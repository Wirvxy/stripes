//! The video thread: capture, convert, encode, send.
//!
//! `Video` decides what is opened, closed and tried again, and when. It knows the hardware only as
//! `Hardware`, so that the tests can put one in its place that fails in every way.
use crate::capture::Capture;
use crate::closer;
use crate::diag::{self, Meter, Step};
use crate::encoder::{self, Encoder};
use crate::gpu::{fail, Converter, Gpu, Readback};
use crate::input::{say, InputHandler};
use crate::pattern::{Busy, Drawn, Pattern};
use crate::recovery::{classify, Fault, Next, Recovery, ENCODER, STUCK};
use crate::soft::{self, Painter, SoftEncoder, Turn};
use proto::server::{now_us, Server, Session, DEFAULT_MAX_KBPS};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{Error, Result, HRESULT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::*;

/// After the picture stops changing, this many repeats let the encoder sharpen it.
const REFINE: u32 = 12;
const TICK_US: u64 = 16_667;
/// The same when the processor does the work.
const SOFT_TICK_US: u64 = 1_000_000 / soft::FPS as u64;
/// Faster monitors are capped here; no iPhone shows more than 120 frames a second.
const MIN_GAP_US: u64 = 8_000;
/// The longer side of the largest picture that the processor has to encode.
const SOFT_SIDE: u32 = 1920;

/// No wait is longer than this without a look at whether the program ends.
const SLICE: Duration = Duration::from_millis(50);
/// How long the driver may take to close what it had before it counts as stuck.
const CLOSING: Duration = Duration::from_secs(10);
/// The same after a stream without trouble, where nothing depends on it yet.
const CLOSING_AFTERWARDS: Duration = Duration::from_secs(2);
const REPORT_EVERY: Duration = Duration::from_secs(10);

pub struct Options {
    pub monitor: usize,
    pub test_pattern: bool,
    /// Use the demanding test picture for benchmarks.
    pub busy: bool,
    /// Leave the video hardware alone from the start.
    pub software: bool,
}

/// What the window should know.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// From now on the processor does the video work.
    Safe,
    /// The driver kept failing, so nothing is streamed until `Control::again`. Says why.
    Stopped(String),
    /// Streaming is possible again.
    Running,
}

#[derive(Default)]
pub struct Control {
    /// Set by the user's click to try again after `Stopped`.
    pub again: AtomicBool,
}

/// Picture width for a phone that is far away and has set no limit of its own.
const FAR_WIDTH: u32 = 1280;

/// Runs until the server is stopped.
pub fn run(server: Arc<Server>, input: Arc<InputHandler>, opt: Options, control: Arc<Control>, tell: impl Fn(Notice)) {
    let software = opt.software;
    let hw = Real { server: server.clone(), input, opt };
    Video::new(hw, &server, &control, tell, software).run();
}

/// What the encoder has to deliver: the phone's wishes, as far as this PC can fulfil them.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Want {
    software: bool,
    hevc: bool,
    max_width: u32,
    /// The highest bitrate to expect; the hardware cannot go higher later without stuttering.
    ceiling: u32,
}

impl Want {
    /// An encoder opened for `self` can do what is wanted now.
    fn covers(&self, now: Want) -> bool {
        now.ceiling <= self.ceiling && Want { ceiling: self.ceiling, ..now } == *self
    }
}

/// What the video thread needs from the outside world.
trait Hardware {
    /// Everything that is open for one phone.
    type Rig;
    fn installed(&mut self, hevc: bool) -> bool;
    /// Opens the graphics device, if this kind of work needs one.
    fn device(&mut self, software: bool) -> Result<Self::Rig>;
    /// Starts capturing. False if the encoder in the rig was opened for a picture of another shape.
    fn capture(&mut self, rig: &mut Self::Rig) -> Result<bool>;
    fn encoder(&mut self, rig: &mut Self::Rig, s: &Session, want: Want) -> Result<()>;
    /// Sends the next frame or waits a moment for a change. True if there was a new picture.
    fn step(&mut self, rig: &mut Self::Rig, s: &Session, meter: &mut Meter) -> Result<bool>;
    /// Fails with the reason once Windows has taken the device away.
    fn check(&self, rig: &Self::Rig) -> Result<()>;
    /// False once the monitor has changed.
    fn current(&self, rig: &Self::Rig) -> bool;
    /// Gives up capturing, and the encoder too if asked. Returns at once; another thread closes them.
    fn release(&mut self, rig: &mut Self::Rig, encoder: bool);
    /// The same for everything.
    fn close(&mut self, rig: Self::Rig);
    /// Waits until everything is closed. False if that takes longer than `limit`.
    fn finished(&mut self, limit: Duration) -> bool;
    fn now(&self) -> Duration;
    fn sleep(&mut self, time: Duration);
}

/// A rig and what is ready in it.
struct Open<R> {
    rig: R,
    capturing: bool,
    /// What the encoder was opened for, if there is one.
    encoder: Option<Want>,
}

struct Video<'a, H: Hardware, T: Fn(Notice)> {
    hw: H,
    server: &'a Server,
    control: &'a Control,
    tell: T,
    recovery: Recovery,
    /// Nothing is opened before this time, whichever phone connects.
    not_before: Duration,
    /// The user does not want the video hardware to be used.
    software: bool,
    /// Whether there are hardware encoders for H.264 and H.265, once that has been looked up.
    installed: Option<[bool; 2]>,
    /// The hardware encoder for H.265 does not work on this PC.
    no_hevc: bool,
    /// The window knows that the processor does the work.
    told_safe: bool,
    /// Failures since there last was a new picture.
    failures: u32,
    /// Why the desktop is out of reach at the moment.
    away: Option<HRESULT>,
    meter: Meter,
    reported: Duration,
}

impl<'a, H: Hardware, T: Fn(Notice)> Video<'a, H, T> {
    fn new(hw: H, server: &'a Server, control: &'a Control, tell: T, software: bool) -> Self {
        Self {
            hw,
            server,
            control,
            tell,
            recovery: Recovery::default(),
            not_before: Duration::ZERO,
            software,
            installed: None,
            no_hevc: false,
            told_safe: false,
            failures: 0,
            away: None,
            meter: Meter::new(),
            reported: Duration::ZERO,
        }
    }

    fn run(&mut self) {
        self.tell_safe(self.software);
        while let Some(s) = self.server.next_session() {
            self.session(&s);
        }
        diag::log!("The video thread ends");
    }

    /// Streams to one phone for as long as it stays.
    fn session(&mut self, s: &Session) {
        let start = self.hw.now();
        diag::log!("Session starts");
        self.meter = Meter::new();
        self.reported = start;
        let mut open = None;
        while self.pause(s) {
            let r = self.stream(&mut open, s);
            if self.server.stopping() {
                break;
            }
            let Err(e) = r else { break };
            if let Some(why) = self.failed(&mut open, &e) {
                self.stopped(why);
                break;
            }
        }
        if let Some(o) = open {
            self.hw.close(o.rig);
            if !self.closed(CLOSING_AFTERWARDS) {
                diag::log!("Still closing after the session");
            }
        }
        let took = (self.hw.now() - start).as_secs();
        diag::log!("Session ends after {took} s. Last {}", self.line(s));
    }

