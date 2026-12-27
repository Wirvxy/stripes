//! Turns the phone's input messages into real mouse and keyboard input.
use proto::server::Handler;
use proto::wire::{Event, EV_BUTTON_DOWN, EV_BUTTON_UP, EV_CHAR, EV_KEY_DOWN, EV_KEY_UP, EV_WHEEL};
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

#[derive(Clone, Copy, Default)]
struct Screen {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

#[derive(Default)]
struct State {
    screen: Screen,
    keys: BTreeSet<u16>,
    /// For each logical button, the "up" flag that releases what we pressed.
    buttons: [Option<MOUSE_EVENT_FLAGS>; 3],
    /// The pixel we last put the cursor on.
    aimed: Option<(i32, i32)>,
    last_char: u16,
    warned: bool,
}

pub struct InputHandler(Mutex<State>);

/// Prints from a thread of its own. While something is selected in a console window, Windows stops
/// every program that writes to it, and the network thread must never wait for that.
pub fn say(line: String) {
    static OUT: OnceLock<Sender<String>> = OnceLock::new();
    let out = OUT.get_or_init(|| {
        let (tx, rx) = channel::<String>();
        let _ = std::thread::Builder::new().name("console".into()).spawn(move || {
            use std::io::Write;
            for line in rx {
                let _ = writeln!(std::io::stdout(), "{line}");
            }
        });
        tx
    });
    let _ = out.send(line);
}

fn cursor_position() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.is_ok().then_some((p.x, p.y))
}

/// Pixel `0..size` for a position `0..=65535` across the captured screen.
fn pixel(pos: u16, size: i32) -> i32 {
    let last = (size.max(1) - 1) as i64;
    ((pos as i64 * last + 32767) / 65535) as i32
}

/// SendInput's absolute coordinate for a pixel. Windows computes `abs * extent / 65536` and rounds
/// down, so rounding up here lands on exactly the pixel we mean.
fn absolute(px: i32, origin: i32, extent: i32) -> i32 {
    let extent = extent.max(1) as i64;
    let p = (px as i64 - origin as i64).clamp(0, extent - 1);
    ((p * 65536 + extent - 1) / extent) as i32
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn move_to_pixel(x: i32, y: i32) -> INPUT {
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    mouse(flags, absolute(x, vx, vw), absolute(y, vy, vh), 0)
}

/// Keys that share a scan code with the number pad and differ only by the E0 prefix. MapVirtualKey
/// does not report the prefix for all of them.
fn extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // page up/down, end, home, arrows
            | 0x2C..=0x2E // print screen, insert, delete
            | 0x5B..=0x5D // Windows keys, menu key
            | 0x6F // numpad divide
            | 0x90 // num lock
            | 0xA3 | 0xA5 // right ctrl, right alt
            | 0xA6..=0xB7 // browser, volume, media
    )
}

fn valid_key(vk: u16) -> bool {
    // 1, 2, 4, 5, 6 are mouse buttons, 0xE7 is what KEYEVENTF_UNICODE itself uses.
    (0x03..=0xFE).contains(&vk) && !matches!(vk, 4..=7 | 0xE7)
}

fn key(vk: u16, up: bool) -> INPUT {
    let code = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX) };
    let scan = if vk == 0x13 { 0x45 } else { code as u16 & 0xFF };
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended(vk) || code >> 8 == 0xE0 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    keyboard(VIRTUAL_KEY(vk), scan, flags)
}

fn unicode(unit: u16, up: bool) -> INPUT {
    keyboard(VIRTUAL_KEY(0), unit, if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE })
}

