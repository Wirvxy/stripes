//! The diagnostic log: one file per start in %LOCALAPPDATA%\PC Remote\logs.
//!
//! NEVER log the pairing key, the pairing code, typed text or key codes: whoever reads the file
//! could control this PC or learn a password. Pairing codes and keys passed in by mistake are
//! masked below, but typed text and key codes look like any other text, so nothing can catch them.
// Until the other modules use all of it.
#![allow(dead_code, unused_imports)]
use std::collections::VecDeque;
use std::fmt::{Arguments, Write as _};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write as _};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::time::{Duration, Instant};
use windows::core::{Error, GUID, HRESULT, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

/// Log files kept, the current one included.
const FILES: usize = 10;
const FILE_LIMIT: u64 = 2 << 20;
/// Lines that may wait for the disk, and the extra places only important ones may take.
const QUEUE: usize = 512;
const SPARE: usize = 64;
const MAX_LINE: usize = 2000;
const FLUSH_LIMIT: Duration = Duration::from_millis(500);
/// Longest a line may hold up the thread that logs it, should another one be stuck in the queue.
const WRITE_LIMIT: Duration = Duration::from_millis(2);

/// Empty if the log could not be started; everything else then does nothing.
static LOG: OnceLock<Option<Arc<Queue>>> = OnceLock::new();

/// Starts the log. Problems with it are never reported: the host must work without it.
pub fn start() {
    LOG.get_or_init(|| {
        let queue = Arc::new(Queue::new());
        let from = queue.clone();
        let work = move || {
            let base = std::env::var_os("LOCALAPPDATA");
            let mut writer = Writer::new(base.and_then(|b| LogFile::start(Path::new(&b)).ok()));
            loop {
                writer.step(&from);
            }
        };
        std::thread::Builder::new().name("log".into()).spawn(work).ok().map(|_| queue)
    });
}

/// Adds a line. Never waits for the disk; does nothing before `start`.
pub fn write(line: Arguments) {
    if let Some(Some(q)) = LOG.get() {
        q.write(line, false);
    }
}

/// The same for a line that must survive a crash of the whole PC: it is on the disk, not just with
/// Windows, a moment later.
pub fn write_important(line: Arguments) {
    if let Some(Some(q)) = LOG.get() {
        q.write(line, true);
    }
}

/// `log!("text {x}")`, or `log!(important = true, "text {x}")`.
macro_rules! log {
    (important = true, $($a:tt)*) => { $crate::diag::write_important(format_args!($($a)*)) };
    ($($a:tt)*) => { $crate::diag::write(format_args!($($a)*)) };
}
pub(crate) use log;

/// An error is always important.
pub fn error(what: &str, e: &Error) {
    log!(important = true, "{what}: {}", describe(e));
}

/// Waits until everything so far is on the disk, but never longer than half a second.
pub fn flush() {
    if let Some(Some(q)) = LOG.get() {
        q.flush(FLUSH_LIMIT);
    }
}

struct Line {
    text: String,
    important: bool,
}

struct State {
    lines: VecDeque<Line>,
    /// Number of flushes asked for.
    asked: u64,
}

/// Between the threads that log and the one that writes. The lock is only ever held for a moment,
/// never while anything touches the disk. Even so, nobody but the writer waits for it without a
/// limit: a log must not be able to stop the video, a panic or the way out.
struct Queue {
    state: Mutex<State>,
    work: Condvar,
    /// Lines there was no room for since the writer last looked.
    dropped: AtomicU64,
    /// Number of flushes done.
    done: AtomicU64,
}

impl Queue {
    fn new() -> Self {
        let state = State { lines: VecDeque::with_capacity(QUEUE + SPARE), asked: 0 };
        Self { state: Mutex::new(state), work: Condvar::new(), dropped: AtomicU64::new(0), done: AtomicU64::new(0) }
    }

    fn lock_within(&self, limit: Duration) -> Option<MutexGuard<'_, State>> {
        let start = Instant::now();
        loop {
            match self.state.try_lock() {
                Ok(s) => return Some(s),
                Err(TryLockError::Poisoned(p)) => return Some(p.into_inner()),
                Err(TryLockError::WouldBlock) if start.elapsed() >= limit => return None,
                Err(TryLockError::WouldBlock) => std::thread::yield_now(),
            }
        }
    }

    fn write(&self, line: Arguments, important: bool) {
        let text = compose(line, important);
        let room = if important { QUEUE + SPARE } else { QUEUE };
        match self.lock_within(WRITE_LIMIT) {
            Some(mut s) if s.lines.len() < room => s.lines.push_back(Line { text, important }),
            _ => _ = self.dropped.fetch_add(1, SeqCst),
        }
        self.work.notify_one();
    }

    /// False if the time was up first.
    fn flush(&self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        let mine = match self.lock_within(limit) {
            Some(mut s) => {
                s.asked += 1;
                s.asked
            }
            None => return false,
        };
        self.work.notify_one();
        // Looks again and again instead of waiting for a signal, which would need the lock again.
        while self.done.load(SeqCst) < mine {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(Duration::from_millis(1)));
        }
        true
    }
}