    /// How it went since the last line, on the PC and on the way to the phone.
    fn line(&mut self, s: &Session) -> String {
        let l = s.take_link();
        self.meter.link(&l.round_trips, l.packets, l.lost);
        self.meter.line()
    }

    /// Keeps the distance from the last failure. False if the phone or the program is gone first.
    fn pause(&mut self, s: &Session) -> bool {
        while s.alive() && !self.server.stopping() {
            let left = self.not_before.saturating_sub(self.hw.now());
            if left.is_zero() {
                return true;
            }
            self.hw.sleep(left.min(SLICE));
        }
        false
    }

    /// Opens what is missing and streams until the phone leaves or something fails.
    fn stream(&mut self, open: &mut Option<Open<H::Rig>>, s: &Session) -> Result<()> {
        while s.alive() && !self.server.stopping() {
            let want = self.want(s);
            let Some(o) = open else {
                self.clear()?;
                diag::log!(important = true, "Opening {}", if want.software { "without the video hardware" } else { "the video hardware" });
                *open = Some(Open { rig: self.hw.device(want.software)?, capturing: false, encoder: None });
                continue;
            };
            if o.encoder.is_some_and(|e| !e.covers(want)) {
                diag::log!("The phone wants something else");
                // Capturing starts anew too: only then does the first picture come at once, even if
                // nothing moves on the screen.
                self.release(o, true);
            }
            if !o.capturing {
                self.clear()?;
                let fits = self.hw.capture(&mut o.rig)?;
                o.capturing = true;
                if !fits && o.encoder.is_some() {
                    self.release(o, true);
                    continue;
                }
            }
            if o.encoder.is_none() {
                self.clear()?;
                // Asked again, as a phone that has only just connected may have told us meanwhile.
                let want = self.want(s);
                o.encoder = Some(self.encoder(&mut o.rig, s, want)?);
            }
            if self.hw.step(&mut o.rig, s, &mut self.meter)? {
                self.recovery.captured();
                self.away = None;
                if self.failures > 0 {
                    diag::log!("There is a picture again after {} failures", self.failures);
                    self.failures = 0;
                }
            }
            let now = self.hw.now();
            if now - self.reported >= REPORT_EVERY {
                self.reported = now;
                diag::log!("{}", self.line(s));
            }
        }
        // Phones also leave because the driver hangs, and that has to be remembered.
        open.as_ref().map_or(Ok(()), |o| self.hw.check(&o.rig))
    }

    fn want(&mut self, s: &Session) -> Want {
        let mut hevc = s.hevc() && !self.no_hevc;
        let mut software = self.software || self.recovery.software();
        if !software {
            let hw = &mut self.hw;
            let [h264, h265] = *self.installed.get_or_insert_with(|| {
                let i = [false, true].map(|hevc| hw.installed(hevc));
                diag::log!("Hardware encoders: H.264 {}, H.265 {}", i[0], i[1]);
                i
            });
            hevc &= h265;
            software = !h264 && !hevc;
        }
        self.tell_safe(software);
        let max_width = match s.max_width() {
            // The phone sets no limit, but a full-size picture hardly gets through to another city.
            0 if s.far() => FAR_WIDTH,
            w => w,
        };
        if software {
            // Other phones' wishes for codec and bitrate change nothing here.
            return Want { software, hevc: false, max_width, ceiling: 0 };
        }
        Want { software, hevc, max_width, ceiling: s.max_kbps().max(DEFAULT_MAX_KBPS) }
    }

    /// Opens an encoder; H.264 if H.265 does not work. Returns what it was opened for.
    fn encoder(&mut self, rig: &mut H::Rig, s: &Session, mut want: Want) -> Result<Want> {
        let Err(e) = self.hw.encoder(rig, s, want) else { return Ok(want) };
        // Only if it is this one encoder that does not work, and not the driver.
        if !want.hevc || e.code() != ENCODER || self.hw.check(rig).is_err() {
            return Err(e);
        }
        diag::error("H.265 does not work here, H.264 is used from now on", &e);
        self.no_hevc = true;
        want.hevc = false;
        self.clear()?;
        self.hw.encoder(rig, s, want)?;
        Ok(want)
    }

    fn release(&mut self, o: &mut Open<H::Rig>, encoder: bool) {
        self.hw.release(&mut o.rig, encoder);
        o.capturing = false;
        if encoder {
            o.encoder = None;
        }
    }

    /// Nothing is opened while the driver still has something to close.
    fn clear(&mut self) -> Result<()> {
        if self.closed(CLOSING) {
            return Ok(());
        }
        Err(Error::new(STUCK, "the graphics driver does not finish closing"))
    }

    fn closed(&mut self, limit: Duration) -> bool {
        let end = self.hw.now() + limit;
        loop {
            if self.hw.finished(SLICE) {
                return true;
            }
            if self.server.stopping() || self.hw.now() >= end {
                return false;
            }
        }
    }

    /// Decides what to close after an error and when to try again. Returns the reason if there will
    /// be no other try.
    fn failed(&mut self, open: &mut Option<Open<H::Rig>>, e: &Error) -> Option<&'static str> {
        // A device that is gone explains every other error.
        let removed = open.as_ref().and_then(|o| self.hw.check(&o.rig).err());
        let fault = if removed.is_some() { Fault::Driver } else { classify(e) };
        // A locked PC fails in the same way for hours; once is enough for the log.
        let news = fault != Fault::Away || self.away != Some(e.code());
        self.away = (fault == Fault::Away).then_some(e.code());
        if news {
            diag::error("The stream was interrupted", e);
            if let Some(r) = &removed {
                diag::error("Windows took the graphics device away", r);
            }
            say(format!("The stream was interrupted ({}).", diag::describe(removed.as_ref().unwrap_or(e))));
        }
        match open {
            // The driver is fine, so the device and the encoder can stay.
            Some(o) if fault == Fault::Away && self.hw.current(&o.rig) => self.release(o, false),
            _ => {
                if let Some(o) = open.take() {
                    self.hw.close(o.rig);
                }
            }
        }
        self.failures += 1;
        self.meter.recovery();
        let now = self.hw.now();
        let next = self.recovery.failed(fault, now);
        self.tell_safe(self.recovery.software());
        match next {
            Next::Retry(pause) => {
                self.not_before = now + pause;
                if news {
                    diag::log!(important = true, "{fault:?}, failure {} in a row, next attempt in {pause:?}", self.failures);
                }
                None
            }
            Next::Stop => Some(match fault {
                Fault::Driver if !self.closed(CLOSING_AFTERWARDS) => "The graphics driver no longer responds. Please restart Windows.",
                Fault::Driver => "The graphics driver failed several times, so the stream was switched off to protect this PC.",
                _ => "The stream failed several times, so it was switched off.",
            }),
        }
    }

    /// Lets nobody in until the user wants another try.
    fn stopped(&mut self, why: &str) {
        // A click from before this moment was not meant for it.
        self.control.again.store(false, SeqCst);
        self.server.set_open(false);
        diag::log!(important = true, "Stopped: {why}");
        say(why.into());
        (self.tell)(Notice::Stopped(why.into()));
        while !self.control.again.swap(false, SeqCst) {
            if self.server.stopping() {
                return;
            }
            self.hw.sleep(SLICE);
        }
        diag::log!(important = true, "The user wants another try");
        self.recovery.allow_again();
        self.not_before = Duration::ZERO;
        self.server.set_open(true);
        (self.tell)(Notice::Running);
    }

    fn tell_safe(&mut self, software: bool) {
        if software && !std::mem::replace(&mut self.told_safe, true) {
            diag::log!(important = true, "From now on the processor does the video work");
            (self.tell)(Notice::Safe);
        }
    }
}