fn keyboard(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

impl State {
    /// False if Windows refused, which happens on the lock screen and on UAC prompts.
    fn send(&mut self, inputs: &[INPUT]) -> bool {
        let ok = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) } as usize == inputs.len();
        if !ok && !self.warned {
            self.warned = true;
            say("Windows is blocking input right now (lock screen or administrator prompt).".into());
        }
        if !ok {
            self.aimed = None;
        }
        ok
    }

    fn target(&self, x: u16, y: u16) -> (i32, i32) {
        let s = self.screen;
        (s.left + pixel(x, s.width), s.top + pixel(y, s.height))
    }

    fn at(&mut self, x: u16, y: u16) -> INPUT {
        let (px, py) = self.target(x, y);
        self.aimed = Some((px, py));
        move_to_pixel(px, py)
    }

    /// True if a move to this pixel would change nothing. Asks for both, because either the real
    /// mouse may have moved the cursor since, or our own last move may still be on its way.
    fn already_at(&self, target: (i32, i32), cursor: Option<(i32, i32)>) -> bool {
        self.aimed == Some(target) && cursor == Some(target)
    }

    fn button(&mut self, e: &Event) {
        let i = e.code as usize;
        if i >= self.buttons.len() {
            return;
        }
        if e.kind == EV_BUTTON_UP {
            if let Some(up) = self.buttons[i] {
                let to = self.at(e.x, e.y);
                if self.send(&[to, mouse(up, 0, 0, 0)]) {
                    self.buttons[i] = None;
                }
            }
            return;
        }
        if self.buttons[i].is_some() {
            return;
        }
        // SendInput speaks of physical buttons. With left-handed settings the right one is primary,
        // and a tap should always be the primary click.
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let (down, up) = match (i, swapped) {
            (0, false) | (1, true) => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            (1, false) | (0, true) => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            _ => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        };
        let to = self.at(e.x, e.y);
        if self.send(&[to, mouse(down, 0, 0, 0)]) {
            self.buttons[i] = Some(up);
        }
    }

    fn wheel(&mut self, e: &Event) {
        let (v, h) = (e.value as i16 as i32, (e.value >> 16) as i16 as i32);
        let mut out = vec![self.at(e.x, e.y)];
        if v != 0 {
            out.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, v));
        }
        if h != 0 {
            out.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, h));
        }
        self.send(&out);
    }

    fn character(&mut self, unit: u16) {
        let after_cr = std::mem::replace(&mut self.last_char, unit) == 0x0D;
        // Programs expect the real keys for these; "\r\n" is one line break.
        let vk = match unit {
            0 => return,
            0x0A if after_cr => return,
            0x0A | 0x0D => VK_RETURN,
            0x09 => VK_TAB,
            0x08 => VK_BACK,
            _ => {
                self.send(&[unicode(unit, false), unicode(unit, true)]);
                return;
            }
        };
        self.send(&[key(vk.0, false), key(vk.0, true)]);
    }

    fn release_all(&mut self) {
        // Whatever cannot be released now stays listed and is tried again on the next connection.
        for vk in self.keys.clone() {
            if self.send(&[key(vk, true)]) {
                self.keys.remove(&vk);
            }
        }
        for i in 0..self.buttons.len() {
            if let Some(up) = self.buttons[i] {
                if self.send(&[mouse(up, 0, 0, 0)]) {
                    self.buttons[i] = None;
                }
            }
        }
        self.last_char = 0;
    }
}

