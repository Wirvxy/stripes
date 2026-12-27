//! Android's video decoder, straight to the screen.
//!
//! Three threads meet here. The network thread feeds frames in the moment they are complete. Each
//! decoder has a thread of its own that opens it, shows its pictures and closes it, because opening
//! can take 200 ms and must not hold up the network. The main thread only gives and takes the
//! surface.
//!
//! When a picture is shown: `releaseOutputBufferAtTime` with the present time. Android's compositor
//! looks once per refresh. If it finds two pictures with a time that has come, it takes the newer
//! one and drops the older. Without a time it would show every picture for one refresh, and at 60
//! pictures on a 60 Hz display a single hiccup would then delay all later pictures for good. A time
//! in the future would only add delay. So on 90 and 120 Hz nothing ever waits here.
//!
//! On a 60 Hz display pictures and refreshes come equally fast. When both happen to fall together,
//! tiny irregularities make two pictures land in one refresh and none in the next. There a picture
//! that comes slightly early waits a little, see `due`.
use crate::header::{self, Header};
use crate::link::{hurry, Meter, Sink};
use proto::assembler::Complete;
use proto::server::now_us;
use proto::wire::{FLAG_HEVC, FLAG_KEY};
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_long, c_void, CStr, CString};
use std::ptr::{null_mut, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

// Android's side

#[repr(C)]
struct ANativeWindow([u8; 0]);
#[repr(C)]
struct AMediaCodec([u8; 0]);
#[repr(C)]
struct AMediaFormat([u8; 0]);

#[repr(C)]
#[derive(Default)]
struct BufferInfo {
    offset: i32,
    size: i32,
    time_us: i64,
    flags: u32,
}

const TRY_AGAIN_LATER: isize = -1;
const OUTPUT_FORMAT_CHANGED: isize = -2;
const OUTPUT_BUFFERS_CHANGED: isize = -3;

#[link(name = "mediandk")]
extern "C" {
    fn AMediaCodec_createCodecByName(name: *const c_char) -> *mut AMediaCodec;
    fn AMediaCodec_createDecoderByType(mime: *const c_char) -> *mut AMediaCodec;
    fn AMediaCodec_delete(codec: *mut AMediaCodec) -> c_int;
    fn AMediaCodec_configure(
        codec: *mut AMediaCodec, format: *const AMediaFormat, window: *mut ANativeWindow, crypto: *mut c_void, flags: u32,
    ) -> c_int;
    fn AMediaCodec_start(codec: *mut AMediaCodec) -> c_int;
    fn AMediaCodec_stop(codec: *mut AMediaCodec) -> c_int;
    fn AMediaCodec_dequeueInputBuffer(codec: *mut AMediaCodec, timeout_us: i64) -> isize;
    fn AMediaCodec_getInputBuffer(codec: *mut AMediaCodec, index: usize, size: *mut usize) -> *mut u8;
    // The offset is a `long` on every kind of phone.
    fn AMediaCodec_queueInputBuffer(codec: *mut AMediaCodec, index: usize, offset: c_long, size: usize, time_us: u64, flags: u32) -> c_int;
    fn AMediaCodec_dequeueOutputBuffer(codec: *mut AMediaCodec, info: *mut BufferInfo, timeout_us: i64) -> isize;
    fn AMediaCodec_releaseOutputBuffer(codec: *mut AMediaCodec, index: usize, render: bool) -> c_int;
    fn AMediaCodec_releaseOutputBufferAtTime(codec: *mut AMediaCodec, index: usize, at_ns: i64) -> c_int;
    fn AMediaFormat_new() -> *mut AMediaFormat;
    fn AMediaFormat_delete(format: *mut AMediaFormat) -> c_int;
    fn AMediaFormat_setInt32(format: *mut AMediaFormat, name: *const c_char, value: i32);
    fn AMediaFormat_setString(format: *mut AMediaFormat, name: *const c_char, value: *const c_char);
    fn AMediaFormat_setBuffer(format: *mut AMediaFormat, name: *const c_char, data: *const c_void, size: usize);
}

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(env: *mut c_void, surface: *mut c_void) -> *mut ANativeWindow;
    fn ANativeWindow_release(window: *mut ANativeWindow);
}