/// Encoded size: the desktop, shrunk to the phone's limit, with even sides.
fn fit((w, h): (u32, u32), max_width: u32) -> (u32, u32) {
    let nw = if max_width == 0 { w } else { w.min(max_width.max(320)) };
    let nh = (h as u64 * nw as u64 / w as u64) as u32;
    ((nw & !1).max(2), (nh & !1).max(2))
}

/// The same for the processor, which cannot keep up with everything.
fn soft_fit((w, h): (u32, u32), max_width: u32) -> (u32, u32) {
    let most = if w >= h { SOFT_SIDE } else { (SOFT_SIDE as u64 * w as u64 / h as u64) as u32 };
    fit((w, h), if max_width == 0 { most } else { max_width.min(most) })
}

/// Whatever goes wrong in the video hardware speaks against using it again.
fn hardware(e: Error) -> Error {
    if classify(&e) == Fault::Driver {
        return e;
    }
    Error::new(ENCODER, format!("the video hardware failed: {}", diag::describe(&e)))
}

/// Whatever goes wrong in the software encoder says nothing about the driver or the desktop.
fn software(e: Error) -> Error {
    if classify(&e) == Fault::Other {
        return e;
    }
    fail(format!("the software encoder failed: {}", diag::describe(&e)))
}

/// The pictures that go into the encoder.
#[derive(Clone, Copy, PartialEq)]
struct Source {
    /// As they are captured, before they are turned.
    raw: (u32, u32),
    size: (u32, u32),
    rotation: DXGI_MODE_ROTATION,
    hz: u32,
}

/// From a picture in the desktop's format to an encoded frame.
enum Maker {
    Hardware { enc: Encoder, conv: Converter, picture: Option<ID3D11Texture2D> },
    /// `paint` keeps the last picture. Without a graphics device there is nothing to read back.
    Software { enc: SoftEncoder, paint: Painter, read: Option<Readback> },
}

struct Output {
    maker: Maker,
    hevc: bool,
    source: Source,
    /// There is a picture to encode.
    loaded: bool,
}

impl Output {
    fn tick_us(&self) -> u64 {
        if matches!(self.maker, Maker::Hardware { .. }) { TICK_US } else { SOFT_TICK_US }
    }

    fn load(&mut self, gpu: &Gpu, tex: &ID3D11Texture2D) -> Result<()> {
        match &mut self.maker {
            Maker::Hardware { conv, picture, .. } => *picture = Some(conv.convert(gpu, tex).map_err(hardware)?),
            Maker::Software { paint, read: Some(r), .. } => r.read(gpu, tex, |rows, pitch| paint.paint(rows, pitch).map(|_| ()))?,
            Maker::Software { read: None, .. } => return Err(fail("no way to read the picture")),
        }
        self.loaded = true;
        Ok(())
    }

    /// The same for a picture in normal memory.
    fn load_rows(&mut self, rows: &[u8], pitch: usize) -> Result<()> {
        let Maker::Software { paint, .. } = &mut self.maker else { return Err(fail("the picture is not on the graphics chip")) };
        paint.paint(rows, pitch)?;
        self.loaded = true;
        Ok(())
    }

    fn encode(&mut self, kbps: u32, force_key: bool) -> Result<(Vec<u8>, bool)> {
        match &mut self.maker {
            Maker::Hardware { enc, picture: Some(tex), .. } => {
                enc.set_kbps(kbps);
                enc.encode(tex, force_key).map_err(hardware)
            }
            Maker::Software { enc, paint, .. } => {
                enc.set_kbps(kbps);
                enc.encode(&paint.nv12, force_key).map_err(software)
            }
            Maker::Hardware { picture: None, .. } => Err(fail("nothing to encode")),
        }
    }

    /// Encodes and sends the picture that was loaded last. `at` is when it was on the screen.
    fn send(&mut self, server: &Server, s: &Session, at: u64, repeat: bool, meter: &mut Meter) -> Result<()> {
        let began = now_us();
        let force = s.take_key_request();
        let (data, key) = self.encode(s.kbps(), force)?;
        if force && !key {
            s.request_key();
        }
        let encoded = now_us();
        let bytes = data.len();
        server.send_frame(s, data, key, self.hevc, at, encoded.saturating_sub(at) as u32);
        if key {
            // Requests that came in while this keyframe was being encoded are answered by it.
            s.take_key_request();
        }
        meter.time(Step::Encode, encoded - began);
        meter.time(Step::Send, now_us() - encoded);
        meter.frame(bytes, repeat);
        Ok(())
    }
}

enum Test {
    Plain(Pattern),
    Busy(Busy),
    Drawn(Drawn),
}

/// Dropped in this order: what came from the device goes before it. Never dropped on the video
/// thread, only handed to `closer`, because a driver that hangs may never finish.
struct Rig {
    cap: Option<Capture>,
    out: Option<Output>,
    test: Option<Test>,
    /// None if the processor draws a test picture.
    gpu: Option<Gpu>,
    source: Option<Source>,
    /// No picture has come since capturing started.
    first: bool,
    refine: u32,
    /// Pacing reference for the previous frame. Zero before the first one.
    paced_at: u64,
    /// Number of the next test picture, and when it is due.
    n: u32,
    due: u64,
}

/// Software is capped at 30 pictures/s, including conversion and encoding time.
/// Keep the hardware cooldown after sending, as before.
fn capture_delay(tick: u64, hz: u32, paced_at: u64, now: u64) -> u64 {
    if paced_at == 0 { return 0; }
    let gap = if tick == SOFT_TICK_US { tick } else if hz > 125 { MIN_GAP_US } else { 0 };
    gap.saturating_sub(now.saturating_sub(paced_at))
}

impl Rig {
    fn screen(&mut self, server: &Server, s: &Session, meter: &mut Meter) -> Result<bool> {
        let (Some(cap), Some(out), Some(gpu)) = (&mut self.cap, &mut self.out, &self.gpu) else { return Err(fail("nothing is open")) };
        let tick = out.tick_us();
        let delay = capture_delay(tick, cap.hz, self.paced_at, now_us());
        if delay > 0 {
            std::thread::sleep(Duration::from_micros(delay));
        }
        let wait = if self.refine > 0 { (tick.saturating_sub(now_us() - self.paced_at) / 1000) as u32 } else { 15 };
        let mut began = 0;
        let shown = cap.grab(gpu, server, wait, |t| {
            began = now_us();
            out.load(gpu, t)
        })?;
        if !out.loaded {
            return Ok(false);
        }
        let (at, repeat) = match shown {
            Some(at) => {
                self.refine = REFINE;
                meter.time(Step::Convert, now_us() - began);
                if std::mem::take(&mut self.first) {
                    // A still screen was drawn long ago; that is not delay the phone should report.
                    (now_us(), false)
                } else {
                    meter.time(Step::Capture, began.saturating_sub(at));
                    (at, false)
                }
            }
            None if s.key_requested() => (now_us(), true),
            None if self.refine > 0 && now_us() - self.paced_at >= tick - 1000 => {
                self.refine -= 1;
                (now_us(), true)
            }
            None => return Ok(false),
        };
        out.send(server, s, at, repeat, meter)?;
        // A fresh image started at the readback. Repeats skip readback and start at 'at'.
        // Never use the desktop timestamp here: a still image can be arbitrarily old.
        self.paced_at = match (tick, repeat) {
            (SOFT_TICK_US, true) => at,
            (SOFT_TICK_US, false) => began,
            _ => now_us(),
        };
        Ok(shown.is_some())
    }