impl InputHandler {
    pub fn new() -> Arc<Self> {
        let screen = unsafe {
            Screen {
                left: GetSystemMetrics(SM_XVIRTUALSCREEN),
                top: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        };
        Arc::new(Self(Mutex::new(State { screen, ..Default::default() })))
    }

    /// The captured screen, in physical pixels of the virtual desktop.
    pub fn set_screen(&self, left: i32, top: i32, width: i32, height: i32) {
        self.0.lock().unwrap().screen = Screen { left, top, width, height };
    }

    /// Lets go of everything still held. For the panic hook, so it gives up on the lock after a
    /// moment: the panicking thread itself may own it.
    #[allow(dead_code)] // the input test does not need it
    pub fn release(&self) {
        use std::sync::TryLockError;
        for _ in 0..50 {
            match self.0.try_lock() {
                Ok(mut s) => return s.release_all(),
                Err(TryLockError::Poisoned(p)) => return p.into_inner().release_all(),
                Err(TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
    }
}

impl Handler for InputHandler {
    fn cursor_to(&self, x: u16, y: u16) {
        let mut s = self.0.lock().unwrap();
        // After every click the network side repeats the position. That must not cost a second
        // injection between "down" and "up", which every mouse hook on the PC would have to see.
        let target = s.target(x, y);
        if s.already_at(target, cursor_position()) {
            return;
        }
        let to = s.at(x, y);
        s.send(&[to]);
    }

    fn event(&self, e: &Event) {
        let mut s = self.0.lock().unwrap();
        match e.kind {
            EV_BUTTON_DOWN | EV_BUTTON_UP => s.button(e),
            EV_WHEEL => s.wheel(e),
            EV_KEY_DOWN if valid_key(e.code) => {
                if s.send(&[key(e.code, false)]) {
                    s.keys.insert(e.code);
                }
            }
            EV_KEY_UP if s.keys.contains(&e.code) => {
                if s.send(&[key(e.code, true)]) {
                    s.keys.remove(&e.code);
                }
            }
            EV_CHAR => s.character(e.code),
            _ => {}
        }
    }

    fn connected(&self, peer: SocketAddr) {
        say(format!("Phone connected from {}.", peer.ip()));
        let mut s = self.0.lock().unwrap();
        s.warned = false;
        s.release_all();
        // A mouse event that goes nowhere counts as activity, so a sleeping display wakes up.
        if let Some((x, y)) = cursor_position() {
            s.send(&[move_to_pixel(x, y)]);
        }
    }

    fn disconnected(&self) {
        self.0.lock().unwrap().release_all();
        say("Phone disconnected.".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_cover_the_screen_exactly() {
        for size in [1, 2, 768, 1080, 1366, 1920, 2560, 3840, 7680] {
            assert_eq!(pixel(0, size), 0);
            assert_eq!(pixel(65535, size), size - 1);
            for p in 0..size {
                // What the phone sends for pixel p must come back as pixel p.
                let sent = if size == 1 { 0 } else { (p as f64 * 65535.0 / (size - 1) as f64).round() as u16 };
                assert_eq!(pixel(sent, size), p, "size {size}");
            }
        }
    }

    #[test]
    fn absolute_hits_every_pixel() {
        // Desktops with one screen, and with a second one to the left or above.
        for (origin, extent) in [(0, 1080), (0, 1920), (-1920, 3840), (-1440, 1440 + 2560), (0, 11520)] {
            for p in 0..extent {
                let a = absolute(origin + p, origin, extent) as i64;
                assert!((0..65536).contains(&a));
                assert_eq!(a * extent as i64 / 65536, p as i64, "origin {origin} extent {extent}");
            }
        }
        assert_eq!(absolute(-5, 0, 1920), 0);
        assert_eq!(absolute(5000, 0, 1920), absolute(1919, 0, 1920));
    }

    #[test]
    fn only_pointless_moves_are_left_out() {
        let mut s = State { screen: Screen { left: 0, top: 0, width: 1920, height: 1080 }, ..Default::default() };
        let target = s.target(65535, 0);
        assert_eq!(target, (1919, 0));
        assert!(!s.already_at(target, Some(target)), "nothing was sent yet");
        s.at(65535, 0);
        assert!(s.already_at(target, Some(target)));
        assert!(!s.already_at(target, Some((5, 5))), "somebody moved the real mouse");
        assert!(!s.already_at(target, None));
        s.at(0, 0);
        assert!(!s.already_at(target, Some(target)), "the move away is still on its way");
    }

    #[test]
    fn key_codes() {
        for vk in [0x08, 0x0D, 0x10, 0x25, 0x41, 0x5B, 0x70, 0x87, 0xFE] {
            assert!(valid_key(vk), "{vk:#x}");
        }
        for vk in [0, 1, 2, 4, 5, 6, 0xE7, 0xFF, 0x100, 0xFFFF] {
            assert!(!valid_key(vk), "{vk:#x}");
        }
        let flags = |vk| unsafe { key(vk, false).Anonymous.ki };
        // Left arrow is E0 4B; without the prefix it would be number pad 4.
        assert_eq!((flags(0x25).wScan, flags(0x25).dwFlags), (0x4B, KEYEVENTF_EXTENDEDKEY));
        assert_eq!((flags(0x64).wScan, flags(0x64).dwFlags), (0x4B, KEYBD_EVENT_FLAGS(0)));
        assert_eq!((flags(0x2E).wScan, flags(0x2E).dwFlags), (0x53, KEYEVENTF_EXTENDEDKEY));
        assert_eq!((flags(0x0D).wScan, flags(0x0D).dwFlags), (0x1C, KEYBD_EVENT_FLAGS(0)));
    }
}