struct Writer {
    file: Option<LogFile>,
    batch: VecDeque<Line>,
    text: String,
    lost: u64,
}

impl Writer {
    fn new(file: Option<LogFile>) -> Self {
        Self { file, batch: VecDeque::with_capacity(QUEUE + SPARE), text: String::new(), lost: 0 }
    }

    /// Waits for something to do, then writes all there is.
    fn step(&mut self, q: &Queue) {
        let mut s = q.state.lock().unwrap_or_else(PoisonError::into_inner);
        while s.lines.is_empty() && q.dropped.load(SeqCst) == 0 && s.asked == q.done.load(SeqCst) {
            s = q.work.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
        std::mem::swap(&mut s.lines, &mut self.batch);
        let asked = s.asked;
        drop(s);
        self.lost += q.dropped.swap(0, SeqCst);
        let mut sync = asked != q.done.load(SeqCst);

        self.text.clear();
        let count = self.batch.len() as u64;
        for line in self.batch.drain(..) {
            sync |= line.important;
            self.text.push_str(&line.text);
            self.text.push('\n');
        }
        if self.lost > 0 {
            let _ = writeln!(self.text, "{} {} lines lost here, the log could not keep up", clock(&now()), self.lost);
        }
        if let Some(f) = &mut self.file {
            // What Windows has taken survives a crash of this program, but not one of the PC.
            match f.add(&self.text) {
                Ok(()) => self.lost = 0,
                Err(_) => self.lost += count,
            }
            if sync {
                let _ = f.file.sync_data();
            }
        }
        q.done.store(asked, SeqCst);
    }
}

struct LogFile {
    file: File,
    size: u64,
    limit: u64,
    /// Length of the beginning that is kept for good, once something had to go.
    head: Option<u64>,
}

impl LogFile {
    /// The file for this start, with its header.
    fn start(base: &Path) -> io::Result<Self> {
        let dir = base.join("PC Remote").join("logs");
        let mut f = Self::create(&dir, &file_name(&now(), std::process::id()), FILE_LIMIT)?;
        f.add(&header())?;
        f.file.sync_data()?;
        clean_up(&dir);
        Ok(f)
    }

    fn create(dir: &Path, name: &str, limit: u64) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        // Others may read it, but another Stripes must not delete it while this one runs.
        let file = OpenOptions::new().read(true).write(true).create_new(true).share_mode(FILE_SHARE_READ.0).open(dir.join(name))?;
        Ok(Self { file, size: 0, limit, head: None })
    }

    fn add(&mut self, text: &str) -> io::Result<()> {
        if self.size + text.len() as u64 > self.limit {
            self.make_room()?;
        }
        self.file.seek(SeekFrom::Start(self.size))?;
        self.file.write_all(text.as_bytes())?;
        self.size += text.len() as u64;
        Ok(())
    }

    fn read(&mut self, from: u64, len: u64) -> io::Result<Vec<u8>> {
        let mut part = vec![0; len as usize];
        self.file.seek(SeekFrom::Start(from))?;
        self.file.read_exact(&mut part)?;
        Ok(part)
    }

    /// Takes out the middle: how it started and what happened last matter most. The end is copied
    /// before it is cut off, so that a crash in between does not lose it.
    fn make_room(&mut self) -> io::Result<()> {
        let end_of_line = |part: &[u8]| part.iter().position(|b| *b == b'\n').map_or(part.len(), |i| i + 1);
        let head = match self.head {
            Some(n) => n,
            None => {
                let part = self.read(0, self.size.min(self.limit / 32))?;
                part.iter().rposition(|b| *b == b'\n').map_or(0, |i| i as u64 + 1)
            }
        };
        let keep = self.size.min(self.limit / 8 * 3);
        let tail = self.read(self.size - keep, keep)?;
        let tail = &tail[end_of_line(&tail)..];
        let mut text = b"--- older lines were removed here ---\n".to_vec();
        text.extend_from_slice(tail);
        self.file.seek(SeekFrom::Start(head))?;
        self.file.write_all(&text)?;
        self.size = head + text.len() as u64;
        self.head = Some(head);
        self.file.set_len(self.size)
    }
}

fn now() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

fn clock(t: &SYSTEMTIME) -> String {
    let (date, time) = ((t.wYear, t.wMonth, t.wDay), (t.wHour, t.wMinute, t.wSecond, t.wMilliseconds));
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}", date.0, date.1, date.2, time.0, time.1, time.2, time.3)
}

/// Sorts by time.
fn file_name(t: &SYSTEMTIME, process: u32) -> String {
    format!("{}_{process}.log", clock(t)[..19].replace(' ', "_").replace(':', "-"))
}

/// True for names made by `file_name`, so that nothing else is ever deleted.
fn is_log(name: &str) -> bool {
    let shape: String = name.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    let id = shape.strip_prefix("0000-00-00_00-00-00_").and_then(|r| r.strip_suffix(".log"));
    id.is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b == b'0'))
}

fn clean_up(dir: &Path) {
    let Ok(all) = std::fs::read_dir(dir) else { return };
    let mut logs: Vec<String> = all.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| is_log(n)).collect();
    logs.sort_unstable_by(|a, b| b.cmp(a));
    for old in logs.iter().skip(FILES) {
        let _ = std::fs::remove_file(dir.join(old));
    }
}