    fn test(&mut self, server: &Server, s: &Session, meter: &mut Meter) -> Result<bool> {
        let (Some(test), Some(out)) = (&mut self.test, &mut self.out) else { return Err(fail("nothing is open")) };
        let now = now_us();
        // After a break, go on from here instead of catching up.
        if now > self.due + 100_000 {
            self.due = now;
        }
        std::thread::sleep(Duration::from_micros(self.due.saturating_sub(now)));
        self.due += out.tick_us();
        let at;
        match (test, &self.gpu) {
            (Test::Drawn(d), _) => {
                let pitch = d.size.0 as usize * 4;
                let rows = d.draw(self.n);
                at = now_us();
                out.load_rows(rows, pitch)?;
            }
            (test, Some(gpu)) => {
                let tex = match test {
                    Test::Plain(p) => p.draw(gpu, self.n),
                    Test::Busy(b) => b.draw(gpu, self.n),
                    Test::Drawn(_) => unreachable!(),
                };
                at = now_us();
                out.load(gpu, tex)?;
            }
            _ => return Err(fail("this test picture needs the graphics chip")),
        }
        self.n += 1;
        meter.time(Step::Convert, now_us() - at);
        out.send(server, s, at, false, meter)?;
        Ok(true)
    }
}

struct Real {
    server: Arc<Server>,
    input: Arc<InputHandler>,
    opt: Options,
}

impl Hardware for Real {
    type Rig = Rig;

    fn installed(&mut self, hevc: bool) -> bool {
        encoder::installed(hevc)
    }

    fn device(&mut self, software: bool) -> Result<Rig> {
        let gpu = if self.opt.test_pattern && software { None } else { Some(Gpu::new(self.opt.monitor)?) };
        if let (Some(g), false) = (&gpu, self.opt.test_pattern) {
            let r = g.rect;
            self.input.set_screen(r.left, r.top, r.right - r.left, r.bottom - r.top);
        }
        Ok(Rig { cap: None, out: None, test: None, gpu, source: None, first: true, refine: 0, paced_at: 0, n: 0, due: 0 })
    }

    fn capture(&mut self, rig: &mut Rig) -> Result<bool> {
        let source = if self.opt.test_pattern {
            let size = (1920, 1080);
            if rig.test.is_none() {
                rig.test = Some(match &rig.gpu {
                    None => Test::Drawn(Drawn::new(size)),
                    Some(g) if self.opt.busy => Test::Busy(Busy::new(g, size)?),
                    Some(g) => Test::Plain(Pattern::new(g, size)?),
                });
            }
            Source { raw: size, size, rotation: DXGI_MODE_ROTATION_IDENTITY, hz: 60 }
        } else {
            let gpu = rig.gpu.as_ref().ok_or_else(|| fail("nothing is open"))?;
            let c = Capture::new(gpu)?;
            let source = Source { raw: c.raw, size: c.size, rotation: c.rotation, hz: c.hz };
            rig.cap = Some(c);
            source
        };
        self.server.set_size(source.size.0, source.size.1);
        diag::log!("Capturing {}x{} at {} Hz, rotation {}", source.size.0, source.size.1, source.hz, source.rotation.0);
        (rig.source, rig.first) = (Some(source), true);
        Ok(rig.out.as_ref().is_none_or(|o| o.source == source))
    }

    fn encoder(&mut self, rig: &mut Rig, s: &Session, want: Want) -> Result<()> {
        let source = rig.source.ok_or_else(|| fail("nothing is captured"))?;
        let kbps = s.kbps();
        let (maker, to, name) = if want.software {
            let to = soft_fit(source.size, want.max_width);
            let enc = SoftEncoder::new(to, kbps).map_err(software)?;
            let turn = match source.rotation {
                DXGI_MODE_ROTATION_ROTATE90 => Turn::Quarter,
                DXGI_MODE_ROTATION_ROTATE180 => Turn::Half,
                DXGI_MODE_ROTATION_ROTATE270 => Turn::ThreeQuarters,
                _ => Turn::None,
            };
            let paint = Painter::new(source.raw, to, turn);
            let read = rig.gpu.as_ref().map(|g| Readback::new(g, source.raw)).transpose()?;
            (Maker::Software { enc, paint, read }, to, "the software encoder".to_string())
        } else {
            let gpu = rig.gpu.as_ref().ok_or_else(|| fail("nothing is open"))?;
            let to = fit(source.size, want.max_width);
            let conv = Converter::new(gpu, source.raw, to, source.rotation).map_err(hardware)?;
            match Encoder::new(gpu, want.hevc, to, source.hz.clamp(30, 120), kbps, want.ceiling) {
                Ok(enc) => {
                    let name = enc.name.clone();
                    (Maker::Hardware { enc, conv, picture: None }, to, name)
                }
                Err(e) => {
                    // SAFETY: made from the device, which is protected, and used by nobody else.
                    unsafe { closer::close(conv) };
                    return Err(hardware(e));
                }
            }
        };
        diag::log!(
            important = true,
            "Opened {name}: {}, {}x{}, {kbps} kbit/s now, {} at most",
            if want.hevc { "H.265" } else { "H.264" },
            to.0,
            to.1,
            if want.software { soft::MAX_KBPS } else { want.ceiling }
        );
        rig.out = Some(Output { maker, hevc: want.hevc, source, loaded: false });
        rig.refine = 0;
        // A new encoder starts a new stream, which has to begin with a keyframe.
        s.request_key();
        Ok(())
    }

    fn step(&mut self, rig: &mut Rig, s: &Session, meter: &mut Meter) -> Result<bool> {
        if self.opt.test_pattern {
            rig.test(&self.server, s, meter)
        } else {
            rig.screen(&self.server, s, meter)
        }
    }

    fn check(&self, rig: &Rig) -> Result<()> {
        rig.gpu.as_ref().map_or(Ok(()), |g| g.check())
    }

    fn current(&self, rig: &Rig) -> bool {
        rig.gpu.as_ref().is_none_or(|g| g.current())
    }

    fn release(&mut self, rig: &mut Rig, encoder: bool) {
        let parts = (rig.cap.take(), if encoder { rig.out.take() } else { None });
        if parts.0.is_some() || parts.1.is_some() {
            // SAFETY: made from the device, which is protected, and nobody else has them any more.
            unsafe { closer::close(parts) }
        }
    }

    fn close(&mut self, rig: Rig) {
        // SAFETY: the same, and the device goes with them.
        unsafe { closer::close(rig) }
    }

