//! Stripes host: streams this PC's screen to a paired iPhone and plays its input.
#![windows_subsystem = "windows"]
mod capture;
mod closer;
mod cursor;
mod diag;
mod diagnose;
mod encoder;
mod gpu;
mod input;
mod paint;
mod pairing;
mod pattern;
mod recovery;
mod shutdown;
mod soft;
mod stream;
mod ui;

use proto::server::{bind_udp, Handler, Server};
use proto::wire::{Event, DEFAULT_PORT};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, BOOL};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, RECT};
use windows::Win32::Media::timeBeginPeriod;
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Console::*;
use windows::Win32::System::Power::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

/// A copy that is just closing may hold the port for almost this long.
const PORT_PATIENCE: Duration = Duration::from_secs(5);

const HELP: &str = "Stripes host

  --pair            start with the pairing code on screen
  --new-key         make a new pairing code; every phone paired before stops working
  --monitor N       screen to stream (0 is the first)
  --port N          UDP port (default 47800)
  --bind ADDRESS    listen on one address only (default: all)
  --config PATH     where to keep the pairing key
  --view-only       show the screen but ignore the phone's mouse and keyboard
  --no-window       run without a window and print to the console
  --test-pattern    stream a test picture instead of the screen, without a window
  --busy            the same with a demanding picture, for benchmarks
  --window          with --test-pattern: open the window all the same
  --software        leave the graphics chip's video hardware alone (30 frames a second)
  --diagnose PART   test one part of the video path: capture, read, convert, encode or software
  --record-pattern PATH [--hevc]   write the test clip and exit";

struct Args {
    pair: bool,
    new_key: bool,
    monitor: usize,
    port: u16,
    bind: IpAddr,
    config: Option<PathBuf>,
    view_only: bool,
    window: bool,
    test_pattern: bool,
    busy: bool,
    software: bool,
    diagnose: Option<String>,
    record: Option<String>,
    hevc: bool,
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        pair: false,
        new_key: false,
        monitor: 0,
        port: DEFAULT_PORT,
        bind: Ipv4Addr::UNSPECIFIED.into(),
        config: None,
        view_only: false,
        window: true,
        test_pattern: false,
        busy: false,
        software: false,
        diagnose: None,
        record: None,
        hevc: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        let mut val = || it.next().ok_or(format!("{x} needs a value"));
        let bad = |v: &str| format!("{v:?} is not a valid value for {x}");
        match x.as_str() {
            "--pair" => a.pair = true,
            "--new-key" => a.new_key = true,
            "--view-only" => a.view_only = true,
            "--no-window" => a.window = false,
            "--window" => a.window = true,
            "--test-pattern" => (a.test_pattern, a.window) = (true, false),
            "--busy" => (a.test_pattern, a.busy, a.window) = (true, true, false),
            "--software" => a.software = true,
            "--diagnose" => (a.diagnose, a.window) = (Some(val()?), false),
            "--hevc" => a.hevc = true,
            "--monitor" => a.monitor = val().and_then(|v| v.parse().map_err(|_| bad(&v)))?,
            "--port" => a.port = val().and_then(|v| v.parse().map_err(|_| bad(&v)))?,
            "--bind" => a.bind = val().and_then(|v| v.parse().map_err(|_| bad(&v)))?,
            "--config" => a.config = Some(val()?.into()),
            "--record-pattern" => (a.record, a.window) = (Some(val()?), false),
            "--help" | "-h" => {
                console();
                println!("{HELP}");
                shutdown::finish(0);
            }
            _ => return Err(format!("unknown option {x}\n\n{HELP}")),
        }
    }
    Ok(a)
}

/// For the log: which options are on. Free text, such as where the key is kept, stays out.
fn options(a: &Args) -> String {
    let all = [
        ("window", a.window),
        ("pair", a.pair),
        ("new-key", a.new_key),
        ("config", a.config.is_some()),
        ("view-only", a.view_only),
        ("test-pattern", a.test_pattern),
        ("busy", a.busy),
        ("software", a.software),
        ("diagnose", a.diagnose.is_some()),
        ("record-pattern", a.record.is_some()),
        ("hevc", a.hevc),
    ];
    let on: Vec<&str> = all.iter().filter(|o| o.1).map(|o| o.0).collect();
    format!("Options: monitor {}, port {}, bind {}, {}", a.monitor, a.port, a.bind, on.join(", "))
}

