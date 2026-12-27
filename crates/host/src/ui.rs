//! The Stripes window: shows the pairing code, who is connected, and lets the owner of the PC
//! take back control. It repaints only when something changes, so it costs the stream nothing.
use crate::paint::*;
use crate::pairing;
use proto::crypto::Psk;
use proto::server::Server;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, Error, Owned, Result, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetDoubleClickTime, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("PCRemoteWindow");
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);
const WM_NEWS: u32 = WM_APP + 1;
const NETWORK_TIMER: usize = 1;

/// Whether the phone's mouse and keyboard reach this PC.
pub struct Permission {
    pub on: AtomicBool,
    pub release: fn(),
}

/// What the window needs once the PC can be reached.
pub struct Ready {
    pub server: Arc<Server>,
    pub control: Arc<Permission>,
    pub key: Psk,
    pub key_path: PathBuf,
    pub port: u16,
    pub show_code: bool,
    pub video: Arc<crate::stream::Control>,
}

pub enum News {
    Ready(Box<Ready>),
    Failed(String),
    Connected(IpAddr),
    Gone,
    /// The processor does the video work, because the driver failed or the user wants it so.
    Safe,
    /// Nothing is streamed until the user asks for another try. Says why, in at most three lines
    /// of about 45 letters, which is what the window has room for.
    Stopped(String),
    Running,
}

/// News on its way to the window. The message that announces it carries nothing: any program can
/// post one, so a pointer in it could be anything.
static INBOX: Mutex<VecDeque<News>> = Mutex::new(VecDeque::new());

/// A function of its own, so that the inbox is unlocked again before anybody acts on the news.
fn next_news() -> Option<News> {
    INBOX.lock().unwrap().pop_front()
}

/// Hands news to the window from any thread, without ever waiting for it.
#[derive(Clone, Copy)]
pub struct Mailbox(isize);

impl Mailbox {
    pub fn tell(&self, news: News) {
        INBOX.lock().unwrap().push_back(news);
        // SAFETY: posts plain numbers. This fails once the window is gone, when nobody needs news.
        let _ = unsafe { PostMessageW(Some(HWND(self.0 as _)), WM_NEWS, WPARAM(0), LPARAM(0)) };
    }
}

#[derive(Clone)]
enum Phase {
    Starting,
    Failed(String),
    Waiting,
    Live(IpAddr),
    /// No video until the user asks for it. A phone can still be there for a moment.
    Stopped { why: String, phone: Option<IpAddr> },
}

impl Phase {
    fn tone(&self) -> Tone {
        if matches!(self, Phase::Live(_) | Phase::Stopped { phone: Some(_), .. }) { Tone::Live } else { Tone::Calm }
    }
}

/// The controls, in tab order. Each number is also the control's id.
const COPY: usize = 0;
const REPLACE: usize = 1;
const CHECK: usize = 2;
const MAIN: usize = 3;

struct Words {
    title: &'static str,
    heading: &'static str,
    body: String,
    main: &'static str,
}

fn words(phase: &Phase, code: bool, safe: bool) -> Words {
    let w = |title, heading, body: &str, main| Words { title, heading, body: body.into(), main };
    match phase {
        Phase::Starting => w("Stripes", "Starting", "", ""),
        Phase::Failed(why) => w("Stripes", "Stripes can’t start", why, "Close"),
        Phase::Waiting if code => w(
            "Stripes",
            "Scan with your iPhone",
            "In Stripes on the iPhone, choose Add a PC. Anyone with this code can control this PC.",
            "Done",
        ),
        Phase::Waiting => w(
            "Stripes",
            "Ready for your iPhone",
            "Open Stripes on the iPhone and tap this PC. You can minimise this window, but keep it open.",
            "Show pairing code",
        ),
        Phase::Live(ip) => w(
            "Stripes, iPhone connected",
            "iPhone connected",
            &format!("It sees this screen from {ip}.{}", if safe { " Safe mode is on, so video runs at 30 frames a second." } else { "" }),
            "Disconnect and quit",
        ),
        Phase::Stopped { why, .. } => w("Stripes, paused", "Streaming is paused", why, "Try again"),
    }
}