    fn finished(&mut self, limit: Duration) -> bool {
        closer::finished(limit)
    }

    fn now(&self) -> Duration {
        Duration::from_micros(now_us())
    }

    fn sleep(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::{has_parameter_sets, startup};
    use proto::client::Client;
    use proto::crypto::{random, Psk};
    use proto::server::{bind_udp, Handler};
    use proto::wire::{Event, Feedback, FLAG_HEVC, FLAG_KEY};
    use std::cell::RefCell;
    use std::net::SocketAddr;
    use std::rc::Rc;
    use std::sync::Mutex;
    use std::thread::JoinHandle;
    use std::time::Instant;
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};
    use windows::Win32::Graphics::Dxgi::*;

    #[test]
    fn safe_mode_does_not_sleep_a_full_frame_after_encoding() {
        assert_eq!(capture_delay(SOFT_TICK_US, 60, 0, 5_000), 0);
        assert_eq!(capture_delay(SOFT_TICK_US, 60, 100_000, 115_000), SOFT_TICK_US - 15_000);
        assert_eq!(capture_delay(SOFT_TICK_US, 60, 100_000, 135_000), 0);
        assert_eq!(capture_delay(TICK_US, 144, 100_000, 101_000), MIN_GAP_US - 1000);
        assert_eq!(capture_delay(TICK_US, 60, 100_000, 101_000), 0);
    }

    #[test]
    fn sizes_are_even_and_keep_their_shape() {
        assert_eq!(fit((1920, 1080), 0), (1920, 1080));
        assert_eq!(fit((1920, 1080), 1280), (1280, 720));
        assert_eq!(fit((1366, 768), 0), (1366, 768));
        assert_eq!(fit((3440, 1440), 1920), (1920, 802));
        assert_eq!(fit((1080, 1920), 721), (720, 1280));
        assert_eq!(fit((1920, 1080), 3), (320, 180));
        assert_eq!(soft_fit((3840, 2160), 0), (1920, 1080));
        assert_eq!(soft_fit((3840, 2160), 1280), (1280, 720));
        assert_eq!(soft_fit((1440, 2560), 0), (1080, 1920));
        assert_eq!(soft_fit((1366, 768), 0), (1366, 768));
    }

    #[test]
    fn only_the_video_hardware_is_blamed_for_its_errors() {
        for code in [E_FAIL, E_ACCESSDENIED, DXGI_ERROR_ACCESS_LOST] {
            assert_eq!(hardware(code.into()).code(), ENCODER);
            assert_eq!(classify(&software(code.into())), Fault::Other);
        }
        assert_eq!(hardware(DXGI_ERROR_DEVICE_HUNG.into()).code(), DXGI_ERROR_DEVICE_HUNG);
        assert_eq!(classify(&software(DXGI_ERROR_DEVICE_HUNG.into())), Fault::Other);
    }

    struct Quiet;
    impl Handler for Quiet {
        fn cursor_to(&self, _: u16, _: u16) {}
        fn event(&self, _: &Event) {}
        fn connected(&self, _: SocketAddr) {}
        fn disconnected(&self) {}
    }

    /// A server that people can connect to, for 30 seconds at most.
    struct Host {
        server: Arc<Server>,
        addr: SocketAddr,
        key: Psk,
    }