/// Passes the phone's input on for as long as the owner of the PC allows it, and tells the window
/// who comes and goes.
struct Gate {
    input: Arc<dyn Handler>,
    control: Arc<ui::Permission>,
    window: Option<ui::Mailbox>,
}

impl Handler for Gate {
    fn cursor_to(&self, x: u16, y: u16) {
        if self.control.on.load(SeqCst) {
            self.input.cursor_to(x, y);
        }
    }
    fn event(&self, e: &Event) {
        if self.control.on.load(SeqCst) {
            self.input.event(e);
            // Switched off while this key went down, by the owner or because the program ends:
            // nobody else would let go of it.
            if !self.control.on.load(SeqCst) {
                (self.control.release)();
            }
        }
    }
    fn connected(&self, peer: SocketAddr) {
        diag::log!("Phone connected from {}.", peer.ip());
        // With control off, not even the nudge that wakes a sleeping screen is sent.
        if self.control.on.load(SeqCst) {
            self.input.connected(peer);
        } else {
            input::say(format!("Phone connected from {} (view only).", peer.ip()));
        }
        if let Some(w) = &self.window {
            w.tell(ui::News::Connected(peer.ip()));
        }
    }
    fn disconnected(&self) {
        self.input.disconnected();
        diag::log!("Phone disconnected.");
        if let Some(w) = &self.window {
            w.tell(ui::News::Gone);
        }
    }
}

static INPUT: OnceLock<Arc<input::InputHandler>> = OnceLock::new();

fn release_input() {
    if let Some(i) = INPUT.get() {
        i.release();
    }
}

/// Ctrl+C, or the console was closed. Windows calls this on a thread of its own, and ends the
/// program itself as soon as it returns or takes too long.
unsafe extern "system" fn on_close(_: u32) -> BOOL {
    shutdown::signal()
}

/// Release builds abort on a panic, so nothing else would let go of held keys or finish the log.
fn on_panic() {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        release_input();
        diag::log!(important = true, "{p}");
        diag::flush();
        // Last, because a console in which the user has selected something makes this wait.
        print(p);
    }));
}

/// The pairing code must not stay on a screen that is being streamed: clears the window and
/// everything it can scroll back to.
fn clear_console() {
    use std::io::{IsTerminal, Write};
    let mut o = std::io::stdout();
    if o.is_terminal() {
        let _ = o.write_all(b"\x1b[H\x1b[2J\x1b[3J");
        let _ = o.flush();
    }
}

/// This is a window program, so Windows gives it no console. When it was started from one and is not
/// writing to a file, this is how its messages get there.
fn console() {
    unsafe {
        let has = |h| GetStdHandle(h).is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
        if !has(STD_OUTPUT_HANDLE) && AttachConsole(ATTACH_PARENT_PROCESS).is_ok() {
            let access = (GENERIC_READ | GENERIC_WRITE).0;
            if let Ok(h) = CreateFileW(w!("CONOUT$"), access, FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) {
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
                let _ = SetStdHandle(STD_ERROR_HANDLE, h);
            }
        }
        let _ = SetConsoleOutputCP(65001);
        if let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) {
            let mut m = CONSOLE_MODE(0);
            if GetConsoleMode(h, &mut m).is_ok() {
                let _ = SetConsoleMode(h, m | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }
        let _ = SetConsoleCtrlHandler(Some(on_close), true);
    }
}

/// Intel's encoder sleeps between checks for its result. With Windows' default 15.6 ms timer that
/// alone added 16 ms to every frame; with a 1 ms timer it is barely noticeable.
fn fast_timer() {
    unsafe {
        timeBeginPeriod(1);
        // Windows 11 would drop the request, and slow the process, once the window is minimised.
        let keep = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        let size = size_of_val(&keep) as u32;
        let _ = SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, &keep as *const _ as _, size);
    }
}

/// Starts a thread that ends soon after `shutdown::stop`.
fn thread(name: &'static str, priority: THREAD_PRIORITY, f: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    let t = std::thread::Builder::new().name(name.into()).spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), priority);
        }
        f()
    })?;
    shutdown::wait_for(name, t);
    Ok(())
}

/// The PC stays awake while this exists, and the screen stays on while a phone is connected. The
/// requests belong to the thread that makes them.
struct Awake;

impl Awake {
    fn set(&self, screen: bool) {
        let screen = if screen { ES_DISPLAY_REQUIRED } else { EXECUTION_STATE(0) };
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | screen) };
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