fn place(id: usize) -> (f32, f32, f32, f32) {
    let inner = WIDTH - 2.0 * MARGIN;
    match id {
        COPY => (MARGIN, 446.0, (inner - 10.0) / 2.0, 40.0),
        REPLACE => (MARGIN + (inner + 10.0) / 2.0, 446.0, (inner - 10.0) / 2.0, 40.0),
        CHECK => (MARGIN, 450.0, inner, 32.0),
        _ => (MARGIN, 498.0, inner, 46.0),
    }
}

struct State {
    painter: Painter,
    dpi: u32,
    phase: Phase,
    ready: Option<Ready>,
    code: Option<Modules>,
    /// The processor does the video work.
    safe: bool,
    /// What the main button does now, and since when.
    main: (&'static str, Instant),
    network: String,
    vpn: String,
    controls: [HWND; 4],
}

impl State {
    fn new(painter: Painter, (network, vpn): (String, String), controls: [HWND; 4]) -> Self {
        Self { painter, dpi: 96, phase: Phase::Starting, ready: None, code: None, safe: false, main: ("", Instant::now()), network, vpn, controls }
    }
    fn words(&self) -> Words {
        words(&self.phase, self.code.is_some(), self.safe)
    }
    /// Takes the news in. True if the pairing code should be shown now.
    fn hear(&mut self, news: News) -> bool {
        match news {
            News::Ready(r) => {
                let show = r.show_code;
                self.ready = Some(*r);
                self.phase = Phase::Waiting;
                return show;
            }
            News::Failed(why) => (self.phase, self.code) = (Phase::Failed(why), None),
            News::Connected(ip) => {
                // The code must not stay on a screen that is being streamed.
                self.code = None;
                match &mut self.phase {
                    Phase::Stopped { phone, .. } => *phone = Some(ip),
                    p => *p = Phase::Live(ip),
                }
            }
            News::Gone => match &mut self.phase {
                Phase::Stopped { phone, .. } => *phone = None,
                p if matches!(p, Phase::Live(_)) => *p = Phase::Waiting,
                _ => {}
            },
            News::Safe => self.safe = true,
            // Another try cannot help once the program itself has failed.
            News::Stopped(_) if matches!(self.phase, Phase::Failed(_)) => {}
            News::Stopped(why) => {
                let phone = match self.phase {
                    Phase::Live(ip) => Some(ip),
                    Phase::Stopped { phone, .. } => phone,
                    _ => None,
                };
                (self.phase, self.code) = (Phase::Stopped { why, phone }, None);
            }
            News::Running => self.resume(),
        }
        false
    }
    fn resume(&mut self) {
        if let Phase::Stopped { phone, .. } = self.phase {
            self.phase = phone.map_or(Phase::Waiting, Phase::Live);
        }
    }
    fn try_again(&mut self) {
        if let Some(r) = &self.ready {
            r.video.again.store(true, SeqCst);
        }
        self.resume();
    }
    fn paint(&mut self, hdc: HDC, area: &RECT) -> Result<()> {
        let (w, tone, dpi) = (self.words(), self.phase.tone(), self.dpi);
        let Self { painter, code, network, vpn, .. } = self;
        let art = code.as_ref().map_or(Art::Tiger, Art::Code);
        painter.on_dc(hdc, area, dpi, |p, rt| p.scene(rt, &Scene { tone, art, heading: w.heading, body: &w.body, network, vpn }))
    }
}

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

/// Never call into Windows from `f` in a way that can send this window a message: that would come
/// back here while the state is in use.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

/// Releases everything the window drew with. Must happen before the process ends: Direct2D needs the
/// thread pool for that, and Windows shuts it down first.
fn forget_state() {
    let state = STATE.with(|s| s.borrow_mut().take());
    drop(state);
}

/// Holds the state from here on, and forgets it whichever way the function that has this is left.
struct Kept;

impl Kept {
    fn new(state: State) -> Self {
        STATE.with(|s| *s.borrow_mut() = Some(state));
        Self
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        forget_state();
    }
}

fn addresses() -> (String, String) {
    footer(pairing::reachable())
}

fn footer((local, vpn): (Option<Ipv4Addr>, Option<Ipv4Addr>)) -> (String, String) {
    (
        local.map_or("No network".into(), |ip| format!("Network {ip}")),
        vpn.map_or("VPN off".into(), |ip| format!("VPN {ip}")),
    )
}

/// Brings an already running Stripes to the front. True if there is one.
pub fn show_existing() -> bool {
    // SAFETY: plain window calls.
    unsafe {
        let Ok(h) = FindWindowW(CLASS, None) else { return false };
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
        true
    }
}

/// Opens the window, lets `start` begin the real work, and returns when the window is closed.
pub fn run(start: impl FnOnce(Mailbox)) -> Result<()> {
    // SAFETY: ordinary window code; everything passed by pointer outlives its call.
    unsafe {
        // Painting must never take processor time from the stream.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            // The number winresource gives the program's icon.
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let window =
            CreateWindowExW(WS_EX_CONTROLPARENT, CLASS, w!("Stripes"), STYLE, CW_USEDEFAULT, CW_USEDEFAULT, 400, 600, None, None, Some(instance), None)?;
        let dark = BOOL::from(true);
        let _ = DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);

        let mut controls = [HWND::default(); 4];
        for (id, c) in controls.iter_mut().enumerate() {
            let (text, kind) = match id {
                COPY => (w!("Copy as text"), BS_PUSHBUTTON),
                REPLACE => (w!("Replace code"), BS_PUSHBUTTON),
                CHECK => (w!("Phone can use mouse and keyboard"), BS_AUTOCHECKBOX),
                _ => (w!(""), BS_DEFPUSHBUTTON),
            };
            let style = WS_CHILD | WS_TABSTOP | WINDOW_STYLE(kind as u32);
            *c = CreateWindowExW(WINDOW_EX_STYLE(0), w!("BUTTON"), text, style, 0, 0, 0, 0, Some(window), Some(HMENU(id as _)), Some(instance), None)?;
        }
        let _kept = Kept::new(State::new(Painter::new()?, addresses(), controls));
        fit(window, None);
        refresh(window);
        let _ = ShowWindow(window, SW_SHOWDEFAULT);
        let _ = SetForegroundWindow(window);
        SetTimer(Some(window), NETWORK_TIMER, 4000, None);
        start(Mailbox(window.0 as isize));

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            if !IsDialogMessageW(window, &m).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        Ok(())
    }
}

