//! Stands in for pc-remote-host.exe while scripts/test/e2e.py itself is being tested: the same
//! options, window class, log file and ways to end, but a recorded clip and nothing that draws or
//! encodes. PCR_CLIP names the clip. PCR_FAULT makes it misbehave in one way, to see that the
//! script notices; the faults are listed in scripts/test/selftest.py.
#![windows_subsystem = "windows"]

#[cfg(windows)]
fn main() {
    standin::main()
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod standin {
    use mockhost::{arg, parse_psk, read_clip};
    use proto::crypto::random;
    use proto::server::{bind_udp, now_us, Handler, Server};
    use proto::wire::{Event, FLAG_HEVC, FLAG_KEY};
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::Write;
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    type Handle = *mut c_void;
    type Procedure = unsafe extern "system" fn(Handle, u32, usize, isize) -> isize;

    #[repr(C)]
    struct Class {
        style: u32,
        procedure: Procedure,
        extra: [i32; 2],
        instance: Handle,
        icon: Handle,
        cursor: Handle,
        background: Handle,
        menu: *const u16,
        name: *const u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(process: u32) -> i32;
        fn CreateEventW(security: *const c_void, manual: i32, set: i32, name: *const u16) -> Handle;
        fn FreeLibrary(module: Handle) -> i32;
        fn GetModuleHandleW(name: *const u16) -> Handle;
        fn GetStdHandle(which: u32) -> Handle;
        fn IsDebuggerPresent() -> i32;
        fn LoadLibraryW(name: *const u16) -> Handle;
        fn SetConsoleCtrlHandler(handler: unsafe extern "system" fn(u32) -> i32, add: i32) -> i32;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn CreateSolidBrush(colour: u32) -> Handle;
    }
    #[link(name = "user32")]
    extern "system" {
        fn CreateMenu() -> Handle;
        fn CreateWindowExW(
            extended: u32, class: *const u16, text: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32,
            parent: Handle, menu: Handle, instance: Handle, param: *const c_void,
        ) -> Handle;
        fn DefWindowProcW(window: Handle, message: u32, w: usize, l: isize) -> isize;
        fn DestroyWindow(window: Handle) -> i32;
        fn DispatchMessageW(message: *const [u64; 6]) -> isize;
        fn GetMessageW(message: *mut [u64; 6], window: Handle, first: u32, last: u32) -> i32;
        fn MessageBoxW(window: Handle, text: *const u16, title: *const u16, kind: u32) -> i32;
        fn PostMessageW(window: Handle, message: u32, w: usize, l: isize) -> i32;
        fn PostQuitMessage(code: i32);
        fn RegisterClassW(class: *const Class) -> u16;
        fn SetWindowTextW(window: Handle, text: *const u16) -> i32;
    }

    const WM_DESTROY: u32 = 2;
    const WM_CLOSE: u32 = 16;
    const WM_PHONE: u32 = 0x8001;

    static ASKED: AtomicBool = AtomicBool::new(false);
    static LIVE: AtomicBool = AtomicBool::new(false);
    static WINDOW: AtomicIsize = AtomicIsize::new(0);
    static LOG: Mutex<Option<File>> = Mutex::new(None);

    fn fault(name: &str) -> bool {
        std::env::var("PCR_FAULT").is_ok_and(|f| f == name)
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn log(line: &str) {
        if let Some(f) = LOG.lock().unwrap().as_mut() {
            let _ = writeln!(f, "2026-12-26 12:00:00.000 [main 1] {line}");
        }
    }

    fn open_log() {
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("PC Remote").join("logs");
        let _ = std::fs::create_dir_all(&dir);
        let id = std::process::id();
        let mut f = File::create(dir.join(format!("2026-12-26_12-00-00_{id}.log"))).unwrap();
        let _ = write!(f, "Stripes 0.0.0, commit stand-in\nStarted 2026-12-26 12:00:00.000, process {id}\n\n");
        *LOG.lock().unwrap() = Some(f);
    }

    fn finish() -> ! {
        ASKED.store(true, SeqCst);
        if fault("hang") {
            std::thread::sleep(Duration::from_secs(60));
        }
        if fault("slow-end") {
            std::thread::sleep(Duration::from_secs(3));
        }
        if fault("child") {
            let _ = std::process::Command::new(std::env::current_exe().unwrap()).arg("--wait").spawn();
        }
        if !fault("not-clean") {
            log("Ended clean");
        }
        std::process::exit(if fault("code") { 3 } else { 0 })
    }

    unsafe extern "system" fn on_ctrl(_: u32) -> i32 {
        ASKED.store(true, SeqCst);
        1
    }

    unsafe extern "system" fn procedure(window: Handle, message: u32, w: usize, l: isize) -> isize {
        match message {
            WM_PHONE => {
                let title = if LIVE.load(SeqCst) { "Stripes, iPhone connected" } else { "Stripes" };
                SetWindowTextW(window, wide(title).as_ptr());
            }
            WM_CLOSE => {
                let ask = || MessageBoxW(window, wide("Quit Stripes?").as_ptr(), wide("Stripes").as_ptr(), 1);
                if !LIVE.load(SeqCst) || ask() == 1 {
                    DestroyWindow(window);
                }
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(window, message, w, l),
        }
        0
    }

    struct Phone;

    impl Phone {
        fn now(&self, live: bool) {
            LIVE.store(live, SeqCst);
            let window = WINDOW.load(SeqCst);
            if window != 0 {
                // SAFETY: a plain message; a window that is gone makes it fail and nothing else.
                unsafe { PostMessageW(window as Handle, WM_PHONE, 0, 0) };
            }
            log(if live { "Phone connected" } else { "Phone gone" });
        }
    }

    impl Handler for Phone {
        fn cursor_to(&self, _: u16, _: u16) {}
        fn event(&self, _: &Event) {}
        fn connected(&self, _: SocketAddr) {
            self.now(true);
        }
        fn disconnected(&self) {
            self.now(false);
        }
    }

    fn key(path: &Path) -> [u8; 32] {
        if let Ok(text) = std::fs::read_to_string(path) {
            return parse_psk(text.trim()).unwrap();
        }
        let key = random::<32>();
        let text: String = key.iter().map(|b| format!("{b:02X}")).collect();
        std::fs::write(path, text).unwrap();
        key
    }

    /// What a session that is not cleaned up properly would leave behind.
    fn leak() {
        // SAFETY: creates objects and forgets them, on purpose.
        unsafe {
            for _ in 0..3 {
                if fault("leak-handles") {
                    CreateEventW(null(), 0, 0, null());
                }
                if fault("leak-gdi") {
                    CreateSolidBrush(0);
                }
                if fault("leak-user") {
                    CreateMenu();
                }
            }
        }
        if fault("leak-memory") {
            // Or the compiler leaves it out.
            std::mem::forget(std::hint::black_box(vec![1u8; 3 << 20]));
        }
        if fault("leak-threads") {
            std::thread::spawn(|| std::thread::sleep(Duration::from_secs(600)));
        }
    }

    fn serve(clip: Vec<(u8, Vec<u8>)>) {
        let port: u16 = arg("--port").unwrap().parse().unwrap();
        let start = Instant::now();
        let sock = loop {
            match bind_udp(SocketAddr::from(([127, 0, 0, 1], port))) {
                Ok(s) => break s,
                Err(_) if start.elapsed() < Duration::from_secs(3) && !fault("second") => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => {
                    println!("Port {port} is taken: {e}");
                    std::process::exit(1);
                }
            }
        };
        let key = key(Path::new(&arg("--config").unwrap()));
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        if fault("key-in-log") {
            log(&format!("the key is {key:?}"));
        }
        if fault("code-in-log") {
            log(&format!("PCR1:PC:{port}:{hex}:127.0.0.1"));
        }
        let server = Server::new(sock, key, std::sync::Arc::new(Phone));
        server.set_size(1920, 1080);
        let net = server.clone();
        std::thread::spawn(move || net.run());
        println!("Ready on UDP port {port}");
        std::thread::spawn(move || {
            let mut sessions = 0;
            while let Some(s) = server.next_session() {
                sessions += 1;
                let (mut i, mut due) = (0, now_us());
                while s.alive() {
                    let stuck = fault("stall") && i >= 20 || fault("one-session") && sessions > 1;
                    if !stuck {
                        if s.take_key_request() {
                            i = 0;
                        }
                        let (flags, data) = &clip[i % clip.len()];
                        server.send_frame(&s, data.clone(), flags & FLAG_KEY != 0, flags & FLAG_HEVC != 0, now_us(), 0);
                        i += 1;
                    }
                    due += 33_333;
                    std::thread::sleep(Duration::from_micros(due.saturating_sub(now_us())));
                }
                leak();
            }
        });
    }

    pub fn main() {
        let has = |name: &str| std::env::args().any(|a| a == name);
        if has("--wait") {
            return std::thread::sleep(Duration::from_secs(60));
        }
        let clip = std::env::var("PCR_CLIP").ok().and_then(|c| read_clip(&c).ok());
        // SAFETY: plain calls into Windows; every pointer outlives its call.
        unsafe {
            if GetStdHandle(-11i32 as u32).is_null() {
                AttachConsole(u32::MAX);
            }
            SetConsoleCtrlHandler(on_ctrl, 1);
            // Like the host before it had a window for the test picture, or without a clip.
            if clip.is_none() || fault("no-window") && has("--window") {
                println!("unknown option --window, or no clip");
                std::process::exit(1);
            }
            if !fault("no-log") {
                open_log();
            }
            // "sly": only while nobody watches closely, and only for a moment.
            if let Some(driver) = std::env::var("PCR_DRIVER").ok().filter(|_| !fault("sly") || IsDebuggerPresent() == 0) {
                let module = LoadLibraryW(wide(&driver).as_ptr());
                if fault("sly") {
                    FreeLibrary(module);
                }
            }
            if fault("busy") {
                std::thread::spawn(|| while !ASKED.load(SeqCst) {});
            }
            if !has("--window") {
                serve(clip.unwrap());
                while !ASKED.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                finish();
            }
            let (instance, name) = (GetModuleHandleW(null()), wide("PCRemoteWindow"));
            let class = Class {
                style: 0,
                procedure,
                extra: [0; 2],
                instance,
                icon: null_mut(),
                cursor: null_mut(),
                background: null_mut(),
                menu: null(),
                name: name.as_ptr(),
            };
            RegisterClassW(&class);
            let (title, style) = (wide("Stripes"), 0x10CA_0000);
            let window =
                CreateWindowExW(0, name.as_ptr(), title.as_ptr(), style, 0, 0, 400, 600, null_mut(), null_mut(), instance, null());
            WINDOW.store(window as isize, SeqCst);
            std::thread::spawn(|| serve(clip.unwrap()));
            let mut message = [0u64; 6];
            while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                DispatchMessageW(&message);
            }
            finish()
        }
    }
}