#[link(name = "log")]
extern "C" {
    fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

/// Android 13.
type OnRendered = unsafe extern "C" fn(*mut AMediaCodec, *mut c_void, i64, i64);
type SetOnRendered = unsafe extern "C" fn(*mut AMediaCodec, OnRendered, *mut c_void) -> c_int;

/// Finds a function that is newer than the oldest Android this runs on.
fn find(library: &CStr, name: &CStr) -> Option<NonNull<c_void>> {
    // SAFETY: two proper C strings. The libraries are loaded already and never go away.
    unsafe {
        let library = libc::dlopen(library.as_ptr(), libc::RTLD_NOW);
        if library.is_null() {
            return None;
        }
        NonNull::new(libc::dlsym(library, name.as_ptr()))
    }
}

/// Only about decoders. Never what is on the screen, typed or used to connect.
fn note(text: String) {
    if let Ok(text) = CString::new(text) {
        // SAFETY: two proper C strings. 4 means information.
        unsafe { __android_log_write(4, c"Stripes".as_ptr(), text.as_ptr()) };
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The clock of Android's displays, and of SystemClock.uptimeMillis().
pub fn monotonic_ns() -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid place for the answer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as i64 * 1_000_000_000 + t.tv_nsec as i64
}

/// Where the pictures go. The memory stays valid as long as this exists, even if Android has
/// taken the surface away meanwhile.
pub struct Window(NonNull<ANativeWindow>);

// SAFETY: Android's windows are counted and locked inside, for use from any thread.
unsafe impl Send for Window {}
unsafe impl Sync for Window {}

impl Window {
    /// # Safety
    /// `env` is this thread's JNI environment and `surface` a valid android.view.Surface.
    pub unsafe fn new(env: *mut c_void, surface: *mut c_void) -> Option<Self> {
        NonNull::new(ANativeWindow_fromSurface(env, surface)).map(Self)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: `new` got one reference, and this gives it back.
        unsafe { ANativeWindow_release(self.0.as_ptr()) };
    }
}

// How decoders are opened

pub struct Choice {
    /// The decoders for H.264 and HEVC, or empty for Android's choice.
    pub names: [String; 2],
    /// Bit 0 if the H.264 one can work without buffering, bit 1 for the HEVC one.
    pub low_latency: u32,
    /// Android's API level.
    pub sdk: i32,
    pub refresh_hz: f64,
}

/// The makers' own switches against buffering, for phones from before Android 11 and for some
/// newer ones. A decoder ignores the ones it does not know.
const VENDOR: [(&[&str], &CStr, i32); 7] = [
    (&["qcom", "qti"], c"vendor.qti-ext-dec-low-latency.enable", 1),
    (&["qcom", "qti"], c"vendor.qti-ext-dec-picture-order.enable", 1),
    (&["exynos"], c"vendor.rtc-ext-dec-low-latency.enable", 1),
    (&["hisi"], c"vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-req", 1),
    (&["hisi"], c"vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-rdy", -1),
    (&["mtk"], c"vdec-lowlatency", 1),
    (&["amlogic"], c"vendor.low-latency.enable", 1),
];

// What is asked of a decoder. Whenever one refuses, the next step asks for less.
/// Everything that lowers the delay.
const ALL: u32 = 0;
/// Only what Android documents.
const DOCUMENTED: u32 = 1;
// 2 is the chosen decoder without any wishes.
/// Whatever Android opens for this kind of video.
const PLAIN: u32 = 3;

struct Format(NonNull<AMediaFormat>);

impl Format {
    fn new() -> Option<Self> {
        // SAFETY: no conditions.
        NonNull::new(unsafe { AMediaFormat_new() }).map(Self)
    }
    fn int(&self, name: &CStr, value: i32) {
        // SAFETY: a valid format and a proper C string.
        unsafe { AMediaFormat_setInt32(self.0.as_ptr(), name.as_ptr(), value) };
    }
    fn text(&self, name: &CStr, value: &CStr) {
        // SAFETY: as above.
        unsafe { AMediaFormat_setString(self.0.as_ptr(), name.as_ptr(), value.as_ptr()) };
    }
    fn bytes(&self, name: &CStr, value: &[u8]) {
        // SAFETY: as above. The bytes are copied.
        unsafe { AMediaFormat_setBuffer(self.0.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len()) };
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        // SAFETY: made in `new`, and used by nobody else.
        unsafe { AMediaFormat_delete(self.0.as_ptr()) };
    }
}

// One decoder

/// How long a decoder's thread sleeps at most before it looks whether it should end.
const IDLE_US: u64 = 20_000;

#[derive(Clone, Copy)]
struct Raw(NonNull<AMediaCodec>);

// SAFETY: Android's decoders take calls from any thread. `Codec::raw` guards their end.
unsafe impl Send for Raw {}

/// One decoder, from before it is opened until it is gone.
struct Codec {
    hevc: bool,
    config: Vec<Vec<u8>>,
    size: (u32, u32),
    /// Room for one frame.
    room: usize,
    meter: Arc<Meter>,
    /// There while it can be fed. Locked while feeding, so that nobody closes it meanwhile.
    raw: Mutex<Option<Raw>>,
    /// Told to end. Otherwise it ends only after an error.
    quit: AtomicBool,
    ended: AtomicBool,
    /// Takes frames.
    opened: AtomicBool,
    pictures: AtomicU32,
    inside: Mutex<Inside>,
    /// Android tells when pictures are visible. Not every phone that promises to does it.
    confirms: AtomicBool,
}

/// What is known about the frames inside the decoder.
struct Inside {
    /// When the last ones were fed, which also names them, and when the PC captured them.
    times: [(u64, u64); 64],
    count: usize,
    newest: u64,
    /// Fed since the last picture came out, and when the first of them was.
    unanswered: u32,
    since: u64,
}

impl Inside {
    /// Returns the name of the new frame.
    fn add(&mut self, now: u64, capture_us: u64) -> u64 {
        self.newest = now.max(self.newest + 1);
        self.times[self.count % self.times.len()] = (self.newest, capture_us);
        self.count = self.count.wrapping_add(1);
        if self.unanswered == 0 {
            self.since = now;
        }
        self.unanswered += 1;
        self.newest
    }

    fn captured(&self, name: u64) -> Option<u64> {
        self.times.iter().find(|t| t.0 == name && name != 0).map(|t| t.1)
    }
}

enum Fed {
    Yes,
    /// Later.
    Full,
    /// This many bytes do not fit.
    TooBig(usize),
    Error,
}

impl Codec {
    fn end(&self) {
        self.quit.store(true, SeqCst);
    }

    fn open(&self) -> bool {
        self.opened.load(SeqCst) && !self.quit.load(SeqCst) && !self.ended.load(SeqCst)
    }

    /// Never waits. On the network thread.
    fn feed(&self, frame: &Frame) -> Fed {
        let guard = lock(&self.raw);
        let Some(Raw(codec)) = *guard else { return Fed::Full };
        let codec = codec.as_ptr();
        // SAFETY: the decoder is not closed while `guard` lives.
        let index = match unsafe { AMediaCodec_dequeueInputBuffer(codec, 0) } {
            i if i >= 0 => i as usize,
            TRY_AGAIN_LATER => return Fed::Full,
            _ => return Fed::Error,
        };
        let mut room = 0;
        // SAFETY: an index that was just handed out.
        let buffer = unsafe { AMediaCodec_getInputBuffer(codec, index, &mut room) };
        if buffer.is_null() {
            return Fed::Error;
        }
        let nothing = Vec::new();
        let (config, body) = frame.header.as_ref().map_or((&nothing, 0), |h| (&h.config, h.body));
        let body = frame.data.get(body..).unwrap_or_default();
        let size = config.iter().map(Vec::len).sum::<usize>() + body.len();
        if size > room {
            return Fed::TooBig(size);
        }
        let mut at = 0;
        for part in config.iter().map(Vec::as_slice).chain([body]) {
            // SAFETY: all parts together fit, as checked above, and nobody else has this buffer.
            unsafe { std::ptr::copy_nonoverlapping(part.as_ptr(), buffer.add(at), part.len()) };
            at += part.len();
        }
        let time = lock(&self.inside).add(now_us(), frame.capture_us);
        // SAFETY: the index from above, with that many bytes written.
        match unsafe { AMediaCodec_queueInputBuffer(codec, index, 0, size, time, 0) } {
            0 => Fed::Yes,
            _ => Fed::Error,
        }
    }

    /// The decoder's own thread.
    fn run(self: Arc<Self>, shared: Arc<Shared>, window: Arc<Window>) {
        hurry(-10);
        if let Some(raw) = self.start(&shared, &window) {
            *lock(&self.raw) = Some(raw);
            self.opened.store(true, SeqCst);
            self.show(raw.0.as_ptr(), &shared);
            // Waits for a frame that is being fed right now. Nobody feeds it after this.
            *lock(&self.raw) = None;
            // SAFETY: no other thread can get at it any more. `rendered` is not called after this,
            // because closing waits for the thread that calls it.
            unsafe {
                AMediaCodec_stop(raw.0.as_ptr());
                AMediaCodec_delete(raw.0.as_ptr());
            }
        }
        drop(window);
        self.ended.store(true, SeqCst);
        lock(&shared.now).codec = None;
        shared.gone.notify_all();
    }

    /// Opens the decoder with as many of our wishes as it accepts.
    fn start(&self, shared: &Shared, window: &Window) -> Option<Raw> {
        let step = &shared.step[self.hevc as usize];
        for s in step.load(SeqCst)..=PLAIN {
            if self.quit.load(SeqCst) {
                return None;
            }
            let name = &shared.choice.names[self.hevc as usize];
            let by_name = CString::new(name.as_str()).ok().filter(|n| s < PLAIN && !n.is_empty());
            let mime = if self.hevc { c"video/hevc" } else { c"video/avc" };
            let format = self.format(shared, mime, s)?;
            // SAFETY: proper C strings.
            let made = unsafe {
                match &by_name {
                    Some(n) => AMediaCodec_createCodecByName(n.as_ptr()),
                    None => AMediaCodec_createDecoderByType(mime.as_ptr()),
                }
            };
            let Some(codec) = NonNull::new(made) else { continue };
            // SAFETY: all of them valid. `self` outlives the decoder: `run` owns a reference to it
            // until after it has closed the decoder.
            let error = unsafe {
                let mut error = AMediaCodec_configure(codec.as_ptr(), format.0.as_ptr(), window.0.as_ptr(), null_mut(), 0);
                if error == 0 {
                    if let Some(f) = shared.set_on_rendered {
                        f(codec.as_ptr(), rendered, (self as *const Self).cast_mut().cast());
                    }
                    error = AMediaCodec_start(codec.as_ptr());
                }
                error
            };
            let (kind, (w, h)) = (if self.hevc { "HEVC" } else { "H.264" }, self.size);
            if error == 0 {
                step.store(s, SeqCst);
                let name = if by_name.is_some() { name } else { "Android's choice" };
                note(format!("Decoding {kind}, {w} x {h}, with {name}, step {s}"));
                return Some(Raw(codec));
            }
            note(format!("The {kind} decoder refused step {s}, error {error}"));
            // SAFETY: nobody else has seen it.
            unsafe { AMediaCodec_delete(codec.as_ptr()) };
        }
        None
    }

    fn format(&self, shared: &Shared, mime: &CStr, step: u32) -> Option<Format> {
        let f = Format::new()?;
        let (width, height) = self.size;
        f.text(c"mime", mime);
        f.int(c"width", width as i32);
        f.int(c"height", height as i32);
        f.int(c"max-input-size", self.room as i32);
        for (name, config) in [c"csd-0", c"csd-1"].into_iter().zip(&self.config) {
            f.bytes(name, config);
        }
        let choice = &shared.choice;
        if step < PLAIN {
            // BT.709, limited range. That is what the PC sends, should the video itself not say so.
            f.int(c"color-standard", 1);
            f.int(c"color-range", 2);
            f.int(c"color-transfer", 3);
        }
        if step <= DOCUMENTED {
            f.int(c"priority", 0);
            f.int(c"frame-rate", 60);
            if choice.sdk >= 30 && choice.low_latency >> self.hevc as u32 & 1 == 1 {
                f.int(c"low-latency", 1);
            }
        }
        if step == ALL {
            // Makes the decoder's clock run fast, so each picture is done sooner. Much more than the
            // chip can do would be refused, so big pictures ask for less.
            const FAST: u32 = 3840 * 2160 * 60;
            f.int(c"operating-rate", (FAST / width.saturating_mul(height).max(1)).clamp(120, 240) as i32);
            let name = choice.names[self.hevc as usize].to_ascii_lowercase();
            for (makers, key, value) in VENDOR {
                if name.is_empty() || makers.iter().any(|m| name.contains(m)) {
                    f.int(key, value);
                }
            }
        }
        Some(f)
    }

    /// Shows pictures until told to end, or until the decoder fails.
    fn show(&self, codec: *mut AMediaCodec, shared: &Shared) {
        let period = (1e6 / shared.choice.refresh_hz) as u64;
        // The picture to show next, with its name, and when.
        let mut next: Option<(usize, u64)> = None;
        let (mut at, mut last) = (0, 0);
        let mut look = false;
        while !self.quit.load(SeqCst) {
            let now = now_us();
            let wait = match next {
                None => IDLE_US,
                Some(_) if look => 0,
                Some((index, name)) if now >= at => {
                    // SAFETY: an index from below that was not given back yet.
                    unsafe { AMediaCodec_releaseOutputBufferAtTime(codec, index, monotonic_ns()) };
                    if !self.confirms.load(SeqCst) {
                        let captured = lock(&self.inside).captured(name);
                        if let Some(capture_us) = captured {
                            self.meter.shown(now, capture_us, false);
                        }
                    }
                    (next, last) = (None, now);
                    continue;
                }
                Some(_) => at - now,
            };
            look = false;
            let mut info = BufferInfo::default();
            // SAFETY: only this thread closes the decoder, and not before this function returns.
            match unsafe { AMediaCodec_dequeueOutputBuffer(codec, &mut info, wait as i64) } {
                i if i >= 0 => {
                    let (now, name) = (now_us(), info.time_us as u64);
                    self.pictures.fetch_add(1, SeqCst);
                    // If a newer frame is inside, its picture may be ready already.
                    look = {
                        let mut inside = lock(&self.inside);
                        inside.unanswered = 0;
                        inside.newest > name
                    };
                    let took = now.saturating_sub(name);
                    if took < 1_000_000 {
                        self.meter.decoded(took);
                    }
                    if let Some((older, _)) = next.replace((i as usize, name)) {
                        // SAFETY: as above.
                        unsafe { AMediaCodec_releaseOutputBuffer(codec, older, false) };
                    }
                    at = due(now, last, period);
                }
                TRY_AGAIN_LATER | OUTPUT_FORMAT_CHANGED | OUTPUT_BUFFERS_CHANGED => {}
                error => {
                    note(format!("The decoder failed, error {error}"));
                    return;
                }
            }
        }
    }
}

/// When to show a picture that is ready `now`.
///
/// Normally at once. But if the last one was shown a little less than one refresh ago, both could
/// land in the same refresh, so wait for the rest of it. Never longer than a quarter: after a
/// hiccup, catching up at once is better. Each wait is a little shorter than the one before, so
/// that the delay goes away again. In a simulation of a 60 Hz display this halved the pictures
/// that were skipped, for 1 ms of delay.
fn due(now: u64, last: u64, period: u64) -> u64 {
    let ideal = last + period - period / 100;
    if ideal > now && ideal - now <= period / 4 {
        ideal
    } else {
        now
    }
}

/// Android has shown a picture. On one of its own threads.
unsafe extern "C" fn rendered(_: *mut AMediaCodec, codec: *mut c_void, name: i64, at_ns: i64) {
    // SAFETY: `Codec::start` passed itself, and it exists for longer than the decoder does.
    let codec = unsafe { &*codec.cast::<Codec>() };
    codec.confirms.store(true, SeqCst);
    let captured = lock(&codec.inside).captured(name as u64);
    if let Some(capture_us) = captured {
        let ago = (monotonic_ns() - at_ns) / 1000;
        // Anything else is not a time on this clock.
        let ago = if (-100_000..2_000_000).contains(&ago) { ago } else { 0 };
        codec.meter.shown(now_us().saturating_add_signed(-ago), capture_us, true);
    }
}

// What the threads share

struct Shared {
    choice: Choice,
    meter: Arc<Meter>,
    set_on_rendered: Option<SetOnRendered>,
    /// What the decoders for H.264 and HEVC accepted.
    step: [AtomicU32; 2],
    /// The expected size of the video, for HEVC.
    size: Mutex<(u32, u32)>,
    now: Mutex<Now>,
    /// A decoder has gone away.
    gone: Condvar,
}

#[derive(Default)]
struct Now {
    window: Option<Arc<Window>>,
    /// There from before it is opened until it has let go of its window.
    codec: Option<Arc<Codec>>,
}

/// The main thread's end.
pub struct Video(Arc<Shared>);

impl Video {
    pub fn new(choice: Choice, meter: Arc<Meter>) -> (Self, Decoder) {
        // SAFETY: that is the declared type of this function.
        let set_on_rendered = (choice.sdk >= 33)
            .then(|| find(c"libmediandk.so", c"AMediaCodec_setOnFrameRenderedCallback"))
            .flatten()
            .map(|f| unsafe { std::mem::transmute::<*mut c_void, SetOnRendered>(f.as_ptr()) });
        let shared = Arc::new(Shared {
            choice,
            meter,
            set_on_rendered,
            step: [AtomicU32::new(ALL), AtomicU32::new(ALL)],
            size: Mutex::new((1920, 1080)),
            now: Mutex::default(),
            gone: Condvar::new(),
        });
        let decoder = Decoder {
            shared: shared.clone(),
            codec: None,
            backlog: VecDeque::new(),
            allowed: PATIENT,
            refused: 0,
            broken: true,
            ask: false,
            troubles: 0,
            not_before: 0,
            room: 0,
        };
        (Self(shared), decoder)
    }

    /// The size of the video, as far as known.
    pub fn size(&self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            *lock(&self.0.size) = (width, height);
        }
    }

    /// Shows the video on `window` from now on. Returns when nothing uses the old one any more.
    pub fn surface(&self, window: Option<Window>) {
        if let (Some(new), Some(old)) = (&window, &lock(&self.0.now).window) {
            if new.0 == old.0 {
                return;
            }
        }
        self.end();
        // The window may be drawn on until this function returns. A decoder that hangs for longer
        // than this would make Android close the app. Its window stays valid memory, so then the
        // worst that can happen is a picture nobody sees.
        self.wait(Duration::from_secs(2));
        let Some(window) = window else { return };
        lock(&self.0.now).window = Some(Arc::new(window));
    }

    /// Takes the window away without waiting.
    pub fn end(&self) {
        let mut now = lock(&self.0.now);
        now.window = None;
        if let Some(c) = &now.codec {
            c.end();
        }
    }

    /// Waits until the decoder is gone.
    pub fn wait(&self, at_most: Duration) {
        let guard = lock(&self.0.now);
        drop(self.0.gone.wait_timeout_while(guard, at_most, |now| now.codec.is_some()));
    }
}

// The network thread's end

/// Frames that may wait while there is no decoder yet: about a second. Decoding them all takes less
/// time than getting a new keyframe.
const PATIENT: usize = 60;
/// Frames that may wait for a decoder that works.
const BACKLOG: usize = 8;
/// A decoder that takes nothing for so long is stuck.
const STUCK_US: u64 = 500_000;
/// More pictures than any decoder may hold back.
const HELD_BACK: u32 = 20;

struct Frame {
    data: Vec<u8>,
    key: bool,
    hevc: bool,
    header: Option<Header>,
    capture_us: u64,
}

pub struct Decoder {
    shared: Arc<Shared>,
    codec: Option<Arc<Codec>>,
    backlog: VecDeque<Frame>,
    allowed: usize,
    /// Since when the decoder has taken nothing, or 0.
    refused: u64,
    /// Nothing can be decoded before the next keyframe.
    broken: bool,
    /// Still has to ask for it.
    ask: bool,
    /// Failures in a row.
    troubles: u32,
    /// Do not try again before this.
    not_before: u64,
    /// Size of the biggest frame that did not fit.
    room: usize,
}

impl Decoder {
    /// Only a keyframe can help now.
    fn fail(&mut self) {
        self.backlog.clear();
        self.broken = true;
        self.ask = true;
    }

    /// The decoder failed. Try again, but not too fast, and with fewer wishes if it accepted them and
    /// then did not work. If it could not be opened at all, the reason was something else, such as
    /// another app that is using it.
    fn trouble(&mut self, codec: &Codec, now: u64) {
        let pictures = codec.pictures.load(SeqCst);
        self.troubles = if pictures >= 100 { 1 } else { self.troubles + 1 };
        if codec.opened.load(SeqCst) && (pictures == 0 || self.troubles >= 3) {
            let step = &self.shared.step[codec.hevc as usize];
            step.store((step.load(SeqCst) + 1).min(PLAIN), SeqCst);
        }
        self.not_before = now + (20_000 << self.troubles.min(7));
    }

    /// Opens a decoder for the keyframe at the front, if there is a window for it.
    fn open(&mut self, now: u64) {
        let Some(frame) = self.backlog.front() else { return };
        let Some(header) = frame.header.as_ref().filter(|_| frame.key) else {
            self.not_before = self.not_before.max(now + 100_000);
            return self.fail();
        };
        if now < self.not_before {
            return;
        }
        let mut state = lock(&self.shared.now);
        // One at a time: a window takes only one decoder.
        let (Some(window), None) = (state.window.clone(), &state.codec) else { return };
        let size = header.size.unwrap_or(*lock(&self.shared.size));
        let codec = Arc::new(Codec {
            hevc: frame.hevc,
            config: header.config.clone(),
            size,
            room: (size.0 as u64 * size.1 as u64 * 3 / 4).clamp(1 << 20, 8 << 20).max(self.room as u64) as usize,
            meter: self.shared.meter.clone(),
            raw: Mutex::new(None),
            quit: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            opened: AtomicBool::new(false),
            pictures: AtomicU32::new(0),
            inside: Mutex::new(Inside { times: [(0, 0); 64], count: 0, newest: 0, unanswered: 0, since: 0 }),
            confirms: AtomicBool::new(false),
        });
        let (running, shared) = (codec.clone(), self.shared.clone());
        let thread = std::thread::Builder::new().name("Stripes video".into()).spawn(move || running.run(shared, window));
        if thread.is_err() {
            self.not_before = now + 1_000_000;
            return;
        }
        state.codec = Some(codec.clone());
        drop(state);
        self.codec = Some(codec);
        self.refused = 0;
    }

    /// Moves waiting frames into the decoder.
    fn feed(&mut self) {
        let now = now_us();
        if self.codec.as_ref().is_some_and(|c| c.ended.load(SeqCst)) {
            if let Some(c) = self.codec.take() {
                if !c.quit.load(SeqCst) {
                    self.trouble(&c, now);
                }
            }
            // The pictures that later frames build on are gone with it.
            if !self.backlog.front().is_some_and(|f| f.key) {
                self.fail();
            }
        }
        if self.codec.is_none() && !self.backlog.is_empty() {
            self.open(now);
        }
        let Some(codec) = self.codec.clone() else { return self.limit(None, now) };
        while let Some(frame) = self.backlog.front().filter(|_| codec.open()) {
            let same = frame.hevc == codec.hevc && frame.header.as_ref().is_none_or(|h| h.config == codec.config);
            if !same {
                // The size of the video or the kind of compression has changed.
                codec.end();
                break;
            }
            match codec.feed(frame) {
                Fed::Yes => {
                    self.refused = 0;
                    self.backlog.pop_front();
                }
                Fed::Full => {
                    // Counts on even if the backlog is given up meanwhile.
                    if self.refused == 0 {
                        self.refused = now;
                    }
                    break;
                }
                Fed::TooBig(size) if size > codec.room => {
                    self.room = size * 2;
                    codec.end();
                    break;
                }
                Fed::TooBig(_) | Fed::Error => return self.replace(&codec, now),
            }
        }
        self.limit(Some(&codec), now);
    }

    fn replace(&mut self, codec: &Codec, now: u64) {
        codec.end();
        self.trouble(codec, now);
        self.fail();
    }

    /// Gives up on frames that wait too long, and on a decoder that no longer works.
    fn limit(&mut self, codec: Option<&Arc<Codec>>, now: u64) {
        let waiting = self.backlog.len();
        let Some(codec) = codec.filter(|c| c.open()) else {
            self.allowed = PATIENT;
            if waiting > PATIENT {
                self.fail();
            }
            return;
        };
        let silent = {
            let inside = lock(&codec.inside);
            inside.unanswered > HELD_BACK && now.saturating_sub(inside.since) > STUCK_US
        };
        let blocked = self.refused != 0 && now.saturating_sub(self.refused) > STUCK_US;
        if silent || blocked {
            note("The decoder is stuck".into());
            let codec = codec.clone();
            return self.replace(&codec, now);
        }
        // What piled up while the decoder was opened may drain, but not grow again.
        self.allowed = self.allowed.min(waiting + 4).max(BACKLOG);
        if waiting > self.allowed {
            self.fail();
        }
    }
}

impl Sink for Decoder {
    fn frame(&mut self, f: Complete) {
        let (key, hevc) = (f.flags & FLAG_KEY != 0, f.flags & FLAG_HEVC != 0);
        if key {
            // It replaces everything before it.
            self.backlog.clear();
            (self.broken, self.ask) = (false, false);
        } else if self.broken {
            return;
        }
        let header = if key { header::read(&f.data, hevc) } else { None };
        self.backlog.push_back(Frame { data: f.data, key, hevc, header, capture_us: f.capture_us });
        self.feed();
    }

    fn pump(&mut self) -> bool {
        self.feed();
        // Without a window or a decoder there is nothing to hurry for.
        !self.backlog.is_empty() && self.codec.is_some()
    }

    fn failed(&mut self) -> bool {
        // Without a window a keyframe would only be lost again.
        let now = self.ask && now_us() >= self.not_before && lock(&self.shared.now).window.is_some();
        self.ask &= !now;
        now
    }

    fn reset(&mut self) {
        self.backlog.clear();
        // The next connection starts with a keyframe anyway.
        (self.broken, self.ask) = (true, false);
    }
}