/// Sizes the window for its screen: centred at first, where Windows suggests after a move.
unsafe fn fit(window: HWND, suggested: Option<RECT>) {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let monitor = suggested.map_or_else(|| MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), |r| MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST));
    let _ = GetMonitorInfoW(monitor, &mut info);
    let work = info.rcWork;
    let real = GetDpiForWindow(window).max(96);
    let mut frame = RECT::default();
    let _ = AdjustWindowRectExForDpi(&mut frame, STYLE, false, WS_EX_CONTROLPARENT, real);
    let (fw, fh) = (frame.right - frame.left, frame.bottom - frame.top);
    // Large scaling on a small screen: everything shrinks, rather than the buttons falling off.
    let room = ((work.bottom - work.top - fh) as f32 * 96.0 / HEIGHT) as u32;
    let dpi = if room > 48 { real.min(room) } else { real };
    let px = |v: f32| (v * dpi as f32 / 96.0).round() as i32;
    let (w, h) = (px(WIDTH) + fw, px(HEIGHT) + fh);
    let (x, y) = suggested.map_or(((work.left + work.right - w) / 2, (work.top + work.bottom - h) / 2), |r| (r.left, r.top));
    let Some(controls) = with(|s| {
        s.dpi = dpi;
        s.controls
    }) else {
        return;
    };
    let _ = SetWindowPos(window, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    for (id, c) in controls.into_iter().enumerate() {
        let (x, y, w, h) = place(id);
        let _ = SetWindowPos(c, None, px(x), px(y), px(w), px(h), SWP_NOZORDER | SWP_NOACTIVATE);
    }
    let _ = InvalidateRect(Some(window), None, false);
}

