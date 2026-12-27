//! Checks real input end to end on this PC: phone stand-in -> encrypted UDP -> SendInput -> a small
//! window of its own. It never injects anything unless that window is in front and under the pointer.
#[path = "input.rs"]
mod input;

use input::InputHandler;
use proto::client::Client;
use proto::crypto::random;
use proto::server::{bind_udp, Handler, Server};
use proto::wire::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, HBRUSH, WHITE_BRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;

const SIDE: i32 = 260;

/// (message, wparam, x or wheel delta, y)
static SEEN: Mutex<Vec<(u32, usize, i32, i32)>> = Mutex::new(Vec::new());

extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let (x, y) = (l.0 as i16 as i32, (l.0 >> 16) as i16 as i32);
    match m {
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSEMOVE | WM_KEYDOWN | WM_KEYUP | WM_CHAR => {
            SEEN.lock().unwrap().push((m, w.0, x, y));
            LRESULT(0)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            SEEN.lock().unwrap().push((m, w.0, (w.0 >> 16) as i16 as i32, 0));
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, w, l) },
    }
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

/// Releases everything and puts the pointer back, however the test ends.
struct Cleanup(Arc<InputHandler>, POINT, HWND);
impl Drop for Cleanup {
    fn drop(&mut self) {
        self.0.disconnected();
        unsafe {
            let _ = SetCursorPos(self.1.x, self.1.y);
            let _ = DestroyWindow(self.2);
        }
    }
}

type Res<T = ()> = Result<T, String>;

struct Test {
    hwnd: HWND,
    handler: Arc<InputHandler>,
    client: Client,
    left: i32,
    top: i32,
    moves: u32,
    checks: u32,
    failed: u32,
}