fn bind(to: SocketAddr, patience: Duration) -> Result<UdpSocket, String> {
    let end = Instant::now() + patience;
    loop {
        match bind_udp(to) {
            Err(e) if e.kind() == ErrorKind::AddrInUse => {
                if Instant::now() >= end || shutdown::requested() {
                    return Err(format!("Port {} is taken. Stripes may already be running.", to.port()));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            r => return r.map_err(|e| format!("Cannot listen on {to}: {e}")),
        }
    }
}

type Outcome = Result<(), Box<dyn std::error::Error>>;

/// Does the actual work, on its own thread if there is a window. Returns when it failed or when the
/// program is to end.
fn serve(a: Args, window: Option<ui::Mailbox>) -> Outcome {
    encoder::startup()?;
    if let Some(part) = &a.diagnose {
        return diagnose::run(a.monitor, part);
    }
    let r = if a.test_pattern && a.software && a.record.is_none() {
        // This has to work without touching the graphics chip.
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        RECT { left: 0, top: 0, right: w, bottom: h }
    } else {
        // Fail here, with a clear message, rather than when the phone connects. No encoder is tried:
        // opening and closing the driver's at every start is a risk of its own.
        let gpu = gpu::Gpu::new(a.monitor)?;
        let r = gpu.rect;
        let recorded = a.record.map(|path| pattern::record(&gpu, &path, a.hevc));
        // Safety: this was the only use of it, and `Gpu` turns on multithread protection.
        unsafe { closer::close(gpu) };
        if let Some(done) = recorded {
            return done;
        }
        r
    };

    let sock = match bind(SocketAddr::new(a.bind, a.port), PORT_PATIENCE) {
        // The window was closed in the meantime.
        _ if shutdown::requested() => return Ok(()),
        s => s?,
    };
    // After the bind, so a second copy started by mistake cannot replace the key.
    let path = a.config.unwrap_or_else(pairing::default_path);
    let (key, new) = pairing::load_or_create(&path, a.new_key).map_err(|e| format!("Pairing key {}: {e}", path.display()))?;
    // The code gives full control of this PC, so it is not shown on every start.
    let show_code = new || a.pair;
    let mut code_shown = show_code && window.is_none();
    if code_shown {
        pairing::print(&pairing::code(&key, a.port));
    }

    let input = input::InputHandler::new();
    input.set_screen(r.left, r.top, r.right - r.left, r.bottom - r.top);
    let _ = INPUT.set(input.clone());
    let control = Arc::new(ui::Permission { on: AtomicBool::new(!a.view_only), release: release_input });
    let server = Server::new(sock, key, Arc::new(Gate { input: input.clone(), control: control.clone(), window }));
    shutdown::serving(control.clone(), server.clone());
    let again = Arc::new(stream::Control::default());
    if let Some(w) = &window {
        // Before the network starts, so that it is the first thing the window hears.
        let ready = ui::Ready { server: server.clone(), control, key, key_path: path, port: a.port, show_code, video: again.clone() };
        w.tell(ui::News::Ready(Box::new(ready)));
    }
    let (failed, failure) = std::sync::mpsc::channel();
    let net = server.clone();
    // Not above everything else: the desktop and the graphics driver must always get their turn.
    thread("network", THREAD_PRIORITY_HIGHEST, move || {
        if let Err(e) = net.run() {
            let _ = failed.send(e);
        }
    })?;
    let video = server.clone();
    let opt = stream::Options { monitor: a.monitor, test_pattern: a.test_pattern, busy: a.busy, software: a.software };
    thread("video", THREAD_PRIORITY_HIGHEST, move || {
        let _ = encoder::startup();
        stream::run(video, input, opt, again, move |n| {
            let Some(w) = &window else { return };
            w.tell(match n {
                stream::Notice::Safe => ui::News::Safe,
                stream::Notice::Stopped(why) => ui::News::Stopped(why),
                stream::Notice::Running => ui::News::Running,
            });
        })
    })?;

    let picture = if a.test_pattern { "a test picture" } else { "the screen" };
    let encoder = if a.software { "the processor" } else { "the graphics chip" };
    println!("Ready on UDP port {}, sending {picture}, encoded by {encoder}.", a.port);
    diag::log!("Ready on UDP port {}, sending {picture}, encoded by {encoder}.", a.port);
    if window.is_none() && !code_shown {
        println!("Waiting for your phone. To pair another one, restart with --pair.");
    }
    let awake = Awake;
    awake.set(false);
    let mut live = false;
    loop {
        match failure.recv_timeout(Duration::from_millis(250)) {
            Ok(e) => return Err(format!("The network failed: {e}").into()),
            // The network thread was told to end.
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) if shutdown::requested() => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = server.session().is_some();
        if now != live {
            live = now;
            awake.set(live);
            if live && std::mem::take(&mut code_shown) {
                clear_console();
                println!("Phone connected, pairing code cleared. To show it again, restart with --pair.");
            }
        }
    }
}

fn explain(e: &(dyn std::error::Error + 'static)) -> String {
    e.downcast_ref::<windows::core::Error>().map_or_else(|| e.to_string(), |w| w.message())
}

fn log_failure(e: &(dyn std::error::Error + 'static)) {
    match e.downcast_ref::<windows::core::Error>() {
        Some(w) => diag::error("Failed", w),
        // The rest is the list of options.
        None => diag::log!(important = true, "Failed: {}", e.to_string().lines().next().unwrap_or_default()),
    }
}

fn run() -> Outcome {
    let a = args()?;
    // Clicking the shortcut again brings the open window back. That gets no log: only the last few
    // are kept, and the one that matters must not be pushed out.
    if a.window && std::env::args().len() == 1 && ui::show_existing() {
        return Ok(());
    }
    diag::start();
    diag::log!("{}", options(&a));
    unsafe {
        // Without this, coordinates and sizes are wrong on scaled displays.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
    }
    fast_timer();
    on_panic();
    if !a.window {
        console();
        return serve(a, None);
    }
    encoder::startup()?;
    ui::run(|mailbox| {
        let work = move || {
            if let Err(e) = serve(a, Some(mailbox)) {
                // The window stays to say why; everything else ends.
                shutdown::stop();
                log_failure(&*e);
                mailbox.tell(ui::News::Failed(explain(&*e)));
            }
        };
        if let Err(e) = thread("host", THREAD_PRIORITY_NORMAL, work) {
            mailbox.tell(ui::News::Failed(e.to_string()));
        }
    })?;
    Ok(())
}

fn main() {
    shutdown::wait_for_main();
    let code = match run() {
        Ok(()) => 0,
        Err(e) => {
            // First of all, because writing to a console can wait for the user.
            shutdown::stop();
            diag::start();
            log_failure(&*e);
            console();
            eprintln!("{}", explain(&*e));
            1
        }
    };
    shutdown::finish(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::wire::EV_KEY_DOWN;

    #[test]
    fn a_port_that_becomes_free_is_taken() {
        let old = bind_udp(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let to = old.local_addr().unwrap();
        let start = Instant::now();
        assert!(bind(to, Duration::from_millis(300)).unwrap_err().contains("is taken"));
        assert!(start.elapsed() >= Duration::from_millis(300));
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(old);
        });
        assert_eq!(bind(to, Duration::from_secs(10)).unwrap().local_addr().unwrap(), to);
        closing.join().unwrap();
    }

    /// The program ends while Windows is taking a key from the network thread.
    #[test]
    fn a_late_key_press_does_not_stay_down() {
        static HELD: AtomicBool = AtomicBool::new(false);
        struct Late(Arc<ui::Permission>);
        impl Handler for Late {
            fn cursor_to(&self, _: u16, _: u16) {}
            fn event(&self, _: &Event) {
                self.0.on.store(false, SeqCst);
                (self.0.release)();
                HELD.store(true, SeqCst);
            }
            fn connected(&self, _: SocketAddr) {}
            fn disconnected(&self) {}
        }
        let control = Arc::new(ui::Permission { on: AtomicBool::new(true), release: || HELD.store(false, SeqCst) });
        let gate = Gate { input: Arc::new(Late(control.clone())), control, window: None };
        gate.event(&Event { id: 1, kind: EV_KEY_DOWN, code: 0x41, value: 0, x: 0, y: 0 });
        assert!(!HELD.load(SeqCst));
    }

    #[test]
    fn the_log_does_not_say_where_the_key_is() {
        let a = Args {
            pair: false,
            new_key: false,
            monitor: 1,
            port: 5,
            bind: Ipv4Addr::LOCALHOST.into(),
            config: Some("C:/secret/place".into()),
            view_only: true,
            window: false,
            test_pattern: false,
            busy: false,
            software: true,
            diagnose: None,
            record: None,
            hevc: false,
        };
        assert_eq!(options(&a), "Options: monitor 1, port 5, bind 127.0.0.1, config, view-only, software");
    }
}