/// Brings the title, the controls and the picture in line with the state.
unsafe fn refresh(window: HWND) {
    let Some((controls, w, code, on, visible)) = with(|s| {
        let code = s.code.is_some();
        let running = matches!(s.phase, Phase::Waiting | Phase::Live(_));
        let w = s.words();
        let visible = [code, code, running && !code, !w.main.is_empty()];
        let on = s.ready.as_ref().is_some_and(|r| r.control.on.load(SeqCst));
        if s.main.0 != w.main {
            s.main = (w.main, Instant::now());
        }
        (s.controls, w, code, on, visible)
    }) else {
        return;
    };
    if code {
        // Keeps the code out of screenshots and out of any screen sharing, ours included.
        if SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE).is_err() {
            let _ = SetWindowDisplayAffinity(window, WDA_MONITOR);
        }
    }
    let _ = SetWindowTextW(window, &HSTRING::from(w.title));
    let _ = SetWindowTextW(controls[MAIN], &HSTRING::from(w.main));
    SendMessageW(controls[CHECK], BM_SETCHECK, Some(WPARAM(on as usize)), None);
    for (c, show) in controls.iter().zip(visible) {
        let _ = ShowWindow(*c, if show { SW_SHOWNA } else { SW_HIDE });
    }
    let focus = GetFocus();
    if visible[MAIN] && !controls.iter().zip(visible).any(|(c, v)| v && *c == focus) && GetForegroundWindow() == window {
        let _ = SetFocus(Some(controls[MAIN]));
    }
    let _ = RedrawWindow(Some(window), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW);
    if !code {
        // Only now that the code is off the screen.
        let _ = SetWindowDisplayAffinity(window, WDA_NONE);
    }
}

unsafe fn show_code(window: HWND) {
    with(|s| {
        if let (Some(r), Phase::Waiting) = (&s.ready, &s.phase) {
            s.code = pairing::modules(&pairing::code(&r.key, r.port));
        }
    });
    refresh(window);
}

unsafe fn news(window: HWND, news: News) {
    let show = with(|s| s.hear(news)) == Some(true);
    if show { show_code(window) } else { refresh(window) }
}

unsafe fn ask(window: HWND, question: PCWSTR) -> bool {
    MessageBoxW(Some(window), question, w!("Stripes"), MB_OKCANCEL | MB_DEFBUTTON2 | MB_ICONWARNING) == IDOK
}

unsafe fn tell(window: HWND, text: &str) {
    MessageBoxW(Some(window), &HSTRING::from(text), w!("Stripes"), MB_OK | MB_ICONINFORMATION);
}

unsafe fn replace_code(window: HWND) {
    if !ask(window, w!("Replace the pairing code?\n\nEvery phone paired so far stops working until it scans the new code.")) {
        return;
    }
    let done = with(|s| {
        s.ready.as_mut().map(|r| {
            pairing::load_or_create(&r.key_path, true).map(|(key, _)| {
                r.server.set_key(key);
                r.key = key;
            })
        })
    });
    if let Some(Some(Err(e))) = done {
        tell(window, &format!("The code could not be replaced, so the old one still works.\n\n{e}"));
    }
    show_code(window);
}

unsafe fn copy_code(window: HWND) {
    let Some(Some(code)) = with(|s| s.ready.as_ref().map(|r| pairing::code(&r.key, r.port))) else { return };
    let copied = to_clipboard(window, &code).is_ok();
    tell(window, if copied { "Code copied. Paste it into Stripes on the iPhone, and nowhere else." } else { "Another program is using the clipboard. Try again." });
}