    fn host() -> Host {
        let sock = bind_udp("127.0.0.1:0".parse().unwrap()).unwrap();
        let (addr, key) = (sock.local_addr().unwrap(), random::<32>());
        let server = Server::new(sock, key, Arc::new(Quiet));
        let net = server.clone();
        std::thread::spawn(move || net.run().unwrap());
        let late = Arc::downgrade(&server);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(30));
            if let Some(s) = late.upgrade() {
                s.stop();
            }
        });
        Host { server, addr, key }
    }

    /// Stays connected, and comes back whenever it is thrown out.
    struct Phone {
        wish: Arc<Mutex<Feedback>>,
        hang_up: Arc<AtomicBool>,
        over: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl Phone {
        fn new(h: &Host, wish: Feedback) -> Self {
            let (addr, key) = (h.addr, h.key);
            let p = Self { wish: Arc::new(Mutex::new(wish)), hang_up: Default::default(), over: Default::default(), thread: None };
            let (wish, hang_up, over) = (p.wish.clone(), p.hang_up.clone(), p.over.clone());
            let work = move || {
                while !over.load(SeqCst) {
                    let Ok(mut c) = Client::connect(&[addr], &key, Duration::from_millis(300)) else { continue };
                    let (mut out, mut clock, mut heard) = (Vec::new(), 0, Instant::now());
                    while heard.elapsed() < Duration::from_millis(500) && !over.load(SeqCst) {
                        if hang_up.swap(false, SeqCst) {
                            c.bye();
                            break;
                        }
                        c.config = wish.lock().unwrap().clone();
                        c.poll(&mut out);
                        if c.state.host_us != clock {
                            (clock, heard) = (c.state.host_us, Instant::now());
                        }
                    }
                }
            };
            Self { thread: Some(std::thread::spawn(work)), ..p }
        }
    }

    // Not `Drop`: the struct update above has to move out of it.
    fn send_away(mut p: Phone) {
        p.over.store(true, SeqCst);
        p.thread.take().unwrap().join().unwrap();
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Did {
        Device,
        Capture,
        Encoder(Want),
        Step,
        Release(bool),
        Close,
    }

    struct World {
        server: Arc<Server>,
        /// What the phone wants, known before anything is opened.
        wish: Arc<Mutex<Feedback>>,
        now: Duration,
        /// Time passes by itself instead of only when somebody waits.
        real: Option<Instant>,
        /// Steps in a row count once.
        did: Vec<(Duration, Did)>,
        /// Open right now: device, capture, encoder.
        open: [bool; 3],
        closing_takes: Duration,
        closed_at: Duration,
        removed: Option<HRESULT>,
        moved: bool,
        installed: [bool; 2],
    }

    impl World {
        fn count(&self, what: impl Fn(&Did) -> bool) -> usize {
            self.did.iter().filter(|(_, d)| what(d)).count()
        }
        fn devices(&self) -> usize {
            self.count(|d| *d == Did::Device)
        }
        fn wants(&self) -> Vec<Want> {
            self.did.iter().filter_map(|(_, d)| if let Did::Encoder(w) = d { Some(*w) } else { None }).collect()
        }
        fn kinds(&self) -> Vec<Did> {
            self.did.iter().map(|(_, d)| *d).collect()
        }
    }

    type Script = Box<dyn FnMut(&mut World, Did) -> Result<()>>;

    /// Hardware that does what the script says. It insists on order: one device at a time, and
    /// nothing opened while something is closing.
    struct Fake {
        w: Rc<RefCell<World>>,
        script: Script,
    }

    impl Fake {
        fn time(&self) -> Duration {
            let w = self.w.borrow();
            w.real.map_or(w.now, |start| w.now + start.elapsed())
        }

        fn note(&mut self, did: Did) -> Result<()> {
            let now = self.time();
            let mut w = self.w.borrow_mut();
            if did != Did::Step || w.did.last().is_none_or(|(_, d)| *d != Did::Step) {
                w.did.push((now, did));
            }
            let part = match did {
                Did::Device => Some(0),
                Did::Capture => Some(1),
                Did::Encoder(_) => Some(2),
                _ => None,
            };
            if let Some(i) = part {
                assert!(now >= w.closed_at, "{did:?} was opened while something was closing");
                assert!(!w.open[i], "{did:?} was opened twice");
                assert!(w.open[..i].iter().all(|o| *o), "{did:?} was opened too early");
            }
            let r = (self.script)(&mut w, did);
            if let Some(i) = part {
                w.open[i] = r.is_ok();
            }
            r
        }

        fn closing(&mut self) {
            let now = self.time();
            let mut w = self.w.borrow_mut();
            w.closed_at = w.closed_at.max(now + w.closing_takes);
        }
    }

    impl Hardware for Fake {
        type Rig = ();
        fn installed(&mut self, hevc: bool) -> bool {
            self.w.borrow().installed[hevc as usize]
        }
        fn device(&mut self, _: bool) -> Result<()> {
            let (server, wish) = (self.w.borrow().server.clone(), self.w.borrow().wish.clone());
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(1) {
                let w = wish.lock().unwrap().clone();
                if server.session().is_none_or(|s| s.hevc() == w.hevc && s.max_width() == w.max_width as u32) {
                    break;
                }
                std::thread::yield_now();
            }
            self.note(Did::Device)
        }
        fn capture(&mut self, _: &mut ()) -> Result<bool> {
            self.note(Did::Capture).map(|_| true)
        }
        fn encoder(&mut self, _: &mut (), _: &Session, want: Want) -> Result<()> {
            let r = self.note(Did::Encoder(want));
            if r.is_err() {
                self.closing();
            }
            r
        }
        fn step(&mut self, _: &mut (), _: &Session, _: &mut Meter) -> Result<bool> {
            assert_eq!(self.w.borrow().open, [true; 3]);
            self.w.borrow_mut().now += Duration::from_millis(16);
            std::thread::yield_now();
            self.note(Did::Step).map(|_| true)
        }
        fn check(&self, _: &()) -> Result<()> {
            self.w.borrow().removed.map_or(Ok(()), |r| Err(r.into()))
        }
        fn current(&self, _: &()) -> bool {
            !self.w.borrow().moved
        }
        fn release(&mut self, _: &mut (), encoder: bool) {
            let _ = self.note(Did::Release(encoder));
            self.closing();
            let mut w = self.w.borrow_mut();
            w.open[1] = false;
            w.open[2] &= !encoder;
        }
        fn close(&mut self, _: ()) {
            let _ = self.note(Did::Close);
            self.closing();
            let mut w = self.w.borrow_mut();
            // The next device is a new one.
            (w.open, w.removed, w.moved) = ([false; 3], None, false);
        }
        fn finished(&mut self, limit: Duration) -> bool {
            let left = self.w.borrow().closed_at.saturating_sub(self.time());
            self.sleep(left.min(limit));
            left <= limit
        }
        fn now(&self) -> Duration {
            self.time()
        }
        fn sleep(&mut self, time: Duration) {
            let mut w = self.w.borrow_mut();
            if w.real.is_some() {
                drop(w);
                std::thread::sleep(time);
            } else {
                w.now += time;
                std::thread::yield_now();
            }
        }
    }

    fn world(h: &Host, p: &Phone) -> World {
        World {
            server: h.server.clone(),
            wish: p.wish.clone(),
            now: Duration::from_secs(1),
            real: None,
            did: Vec::new(),
            open: [false; 3],
            closing_takes: Duration::from_millis(300),
            closed_at: Duration::ZERO,
            removed: None,
            moved: false,
            installed: [true; 2],
        }
    }

    /// Runs the video thread with one phone until the script stops the server, or the first `Stopped`.
    fn play(wish: Feedback, set: impl FnOnce(&mut World), script: impl FnMut(&mut World, Did) -> Result<()> + 'static) -> (World, Vec<Notice>) {
        let h = host();
        let p = Phone::new(&h, wish);
        let mut w = world(&h, &p);
        set(&mut w);
        let w = Rc::new(RefCell::new(w));
        let (control, told) = (Control::default(), RefCell::new(Vec::new()));
        let tell = |n: Notice| {
            if matches!(n, Notice::Stopped(_)) {
                h.server.stop();
            }
            told.borrow_mut().push(n);
        };
        Video::new(Fake { w: w.clone(), script: Box::new(script) }, &h.server, &control, tell, false).run();
        send_away(p);
        (Rc::into_inner(w).unwrap().into_inner(), told.into_inner())
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    struct Dice(u32);
    impl Dice {
        fn below(&mut self, n: u32) -> u32 {
            self.0 = self.0.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (self.0 >> 16) % n
        }
    }

    #[test]
    fn a_failing_driver_is_bothered_a_few_times_only() {
        for seed in 0..16 {
            // Two retries after driver failures, four after others.
            let (mixed, most) = if seed % 2 == 0 { (false, 3) } else { (true, 7) };
            let (mut dice, mut left) = (Dice(seed), 0);
            let (w, told) = play(Feedback::default(), |_| {}, move |w, did| {
                let lucky = match did {
                    Did::Step => {
                        // Streams for up to three minutes before it fails.
                        w.now += secs(1);
                        left -= 1;
                        left > 0
                    }
                    Did::Device => {
                        left = dice.below(180) as i32;
                        dice.below(4) > 0
                    }
                    Did::Release(_) | Did::Close => true,
                    _ => dice.below(4) > 0,
                };
                let codes = [STUCK, ENCODER, DXGI_ERROR_DEVICE_HUNG, E_FAIL, DXGI_ERROR_INVALID_CALL];
                if lucky { Ok(()) } else { Err(codes[dice.below(if mixed { 5 } else { 3 }) as usize].into()) }
            });
            assert!(matches!(told.last(), Some(Notice::Stopped(_))), "seed {seed}: {told:?}");
            for (from, _) in &w.did {
                let near = |d: Did| w.did.iter().filter(|(t, x)| *x == d && t >= from && *t < *from + secs(15 * 60)).count();
                assert!(near(Did::Device) <= most, "seed {seed}: {:?}", w.did);
            }
            assert_eq!(w.open, [false; 3]);
        }
    }

    #[test]
    fn nothing_is_opened_while_something_is_closing() {
        // `Fake` checks it at every step; this makes closing take its time in all situations.
        for seed in 0..8 {
            let (mut dice, mut n) = (Dice(seed), 0);
            let (w, _) = play(Feedback { hevc: true, ..Default::default() }, |_| {}, move |w, did| {
                w.closing_takes = Duration::from_millis(dice.below(9_000) as u64);
                if matches!(did, Did::Release(_) | Did::Close) {
                    return Ok(());
                }
                n += 1;
                if n > 3_000 {
                    w.server.stop();
                }
                w.moved = dice.below(3) == 0;
                match dice.below(40) {
                    0 => Err(DXGI_ERROR_ACCESS_LOST.into()),
                    1 if n % 500 == 0 => Err(E_FAIL.into()),
                    2 => {
                        let mut f = w.wish.lock().unwrap();
                        f.max_width = if f.max_width == 0 { 1280 } else { 0 };
                        Ok(())
                    }
                    _ => Ok(()),
                }
            });
            assert!(w.devices() > 1);
        }
    }

    #[test]
    fn a_driver_that_never_finishes_closing_is_not_asked_again() {
        let (w, told) = play(Feedback::default(), |w| w.closing_takes = secs(1_000_000), |_, did| {
            if did == Did::Step { Err(STUCK.into()) } else { Ok(()) }
        });
        assert_eq!(w.devices(), 1, "{:?}", w.did);
        assert!(w.now > secs(70) && w.now < secs(200));
        let Some(Notice::Stopped(why)) = told.last() else { panic!("{told:?}") };
        assert!(why.contains("restart Windows"));
    }

    #[test]
    fn a_lost_device_is_closed_first_and_its_encoder_never_used_again() {
        let mut frames = 0;
        let (w, told) = play(Feedback { hevc: true, ..Default::default() }, |_| {}, move |w, did| {
            frames += (did == Did::Step) as u32;
            if frames == 20 {
                frames += 1;
                // The real reason is with the device, the error itself says nothing.
                w.removed = Some(DXGI_ERROR_INVALID_CALL);
                return Err(E_FAIL.into());
            }
            if frames > 60 {
                w.server.stop();
            }
            Ok(())
        });
        let hard = Want { software: false, hevc: true, max_width: 0, ceiling: DEFAULT_MAX_KBPS };
        let soft = Want { software: true, hevc: false, max_width: 0, ceiling: 0 };
        let round = |want| [Did::Device, Did::Capture, Did::Encoder(want), Did::Step, Did::Close];
        assert_eq!(w.kinds(), [round(hard), round(soft)].concat());
        assert!(w.did[5].0 - w.did[4].0 >= secs(10), "{:?}", w.did);
        assert_eq!(told, [Notice::Safe]);
    }

    #[test]
    fn a_lock_screen_keeps_the_device_and_the_encoder() {
        let (mut captures, mut frames) = (0, 0);
        let (w, told) = play(Feedback::default(), |_| {}, move |w, did| match did {
            Did::Capture => {
                captures += 1;
                if (2..=9).contains(&captures) { Err(E_ACCESSDENIED.into()) } else { Ok(()) }
            }
            Did::Step => {
                frames += 1;
                if frames > 40 {
                    w.server.stop();
                }
                if frames == 20 { Err(DXGI_ERROR_ACCESS_LOST.into()) } else { Ok(()) }
            }
            _ => Ok(()),
        });
        assert_eq!((w.devices(), w.wants().len()), (1, 1), "{:?}", w.did);
        assert_eq!(w.count(|d| *d == Did::Capture), 10);
        assert_eq!(w.count(|d| *d == Did::Release(true)), 0);
        assert!(told.is_empty(), "the driver is not to blame: {told:?}");
    }

    #[test]
    fn a_new_resolution_takes_a_new_device() {
        let mut frames = 0;
        let (w, told) = play(Feedback::default(), |_| {}, move |w, did| {
            frames += (did == Did::Step) as u32;
            if frames > 40 {
                w.server.stop();
            }
            if did == Did::Step && frames == 20 {
                w.moved = true;
                return Err(DXGI_ERROR_ACCESS_LOST.into());
            }
            Ok(())
        });
        assert_eq!(w.devices(), 2);
        assert!(w.wants().iter().all(|w| !w.software) && told.is_empty());
    }

    #[test]
    fn h264_is_used_where_h265_does_not_work() {
        let (mut frames, mut phones) = (0, 0);
        let h = host();
        let p = Phone::new(&h, Feedback { hevc: true, ..Default::default() });
        let hang_up = p.hang_up.clone();
        let w = Rc::new(RefCell::new(world(&h, &p)));
        let script = move |w: &mut World, did| {
            match did {
                Did::Encoder(want) if want.hevc => return Err(ENCODER.into()),
                Did::Device => phones += 1,
                Did::Step => frames += 1,
                _ => {}
            }
            if frames == 20 {
                frames += 1;
                hang_up.store(true, SeqCst);
            }
            if phones == 2 && did == Did::Step {
                w.server.stop();
            }
            Ok(())
        };
        let (control, told) = (Control::default(), RefCell::new(Vec::new()));
        Video::new(Fake { w: w.clone(), script: Box::new(script) }, &h.server, &control, |n| told.borrow_mut().push(n), false).run();
        send_away(p);
        let w = w.borrow();
        let codecs: Vec<bool> = w.wants().iter().map(|w| w.hevc).collect();
        assert_eq!(codecs, [true, false, false], "tried once, also for the next phone");
        assert!(w.wants().iter().all(|w| !w.software) && told.borrow().is_empty());
        assert!(w.did.iter().take(5).all(|(t, _)| *t < secs(2)), "no pause: {:?}", w.did);
    }

    #[test]
    fn a_pc_without_a_hardware_encoder_uses_the_processor_at_once() {
        let mut frames = 0;
        let (w, told) = play(Feedback { hevc: true, ..Default::default() }, |w| w.installed = [false; 2], move |w, did| {
            frames += (did == Did::Step) as u32;
            if frames > 20 {
                w.server.stop();
            }
            Ok(())
        });
        assert_eq!(w.kinds()[..4], [Did::Device, Did::Capture, Did::Encoder(w.wants()[0]), Did::Step]);
        assert!(w.wants()[0].software && w.did[3].0 < secs(2));
        assert_eq!(told, [Notice::Safe]);
    }

    #[test]
    fn new_wishes_change_the_encoder_and_not_the_device() {
        let wishes = [
            Feedback { hevc: true, ..Default::default() },
            Feedback { hevc: true, max_width: 1280, ..Default::default() },
            Feedback { hevc: true, max_width: 1280, max_kbps: 90_000, ..Default::default() },
            // The encoder in use can do less, so this must not touch it.
            Feedback { hevc: true, max_width: 1280, max_kbps: 10_000, ..Default::default() },
        ];
        let start = Instant::now();
        let mut n = 0;
        let (w, _) = play(Feedback::default(), |_| {}, move |w, did| {
            if did == Did::Step && start.elapsed() > Duration::from_millis(400 * (n as u64 + 1)) {
                match wishes.get(n) {
                    Some(f) => *w.wish.lock().unwrap() = f.clone(),
                    None => w.server.stop(),
                }
                n += 1;
            }
            Ok(())
        });
        let seen: Vec<_> = w.wants().iter().map(|w| (w.hevc, w.max_width, w.ceiling)).collect();
        assert_eq!(seen, [(false, 0, 40_000), (true, 0, 40_000), (true, 1280, 40_000), (true, 1280, 90_000)]);
        assert_eq!(w.devices(), 1);
        let change = [Did::Step, Did::Release(true), Did::Capture, Did::Encoder(w.wants()[1]), Did::Step];
        assert_eq!(w.kinds()[3..8], change);
    }

    #[test]
    fn a_failure_is_remembered_after_the_phone_has_gone() {
        let h = host();
        let p = Phone::new(&h, Feedback::default());
        let (hang_up, mut frames) = (p.hang_up.clone(), 0);
        let w = Rc::new(RefCell::new(world(&h, &p)));
        let script = move |w: &mut World, did| {
            if did == Did::Step {
                frames += 1;
                if frames == 20 {
                    // The phone loses patience with a driver that hangs, and nothing else fails.
                    w.removed = Some(DXGI_ERROR_DEVICE_HUNG);
                    hang_up.store(true, SeqCst);
                } else if w.devices() == 2 {
                    w.server.stop();
                }
            }
            Ok(())
        };
        let (control, told) = (Control::default(), RefCell::new(Vec::new()));
        Video::new(Fake { w: w.clone(), script: Box::new(script) }, &h.server, &control, |n| told.borrow_mut().push(n), false).run();
        send_away(p);
        let w = w.borrow();
        let at = |what: Did, n: usize| w.did.iter().filter(|(_, d)| *d == what).nth(n).unwrap().0;
        assert!(at(Did::Device, 1) - at(Did::Close, 0) >= secs(10), "the next phone has to wait too: {:?}", w.did);
        assert_eq!(w.wants().iter().map(|w| w.software).collect::<Vec<_>>(), [false, true]);
        assert_eq!(*told.borrow(), [Notice::Safe]);
    }

    /// Runs the loop in real time, stops the server once `ready` says so, and returns how long the
    /// loop went on after that.
    fn stopping(set: impl FnOnce(&mut Video<Fake, &dyn Fn(Notice)>), ready: impl Fn(&Host) -> bool + Send + 'static, script: Script) -> Duration {
        let h = host();
        let p = Phone::new(&h, Feedback::default());
        let w = Rc::new(RefCell::new(world(&h, &p)));
        w.borrow_mut().real = Some(Instant::now());
        let server = h.server.clone();
        let stopped = std::thread::spawn(move || {
            while !ready(&h) {
                std::thread::sleep(Duration::from_millis(5));
            }
            // Well into whatever it is waiting for.
            std::thread::sleep(Duration::from_millis(300));
            h.server.stop();
            Instant::now()
        });
        let control = Control::default();
        let mut v: Video<Fake, &dyn Fn(Notice)> = Video::new(Fake { w, script }, &server, &control, &|_| {}, false);
        set(&mut v);
        v.run();
        let end = Instant::now();
        send_away(p);
        end.saturating_duration_since(stopped.join().unwrap())
    }

    #[test]
    fn stopping_ends_every_wait() {
        let connected = |h: &Host| h.server.session().is_some();
        let took = stopping(|v| v.not_before = secs(61), connected, Box::new(|_, did| panic!("{did:?} during the pause")));
        assert!(took < Duration::from_millis(200), "pause: {took:?}");
        let took = stopping(|v| v.hw.w.borrow_mut().closed_at = secs(1000), connected, Box::new(|_, did| panic!("{did:?} while closing")));
        assert!(took < Duration::from_millis(200), "closing: {took:?}");
        // Streams normally, but closing takes forever afterwards.
        let took = stopping(|v| v.hw.w.borrow_mut().closing_takes = secs(1000), connected, Box::new(|_, _| Ok(())));
        assert!(took < Duration::from_millis(200), "streaming: {took:?}");
        // Switched off for good at the first failure; the phone has been thrown out then.
        let used_up = |v: &mut Video<Fake, &dyn Fn(Notice)>| {
            for _ in 0..2 {
                v.recovery.failed(Fault::Driver, secs(1));
            }
        };
        let was = AtomicBool::new(false);
        let gone = move |h: &Host| {
            let now = h.server.session().is_some();
            was.fetch_or(now, SeqCst) && !now
        };
        let took = stopping(used_up, gone, Box::new(|_, did| if did == Did::Device { Err(STUCK.into()) } else { Ok(()) }));
        assert!(took < Duration::from_millis(200), "switched off: {took:?}");
    }

    #[test]
    fn after_a_stop_nobody_gets_in_until_the_user_says_so() {
        let h = host();
        let p = Phone::new(&h, Feedback::default());
        let w = Rc::new(RefCell::new(world(&h, &p)));
        let script = |w: &mut World, did| match did {
            Did::Step if w.devices() < 4 => Err(DXGI_ERROR_DEVICE_REMOVED.into()),
            Did::Step => {
                w.server.stop();
                Ok(())
            }
            _ => Ok(()),
        };
        // A click from earlier does not count.
        let (control, told) = (Control { again: AtomicBool::new(true) }, RefCell::new(Vec::new()));
        let tell = |n: Notice| {
            if let Notice::Stopped(why) = &n {
                assert!(why.contains("several times"), "{why}");
                assert!(!control.again.load(SeqCst));
                assert!(Client::connect(&[h.addr], &h.key, Duration::from_millis(600)).is_err(), "somebody got in");
                assert!(h.server.session().is_none());
                assert_eq!(w.borrow().devices(), 3);
                control.again.store(true, SeqCst);
            }
            told.borrow_mut().push(n);
        };
        Video::new(Fake { w: w.clone(), script: Box::new(script) }, &h.server, &control, tell, false).run();
        send_away(p);
        let told = told.into_inner();
        assert!(matches!(&told[..], [Notice::Safe, Notice::Stopped(_), Notice::Running]), "{told:?}");
        let w = w.borrow();
        assert_eq!(w.devices(), 4);
        assert_eq!(w.wants().iter().filter(|w| !w.software).count(), 1, "the hardware encoder stays off after the click too");
    }

    /// The whole way from a picture to a phone, by the processor alone.
    #[test]
    fn a_test_picture_reaches_the_phone_without_the_graphics_chip() {
        let h = host();
        let (server, told) = (h.server.clone(), Arc::new(Mutex::new(Vec::new())));
        let notices = told.clone();
        let video = std::thread::spawn(move || {
            startup().unwrap();
            let opt = Options { monitor: 0, test_pattern: true, busy: false, software: true };
            run(server, InputHandler::new(), opt, Arc::new(Control::default()), move |n| notices.lock().unwrap().push(n));
        });
        let mut c = Client::connect(&[h.addr], &h.key, secs(5)).unwrap();
        // H.265 is asked for, but the processor only does H.264.
        c.config.hevc = true;
        let start = Instant::now();
        let mut frames = Vec::new();
        while frames.len() < 45 && start.elapsed() < secs(15) {
            c.poll(&mut frames);
        }
        assert!(frames.len() >= 45, "only {} frames", frames.len());
        assert!(frames[0].flags & FLAG_KEY != 0 && has_parameter_sets(&frames[0].data, false), "a phone cannot start with this");
        assert_eq!(frames.iter().filter(|f| f.flags & FLAG_KEY != 0).count(), 1);
        assert!(frames.iter().all(|f| f.flags & FLAG_HEVC == 0 && !f.data.is_empty()));
        let us = frames[44].capture_us - frames[0].capture_us;
        assert!(us > 1_300_000, "45 frames in {us} us are more than 30 a second");
        assert_eq!((c.state.width, c.state.height), (1920, 1080));

        // Another size starts a new stream.
        c.config.max_width = 640;
        frames.clear();
        while !frames.iter().any(|f| f.flags & FLAG_KEY != 0) && start.elapsed() < secs(25) {
            c.poll(&mut frames);
        }
        assert!(frames.last().is_some_and(|f| f.flags & FLAG_KEY != 0));

        let stop = Instant::now();
        h.server.stop();
        video.join().unwrap();
        assert!(stop.elapsed() < secs(1), "{:?}", stop.elapsed());
        assert_eq!(*told.lock().unwrap(), [Notice::Safe]);
    }
}