/// Time, thread and text on one line. The thread's number is the one a debugger shows.
fn compose(line: Arguments, important: bool) -> String {
    // Masked before it is cut, or half a key would pass.
    let mut text = mask(&line.to_string());
    if text.len() > MAX_LINE {
        let end = (0..=MAX_LINE).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
        text.truncate(end);
        text.push_str(" ...");
    }
    let thread = std::thread::current();
    let (name, id) = (thread.name().unwrap_or("unnamed"), unsafe { GetCurrentThreadId() });
    format!("{} [{name} {id}] {}{text}", clock(&now()), if important { "! " } else { "" })
}

/// Hides everything that could be the pairing code or the key: PCR1:..., 64 or more hex digits,
/// also with separators in between, and lists of 32 or more numbers, as {:?} prints a key. It may
/// take the end of the word before with it, if that looks like hex digits too.
fn mask(text: &str) -> String {
    const HIDDEN: &str = "[hidden]";
    let text: String = text.trim_end().chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut copied) = (0, 0);
    while i < b.len() {
        let (len, secret) = if b[i..].len() >= 5 && b[i..i + 5].eq_ignore_ascii_case(b"PCR1:") {
            let end = b[i..].iter().position(|c| matches!(c, b' ' | b'"' | b'\''));
            (end.unwrap_or(b.len() - i), true)
        } else {
            numbers(&b[i..])
        };
        if secret {
            out.push_str(&text[copied..i]);
            out.push_str(HIDDEN);
            copied = i + len;
        }
        i += len.max(1);
    }
    out.push_str(&text[copied..]);
    out
}

/// Length of the hex digits at the start of `b`, separators between them included, and whether
/// there are enough of them for a key.
fn numbers(b: &[u8]) -> (usize, bool) {
    let (mut end, mut digits, mut groups) = (0, 0, 0);
    for (i, c) in b.iter().enumerate() {
        if c.is_ascii_hexdigit() {
            groups += (i == 0 || end != i) as usize;
            digits += 1;
            end = i + 1;
        } else if i == 0 || !matches!(c, b' ' | b',' | b':' | b'-' | b'_' | b'x' | b'X') {
            break;
        }
    }
    (end, digits >= 64 || groups >= 32)
}

/// Text or number from HKEY_LOCAL_MACHINE.
fn registry(key: &str, value: &str) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut size = size_of_val(&buf) as u32;
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &key, &value, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) }
        .ok()
        .ok()
        .map(|_| String::from_utf16_lossy(buf.split(|c| *c == 0).next().unwrap_or_default()))
        .or_else(|| {
            let (mut n, mut size) = (0u32, 4);
            let to = Some(&raw mut n as *mut _);
            unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &key, &value, RRF_RT_REG_DWORD, None, to, Some(&mut size)) }.ok().ok()?;
            Some(n.to_string())
        })
}

/// When this exe was linked, in the form Windows reports it for a crash, and the id it shares with
/// its PDB: a GUID and an age, because the linker keeps the GUID when it updates a PDB. All are read
/// from the exe's own headers in memory.
fn image() -> Option<(u32, GUID, u32)> {
    const CODEVIEW: u32 = 2;
    // SAFETY: Windows has loaded this very exe, so its headers are there and in order.
    unsafe {
        let base = GetModuleHandleW(None).ok()?.0 as *const u8;
        let at = |offset: u32| base.add(offset as usize).cast::<u32>().read_unaligned();
        let pe = at(0x3C);
        // Only 64-bit programs have the debug directory at this place.
        if at(pe + 24) as u16 != 0x20B {
            return None;
        }
        let (debug, size) = (at(pe + 184), at(pe + 188));
        let entry = (0..size / 28).map(|i| debug + i * 28).find(|e| at(e + 12) == CODEVIEW)?;
        let info = at(entry + 20);
        let id = base.add(info as usize + 4).cast::<GUID>().read_unaligned();
        (at(info) == u32::from_le_bytes(*b"RSDS")).then(|| (at(pe + 8), id, at(info + 20)))
    }
}

/// Seconds since 1970 as local time.
fn local(seconds: u32) -> SYSTEMTIME {
    let t = (seconds as u64 + 11_644_473_600) * 10_000_000;
    let t = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let (mut utc, mut local) = Default::default();
    unsafe {
        let _ = FileTimeToSystemTime(&t, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut local);
    }
    local
}