impl Test {
    fn pump(&mut self) {
        unsafe {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        self.client.poll(&mut Vec::new());
    }

    fn until(&mut self, what: impl Fn(&Self) -> bool) -> bool {
        let end = Instant::now() + Duration::from_millis(800);
        while Instant::now() < end {
            self.pump();
            if what(self) {
                return true;
            }
        }
        false
    }

    fn check(&mut self, name: &str, ok: bool) {
        self.checks += 1;
        self.failed += !ok as u32;
        println!("{} {name}", if ok { "ok    " } else { "FAILED" });
    }

    /// The safety rule: our window in front, and the pointer over it.
    fn guard(&self) -> Res {
        let p = cursor();
        let inside = (self.left..self.left + SIDE).contains(&p.x) && (self.top..self.top + SIDE).contains(&p.y);
        let (front, under) = unsafe { (GetForegroundWindow(), WindowFromPoint(p)) };
        if front != self.hwnd {
            return Err("stopped: the test window is no longer in front".into());
        }
        if !inside || under != self.hwnd {
            return Err("stopped: the pointer is no longer over the test window".into());
        }
        Ok(())
    }

    /// Moves the window without injecting input, brings it to the front, pointer in its centre.
    fn place(&mut self, left: i32, top: i32) -> Res {
        (self.left, self.top) = (left, top);
        unsafe {
            SetWindowPos(self.hwnd, Some(HWND_TOPMOST), left, top, SIDE, SIDE, SWP_SHOWWINDOW).map_err(|e| e.to_string())?;
            if GetForegroundWindow() != self.hwnd && !SetForegroundWindow(self.hwnd).as_bool() {
                // Windows only lets the program in front hand over the focus, so borrow its queue.
                let other = GetWindowThreadProcessId(GetForegroundWindow(), None);
                let me = GetCurrentThreadId();
                if other != 0 && AttachThreadInput(me, other, true).as_bool() {
                    let _ = BringWindowToTop(self.hwnd);
                    let _ = SetForegroundWindow(self.hwnd);
                    let _ = AttachThreadInput(me, other, false);
                }
            }
            SetCursorPos(left + SIDE / 2, top + SIDE / 2).map_err(|e| e.to_string())?;
        }
        self.until(|t| t.guard().is_ok());
        SEEN.lock().unwrap().clear();
        self.guard()
    }

    fn move_to(&mut self, x: u16, y: u16) -> Res {
        self.guard()?;
        self.client.move_to(x, y);
        self.moves += 1;
        let n = self.moves;
        if !self.until(|t| t.client.state.cursor_ack == n) {
            // The acknowledgement only travels with the next feedback; a move is one lost packet away.
            return Err("the host did not acknowledge a move".into());
        }
        Ok(())
    }

    fn event(&mut self, kind: u8, code: u16, value: i32) -> Res {
        self.guard()?;
        let id = self.client.event(kind, code, value);
        if self.until(|t| t.client.state.input_ack >= id) {
            Ok(())
        } else {
            Err("the host did not acknowledge an event".into())
        }
    }

    fn saw(&mut self, what: impl Fn(&[(u32, usize, i32, i32)]) -> bool) -> bool {
        self.until(|_| what(&SEEN.lock().unwrap()))
    }

    fn run(&mut self) -> Res {
        let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let px = |v: i32, size: i32| (v as f64 * 65535.0 / (size - 1) as f64).round() as u16;

        // The real corners of the real screen, with the window moved under each one.
        self.handler.set_screen(0, 0, sw, sh);
        for (name, x, y) in [("top left", 0, 0), ("top right", sw - 1, 0), ("bottom left", 0, sh - 1), ("bottom right", sw - 1, sh - 1)] {
            self.place(if x == 0 { 0 } else { sw - SIDE }, if y == 0 { 0 } else { sh - SIDE })?;
            self.move_to(px(x, sw), px(y, sh))?;
            let p = cursor();
            self.check(&format!("{name} corner of the screen: wanted {x},{y} got {},{}", p.x, p.y), (p.x, p.y) == (x, y));
        }

        self.place((sw - SIDE) / 2, (sh - SIDE) / 2)?;
        let mut wrong = 0;
        for i in 0..40 {
            let (x, y) = (self.left + 5 + i * 6, self.top + SIDE - 7 - i * 5);
            self.move_to(px(x, sw), px(y, sh))?;
            let p = cursor();
            if (p.x - x).abs().max((p.y - y).abs()) > 3 {
                // Rounding could be off by a pixel, never by this much: someone is using the mouse.
                return Err(format!("stopped: the mouse is in use (wanted {x},{y} got {},{})", p.x, p.y));
            }
            wrong += ((p.x, p.y) != (x, y)) as u32;
        }
        self.check(&format!("40 positions exact to the pixel ({wrong} wrong)"), wrong == 0);

        // From here on the window itself is "the screen", so nothing can land outside it.
        self.handler.set_screen(self.left, self.top, SIDE, SIDE);
        let c = px(100, SIDE);
        self.move_to(c, c)?;
        for (name, code, down, up) in [("left click", 0, WM_LBUTTONDOWN, WM_LBUTTONUP), ("right click", 1, WM_RBUTTONDOWN, WM_RBUTTONUP)] {
            SEEN.lock().unwrap().clear();
            self.event(EV_BUTTON_DOWN, code, 0)?;
            self.event(EV_BUTTON_UP, code, 0)?;
            let ok = self.saw(|s| {
                let at = |m| s.iter().any(|e| e.0 == m && (e.2, e.3) == (100, 100));
                at(down) && at(up)
            });
            self.check(name, ok);
        }

        SEEN.lock().unwrap().clear();
        self.event(EV_BUTTON_DOWN, 0, 0)?;
        for i in 1..=10 {
            let p = px(100 + i * 6, SIDE);
            self.move_to(p, p)?;
        }
        self.event(EV_BUTTON_UP, 0, 0)?;
        let ok = self.saw(|s| {
            let down = s.iter().position(|e| e.0 == WM_LBUTTONDOWN && e.2 == 100);
            let up = s.iter().position(|e| e.0 == WM_LBUTTONUP && (e.2, e.3) == (160, 160));
            let held = s.iter().filter(|e| e.0 == WM_MOUSEMOVE && e.1 & 1 != 0).count();
            matches!((down, up), (Some(d), Some(u)) if d < u) && held >= 5
        });
        self.check("drag from 100,100 to 160,160", ok);

        for (name, value, message, delta) in [
            ("wheel up", 120, WM_MOUSEWHEEL, 120),
            ("wheel down, a third of a notch", -40 & 0xFFFF, WM_MOUSEWHEEL, -40),
            ("wheel right", 120 << 16, WM_MOUSEHWHEEL, 120),
            ("wheel left", -120 << 16, WM_MOUSEHWHEEL, -120),
        ] {
            SEEN.lock().unwrap().clear();
            self.event(EV_WHEEL, 0, value)?;
            let ok = self.saw(|s| s.iter().any(|e| e.0 == message && e.2 == delta));
            self.check(name, ok);
        }

        SEEN.lock().unwrap().clear();
        let text = "Hi, héllo Ωж漢字 😀!";
        for u in text.encode_utf16() {
            self.event(EV_CHAR, u, 0)?;
        }
        let want: Vec<u16> = text.encode_utf16().collect();
        let typed = |s: &[(u32, usize, i32, i32)]| s.iter().filter(|e| e.0 == WM_CHAR).map(|e| e.1 as u16).collect::<Vec<_>>();
        let ok = self.saw(|s| typed(s) == want);
        self.check(&format!("typed text arrives as {:?}", String::from_utf16_lossy(&typed(&SEEN.lock().unwrap()))), ok);

        SEEN.lock().unwrap().clear();
        for u in "\r\n\t".encode_utf16() {
            self.event(EV_CHAR, u, 0)?;
        }
        let ok = self.saw(|s| s.iter().filter(|e| e.0 == WM_KEYDOWN).map(|e| e.1).eq([0x0D, 0x09]));
        self.check("line break and tab arrive as one Return and one Tab key", ok);

        SEEN.lock().unwrap().clear();
        self.event(EV_KEY_DOWN, 0x87, 0)?;
        self.event(EV_KEY_UP, 0x87, 0)?;
        let ok = self.saw(|s| [WM_KEYDOWN, WM_KEYUP].iter().all(|m| s.iter().any(|e| e.0 == *m && e.1 == 0x87)));
        self.check("F24 down and up", ok);

        SEEN.lock().unwrap().clear();
        for (kind, code) in [(99, 1), (EV_BUTTON_DOWN, 9), (EV_KEY_DOWN, 0), (EV_KEY_DOWN, 0xFFFF), (EV_KEY_UP, 0x41), (EV_CHAR, 0)] {
            self.event(kind, code, 0)?;
        }
        for _ in 0..50 {
            self.pump();
        }
        let ok = SEEN.lock().unwrap().iter().all(|e| e.0 == WM_MOUSEMOVE);
        self.check("unknown codes are ignored", ok);

        // The phone vanishes while Shift and the left button are held.
        SEEN.lock().unwrap().clear();
        self.event(EV_KEY_DOWN, VK_SHIFT.0, 0)?;
        self.event(EV_BUTTON_DOWN, 0, 0)?;
        let held = || unsafe { (GetAsyncKeyState(VK_SHIFT.0 as i32) < 0, GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0) };
        self.check("Shift and the left button are held", held() == (true, true));
        let gone = Instant::now();
        let mut freed = None;
        while gone.elapsed() < Duration::from_secs(6) && freed.is_none() {
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            if held() == (false, false) {
                freed = Some(gone.elapsed());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.check(&format!("both released after the phone vanished ({freed:.1?})"), freed.is_some());
        Ok(())
    }
}

fn setup() -> Res<(Test, Cleanup)> {
    let e = |e: windows::core::Error| e.to_string();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let module = GetModuleHandleW(None).map_err(e)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: w!("PCRemoteInputTest"),
            hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
            hCursor: LoadCursorW(None, IDC_ARROW).map_err(e)?,
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class.lpszClassName,
            w!("Stripes input test"),
            WS_POPUP,
            0,
            0,
            SIDE,
            SIDE,
            None,
            None,
            Some(module.into()),
            None,
        )
        .map_err(e)?;

        let psk = random::<32>();
        let sock = bind_udp("127.0.0.1:0".parse().unwrap()).map_err(|e| e.to_string())?;
        let addr = sock.local_addr().map_err(|e| e.to_string())?;
        let handler = InputHandler::new();
        let cleanup = Cleanup(handler.clone(), cursor(), hwnd);
        let server = Server::new(sock, psk, handler.clone());
        std::thread::spawn(move || server.run());
        let client = Client::connect(&[addr], &psk, Duration::from_secs(3)).map_err(|e| format!("connect: {e}"))?;
        Ok((Test { hwnd, handler, client, left: 0, top: 0, moves: 0, checks: 0, failed: 0 }, cleanup))
    }
}

fn main() {
    if !std::env::args().any(|a| a == "--run") {
        println!("This opens a small white window and moves the mouse, clicks and types in it for about");
        println!("10 seconds. Leave the mouse and keyboard alone meanwhile. Start it with --run.");
        std::process::exit(2);
    }
    let code = match setup() {
        Err(e) => {
            println!("could not start: {e}");
            2
        }
        Ok((mut t, cleanup)) => {
            let r = t.run();
            drop(cleanup);
            println!("{} checks, {} failed", t.checks, t.failed);
            match r {
                Err(e) => {
                    println!("{e}");
                    2
                }
                Ok(()) => (t.failed > 0) as i32,
            }
        }
    };
    std::process::exit(code);
}