unsafe fn to_clipboard(window: HWND, text: &str) -> Result<()> {
    OpenClipboard(Some(window))?;
    let put = |format: u32, bytes: &[u8]| -> Result<()> {
        let m = Owned::new(GlobalAlloc(GMEM_MOVEABLE, bytes.len())?);
        let to = GlobalLock(*m);
        if to.is_null() {
            return Err(Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast(), bytes.len());
        let _ = GlobalUnlock(*m);
        SetClipboardData(format, Some(HANDLE(m.0)))?;
        // Now it belongs to Windows.
        std::mem::forget(m);
        Ok(())
    };
    let done = EmptyClipboard().and_then(|_| {
        // Keeps the code out of the clipboard history and off Microsoft's servers.
        for name in [w!("CanIncludeInClipboardHistory"), w!("CanUploadToCloudClipboard")] {
            put(RegisterClipboardFormatW(name), &0u32.to_le_bytes())?;
        }
        let wide: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        put(13 /* CF_UNICODETEXT */, &wide)
    });
    let _ = CloseClipboard();
    done
}

unsafe fn pressed(window: HWND, id: usize) {
    match id {
        COPY => copy_code(window),
        REPLACE => replace_code(window),
        CHECK => {
            let Some(Some(c)) = with(|s| s.ready.as_ref().map(|r| r.control.clone())) else { return };
            let on = !c.on.load(SeqCst);
            c.on.store(on, SeqCst);
            if !on {
                (c.release)();
            }
            refresh(window);
        }
        // The second half of a double click, or a click that was meant for what the button did just
        // before. It could end the program: the phone comes back at once after "Try again".
        MAIN if with(|s| s.main.1.elapsed() < Duration::from_millis(GetDoubleClickTime() as u64)) == Some(true) => {}
        MAIN => match with(|s| (s.phase.clone(), s.code.is_some())) {
            Some((Phase::Waiting, false)) => show_code(window),
            Some((Phase::Waiting, true)) => {
                with(|s| s.code = None);
                refresh(window);
            }
            Some((Phase::Live(_) | Phase::Failed(_), _)) => {
                let _ = DestroyWindow(window);
            }
            Some((Phase::Stopped { .. }, _)) => {
                with(State::try_again);
                refresh(window);
            }
            _ => {}
        },
        _ => {}
    }
}

/// Draws one control in place of the grey Windows one. The controls stay real buttons, so the
/// keyboard and screen readers work as everywhere else.
unsafe fn draw_control(d: &NMCUSTOMDRAW) -> bool {
    let h = d.hdr.hwndFrom;
    let mut text = [0u16; 64];
    let len = GetWindowTextW(h, &mut text) as usize;
    let text = String::from_utf16_lossy(&text[..len]);
    let checked = SendMessageW(h, BM_GETCHECK, None, None).0 == 1;
    let hide_focus = SendMessageW(h, WM_QUERYUISTATE, None, None).0 as u32 & UISF_HIDEFOCUS != 0;
    let mut area = RECT::default();
    let _ = GetClientRect(h, &mut area);
    let is = |s: NMCUSTOMDRAW_DRAW_STATE_FLAGS| d.uItemState.0 & s.0 != 0;
    let look = Look { hot: is(CDIS_HOT), down: is(CDIS_SELECTED), focus: is(CDIS_FOCUS) && !hide_focus };
    let kind = match d.hdr.idFrom {
        CHECK => Kind::Check(checked),
        MAIN => Kind::Main,
        _ => Kind::Plain,
    };
    with(|s| {
        let (tone, dpi) = (s.phase.tone(), s.dpi);
        let dip = |v: i32| v as f32 * 96.0 / dpi as f32;
        s.painter.on_dc(d.hdc, &area, dpi, |p, rt| p.control(rt, tone, rect(0.0, 0.0, dip(area.right), dip(area.bottom)), &text, kind, look))
    })
    .is_some_and(|r| r.is_ok())
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NEWS => {
            while let Some(n) = next_news() {
                news(window, n);
            }
        }
        WM_PAINT => {
            let mut p = PAINTSTRUCT::default();
            let hdc = BeginPaint(window, &mut p);
            let mut area = RECT::default();
            let _ = GetClientRect(window, &mut area);
            with(|s| s.paint(hdc, &area));
            let _ = EndPaint(window, &p);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_NOTIFY => {
            let n = &*(lp.0 as *const NMHDR);
            if n.code == NM_CUSTOMDRAW {
                let d = &*(lp.0 as *const NMCUSTOMDRAW);
                let ours = (d.dwDrawStage == CDDS_PREERASE || d.dwDrawStage == CDDS_PREPAINT) && draw_control(d);
                return LRESULT(if ours { CDRF_SKIPDEFAULT } else { CDRF_DODEFAULT } as isize);
            }
        }
        WM_COMMAND if (wp.0 >> 16) as u32 == BN_CLICKED && lp.0 != 0 => pressed(window, wp.0 & 0xFFFF),
        // Enter, sent by IsDialogMessage when no button has the focus.
        WM_COMMAND if wp.0 & 0xFFFF == IDOK.0 as usize && lp.0 == 0 => {}
        WM_TIMER if wp.0 == NETWORK_TIMER => {
            if !IsIconic(window).as_bool() {
                let now = addresses();
                if with(|s| {
                    let changed = (&s.network, &s.vpn) != (&now.0, &now.1);
                    (s.network, s.vpn) = now;
                    changed
                }) == Some(true)
                {
                    let _ = InvalidateRect(Some(window), None, false);
                }
            }
        }
        WM_DPICHANGED => fit(window, Some(*(lp.0 as *const RECT))),
        WM_CLOSE => {
            // Somebody using the PC from the phone would lock themselves out.
            let live = with(|s| matches!(s.phase, Phase::Live(_))) == Some(true);
            if !live || ask(window, w!("Quit Stripes?\n\nThe iPhone is disconnected and can't reconnect until Stripes runs again.")) {
                let _ = DestroyWindow(window);
            }
        }
        WM_DESTROY => PostQuitMessage(0),
        // Windows shuts down or signs out, or an installer needs the program closed. Nobody is asked.
        WM_QUERYENDSESSION => return LRESULT(1),
        WM_ENDSESSION if wp.0 != 0 => {
            // Windows ends the process soon after this returns, so `run` does not get to do it.
            forget_state();
            crate::shutdown::finish(0)
        }
        _ => return DefWindowProcW(window, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "PCR1:DESKTOP-EXAMPLE:47800:0707070707070707070707070707070707070707070707070707070707070707:192.168.100.105:100.101.102.103";

    struct Shown {
        name: &'static str,
        phase: Phase,
        code: bool,
        safe: bool,
    }

    fn states() -> Vec<Shown> {
        let widest = IpAddr::from([192, 168, 100, 105]);
        let failed = "The port 47800 is taken by another program. Close it, or start Stripes with a different port.";
        // The reasons that stream.rs gives.
        let driver = "The graphics driver failed several times, so the stream was switched off to protect this PC.";
        let restart = "The graphics driver no longer responds. Please restart Windows.";
        let other = "The stream failed several times, so it was switched off.";
        let stopped = |why: &str, phone| Phase::Stopped { why: why.into(), phone };
        let shown = |name, phase| Shown { name, phase, code: false, safe: false };
        vec![
            shown("starting", Phase::Starting),
            shown("failed", Phase::Failed(failed.into())),
            shown("ready", Phase::Waiting),
            Shown { code: true, ..shown("code", Phase::Waiting) },
            shown("live", Phase::Live(widest)),
            Shown { safe: true, ..shown("live-safe", Phase::Live(widest)) },
            Shown { safe: true, ..shown("stopped", stopped(driver, None)) },
            Shown { safe: true, ..shown("stopped-phone", stopped(driver, Some(widest))) },
            Shown { safe: true, ..shown("stopped-restart", stopped(restart, None)) },
            shown("stopped-other", stopped(other, None)),
        ]
    }

    fn draw(p: &mut Painter, dpi: u32, phase: &Phase, code: Option<&Modules>, safe: bool) -> Vec<u8> {
        let w = words(phase, code.is_some(), safe);
        let live = matches!(phase, Phase::Live(_));
        let tone = phase.tone();
        let (network, vpn) = footer((Some(Ipv4Addr::new(192, 168, 100, 105)), Some(Ipv4Addr::new(100, 101, 102, 103))));
        p.pixels(dpi, |p, rt| {
            let art = code.map_or(Art::Tiger, Art::Code);
            p.scene(rt, &Scene { tone, art, heading: w.heading, body: &w.body, network: &network, vpn: &vpn })?;
            let mut put = |id: usize, label: &str, kind, look| {
                let (x, y, w, h) = place(id);
                p.control(rt, tone, rect(x, y, w, h), label, kind, look)
            };
            if code.is_some() {
                put(COPY, "Copy as text", Kind::Plain, Look::default())?;
                put(REPLACE, "Replace code", Kind::Plain, Look { hot: true, ..Look::default() })?;
            } else if live || matches!(phase, Phase::Waiting) {
                put(CHECK, "Phone can use mouse and keyboard", Kind::Check(!live), Look::default())?;
            }
            if !w.main.is_empty() {
                put(MAIN, w.main, Kind::Main, Look { focus: live, ..Look::default() })?;
            }
            Ok(())
        })
        .unwrap()
    }

    #[test]
    fn every_text_fits() {
        crate::encoder::startup().unwrap();
        let p = Painter::new().unwrap();
        for Shown { name, phase, code, safe } in states() {
            let w = words(&phase, code, safe);
            assert!(p.heading_fits(w.heading), "{name}: heading");
            assert!(p.body_fits(&w.body), "{name}: body");
        }
        let (a, b) = footer((Some(Ipv4Addr::new(255, 255, 255, 255)), Some(Ipv4Addr::new(255, 255, 255, 255))));
        assert!(p.footer_fits(&a, &b));
    }

    /// A phone can only read the code if every module is where it belongs, at every scaling.
    #[test]
    fn code_is_drawn_exactly() {
        crate::encoder::startup().unwrap();
        let mut p = Painter::new().unwrap();
        let code = pairing::modules(CODE).unwrap();
        let Modules(side, dark) = &code;
        for dpi in [96, 120, 144, 192, 240] {
            let px = draw(&mut p, dpi, &Phase::Waiting, Some(&code), false);
            let width = (WIDTH * dpi as f32 / 96.0).round() as usize;
            let is_dark = |x: usize, y: usize| px[(y * width + x) * 4 + 1] < 128;
            let art = (332.0 * dpi as f32 / 96.0) as usize;
            let rows: Vec<usize> = (0..art).filter(|y| (0..width).any(|x| is_dark(x, *y))).collect();
            let cols: Vec<usize> = (0..width).filter(|x| rows.iter().any(|y| is_dark(*x, *y))).collect();
            let (top, left, size) = (rows[0], cols[0], rows.len());
            assert_eq!((size, size % side), (cols.len(), 0), "at {dpi} dpi");
            let m = size / side;
            assert!(m >= 4 * dpi as usize / 96 && left >= 4 * m && top >= 4 * m, "too small or no quiet zone at {dpi} dpi");
            for i in 0..side * side {
                let (x, y) = (left + i % side * m, top + i / side * m);
                assert!(is_dark(x, y) == dark[i] && is_dark(x + m - 1, y + m - 1) == dark[i], "module {i} at {dpi} dpi");
            }
        }
    }

    /// Draws like the window does, then ends the process from this thread like `main` does.
    fn draw_and_exit(how: &str) -> ! {
        use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX};
        crate::encoder::startup().unwrap();
        // SAFETY: a memory picture of our own, used only here.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
            let screen = GetDC(None);
            let hdc = CreateCompatibleDC(Some(screen));
            SelectObject(hdc, CreateCompatibleBitmap(screen, WIDTH as i32, HEIGHT as i32).into());
            let mut state = State::new(Painter::new().unwrap(), Default::default(), Default::default());
            state.phase = Phase::Waiting;
            state.paint(hdc, &RECT { left: 0, top: 0, right: WIDTH as i32, bottom: HEIGHT as i32 }).unwrap();
            let kept = Kept::new(state);
            match how {
                // What `run` does when it returns, with or without an error.
                "return" => drop(kept),
                // Must not come back from here.
                "sign out" => _ = window_proc(HWND::default(), WM_ENDSESSION, WPARAM(1), LPARAM(0)),
                _ => std::mem::forget(kept),
            }
        }
        std::process::exit(if how == "return" { 0 } else { 1 })
    }

    /// Stripes crashed at every exit: Direct2D's objects were released by the thread-local clean-up,
    /// when Windows had already shut down the thread pool they need.
    #[test]
    fn the_program_can_end_after_drawing() {
        if let Ok(how) = std::env::var("PCR_DRAW_AND_EXIT") {
            draw_and_exit(&how);
        }
        let run = |how| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "ui::tests::the_program_can_end_after_drawing"])
                .env("PCR_DRAW_AND_EXIT", how)
                .output()
                .unwrap()
                .status
        };
        // What the crash looked like, for whoever wants to see it; newer Windows may not do it any more.
        if std::env::var_os("PCR_SHOW_CRASH").is_some() {
            println!("without the clean-up: {}", run("leave it"));
        }
        assert_eq!(run("return").code(), Some(0));
        assert_eq!(run("sign out").code(), Some(0));
    }

    fn ready() -> Box<Ready> {
        struct Nobody;
        impl proto::server::Handler for Nobody {
            fn cursor_to(&self, _: u16, _: u16) {}
            fn event(&self, _: &proto::wire::Event) {}
            fn connected(&self, _: std::net::SocketAddr) {}
            fn disconnected(&self) {}
        }
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        Box::new(Ready {
            server: Server::new(sock, [7; 32], Arc::new(Nobody)),
            control: Arc::new(Permission { on: AtomicBool::new(true), release: || {} }),
            key: [7; 32],
            key_path: PathBuf::new(),
            port: 47800,
            show_code: false,
            video: Default::default(),
        })
    }

    #[test]
    fn paused_stays_until_somebody_tries_again() {
        crate::encoder::startup().unwrap();
        let mut s = State::new(Painter::new().unwrap(), Default::default(), Default::default());
        let ip = IpAddr::from([192, 168, 1, 5]);
        let stop = || News::Stopped("Why.".into());
        let heading = |s: &State| s.words().heading;
        let r = ready();
        let again = r.video.clone();
        s.hear(News::Ready(r));

        s.hear(News::Connected(ip));
        assert_eq!(s.words().body, "It sees this screen from 192.168.1.5.");
        s.hear(News::Safe);
        assert_eq!(s.words().body, "It sees this screen from 192.168.1.5. Safe mode is on, so video runs at 30 frames a second.");

        // Stopping sends the phone away, and either news can come first.
        s.hear(stop());
        assert!(heading(&s) == "Streaming is paused" && s.words().body == "Why." && s.phase.tone() == Tone::Live);
        s.hear(News::Gone);
        assert!(heading(&s) == "Streaming is paused" && s.phase.tone() == Tone::Calm);
        s.hear(News::Connected(ip));
        s.hear(News::Gone);
        assert_eq!(heading(&s), "Streaming is paused");

        assert!(!again.again.load(SeqCst));
        s.try_again();
        assert!(again.again.load(SeqCst) && heading(&s) == "Ready for your iPhone");
        s.hear(News::Running);
        assert_eq!(heading(&s), "Ready for your iPhone");

        // A phone that never left is still shown as connected.
        s.hear(News::Connected(ip));
        s.hear(stop());
        s.hear(News::Running);
        assert!(matches!(s.phase, Phase::Live(i) if i == ip) && s.safe);
        s.hear(News::Running);
        assert!(matches!(s.phase, Phase::Live(_)));

        s.hear(News::Failed("The network failed.".into()));
        s.hear(stop());
        assert_eq!(heading(&s), "Stripes can’t start");
    }

    /// Any program can post any numbers to the window. No window is needed to see what it does then.
    #[test]
    fn news_goes_through_the_inbox_only() {
        // Without a window this posts to the thread's own queue, where nobody looks.
        let mailbox = Mailbox(0);
        let tell_three = || {
            mailbox.tell(News::Safe);
            mailbox.tell(News::Stopped("Why.".into()));
            mailbox.tell(News::Gone);
        };
        std::thread::scope(|t| _ = t.spawn(tell_three));
        assert!(matches!(next_news(), Some(News::Safe)));
        assert!(INBOX.try_lock().is_ok(), "nobody waits while the window acts on news");
        assert!(matches!(next_news(), Some(News::Stopped(why)) if why == "Why."));
        assert!(matches!(next_news(), Some(News::Gone)));
        assert!(next_news().is_none());

        let send = |msg, wp| unsafe { window_proc(HWND::default(), msg, WPARAM(wp), LPARAM(0xDEAD)).0 };
        assert_eq!(send(WM_NEWS, 0xBEEF), 0);
        tell_three();
        assert_eq!(send(WM_NEWS, 0), 0);
        assert!(next_news().is_none(), "one message is enough for all the news");
        assert_eq!(send(WM_QUERYENDSESSION, 0), 1, "never in the way of a shutdown");
        assert_eq!(send(WM_ENDSESSION, 0), 0, "somebody else cancelled it, so this goes on");
    }

    /// Writes every state as raw BGRA pictures: PCR_PICTURES=folder cargo test -- --ignored pictures
    #[test]
    #[ignore = "writes files for a person to look at"]
    fn pictures() {
        crate::encoder::startup().unwrap();
        let dir = PathBuf::from(std::env::var("PCR_PICTURES").unwrap());
        let mut p = Painter::new().unwrap();
        let modules = pairing::modules(CODE).unwrap();
        for dpi in [96, 144, 192] {
            for Shown { name, phase, code, safe } in states() {
                std::fs::write(dir.join(format!("{name}-{dpi}.bgra")), draw(&mut p, dpi, &phase, code.then_some(&modules), safe)).unwrap();
            }
        }
    }
}