/// What is needed to make sense of a log or a crash. Asks the registry about the graphics chips,
/// not DXGI, which would load the driver this log may have to report on.
fn header() -> String {
    const WINDOWS: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    const DISPLAY: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let get = |key: &str, value: &str| registry(key, value).unwrap_or_else(|| "?".into());
    let commit = option_env!("PC_REMOTE_COMMIT").unwrap_or("unknown");
    let mut h = format!("Stripes {}, commit {commit}\n", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(h, "Started {}, process {}", clock(&now()), std::process::id());
    let _ = match image() {
        Some((stamp, id, age)) => {
            writeln!(h, "Linked {}, time stamp 0x{stamp:08x}, PDB {id:?} age {age}", &clock(&local(stamp))[..19])
        }
        None => writeln!(h, "Linked at an unknown time"),
    };
    let [name, version, build, update] = ["ProductName", "DisplayVersion", "CurrentBuildNumber", "UBR"].map(|v| get(WINDOWS, v));
    let _ = writeln!(h, "{name} {version}, build {build}.{update}");
    for i in 0..32 {
        let key = format!(r"{DISPLAY}\{i:04}");
        if let Some(name) = registry(&key, "DriverDesc") {
            let _ = writeln!(h, "Graphics: {name}, driver {} of {}", get(&key, "DriverVersion"), get(&key, "DriverDate"));
        }
    }
    h.push('\n');
    h
}

macro_rules! names {
    ($($n:ident)*) => { &[$(($n, stringify!($n))),*] };
}

/// Windows has no text, or a vague one, for many of these.
const NAMES: &[(HRESULT, &str)] = names! {
    S_OK E_ABORT E_ACCESSDENIED E_FAIL E_HANDLE E_INVALIDARG E_NOINTERFACE E_NOTIMPL E_OUTOFMEMORY E_POINTER
    E_UNEXPECTED CLASS_E_CLASSNOTAVAILABLE CO_E_NOTINITIALIZED REGDB_E_CLASSNOTREG RPC_E_CHANGED_MODE RPC_E_DISCONNECTED
    RPC_E_WRONG_THREAD
    DXGI_ERROR_ACCESS_DENIED DXGI_ERROR_ACCESS_LOST DXGI_ERROR_ALREADY_EXISTS DXGI_ERROR_CANNOT_PROTECT_CONTENT
    DXGI_ERROR_DEVICE_HUNG DXGI_ERROR_DEVICE_REMOVED DXGI_ERROR_DEVICE_RESET DXGI_ERROR_DRIVER_INTERNAL_ERROR
    DXGI_ERROR_FRAME_STATISTICS_DISJOINT DXGI_ERROR_GRAPHICS_VIDPN_SOURCE_IN_USE DXGI_ERROR_HW_PROTECTION_OUTOFMEMORY
    DXGI_ERROR_INVALID_CALL DXGI_ERROR_MODE_CHANGE_IN_PROGRESS DXGI_ERROR_MORE_DATA DXGI_ERROR_NONEXCLUSIVE
    DXGI_ERROR_NOT_CURRENT DXGI_ERROR_NOT_CURRENTLY_AVAILABLE DXGI_ERROR_NOT_FOUND DXGI_ERROR_REMOTE_CLIENT_DISCONNECTED
    DXGI_ERROR_REMOTE_OUTOFMEMORY DXGI_ERROR_RESTRICT_TO_OUTPUT_STALE DXGI_ERROR_SDK_COMPONENT_MISSING
    DXGI_ERROR_SESSION_DISCONNECTED DXGI_ERROR_UNSUPPORTED DXGI_ERROR_WAIT_TIMEOUT DXGI_ERROR_WAS_STILL_DRAWING
    D3D11_ERROR_DEFERRED_CONTEXT_MAP_WITHOUT_INITIAL_DISCARD D3D11_ERROR_FILE_NOT_FOUND
    D3D11_ERROR_TOO_MANY_UNIQUE_STATE_OBJECTS D3D11_ERROR_TOO_MANY_UNIQUE_VIEW_OBJECTS
    MF_E_ATTRIBUTENOTFOUND MF_E_BUFFERTOOSMALL MF_E_DXGI_DEVICE_NOT_INITIALIZED MF_E_DXGI_NEW_VIDEO_DEVICE
    MF_E_DXGI_VIDEO_DEVICE_LOCKED MF_E_HW_MFT_FAILED_START_STREAMING MF_E_INSUFFICIENT_BUFFER MF_E_INVALIDINDEX
    MF_E_INVALIDMEDIATYPE MF_E_INVALIDREQUEST MF_E_INVALIDSTREAMNUMBER MF_E_INVALIDTYPE MF_E_INVALID_STATE_TRANSITION
    MF_E_INVALID_STREAM_DATA MF_E_INVALID_TIMESTAMP MF_E_INVALID_WORKQUEUE MF_E_MULTIPLE_BEGIN MF_E_MULTIPLE_SUBSCRIBERS
    MF_E_NOTACCEPTING MF_E_NOT_AVAILABLE MF_E_NOT_FOUND MF_E_NOT_INITIALIZED MF_E_NO_EVENTS_AVAILABLE MF_E_NO_MORE_TYPES
    MF_E_NO_SAMPLE_DURATION MF_E_NO_SAMPLE_TIMESTAMP MF_E_OPERATION_CANCELLED MF_E_OPERATION_IN_PROGRESS
    MF_E_OPERATION_UNSUPPORTED_AT_D3D_FEATURE_LEVEL MF_E_SAMPLEALLOCATOR_CANCELED MF_E_SAMPLEALLOCATOR_EMPTY
    MF_E_SAMPLE_NOT_WRITABLE MF_E_SHUTDOWN MF_E_STREAM_ERROR MF_E_TRANSFORM_ASYNC_LOCKED
    MF_E_TRANSFORM_ASYNC_MFT_NOT_SUPPORTED MF_E_TRANSFORM_CANNOT_CHANGE_MEDIATYPE_WHILE_PROCESSING
    MF_E_TRANSFORM_CONFLICTS_WITH_OTHER_CURRENTLY_ENABLED_FEATURES MF_E_TRANSFORM_INPUT_REMAINING
    MF_E_TRANSFORM_NEED_MORE_INPUT MF_E_TRANSFORM_NOT_POSSIBLE_FOR_CURRENT_INPUT_MEDIATYPE
    MF_E_TRANSFORM_NOT_POSSIBLE_FOR_CURRENT_MEDIATYPE_COMBINATION MF_E_TRANSFORM_NOT_POSSIBLE_FOR_CURRENT_OUTPUT_MEDIATYPE
    MF_E_TRANSFORM_PROPERTY_NOT_WRITEABLE MF_E_TRANSFORM_PROPERTY_PID_NOT_RECOGNIZED
    MF_E_TRANSFORM_PROPERTY_VALUE_INCOMPATIBLE MF_E_TRANSFORM_PROPERTY_VALUE_OUT_OF_RANGE
    MF_E_TRANSFORM_PROPERTY_VALUE_SIZE_WRONG MF_E_TRANSFORM_PROPERTY_VARIANT_TYPE_WRONG MF_E_TRANSFORM_STREAM_CHANGE
    MF_E_TRANSFORM_STREAM_INVALID_RESOLUTION MF_E_TRANSFORM_TYPE_NOT_SET MF_E_UNEXPECTED MF_E_UNSUPPORTED_D3D_TYPE
    MF_E_UNSUPPORTED_FORMAT MF_E_UNSUPPORTED_MEDIATYPE_AT_D3D_FEATURE_LEVEL MF_E_VIDEO_DEVICE_LOCKED
    MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED
};

/// Number, name and Windows' own text, such as "0x887A0005 DXGI_ERROR_DEVICE_REMOVED: The GPU ...".
pub fn describe(e: &Error) -> String {
    let code = e.code();
    let mut s = format!("0x{:08X}", code.0);
    if let Some((_, name)) = NAMES.iter().find(|(c, _)| *c == code) {
        let _ = write!(s, " {name}");
    } else if code.0 as u32 >> 16 == 0x8007 {
        let _ = write!(s, " Win32 error {}", code.0 & 0xFFFF);
    }
    let text = e.message();
    if !text.is_empty() {
        let _ = write!(s, ": {text}");
    }
    s
}

/// The latest times, enough for eight seconds at 120 frames a second.
const SAMPLES: usize = 1024;

struct Times {
    ring: [u32; SAMPLES],
    count: usize,
    max: u32,
}

impl Times {
    const fn new() -> Self {
        Self { ring: [0; SAMPLES], count: 0, max: 0 }
    }

    fn add(&mut self, us: u64) {
        let us = us.min(u32::MAX as u64) as u32;
        self.ring[self.count % SAMPLES] = us;
        self.count += 1;
        self.max = self.max.max(us);
    }

    /// Median and 95th percentile of the latest times, maximum of all; then starts again.
    fn take(&mut self) -> Option<[u32; 3]> {
        let seen = &mut self.ring[..self.count.min(SAMPLES)];
        if seen.is_empty() {
            return None;
        }
        let mut rank = |percent: usize| {
            let i = (seen.len() * percent).div_ceil(100) - 1;
            *seen.select_nth_unstable(i).1
        };
        let r = [rank(50), rank(95), self.max];
        (self.count, self.max) = (0, 0);
        Some(r)
    }
}

#[derive(Clone, Copy)]
pub enum Step {
    Capture,
    Convert,
    Encode,
    Send,
}

/// Collects how the stream is doing. Adding to it costs a few writes to memory it already has.
pub struct Meter {
    since: Instant,
    times: [Times; 4],
    frames: u32,
    repeats: u32,
    bytes: u64,
    recoveries: u32,
    round_trip: Times,
    packets: u64,
    lost: u64,
}

impl Meter {
    pub fn new() -> Self {
        let (times, round_trip) = ([const { Times::new() }; 4], Times::new());
        Self { since: Instant::now(), times, frames: 0, repeats: 0, bytes: 0, recoveries: 0, round_trip, packets: 0, lost: 0 }
    }

    /// One step of one frame took this long, in microseconds.
    pub fn time(&mut self, step: Step, us: u64) {
        self.times[step as usize].add(us);
    }

    /// A frame was sent. `repeat`: of a picture that had not changed.
    pub fn frame(&mut self, bytes: usize, repeat: bool) {
        self.frames += 1;
        self.repeats += repeat as u32;
        self.bytes += bytes as u64;
    }

    /// Something had to be opened again after an error.
    pub fn recovery(&mut self) {
        self.recoveries += 1;
    }

    /// What the phone said about the connection: times to it and back in microseconds, packets it
    /// knows of, and how many of those have not arrived.
    pub fn link(&mut self, round_trips: &[u32], packets: u64, lost: u64) {
        round_trips.iter().for_each(|us| self.round_trip.add(*us as u64));
        self.packets += packets;
        self.lost += lost;
    }

    /// Everything since the last call, for the log; then starts again.
    pub fn line(&mut self) -> String {
        let took = self.since.elapsed();
        self.report(took)
    }

    fn report(&mut self, took: Duration) -> String {
        let s = took.as_secs_f64().max(0.001);
        let (fps, mbit) = (self.frames as f64 / s, self.bytes as f64 * 8.0 / 1e6 / s);
        let mut line = format!(
            "{s:.1} s: {} frames ({fps:.1}/s), {} repeats, {} bytes ({mbit:.1} Mbit/s), {} recoveries; median/p95/max us:",
            self.frames, self.repeats, self.bytes, self.recoveries
        );
        for (name, t) in ["capture", "convert", "encode", "send"].iter().zip(&mut self.times) {
            let _ = match t.take() {
                Some([median, p95, max]) => write!(line, " {name} {median}/{p95}/{max}"),
                None => write!(line, " {name} -"),
            };
        }
        let _ = match self.round_trip.take() {
            Some([median, p95, max]) => write!(line, "; network round trip {median}/{p95}/{max}"),
            None => write!(line, "; network round trip -"),
        };
        let _ = write!(line, ", {} of {} packets lost", self.lost, self.packets);
        (self.since, self.frames, self.repeats, self.bytes, self.recoveries) = (Instant::now(), 0, 0, 0, 0);
        (self.packets, self.lost) = (0, 0);
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a test with a time limit: one that waits forever must fail, not hold up everything else.
    fn timed(f: impl FnOnce() + Send + 'static) {
        use std::sync::mpsc::{channel, RecvTimeoutError};
        let (tx, rx) = channel();
        let t = std::thread::spawn(move || {
            f();
            let _ = tx.send(());
        });
        assert_ne!(rx.recv_timeout(Duration::from_secs(20)), Err(RecvTimeoutError::Timeout), "stuck");
        t.join().unwrap();
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pcr-diag-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Runs lines through the queue and the writer, as in the program, and returns the file.
    fn logged(name: &str, f: impl FnOnce(&Queue)) -> String {
        let dir = temp(name);
        let q = Queue::new();
        let mut w = Writer::new(Some(LogFile::create(&dir, "x.log", FILE_LIMIT).unwrap()));
        f(&q);
        w.step(&q);
        drop(w);
        let text = std::fs::read_to_string(dir.join("x.log")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        text
    }

    #[test]
    fn keys_and_codes_are_masked() {
        let key: [u8; 32] = core::array::from_fn(|i| i as u8 * 8);
        let hex: String = key.iter().map(|b| format!("{b:02X}")).collect();
        let code = format!("PCR1:MY-PC:47800:{hex}:192.168.1.5:100.64.0.9");
        let small = [7u8; 32];
        for (text, want) in [
            (format!("{code}"), "[hidden]"),
            (format!("code {code} shown"), "code [hidden] shown"),
            (format!("code {:?}, shown", code.to_lowercase()), "code \"[hidden]\", shown"),
            (format!("PCR1:MY-PC:478"), "[hidden]"),
            (format!("key={hex}."), "key=[hidden]."),
            (format!("é {} é", hex.to_lowercase()), "é [hidden] é"),
            (format!("{hex}{hex}00"), "[hidden]"),
            (format!("key {key:?}!"), "key [[hidden]]!"),
            (format!("key {small:?}!"), "key [[hidden]]!"),
            (format!("key {key:02X?}!"), "key [[hidden]]!"),
            (format!("key {key:#?}!"), "key [     [hidden], ]!"),
        ] {
            assert_eq!(mask(&text), want, "{text}");
        }
        // A key at the very place where long lines are cut.
        for n in MAX_LINE - 70..MAX_LINE + 10 {
            let line = compose(format_args!("{}{hex}", "-".repeat(n)), false);
            assert!(!line.contains("0008"), "{line}");
        }
        let text = logged("mask", |q| {
            q.write(format_args!("text {code}"), false);
            q.write(format_args!("key {hex}"), true);
        });
        assert!(text.contains("] text [hidden]\n") && text.contains("] ! key [hidden]\n"), "{text}");
        assert!(!text.contains("PCR1") && !text.contains("0008"), "{text}");
    }

    #[test]
    fn ordinary_lines_are_left_alone() {
        let mut m = Meter::new();
        for i in 0..100 {
            m.time(Step::Encode, i);
        }
        for text in [
            m.line(),
            describe(&Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED)),
            "2026-12-26 14:05:04.123 0xdeadbeef 1 2 3 4 5 6 7 8 9 10".into(),
            "Phone connected from 2001:0db8:85a3:0000:0000:8a2e:0370:7334".into(),
            "A".repeat(63),
        ] {
            assert_eq!(mask(&text), text);
        }
        assert_eq!(mask("one\r\ntwo\tthree\n"), "one  two three");
    }

    #[test]
    fn lines_have_a_time_and_a_thread() {
        let line = std::thread::Builder::new().name("video".into()).spawn(|| compose(format_args!("hello"), false));
        let line = line.unwrap().join().unwrap();
        let shape: String = line.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
        assert!(shape.starts_with("0000-00-00 00:00:00.000 [video 0") && line.ends_with("] hello"), "{line}");
        assert!(compose(format_args!("{}", "é".repeat(5000)), false).len() < MAX_LINE + 200);
    }

    #[test]
    fn the_newest_ten_files_are_kept() {
        let dir = temp("files");
        std::fs::create_dir_all(&dir).unwrap();
        let name = |i: u16| file_name(&SYSTEMTIME { wYear: 2026, wMonth: 12, wDay: i, wHour: 23 - i, ..Default::default() }, 4321);
        assert_eq!(name(5), "2026-12-05_18-00-00_4321.log");
        for i in 1..=14 {
            std::fs::write(dir.join(name(i)), "x").unwrap();
        }
        let others = ["notes.log", "2026-12-01_00-00-00_.log", "2026-12-01_00-00-00_1.txt", "2026-12-01_00-00-00_a.log"];
        for o in others {
            std::fs::write(dir.join(o), "x").unwrap();
        }
        clean_up(&dir);
        for i in 1..=14 {
            assert_eq!(dir.join(name(i)).exists(), i > 4, "{i}");
        }
        assert!(others.iter().all(|o| dir.join(o).exists()));
        // A log in use stays, however old it is.
        let open = LogFile::create(&dir, "2020-01-01_00-00-00_1.log", FILE_LIMIT).unwrap();
        clean_up(&dir);
        assert!(dir.join("2020-01-01_00-00-00_1.log").exists());
        drop(open);
        clean_up(&dir);
        assert!(!dir.join("2020-01-01_00-00-00_1.log").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_full_file_keeps_its_beginning_and_its_end() {
        const LIMIT: u64 = 64 * 1024;
        let dir = temp("size");
        let mut f = LogFile::create(&dir, "x.log", LIMIT).unwrap();
        f.add("the header\n").unwrap();
        for i in 0..20_000 {
            f.add(&format!("line {i}\n")).unwrap();
            if i % 1000 == 0 {
                assert_eq!(f.file.metadata().unwrap().len(), f.size);
            }
            assert!(f.size <= LIMIT);
        }
        drop(f);
        let text = std::fs::read_to_string(dir.join("x.log")).unwrap();
        assert!(text.len() as u64 > LIMIT / 3);
        assert!(text.starts_with("the header\nline 0\nline 1\n") && text.ends_with("line 19999\n"));
        assert_eq!(text.matches("--- older lines were removed here ---\n").count(), 1);
        let n: Vec<u32> = text.lines().filter_map(|l| l.strip_prefix("line ")).map(|n| n.parse().unwrap()).collect();
        assert_eq!(n.windows(2).filter(|w| w[1] != w[0] + 1).count(), 1, "one gap, and no broken line");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_full_queue_drops_and_counts() {
        timed(|| {
            let text = logged("full", |q| {
                let start = Instant::now();
                for i in 0..QUEUE + 5 {
                    q.write(format_args!("line {i}"), false);
                }
                for i in 0..SPARE + 2 {
                    q.write(format_args!("urgent {i}"), true);
                }
                // Nobody is writing, and still nobody had to wait.
                assert!(start.elapsed() < Duration::from_secs(1));
                assert_eq!(q.dropped.load(SeqCst), 7);
            });
            assert!(text.contains(&format!("line {}\n", QUEUE - 1)) && !text.contains(&format!("line {QUEUE}\n")), "{text}");
            assert!(text.contains(&format!("urgent {}\n", SPARE - 1)));
            assert!(text.ends_with(" 7 lines lost here, the log could not keep up\n"), "{text}");
            assert_eq!(text.lines().count(), QUEUE + SPARE + 1);
        });
    }

    #[test]
    fn many_threads_lose_nothing_unnoticed() {
        timed(|| {
            let q = Queue::new();
            let mut w = Writer::new(None);
            let (mut got, mut lost) = (0, 0);
            std::thread::scope(|s| {
                for t in 0..4 {
                    let q = &q;
                    s.spawn(move || (0..2000).for_each(|i| q.write(format_args!("{t} {i}"), i % 100 == 0)));
                }
                while got + lost < 8000 {
                    w.step(&q);
                    got += w.text.lines().filter(|l| !l.contains("lines lost")).count();
                    lost = w.lost as usize;
                }
            });
            assert_eq!(got + lost, 8000);
        });
    }

    #[test]
    fn nobody_waits_for_a_stuck_thread() {
        timed(|| {
            const LIMIT: Duration = Duration::from_millis(100);
            // Generous, because the tests run side by side.
            const SLACK: Duration = Duration::from_millis(400);
            assert!(FLUSH_LIMIT <= Duration::from_millis(500));
            let q = Queue::new();
            q.write(format_args!("x"), true);
            // The writer is stuck, on a disk that does not answer for instance.
            let start = Instant::now();
            assert!(!q.flush(LIMIT));
            assert!((LIMIT..LIMIT + SLACK).contains(&start.elapsed()));
            // Someone is stuck with the lock, even this very thread, as in a panic.
            let held = q.state.lock().unwrap();
            let start = Instant::now();
            assert!(!q.flush(LIMIT));
            assert!((LIMIT..LIMIT + SLACK).contains(&start.elapsed()));
            let start = Instant::now();
            q.write(format_args!("y"), true);
            assert!(start.elapsed() < WRITE_LIMIT + SLACK);
            assert_eq!((q.dropped.load(SeqCst), held.lines.len()), (1, 1));
        });
    }

    #[test]
    fn after_a_flush_everything_is_in_the_file() {
        timed(|| {
            const ROUNDS: u64 = 20;
            let dir = temp("flush");
            let q = Queue::new();
            let mut w = Writer::new(Some(LogFile::create(&dir, "x.log", FILE_LIMIT).unwrap()));
            std::thread::scope(|s| {
                let from = &q;
                s.spawn(move || {
                    while from.done.load(SeqCst) < ROUNDS {
                        w.step(from);
                    }
                });
                for i in 0..ROUNDS {
                    q.write(format_args!("line {i}"), false);
                    assert!(q.flush(Duration::from_secs(5)));
                    assert!(std::fs::read_to_string(dir.join("x.log")).unwrap().ends_with(&format!("line {i}\n")));
                }
            });
            std::fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn nothing_happens_before_the_start() {
        log!("text {}", 1);
        log!(important = true, "text");
        flush();
    }

    #[test]
    fn meter_numbers() {
        let mut m = Meter::new();
        for i in (1..=100).rev() {
            m.time(Step::Capture, i);
            m.time(Step::Encode, i * 10);
            m.frame(1000, i > 90);
        }
        m.time(Step::Send, 5);
        m.time(Step::Send, u64::MAX);
        m.link(&[5_000, 9_000], 1000, 3);
        m.link(&[5_000], 200, 0);
        m.recovery();
        assert_eq!(
            m.report(Duration::from_secs(2)),
            "2.0 s: 100 frames (50.0/s), 10 repeats, 100000 bytes (0.4 Mbit/s), 1 recoveries; \
             median/p95/max us: capture 50/95/100 convert - encode 500/950/1000 send 5/4294967295/4294967295; network round trip 5000/9000/9000, 3 of 1200 packets lost"
        );
        assert_eq!(
            m.report(Duration::from_secs(1)),
            "1.0 s: 0 frames (0.0/s), 0 repeats, 0 bytes (0.0 Mbit/s), 0 recoveries; \
             median/p95/max us: capture - convert - encode - send -; network round trip -, 0 of 0 packets lost"
        );
        // More than it remembers: the latest count, but the maximum is of all.
        m.time(Step::Convert, 9999);
        (0..SAMPLES).for_each(|_| m.time(Step::Convert, 7));
        assert!(m.line().contains(" convert 7/7/9999 "));
        assert!(m.line().contains(" convert - "));
    }

    #[test]
    fn errors_have_names() {
        let d = |code| describe(&Error::from_hresult(code));
        assert!(d(DXGI_ERROR_DEVICE_REMOVED).starts_with("0x887A0005 DXGI_ERROR_DEVICE_REMOVED"));
        assert!(d(DXGI_ERROR_ACCESS_LOST).starts_with("0x887A0026 DXGI_ERROR_ACCESS_LOST"));
        assert!(d(MF_E_TRANSFORM_NEED_MORE_INPUT).starts_with("0xC00D6D72 MF_E_TRANSFORM_NEED_MORE_INPUT"));
        assert!(d(E_ACCESSDENIED).starts_with("0x80070005 E_ACCESSDENIED: "));
        assert!(d(HRESULT::from_win32(1168)).starts_with("0x80070490 Win32 error 1168: "));
        assert!(d(HRESULT(0x8123_4567u32 as i32)).starts_with("0x81234567"));
        assert_eq!(describe(&crate::gpu::fail("monitor 3 not found")), "0x80004005 E_FAIL: monitor 3 not found");
        let mut all: Vec<_> = NAMES.iter().map(|(c, _)| c.0).collect();
        all.sort_unstable();
        assert!(all.windows(2).all(|w| w[0] != w[1]), "a number with two names");
    }

    #[test]
    fn the_header_says_what_ran_where() {
        let h = header();
        assert!(h.starts_with(&format!("Stripes {}, commit ", env!("CARGO_PKG_VERSION"))), "{h}");
        let (stamp, id, age) = image().expect("the exe has a PDB");
        assert!(h.contains(&format!("0x{stamp:08x}, PDB {id:?} age {age}")) && id != GUID::zeroed() && age > 0, "{h}");
        assert!(h.contains(", build ") && !h.contains('?'), "{h}");
        assert_eq!(mask(h.lines().nth(2).unwrap()), h.lines().nth(2).unwrap());
        // The way it really starts, in another folder.
        let base = temp("start");
        let f = LogFile::start(&base).unwrap();
        let all: Vec<_> = std::fs::read_dir(base.join("PC Remote").join("logs")).unwrap().flatten().collect();
        assert!(all.len() == 1 && is_log(&all[0].file_name().into_string().unwrap()));
        let text = std::fs::read_to_string(all[0].path()).unwrap();
        assert!(text.starts_with("Stripes ") && text.ends_with("\n\n") && text.contains("\nStarted 20"), "{text}");
        println!("{text}");
        drop(f);
        std::fs::remove_dir_all(base).unwrap();
    }
}
