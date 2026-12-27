//! Turns touches and typing into input for the PC, and says where the picture and the cursor go.
//! The Android counterpart of ios/App/UI/SessionViewController.swift. One thread uses it.
use crate::gesture::*;
use crate::keys::{self, Level, Modifiers};
use crate::link::{Link, Status, View};
use proto::wire::*;

/// Where input goes.
pub trait Pc {
    fn move_to(&self, x: u16, y: u16);
    fn send(&self, events: &[(u8, u16, i32)]);
}

impl Pc for Link {
    fn move_to(&self, x: u16, y: u16) {
        Link::move_to(self, x, y)
    }
    fn send(&self, events: &[(u8, u16, i32)]) {
        Link::send(self, events)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    pub mode: Mode,
    pub natural_scroll: bool,
    pub speed: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self { mode: Mode::Trackpad, natural_scroll: true, speed: 1.0 }
    }
}

/// In dp.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    pub video: P,
    /// Size of one PC pixel.
    pub scale: f64,
    pub cursor: P,
    pub cursor_visible: bool,
}

/// After every call: what the phone should do now.
pub const CLICKED: u32 = 1;
pub const DRAGGING: u32 = 2;
/// Call `animate` before every picture the phone draws, until this is gone.
pub const ANIMATE: u32 = 4;

pub struct Control {
    options: Options,
    engine: Engine,
    viewport: Viewport,
    cursor: Cursor,
    marked: Cursor,
    /// Last position the PC was told about, or `None` if the PC moved the cursor itself.
    sent: Option<Cursor>,
    host: View,
    /// Kept while a new connection has not said anything yet, so that the cursor does not blink.
    visible: bool,
    shape: Option<(P, P)>,
    /// How far ahead of its real position the cursor is drawn.
    lead: P,
    lead_until: f64,
    refresh: f64,
    wheel: Wheel,
    momentum: Momentum,
    modifiers: Modifiers,
    last_click: f64,
    last_touch: f64,
    held: Vec<(u8, u16)>,
    /// Text the keyboard may still change.
    composing: String,
    /// How many characters at the end of it the PC has right before its caret. After a click or a
    /// shortcut that is none, and backspaces would hit something else.
    reach: usize,
    felt: u32,
    /// Used again and again, because nothing may be allocated while a finger moves.
    actions: Vec<Action>,
}

/// The PC may have reported its position while the finger was still down.
const ADOPT_AFTER: f64 = 0.16;
/// A moving finger reports at every refresh. Without news for this long it has stopped.
const RESTED: f64 = 0.03;
/// The picture gets at least this much height above the keyboard.
const LEAST_CLEAR: f64 = 80.0;
/// More than `KeyInput.kt` ever remembers. A dictation can be corrected from its first word.
const MOST_ERASED: usize = 6000;

impl Default for Control {
    fn default() -> Self {
        Self::new(Options::default(), 1.0 / 60.0)
    }
}

impl Control {
    /// `refresh` is the time between two pictures of the phone's display.
    pub fn new(options: Options, refresh: f64) -> Self {
        let middle = Cursor::new(0.5, 0.5);
        let mut engine = Engine::default();
        engine.mode = options.mode;
        Self {
            options,
            engine,
            viewport: Viewport::default(),
            cursor: middle,
            marked: middle,
            sent: None,
            host: View::default(),
            visible: false,
            shape: None,
            lead: P::default(),
            lead_until: f64::MAX,
            refresh,
            wheel: Wheel::default(),
            momentum: Momentum::default(),
            modifiers: Modifiers::default(),
            last_click: -9.0,
            last_touch: -9.0,
            held: Vec::with_capacity(16),
            composing: String::new(),
            reach: 0,
            felt: 0,
            actions: Vec::with_capacity(8),
        }
    }

    // What the views need

    pub fn place(&self) -> Place {
        let v = &self.viewport;
        let mut at = v.point(self.cursor);
        if self.lead != P::default() {
            // By way of a cursor position, because that stops at the edges like the real one.
            at = v.point(v.cursor(v.inside(p(at.x + self.lead.x, at.y + self.lead.y))));
        }
        let hot = self.shape.map_or(P::default(), |s| s.1);
        Place {
            video: v.origin,
            scale: v.scale(),
            cursor: at - hot * v.scale(),
            cursor_visible: v.ready() && self.shape.is_some() && self.visible,
        }
    }

    /// CLICKED, DRAGGING and ANIMATE, and from bit 8 on two bits for each modifier.
    pub fn flags(&mut self) -> u32 {
        let mut f = std::mem::take(&mut self.felt);
        if self.momentum.active() {
            f |= ANIMATE;
        }
        for (i, l) in self.modifiers.levels.iter().enumerate() {
            f |= (*l as u32) << (8 + 2 * i);
        }
        f
    }

    /// When `tick` wants to be called, if ever.
    pub fn deadline(&self) -> Option<f64> {
        let lead = (self.lead != P::default()).then_some(self.lead_until);
        let adopt = (self.engine.touching() == 0 && self.differs()).then_some(self.last_touch + ADOPT_AFTER);
        [self.engine.deadline(), lead, adopt].into_iter().flatten().reduce(f64::min)
    }

    // What happens to them

    pub fn layout(&mut self, size: P, clear: (f64, f64)) {
        // Sideways a keyboard can cover nearly everything.
        let bottom = clear.1.max((clear.0 + LEAST_CLEAR).min(size.y));
        self.viewport.set_layout(size, (clear.0, bottom));
        self.viewport.follow(self.cursor);
    }

    pub fn set(&mut self, options: Options, pc: &dyn Pc, now: f64) {
        if self.options.mode != options.mode {
            self.cancel(pc, now);
            self.engine.mode = options.mode;
        }
        self.options = options;
    }

    /// News from the PC.
    pub fn host(&mut self, view: View, pc: &dyn Pc, now: f64) {
        if view.status != self.host.status {
            // The PC has let go of everything when the connection dropped, so forget it here too.
            if view.status != Status::Connected {
                self.release(pc, now);
            }
            // A new connection has not been told where the cursor is, so the next click must say it.
            self.sent = None;
            // What was typed without a connection never arrived.
            self.reach = 0;
        }
        if let Some(s) = view.state {
            self.visible = s.cursor_visible;
            let screen = p(s.width as f64, s.height as f64);
            if s.width > 0 && s.height > 0 && screen != self.viewport.screen {
                self.viewport.set_screen(screen);
                self.viewport.follow(self.cursor);
            }
        }
        if let Some(s) = &view.shape {
            self.shape = Some((p(s.width as f64, s.height as f64), p(s.hot_x as f64, s.hot_y as f64)));
        }
        self.host = view;
        self.adopt(now);
    }

    fn differs(&self) -> bool {
        let at = self.cursor.wire();
        self.host.settled && self.host.state.is_some_and(|s| (s.cursor_x, s.cursor_y) != at)
    }

    /// Takes over the PC's position when nobody touches the phone, for example after somebody used
    /// the real mouse.
    fn adopt(&mut self, now: f64) {
        let Some(s) = self.host.state else { return };
        if self.engine.touching() == 0 && now - self.last_touch >= ADOPT_AFTER - 0.005 && self.differs() {
            self.cursor = Cursor::from_wire(s.cursor_x, s.cursor_y);
            self.sent = None;
            self.viewport.follow(self.cursor);
        }
    }

    pub fn down(&mut self, id: i32, at: P, now: f64, pc: &dyn Pc) {
        let coasting = self.momentum.active();
        self.touch(now, pc, |e, a| e.down(id, at, now, coasting, a));
    }

    pub fn moved(&mut self, touches: &[(i32, P)], now: f64, pc: &dyn Pc) {
        self.touch(now, pc, |e, a| e.moved(touches, now, a));
    }

    pub fn up(&mut self, id: i32, at: P, now: f64, pc: &dyn Pc) {
        self.touch(now, pc, |e, a| e.up(id, at, now, a));
    }

    pub fn cancel(&mut self, pc: &dyn Pc, now: f64) {
        self.touch(now, pc, |e, a| e.cancel(a));
    }

    pub fn tick(&mut self, now: f64, pc: &dyn Pc) {
        if now >= self.lead_until - 0.001 {
            self.lead = P::default();
        }
        self.run(now, pc, |e, a| e.tick(now, a));
        self.adopt(now);
    }

    /// Moves a coasting scroll on.
    pub fn animate(&mut self, now: f64, pc: &dyn Pc) {
        if !self.momentum.active() {
            return;
        }
        let travel = self.momentum.step(now);
        self.scroll(travel, pc);
        if !self.momentum.active() {
            self.wheel.reset();
            self.consume(pc);
        }
    }

    fn touch(&mut self, now: f64, pc: &dyn Pc, step: impl FnOnce(&mut Engine, &mut Vec<Action>)) {
        self.last_touch = now;
        self.lead = P::default();
        self.run(now, pc, step);
    }

    fn run(&mut self, now: f64, pc: &dyn Pc, step: impl FnOnce(&mut Engine, &mut Vec<Action>)) {
        let mut actions = std::mem::take(&mut self.actions);
        step(&mut self.engine, &mut actions);
        for a in actions.drain(..) {
            self.one(a, now, pc);
        }
        self.actions = actions;
    }

    fn one(&mut self, action: Action, now: f64, pc: &dyn Pc) {
        match action {
            Action::StopMomentum => {
                self.momentum.stop();
                self.wheel.reset();
            }
            Action::Mark => self.marked = self.cursor,
            Action::Restore => {
                // Only the trackpad pans during a shaky tap, so only there it has to pan back.
                if self.cursor != self.marked {
                    self.go(self.marked, self.options.mode == Mode::Trackpad, pc);
                }
            }
            Action::Move(d) if self.viewport.ready() => {
                let k = gain(self.engine.speed().length()) * self.options.speed;
                self.look_ahead(k, now);
                self.go(self.viewport.shifted(self.cursor, d * (k / self.viewport.scale())), true, pc);
            }
            Action::MoveTo { at, follow } if self.viewport.ready() => {
                self.look_ahead(1.0, now);
                self.go(self.viewport.cursor(at), follow, pc);
            }
            Action::Move(_) | Action::MoveTo { .. } => {}
            Action::Click(button) => {
                self.tell_cursor(pc);
                self.held.retain(|h| *h != (EV_BUTTON_DOWN, button));
                pc.send(&[(EV_BUTTON_DOWN, button, 0), (EV_BUTTON_UP, button, 0)]);
                self.reach = 0;
                self.last_click = now;
                self.felt |= CLICKED;
                self.consume(pc);
            }
            Action::DragBegan => {
                // The tap before a drag has already clicked. Pressing again on the same spot would
                // count as a double click and open the item, so start a few pixels to the side.
                if now - self.last_click < 0.6 {
                    let aside = if self.cursor.x < 0.5 { 6.0 } else { -6.0 };
                    self.go(self.viewport.shifted(self.cursor, p(aside, 0.0)), false, pc);
                }
                self.tell_cursor(pc);
                self.press(EV_BUTTON_DOWN, 0, pc);
                self.felt |= DRAGGING;
            }
            Action::DragEnded => {
                self.press(EV_BUTTON_UP, 0, pc);
                self.reach = 0;
                self.consume(pc);
            }
            Action::Scroll(d) => self.scroll(d, pc),
            Action::ScrollEnded(speed) => {
                self.momentum.start(speed, now);
                if !self.momentum.active() {
                    self.wheel.reset();
                    self.consume(pc);
                }
            }
            Action::Pinch(factor) => self.viewport.zoom(factor, self.cursor),
        }
    }

    /// `k`: how much further than the finger the cursor goes.
    fn look_ahead(&mut self, k: f64, now: f64) {
        if self.engine.touching() == 1 {
            self.lead = lead(self.engine.speed(), self.refresh) * k;
            self.lead_until = now + RESTED;
        }
    }

    fn go(&mut self, to: Cursor, follow: bool, pc: &dyn Pc) {
        self.cursor = to;
        self.tell_cursor(pc);
        if follow {
            self.viewport.follow(to);
        }
    }

    fn tell_cursor(&mut self, pc: &dyn Pc) {
        if self.sent != Some(self.cursor) {
            self.sent = Some(self.cursor);
            let (x, y) = self.cursor.wire();
            pc.move_to(x, y);
        }
    }

    fn scroll(&mut self, travel: P, pc: &dyn Pc) {
        if let Some((x, y)) = self.wheel.add(travel, self.options.natural_scroll) {
            self.tell_cursor(pc);
            pc.send(&[(EV_WHEEL, 0, (y as u16 as u32 | (x as u16 as u32) << 16) as i32)]);
        }
    }

    /// Presses or lets go, and remembers what is held.
    fn press(&mut self, kind: u8, code: u16, pc: &dyn Pc) {
        let (down, is_down) = match kind {
            EV_BUTTON_DOWN | EV_BUTTON_UP => (EV_BUTTON_DOWN, kind == EV_BUTTON_DOWN),
            _ => (EV_KEY_DOWN, kind == EV_KEY_DOWN),
        };
        self.held.retain(|h| *h != (down, code));
        if is_down {
            self.held.push((down, code));
        }
        pc.send(&[(kind, code, 0)]);
    }

    /// The app was covered or closed, or the connection ended.
    pub fn let_go(&mut self, pc: &dyn Pc, now: f64) {
        self.release(pc, now);
        self.finish_composing();
    }

    /// Keeps the unfinished text, because the keyboard goes on with it after a lost connection.
    fn release(&mut self, pc: &dyn Pc, now: f64) {
        self.cancel(pc, now);
        self.momentum.stop();
        self.wheel.reset();
        self.modifiers = Modifiers::default();
        self.reach = 0;
        let up: Vec<_> = self.held.drain(..).map(|(down, code)| (down + 1, code, 0)).collect();
        if !up.is_empty() {
            pc.send(&up);
        }
    }

    // Keyboard

    /// Repeated presses without letting go are key repeats.
    pub fn key(&mut self, code: u16, down: bool, pc: &dyn Pc) {
        self.press(if down { EV_KEY_DOWN } else { EV_KEY_UP }, code, pc);
        self.reach = 0;
        if !down {
            self.consume(pc);
        }
    }

    pub fn modifier(&mut self, i: usize, now: f64, pc: &dyn Pc) {
        if let Some(down) = keys::MODIFIERS.get(i).and_then(|_| self.modifiers.tap(i, now)) {
            self.press(if down { EV_KEY_DOWN } else { EV_KEY_UP }, keys::MODIFIERS[i], pc);
        }
    }

    fn consume(&mut self, pc: &dyn Pc) {
        for code in self.modifiers.consume().into_iter().flatten() {
            self.press(EV_KEY_UP, code, pc);
        }
    }

    fn tap_key(&mut self, code: u16, pc: &dyn Pc) {
        self.held.retain(|h| *h != (EV_KEY_DOWN, code));
        pc.send(&[(EV_KEY_DOWN, code, 0), (EV_KEY_UP, code, 0)]);
        self.consume(pc);
    }

    fn text(&mut self, text: &str, pc: &dyn Pc) {
        let mut plain: Vec<(u8, u16, i32)> = Vec::new();
        let flush = |plain: &mut Vec<_>| {
            if !plain.is_empty() {
                pc.send(plain);
                plain.clear();
            }
        };
        for c in text.chars() {
            let shortcuts = self.modifiers.make_shortcuts();
            if let Some(code) = keys::control(c).or_else(|| keys::shortcut(c).filter(|_| shortcuts)) {
                flush(&mut plain);
                self.tap_key(code, pc);
                self.reach = if shortcuts { 0 } else { self.reach + 1 };
                continue;
            }
            let shift = self.modifiers.levels[keys::SHIFT] != Level::Off;
            let c = if shift { keys::upper(c) } else { c };
            plain.extend(c.encode_utf16(&mut [0; 2]).iter().map(|u| (EV_CHAR, *u, 0)));
            self.reach += 1;
            if self.modifiers.any() {
                flush(&mut plain);
                self.consume(pc);
            }
        }
        flush(&mut plain);
    }

    /// Windows removes one code point each time: a whole surrogate pair, but only one part of a
    /// combined emoji.
    fn backspace(&mut self, times: usize, pc: &dyn Pc) {
        if times == 0 {
            return;
        }
        self.reach = if self.modifiers.make_shortcuts() { 0 } else { self.reach.saturating_sub(times) };
        // The first one uses up the modifiers.
        self.tap_key(keys::BACKSPACE, pc);
        let rest = [(EV_KEY_DOWN, keys::BACKSPACE, 0), (EV_KEY_UP, keys::BACKSPACE, 0)].repeat(times - 1);
        if !rest.is_empty() {
            pc.send(&rest);
        }
    }

    /// The keyboard shows `text` as unfinished. Only the difference is typed on the PC.
    pub fn compose(&mut self, text: &str, pc: &dyn Pc) {
        let text = text.replace("\r\n", "\n");
        let same = self.composing.chars().zip(text.chars()).take_while(|(a, b)| a == b).count();
        let gone = self.composing.chars().count() - same;
        let from = |n| text.char_indices().nth(n).map_or("", |(i, _)| &text[i..]);
        let new = from(same);
        if new.is_empty() {
            // The backspace key. Out of reach it still counts, but only once.
            self.backspace(gone.min(self.reach.max(1)), pc);
        } else if gone > self.reach || gone > 0 && self.modifiers.make_shortcuts() {
            // Autocorrect, of something the PC's caret has left or in the middle of a shortcut.
            // Only what comes after it was typed.
            self.reach = 0;
            self.text(from(same + gone), pc);
        } else {
            self.backspace(gone, pc);
            self.text(new, pc);
        }
        self.composing = text;
    }

    /// `text` is final. It replaces what was unfinished.
    pub fn commit(&mut self, text: &str, pc: &dyn Pc) {
        self.compose(text, pc);
        self.finish_composing();
    }

    pub fn finish_composing(&mut self) {
        self.composing.clear();
        self.reach = 0;
    }

    /// Characters are code points: an emoji of two UTF-16 units is one.
    pub fn erase(&mut self, characters: usize, pc: &dyn Pc) {
        let n = characters.min(MOST_ERASED);
        for _ in 0..n {
            self.composing.pop();
        }
        self.backspace(n, pc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeSet;
    use std::sync::Arc;

    // Counts what each thread allocates.

    struct Counting;
    thread_local!(static ALLOCATED: Cell<usize> = const { Cell::new(0) });

    // SAFETY: only counts, and passes everything on to the system.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            ALLOCATED.set(ALLOCATED.get() + 1);
            System.alloc(l)
        }
        unsafe fn realloc(&self, at: *mut u8, l: Layout, new: usize) -> *mut u8 {
            ALLOCATED.set(ALLOCATED.get() + 1);
            System.realloc(at, l, new)
        }
        unsafe fn dealloc(&self, at: *mut u8, l: Layout) {
            System.dealloc(at, l)
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    // A PC that does what it is told, and complains about what a real one would get wrong.

    #[derive(Default)]
    struct Screen {
        /// Where the phone last said the cursor is, on this connection.
        at: Option<(u16, u16)>,
        lost: bool,
        buttons: BTreeSet<u16>,
        keys: BTreeSet<u16>,
        /// Button and place. A drag is one press.
        clicks: Vec<(u16, (u16, u16))>,
        pressed: usize,
        moves: usize,
        messages: usize,
        /// Horizontal and vertical.
        wheel: (i32, i32),
        text: String,
        half: Option<u16>,
        backspaces: usize,
        shortcuts: Vec<(Vec<u16>, u16)>,
    }

    #[derive(Default)]
    struct Fake(RefCell<Screen>);

    impl Pc for Fake {
        fn move_to(&self, x: u16, y: u16) {
            let mut s = self.0.borrow_mut();
            s.at = (!s.lost).then_some((x, y));
            s.moves += 1;
        }

        fn send(&self, events: &[(u8, u16, i32)]) {
            let mut s = self.0.borrow_mut();
            assert!(!events.is_empty(), "nothing to say");
            s.messages += 1;
            if s.lost {
                return;
            }
            for &(kind, code, value) in events {
                assert!(s.half.is_none() || kind == EV_CHAR, "half a character");
                match kind {
                    EV_BUTTON_DOWN => {
                        assert!(s.buttons.insert(code), "pressed twice");
                        let at = s.at.expect("a click before the PC knows where");
                        s.clicks.push((code, at));
                        s.pressed += 1;
                    }
                    EV_BUTTON_UP => assert!(s.buttons.remove(&code), "let go without a press"),
                    EV_WHEEL => {
                        assert!(s.at.is_some(), "a scroll before the PC knows where");
                        s.wheel.0 += (value >> 16) as i16 as i32;
                        s.wheel.1 += value as i16 as i32;
                    }
                    EV_KEY_DOWN => {
                        s.keys.insert(code);
                        s.key(code);
                    }
                    EV_KEY_UP => {
                        s.keys.remove(&code);
                    }
                    EV_CHAR => s.unit(code),
                    _ => panic!("unknown event {kind}"),
                }
            }
        }
    }

    impl Screen {
        fn key(&mut self, code: u16) {
            if keys::MODIFIERS.contains(&code) {
                return;
            }
            let held: Vec<u16> = self.keys.iter().copied().filter(|k| [0xA2, 0xA4, 0x5B].contains(k)).collect();
            if !held.is_empty() {
                self.shortcuts.push((held, code));
                return;
            }
            match code {
                keys::BACKSPACE => {
                    self.backspaces += 1;
                    self.text.pop();
                }
                0x0D => self.text.push('\n'),
                0x09 => self.text.push('\t'),
                _ => {}
            }
        }

        fn unit(&mut self, unit: u16) {
            let units: Vec<u16> = self.half.take().into_iter().chain([unit]).collect();
            match String::from_utf16(&units) {
                Ok(t) => self.text += &t,
                Err(_) => {
                    assert_eq!(units.len(), 1, "half a character");
                    self.half = Some(unit);
                }
            }
        }
    }

    impl Fake {
        fn get<T>(&self, f: impl FnOnce(&mut Screen) -> T) -> T {
            f(&mut self.0.borrow_mut())
        }
        fn text(&self) -> String {
            self.get(|s| s.text.clone())
        }
        fn free(&self) -> bool {
            self.get(|s| s.buttons.is_empty() && s.keys.is_empty())
        }
        /// The connection is gone, and a real PC lets go of everything.
        fn lose(&self) {
            self.get(|s| {
                s.lost = true;
                s.at = None;
                s.buttons.clear();
                s.keys.clear();
            });
        }
    }

    const REFRESH: f64 = 1.0 / 60.0;
    const MIDDLE: P = P { x: 400.0, y: 200.0 };

    fn state(x: u16, y: u16) -> State {
        State { cursor_visible: true, cursor_x: x, cursor_y: y, width: 1600, height: 900, ..Default::default() }
    }

    fn view(status: Status, state: Option<State>) -> View {
        let shape = CursorShape { id: 1, width: 32, height: 32, hot_x: 4, hot_y: 2, bgra: vec![] };
        View { status, state, settled: state.is_some(), shape: Some(Arc::new(shape)) }
    }

    /// Connected, 800 x 400 dp, a PC of 1600 x 900 with the cursor in the middle.
    fn connected(mode: Mode) -> (Control, Fake) {
        let pc = Fake::default();
        let mut c = Control::new(Options { mode, ..Default::default() }, REFRESH);
        c.layout(p(800.0, 400.0), (0.0, 400.0));
        c.host(view(Status::Connected, Some(state(32768, 32768))), &pc, 0.0);
        assert_eq!((c.flags(), c.deadline()), (0, None));
        (c, pc)
    }

    fn tap(c: &mut Control, pc: &Fake, at: P, time: f64) {
        c.down(1, at, time, pc);
        c.up(1, at, time + 0.05, pc);
    }

    /// Double tap and hold, until the button is down.
    fn grab(c: &mut Control, pc: &Fake, at: P, time: f64) {
        tap(c, pc, at, time);
        c.down(1, at, time + 0.15, pc);
        c.tick(c.deadline().unwrap(), pc);
        assert_eq!(c.flags() & DRAGGING, DRAGGING);
        assert!(pc.get(|s| s.buttons.contains(&0)));
    }

    fn near(a: f64, b: f64, tolerance: f64) {
        assert!((a - b).abs() <= tolerance, "{a} is not {b}");
    }

    // Touch

    #[test]
    fn a_tap_clicks_where_the_cursor_was_announced() {
        let (mut c, pc) = connected(Mode::Trackpad);
        tap(&mut c, &pc, p(10.0, 10.0), 1.0);
        assert_eq!(pc.get(|s| s.clicks.clone()), [(0, (32768, 32768))]);
        assert_eq!((c.flags(), c.flags()), (CLICKED, 0), "felt once");

        let (mut c, pc) = connected(Mode::Touch);
        let at = p(500.0, 100.0);
        tap(&mut c, &pc, at, 1.0);
        assert_eq!(pc.get(|s| s.clicks.clone()), [(0, c.viewport.cursor(at).wire())]);
        assert!(pc.free());
    }

    #[test]
    fn a_shaky_tap_returns_to_its_pixel() {
        for mode in [Mode::Trackpad, Mode::Touch] {
            for zoom in [1.0, 3.0] {
                let (mut c, pc) = connected(mode);
                c.viewport.zoom(zoom, c.cursor);
                c.down(1, MIDDLE, 1.0, &pc);
                let (start, before) = (c.cursor.wire(), c.place());
                for i in 1..=5 {
                    c.moved(&[(1, p(400.0 + i as f64, 200.0 - i as f64 / 2.0))], 1.0 + i as f64 * 0.01, &pc);
                }
                assert_ne!(c.cursor.wire(), start, "the cursor moves at once");
                c.up(1, p(405.0, 197.5), 1.1, &pc);
                assert_eq!(pc.get(|s| s.clicks.clone()), [(0, start)]);
                assert_eq!(c.place().video, before.video, "the picture must not slip away");
            }
        }
    }

    #[test]
    fn two_fingers_click_right() {
        let (mut c, pc) = connected(Mode::Trackpad);
        c.down(1, p(100.0, 100.0), 1.0, &pc);
        c.down(2, p(200.0, 100.0), 1.02, &pc);
        c.moved(&[(1, p(101.0, 100.0)), (2, p(201.0, 101.0))], 1.05, &pc);
        c.up(1, p(101.0, 100.0), 1.1, &pc);
        c.up(2, p(201.0, 101.0), 1.11, &pc);
        assert_eq!(pc.get(|s| s.clicks.clone()), [(1, (32768, 32768))]);
        assert!(pc.free());
    }

    #[test]
    fn both_clicks_of_a_double_tap_hit_the_same_pixel() {
        for mode in [Mode::Trackpad, Mode::Touch] {
            let (mut c, pc) = connected(mode);
            tap(&mut c, &pc, p(300.0, 100.0), 1.0);
            c.down(1, p(310.0, 104.0), 1.15, &pc);
            c.moved(&[(1, p(313.0, 104.0))], 1.17, &pc);
            c.up(1, p(313.0, 104.0), 1.2, &pc);
            let clicks = pc.get(|s| s.clicks.clone());
            assert_eq!(clicks.len(), 2);
            assert_eq!(clicks[0], clicks[1]);
        }
    }

    #[test]
    fn double_tap_and_hold_drags_from_beside_the_click() {
        for (mode, at, aside) in [
            (Mode::Trackpad, MIDDLE, -6.0),
            (Mode::Touch, p(100.0, 200.0), 6.0),
            (Mode::Touch, p(700.0, 200.0), -6.0),
        ] {
            let (mut c, pc) = connected(mode);
            grab(&mut c, &pc, at, 1.0);
            let [(0, click), (0, start)] = pc.get(|s| s.clicks.clone())[..] else { panic!() };
            // Pressing again on the same spot would count as a double click.
            near((start.0 as f64 - click.0 as f64) / 65535.0 * 1599.0, aside, 0.1);
            assert_eq!(start.1, click.1);
            c.moved(&[(1, at - p(0.0, 60.0))], 1.4, &pc);
            assert!(pc.get(|s| s.buttons.contains(&0)));
            c.up(1, at - p(0.0, 60.0), 1.5, &pc);
            assert!(pc.free());
            assert_eq!(pc.get(|s| (s.pressed, s.at)), (2, Some(c.cursor.wire())));
        }
    }

    #[test]
    fn an_extra_finger_changes_nothing_about_a_drag() {
        let drag = |extra: bool| {
            let (mut c, pc) = connected(Mode::Trackpad);
            grab(&mut c, &pc, MIDDLE, 1.0);
            for i in 1..40 {
                let t = 1.4 + i as f64 * 0.008;
                if i == 10 && extra {
                    c.down(2, p(50.0, 50.0), t - 0.004, &pc);
                }
                // Quick, then slow: the speed has to follow.
                let x = 400.0 - if i < 20 { i as f64 * 10.0 } else { 200.0 + (i - 20) as f64 * 0.3 };
                let touches = [(1, p(x, 200.0)), (2, p(50.0 + i as f64, 50.0))];
                c.moved(&touches[..if extra && i >= 10 { 2 } else { 1 }], t, &pc);
                assert_eq!(c.lead != P::default(), !(extra && i >= 10) && c.engine.speed().length() > 120.0);
            }
            c.up(2, p(50.0, 50.0), 1.8, &pc);
            assert_eq!(pc.get(|s| s.buttons.len()), 1);
            c.up(1, p(0.0, 200.0), 1.81, &pc);
            assert!(pc.free());
            c.cursor
        };
        assert_eq!(drag(true), drag(false));
    }

    /// Two fingers downwards, let go while they move.
    fn flick(c: &mut Control, pc: &Fake, time: f64) {
        c.down(1, p(100.0, 100.0), time, pc);
        c.down(2, p(200.0, 100.0), time, pc);
        for i in 1..=10 {
            let y = 100.0 + 10.0 * i as f64;
            c.moved(&[(1, p(100.0, y)), (2, p(200.0, y))], time + 0.01 * i as f64, pc);
        }
        c.up(1, p(100.0, 200.0), time + 0.1, pc);
        c.up(2, p(200.0, 200.0), time + 0.1, pc);
    }

    #[test]
    fn a_scroll_coasts_and_comes_to_rest() {
        let (mut c, pc) = connected(Mode::Trackpad);
        c.modifier(0, 0.9, &pc);
        flick(&mut c, &pc, 1.0);
        near(pc.get(|s| s.wheel).1 as f64, 300.0, 10.0);
        assert_eq!(c.flags() & ANIMATE, ANIMATE);
        let mut frames = 0;
        let mut t = 1.1;
        while c.flags() & ANIMATE != 0 {
            assert!(pc.get(|s| s.keys.contains(&0xA2)), "Ctrl holds until the scroll is over");
            frames += 1;
            assert!(frames < 200);
            t += REFRESH;
            c.animate(t, &pc);
        }
        // 1000 dp a second for a time constant of 0.325 s, 3 units for each dp.
        near(pc.get(|s| s.wheel).1 as f64, 300.0 + 940.0, 25.0);
        assert_eq!(pc.get(|s| s.wheel).0, 0);
        assert!(pc.free());
        let before = pc.get(|s| s.messages);
        c.animate(t + 1.0, &pc);
        assert_eq!(pc.get(|s| s.messages), before);
        assert_eq!(pc.get(|s| s.pressed), 0);
    }

    #[test]
    fn a_touch_stops_a_coasting_scroll_without_a_click() {
        let (mut c, pc) = connected(Mode::Trackpad);
        flick(&mut c, &pc, 1.0);
        c.animate(1.12, &pc);
        let before = pc.get(|s| s.wheel);
        c.down(1, MIDDLE, 1.13, &pc);
        assert_eq!(c.flags(), 0);
        c.animate(1.15, &pc);
        c.up(1, MIDDLE, 1.2, &pc);
        assert_eq!(pc.get(|s| (s.wheel, s.pressed)), (before, 0));
        tap(&mut c, &pc, MIDDLE, 1.5);
        assert_eq!(pc.get(|s| s.pressed), 1, "the next tap clicks again");
    }

    #[test]
    fn scrolling_sideways_and_the_other_way_round() {
        for (natural, sign) in [(true, 1), (false, -1)] {
            let (mut c, pc) = connected(Mode::Trackpad);
            c.set(Options { natural_scroll: natural, ..Default::default() }, &pc, 0.5);
            c.down(1, p(100.0, 100.0), 1.0, &pc);
            c.down(2, p(200.0, 100.0), 1.0, &pc);
            c.moved(&[(1, p(120.0, 140.0)), (2, p(220.0, 140.0))], 1.1, &pc);
            assert_eq!(pc.get(|s| s.wheel), (-60 * sign, 120 * sign));
        }
    }

    #[test]
    fn a_pinch_zooms_around_the_cursor() {
        let (mut c, pc) = connected(Mode::Trackpad);
        let before = c.place();
        c.down(1, p(300.0, 200.0), 1.0, &pc);
        c.down(2, p(400.0, 200.0), 1.0, &pc);
        c.moved(&[(1, p(250.0, 200.0)), (2, p(450.0, 200.0))], 1.1, &pc);
        c.up(1, p(250.0, 200.0), 1.2, &pc);
        c.up(2, p(450.0, 200.0), 1.2, &pc);
        near(c.place().scale, before.scale * 2.0, 1e-9);
        let hot = p(4.0, 2.0);
        let tip = |at: Place| p(at.cursor.x + hot.x * at.scale, at.cursor.y + hot.y * at.scale);
        assert!((tip(c.place()) - tip(before)).length() < 0.01);
        assert_eq!(pc.get(|s| (s.pressed, s.moves, s.wheel)), (0, 0, (0, 0)));
    }

    #[test]
    fn a_new_mode_works_at_once() {
        let (mut c, pc) = connected(Mode::Trackpad);
        c.set(Options { mode: Mode::Touch, ..Default::default() }, &pc, 0.5);
        c.down(1, p(500.0, 100.0), 1.0, &pc);
        assert_eq!(pc.get(|s| s.at), Some(c.viewport.cursor(p(500.0, 100.0)).wire()));
    }

    #[test]
    fn nothing_stays_held() {
        type End = fn(&mut Control, &Fake);
        let ends: [(&str, End); 5] = [
            ("cancel", |c, pc| {
                c.cancel(pc, 2.0);
                assert!(pc.get(|s| s.buttons.is_empty() && s.keys.len() == 2), "keys are not touches");
                c.let_go(pc, 2.0);
            }),
            ("let go", |c, pc| c.let_go(pc, 2.0)),
            ("new mode", |c, pc| {
                c.set(Options { mode: Mode::Touch, ..Default::default() }, pc, 2.0);
                assert!(pc.get(|s| s.buttons.is_empty()));
                c.let_go(pc, 2.0);
            }),
            ("connection lost", |c, pc| {
                pc.lose();
                c.host(view(Status::Reconnecting, Some(state(1, 1))), pc, 2.0);
                assert_eq!(c.flags() & !DRAGGING, 0);
                pc.get(|s| s.lost = false);
                c.host(view(Status::Connected, None), pc, 2.5);
                c.host(view(Status::Connected, Some(state(1, 1))), pc, 2.6);
            }),
            ("PC gone for good", |c, pc| {
                pc.lose();
                c.host(view(Status::Unreachable, None), pc, 2.0);
                pc.get(|s| s.lost = false);
            }),
        ];
        for (name, end) in ends {
            let (mut c, pc) = connected(Mode::Trackpad);
            grab(&mut c, &pc, MIDDLE, 1.0);
            // Ctrl locked, and an arrow key that repeats.
            c.modifier(0, 1.5, &pc);
            c.modifier(0, 1.6, &pc);
            c.key(0x27, true, &pc);
            c.key(0x27, true, &pc);
            assert_eq!(pc.get(|s| (s.buttons.len(), s.keys.len())), (1, 2));
            end(&mut c, &pc);
            assert!(pc.free(), "{name}");
            assert!(c.held.is_empty() && !c.modifiers.any() && c.engine.touching() == 0, "{name}");
            // The finger is still on the glass, and then a new tap has to work.
            let before = pc.get(|s| (s.moves, s.pressed));
            c.moved(&[(1, p(10.0, 10.0))], 2.7, &pc);
            c.up(1, p(10.0, 10.0), 2.8, &pc);
            assert_eq!(pc.get(|s| (s.moves, s.pressed)), before, "{name}");
            tap(&mut c, &pc, MIDDLE, 3.0);
            assert_eq!(pc.get(|s| (s.pressed, s.clicks.last().unwrap().1)), (before.1 + 1, c.cursor.wire()), "{name}");
            assert!(pc.free(), "{name}");
        }
    }

    #[test]
    fn a_new_connection_does_not_end_a_touch() {
        let (mut c, pc) = connected(Mode::Trackpad);
        pc.lose();
        c.host(view(Status::Reconnecting, Some(state(32768, 32768))), &pc, 0.5);
        c.down(1, MIDDLE, 1.0, &pc);
        pc.get(|s| s.lost = false);
        c.host(view(Status::Connected, None), &pc, 1.01);
        assert!(c.place().cursor_visible, "the cursor must not blink");
        c.host(view(Status::Connected, Some(state(32768, 32768))), &pc, 1.02);
        c.up(1, MIDDLE, 1.05, &pc);
        assert_eq!(pc.get(|s| s.clicks.clone()), [(0, (32768, 32768))]);
    }

    #[test]
    fn a_tap_takes_a_held_key_along() {
        // From ios/Tests/InputTapTests.swift: a complete tap also ends what it holds, and only that.
        let (mut c, pc) = connected(Mode::Trackpad);
        c.key(0x10, true, &pc);
        c.key(0x08, true, &pc);
        c.erase(1, &pc);
        assert_eq!(c.held, [(EV_KEY_DOWN, 0x10)]);
        assert_eq!(pc.get(|s| s.keys.clone()), BTreeSet::from([0x10]));
    }

    // The PC's own mouse

    #[test]
    fn the_pc_moves_the_cursor_only_when_nobody_touches() {
        let (mut c, pc) = connected(Mode::Trackpad);
        c.down(1, MIDDLE, 1.0, &pc);
        c.moved(&[(1, p(440.0, 200.0))], 1.02, &pc);
        let mine = c.cursor.wire();
        c.host(view(Status::Connected, Some(state(100, 200))), &pc, 1.5);
        c.tick(1.6, &pc);
        assert_eq!(c.cursor.wire(), mine, "a finger is down");
        c.up(1, p(440.0, 200.0), 2.0, &pc);
        assert_eq!(c.cursor.wire(), mine, "the PC may have said this before it got the last move");
        near(c.deadline().unwrap(), 2.16, 1e-9);
        c.tick(2.1, &pc);
        assert_eq!(c.cursor.wire(), mine);
        c.tick(c.deadline().unwrap(), &pc);
        assert_eq!((c.cursor.wire(), c.deadline()), ((100, 200), None));

        // Later moves count at once, but not while the PC still has some of ours to apply.
        c.host(View { settled: false, ..view(Status::Connected, Some(state(7, 7))) }, &pc, 3.0);
        assert_eq!((c.cursor.wire(), c.deadline()), ((100, 200), None));
        c.host(view(Status::Connected, Some(state(300, 400))), &pc, 3.1);
        assert_eq!(c.cursor.wire(), (300, 400));
        let moves = pc.get(|s| s.moves);
        tap(&mut c, &pc, MIDDLE, 4.0);
        assert_eq!(pc.get(|s| (s.moves, s.clicks.clone())), (moves + 1, vec![(0, (300, 400))]), "said again before the click");
    }

    // Drawing

    #[test]
    fn the_cursor_is_hidden_until_everything_is_known() {
        let pc = Fake::default();
        let mut c = Control::default();
        assert!(!c.place().cursor_visible);
        c.down(1, MIDDLE, 1.0, &pc);
        c.moved(&[(1, p(500.0, 200.0))], 1.02, &pc);
        assert_eq!(pc.get(|s| s.moves), 0, "no picture, no movement");
        c.cancel(&pc, 1.1);
        c.host(view(Status::Connected, Some(state(0, 0))), &pc, 2.0);
        assert!(!c.place().cursor_visible, "no layout yet");
        c.layout(p(800.0, 400.0), (0.0, 400.0));
        assert!(c.place().cursor_visible);
        c.host(View { shape: None, ..view(Status::Connected, Some(State { cursor_visible: false, ..state(0, 0) })) }, &pc, 2.1);
        assert!(!c.place().cursor_visible, "a film is playing");
    }

    #[test]
    fn the_hot_spot_is_on_the_point() {
        for zoom in [1.0, 2.5, 6.0] {
            let (mut c, _pc) = connected(Mode::Trackpad);
            c.viewport.zoom(zoom, c.cursor);
            let (at, v) = (c.place(), c.viewport);
            near(at.cursor.x + 4.0 * at.scale, v.point(c.cursor).x, 1e-9);
            near(at.cursor.y + 2.0 * at.scale, v.point(c.cursor).y, 1e-9);
        }
    }

    #[test]
    fn the_cursor_is_drawn_ahead_while_the_finger_is_quick() {
        for mode in [Mode::Trackpad, Mode::Touch] {
            let (mut c, pc) = connected(mode);
            c.down(1, MIDDLE, 1.0, &pc);
            let exact = |c: &Control| c.viewport.point(c.cursor) - p(4.0, 2.0) * c.viewport.scale();
            // 60 dp a second: aiming.
            for i in 1..=10 {
                c.moved(&[(1, p(400.0 + i as f64, 200.0))], 1.0 + i as f64 / 60.0, &pc);
                assert!((c.place().cursor - exact(&c)).length() < 1e-9);
            }
            // 600 dp a second.
            for i in 1..=10 {
                c.moved(&[(1, p(410.0 - 10.0 * i as f64, 200.0))], 1.2 + i as f64 / 60.0, &pc);
            }
            let k = if mode == Mode::Touch { 1.0 } else { gain(600.0) };
            near((c.place().cursor - exact(&c)).x, -10.0 * k, 0.01);
            assert_eq!(pc.get(|s| s.at), Some(c.cursor.wire()), "the PC always gets the real position");
            // The finger stops without a last word.
            let end = c.deadline().unwrap();
            near(end, 1.2 + 10.0 / 60.0 + 0.03, 1e-9);
            c.tick(end, &pc);
            assert_eq!(c.deadline(), None);
            assert!((c.place().cursor - exact(&c)).length() < 1e-9);
        }
    }

    #[test]
    fn a_faster_pointer_does_not_draw_ahead_while_aiming() {
        let (mut c, pc) = connected(Mode::Trackpad);
        c.set(Options { speed: 3.0, ..Default::default() }, &pc, 0.5);
        c.down(1, MIDDLE, 1.0, &pc);
        for i in 1..=10 {
            c.moved(&[(1, p(400.0 + 1.5 * i as f64, 200.0))], 1.0 + i as f64 / 60.0, &pc);
            assert_eq!(c.lead, P::default(), "90 dp a second is still aiming");
        }
    }

    #[test]
    fn drawing_stops_at_the_edges() {
        for (dx, dy) in [(-30.0, -20.0), (30.0, -20.0), (-30.0, 20.0), (30.0, 20.0)] {
            for zoom in [1.0, 4.0] {
                for bottom in [400.0, 180.0] {
                    let (mut c, pc) = connected(Mode::Trackpad);
                    c.viewport.zoom(zoom, c.cursor);
                    c.layout(p(800.0, 400.0), (0.0, bottom));
                    c.down(1, MIDDLE, 1.0, &pc);
                    for i in 1..=200 {
                        c.moved(&[(1, MIDDLE - p(-dx, -dy) * i as f64)], 1.0 + i as f64 / 60.0, &pc);
                        assert!(c.lead != P::default());
                        let at = c.place();
                        let tip = p(at.cursor.x + 4.0 * at.scale, at.cursor.y + 2.0 * at.scale);
                        let size = c.viewport.screen * at.scale;
                        assert!(tip.x >= at.video.x - 1e-6 && tip.x <= at.video.x + size.x + 1e-6, "{tip:?} outside");
                        assert!(tip.y >= at.video.y - 1e-6 && tip.y <= at.video.y + size.y + 1e-6, "{tip:?} outside");
                        assert!((-1e-6..=800.0 + 1e-6).contains(&tip.x), "{tip:?}");
                        assert!(tip.y >= -1e-6 && tip.y <= bottom + 1e-6, "{tip:?} is under the keyboard");
                    }
                    let corner = |d: f64| if d < 0.0 { 0 } else { 65535 };
                    assert_eq!(pc.get(|s| s.at), Some((corner(dx), corner(dy))));
                }
            }
        }
    }

    #[test]
    fn the_keyboard_pushes_the_picture_up_and_lets_it_down() {
        let (mut c, _pc) = connected(Mode::Trackpad);
        let before = c.place();
        c.cursor = Cursor::new(0.5, 0.95);
        c.layout(p(800.0, 400.0), (0.0, 150.0));
        assert!(c.viewport.point(c.cursor).y <= 150.0);
        assert_eq!(c.place().scale, before.scale, "nothing jumps in size");
        // Sideways with a tall keyboard some of the picture stays in sight.
        c.layout(p(800.0, 400.0), (0.0, 20.0));
        near(c.viewport.point(c.cursor).y, 60.0, 21.0);
        c.layout(p(800.0, 400.0), (0.0, 400.0));
        assert_eq!(c.place().video, before.video);
    }

    // Everything at once

    struct Dice(u64);

    impl Dice {
        fn next(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as usize % n
        }
        fn upto(&mut self, high: f64) -> f64 {
            self.next(100_001) as f64 / 100_000.0 * high
        }
        fn pick<T: Copy>(&mut self, of: &[T]) -> T {
            of[self.next(of.len())]
        }
    }

    /// What a real PC reports: whole pixels.
    fn pixels(at: (u16, u16)) -> (u16, u16) {
        let round = |v: u16, last: f64| ((v as f64 / 65535.0 * last).round() / last * 65535.0).round() as u16;
        (round(at.0, 1599.0), round(at.1, 899.0))
    }

    /// Calls `tick` the way Kotlin does and proves that it comes to rest.
    fn settle(c: &mut Control, pc: &Fake, now: f64) {
        let mut calls = 0;
        while let Some(d) = c.deadline().filter(|d| *d <= now) {
            assert!(d.is_finite());
            c.tick(now, pc);
            calls += 1;
            assert!(calls <= 3, "tick would be called for ever: {d} at {now}");
        }
        // Kotlin's timer may be up to a millisecond early. One call has to be enough then as well.
        if let Some(d) = c.deadline() {
            if d - now < 0.001 {
                c.tick(now, pc);
                assert!(c.deadline().is_none_or(|d| d > now + 0.0009));
            }
        }
    }

    #[test]
    fn random_touches_never_leave_a_button_held_or_tick_for_ever() {
        let (mut drags, mut clicks, mut adopted, mut coasted) = (0, 0, 0, 0);
        for seed in 1..=6000 {
            let mut d = Dice(seed * 0x9E37_79B9_7F4A_7C15);
            let (mut c, pc) = connected(d.pick(&[Mode::Trackpad, Mode::Touch]));
            let mut ms = 1000 + d.next(1000);
            let mut fingers: Vec<(i32, P)> = Vec::new();
            for _ in 0..60 {
                let before = ms as f64 / 1000.0;
                ms += d.pick(&[0, 1, 4, 8, 8, 16, 30, 50, 100, 170, 400]);
                // Kotlin's timer would have fired in between.
                if let Some(at) = c.deadline().filter(|at| *at < ms as f64 / 1000.0) {
                    settle(&mut c, &pc, (at.max(before) * 1000.0).floor() / 1000.0);
                    settle(&mut c, &pc, (at.max(before) * 1000.0).ceil() / 1000.0);
                }
                let now = ms as f64 / 1000.0;
                let near_last = fingers.first().map_or(MIDDLE, |f| f.1);
                match d.next(24) {
                    0..=6 if fingers.len() < 4 => {
                        let id = (0..4).find(|i| fingers.iter().all(|f| f.0 != *i)).unwrap();
                        let at = if d.next(3) > 0 { near_last } else { p(d.upto(800.0), d.upto(400.0)) };
                        fingers.push((id, at));
                        c.down(id, at, now, &pc);
                    }
                    0..=13 if !fingers.is_empty() => {
                        let step = d.pick(&[0.0, 1.0, 5.0, 40.0, 2000.0]);
                        for f in &mut fingers {
                            f.1 = f.1 - p(d.upto(step) - step / 2.0, d.upto(step) - step / 2.0);
                        }
                        c.moved(&fingers, now, &pc);
                    }
                    14..=17 if !fingers.is_empty() => {
                        let (id, at) = fingers.remove(d.next(fingers.len()));
                        c.up(id, at, now, &pc);
                    }
                    18 => {
                        if d.next(2) == 0 {
                            c.cancel(&pc, now);
                        } else {
                            c.let_go(&pc, now);
                            assert!(pc.free());
                        }
                        // Fingers may stay on the glass, unknown to the program.
                        if d.next(2) == 0 {
                            fingers.clear();
                        }
                    }
                    19 | 20 => {
                        let at = pc.get(|s| s.at).unwrap_or((32768, 32768));
                        let at = if d.next(3) == 0 { (d.next(65536) as u16, d.next(65536) as u16) } else { pixels(at) };
                        let was = c.cursor;
                        c.host(View { settled: d.next(4) > 0, ..view(Status::Connected, Some(state(at.0, at.1))) }, &pc, now);
                        if was != c.cursor {
                            adopted += 1;
                            assert_eq!((c.engine.touching(), c.cursor.wire()), (0, at));
                        }
                    }
                    21 => match d.next(4) {
                        0 => {
                            let mode = d.pick(&[Mode::Trackpad, Mode::Touch]);
                            c.set(Options { mode, speed: d.pick(&[0.5, 1.0, 3.0]), natural_scroll: d.next(2) == 0 }, &pc, now);
                        }
                        1 => c.layout(p(800.0, 400.0), (0.0, d.pick(&[400.0, 150.0, 10.0]))),
                        2 => c.modifier(d.next(5), now, &pc),
                        _ => {
                            pc.lose();
                            c.host(view(Status::Reconnecting, Some(state(5, 5))), &pc, now);
                            c.host(view(Status::Connected, d.pick(&[None, Some(state(9, 9))])), &pc, now);
                            pc.get(|s| s.lost = false);
                            // A drag that begins without a connection never reaches the PC.
                            assert!(c.held.is_empty());
                        }
                    },
                    22 if fingers.is_empty() => {
                        flick(&mut c, &pc, now);
                        ms += 100;
                    }
                    _ => {
                        coasted += c.momentum.active() as usize;
                        c.animate(now, &pc);
                    }
                }
                settle(&mut c, &pc, ms as f64 / 1000.0);
                drags += (c.flags() & DRAGGING != 0) as usize;

                let at = c.place();
                assert!([at.video.x, at.video.y, at.scale, at.cursor.x, at.cursor.y].iter().all(|v| v.is_finite() && v.abs() < 1e5), "{at:?}");
                assert!((0.0..=1.0).contains(&c.cursor.x) && (0.0..=1.0).contains(&c.cursor.y));
                let buttons = pc.get(|s| s.buttons.len());
                assert!(buttons == 0 || c.engine.touching() > 0, "held with no finger down");
                assert_eq!(buttons, c.held.iter().filter(|h| h.0 == EV_BUTTON_DOWN).count());
                if c.sent.is_some() {
                    assert_eq!(pc.get(|s| s.at), Some(c.cursor.wire()), "the phone shows another place than it said");
                }
            }
            for (id, at) in fingers {
                ms += 20;
                c.up(id, at, ms as f64 / 1000.0, &pc);
            }
            assert!(pc.get(|s| s.buttons.is_empty()), "held after the last finger left, seed {seed}");
            settle(&mut c, &pc, ms as f64 / 1000.0 + 1.0);
            assert_eq!(c.deadline(), None);
            clicks += pc.get(|s| s.pressed);
        }
        // The dice must have tried what this is about.
        assert!(drags > 300 && clicks > 5000 && adopted > 500 && coasted > 500, "{drags} {clicks} {adopted} {coasted}");
    }

    #[test]
    fn a_moving_finger_allocates_nothing() {
        for mode in [Mode::Trackpad, Mode::Touch] {
            let (mut c, pc) = connected(mode);
            let count = |c: &mut Control, touches: usize, from: f64| {
                let before = ALLOCATED.get();
                let mut t = from;
                for i in 0..5000 {
                    t += 0.001;
                    let (x, y) = (400.0 + (i as f64 * 0.05).sin() * 300.0, 200.0 + (i as f64 * 0.03).cos() * 150.0);
                    c.moved(&[(1, p(x, y)), (2, p(x + 90.0, y))][..touches], t, &pc);
                    std::hint::black_box((c.place(), c.flags(), c.deadline()));
                }
                ALLOCATED.get() - before
            };
            // The first touch of a session counts too.
            c.down(1, MIDDLE, 1.0, &pc);
            assert_eq!(count(&mut c, 1, 1.0), 0, "one finger");
            c.cancel(&pc, 7.0);
            c.down(1, MIDDLE, 8.0, &pc);
            c.down(2, p(490.0, 200.0), 8.0, &pc);
            assert_eq!(count(&mut c, 2, 8.0), 0, "two fingers");
            assert!(pc.get(|s| s.wheel != (0, 0)));
            c.cancel(&pc, 14.0);
            tap(&mut c, &pc, MIDDLE, 15.0);
            c.down(1, MIDDLE, 15.1, &pc);
            assert_eq!(count(&mut c, 1, 15.1), 0, "a drag that begins with a movement");
            assert_eq!(pc.get(|s| s.buttons.len()), 1);
        }
    }

    // Keyboard

    /// What the keyboard shows after each step must be on the PC, with this many backspaces.
    fn types(steps: &[(&str, &str)], backspaces: usize) {
        let (mut c, pc) = connected(Mode::Trackpad);
        let (mut done, mut open) = (String::new(), String::new());
        for (how, text) in steps {
            match *how {
                "compose" => {
                    c.compose(text, &pc);
                    open = text.to_string();
                }
                "commit" => {
                    c.commit(text, &pc);
                    done += text;
                    open.clear();
                }
                "finish" => {
                    c.finish_composing();
                    done += &std::mem::take(&mut open);
                }
                "erase" => {
                    c.erase(text.chars().count(), &pc);
                    assert!(done.ends_with(text), "the test itself is wrong");
                    done.truncate(done.len() - text.len());
                }
                _ => panic!("{how}"),
            }
            assert_eq!(pc.text(), format!("{done}{open}"), "after {how} {text:?}");
        }
        assert_eq!(pc.get(|s| s.backspaces), backspaces, "{steps:?}");
    }

    #[test]
    fn gboard_types_words() {
        types(
            &[
                ("compose", "h"), ("compose", "he"), ("compose", "hel"), ("compose", "hell"), ("compose", "hello"),
                ("commit", "hello"), ("commit", " "),
                // Autocorrect with the space bar.
                ("compose", "t"), ("compose", "te"), ("compose", "teh"), ("commit", "the "),
                // The backspace key undoes the correction.
                ("erase", "the "), ("commit", "teh"), ("commit", " "),
                // A backspace within a word.
                ("compose", "wo"), ("compose", "wor"), ("compose", "wo"), ("compose", "w"), ("compose", ""),
                ("commit", ""),
            ],
            2 + 4 + 3,
        );
    }

    #[test]
    fn samsung_and_swiftkey_finish_words_differently() {
        types(
            &[
                ("compose", "good"), ("finish", ""), ("commit", " "),
                // A whole word by swiping, then another suggestion for it.
                ("compose", "morning"), ("compose", "mourning"), ("commit", "morning "),
                // The space moves behind the comma.
                ("erase", " "), ("commit", ", "),
                ("compose", "i"), ("commit", "I "), ("compose", "dont"), ("commit", "don't "),
            ],
            // "rning", then "urning", then " ", "i" and "t".
            5 + 6 + 1 + 1 + 1,
        );
    }

    #[test]
    fn voice_input_rewrites_its_sentence() {
        types(
            &[
                ("compose", "hello"), ("compose", "hello how"), ("compose", "hello how are"),
                ("compose", "Hello, how are you"), ("commit", "Hello, how are you?"), ("commit", "\n"),
            ],
            13,
        );
        // A long dictation that is corrected at the very start.
        let long = "all work and no play makes jack a dull boy ".repeat(12);
        let fixed = format!("A{}", &long[1..]);
        types(&[("compose", &long), ("commit", &fixed)], long.len());
    }

    #[test]
    fn accents_and_asian_scripts() {
        types(&[("compose", "caf"), ("compose", "cafe"), ("compose", "café"), ("commit", "café ")], 1);
        // Decomposed: the accent is a character of its own.
        types(&[("compose", "e"), ("compose", "e\u{301}"), ("commit", "e\u{301}t")], 0);
        // Vietnamese.
        types(&[("compose", "v"), ("compose", "vi"), ("compose", "vie"), ("compose", "viê"), ("compose", "việ"), ("commit", "việt")], 2);
        // Japanese, from kana to kanji and to another suggestion.
        types(
            &[
                ("compose", "k"), ("compose", "か"), ("compose", "かn"), ("compose", "かん"), ("compose", "かんj"),
                ("compose", "かんじ"), ("compose", "感じ"), ("commit", "漢字"), ("commit", "。"),
            ],
            1 + 1 + 1 + 3 + 2,
        );
        // Chinese, one part of the sentence at a time.
        types(&[("compose", "nihao"), ("compose", "你hao"), ("commit", "你好")], 5 + 3);
        // Korean syllables grow, and the last consonant can move on to the next one.
        types(
            &[("compose", "ㅎ"), ("compose", "하"), ("compose", "한"), ("compose", "하"), ("commit", "하"), ("compose", "나"), ("finish", "")],
            3,
        );
    }

    #[test]
    fn emoji_arrive_whole() {
        let family = "👨\u{200D}👩\u{200D}👧";
        types(
            &[
                ("commit", "😀"), ("commit", "👍🏽"), ("commit", "🇩🇪"), ("commit", family), ("commit", "❤\u{FE0F}"),
                // Windows takes a combined emoji apart one code point at a time.
                ("erase", "❤\u{FE0F}"), ("erase", family), ("erase", "🇩🇪"),
                // A word that becomes an emoji, and another skin colour.
                ("compose", "smile"), ("compose", "😄"), ("compose", "👍"), ("commit", "👍🏿"),
            ],
            2 + 5 + 2 + 5 + 1,
        );
    }

    #[test]
    fn a_long_paste_arrives_in_order() {
        let paste: String = (0..500).map(|i| ['a', 'é', '😀', '字', ' '][i % 5]).collect();
        let (mut c, pc) = connected(Mode::Trackpad);
        c.commit(&paste, &pc);
        assert_eq!(pc.text(), paste);
        assert_eq!(pc.get(|s| s.messages), 1);
        types(&[("commit", &paste), ("commit", &"x".repeat(71)), ("erase", &"x".repeat(71)), ("erase", &paste)], 571);
    }

    #[test]
    fn line_breaks_and_tabs_are_keys() {
        let (mut c, pc) = connected(Mode::Trackpad);
        c.commit("a\tb\r\nc\n\r\n", &pc);
        assert_eq!(pc.text(), "a\tb\nc\n\n");
        types(&[("compose", "one\ntwo"), ("compose", "one two"), ("commit", "one\ttwo\n")], 4 + 4);
    }

    fn shortcuts(pc: &Fake) -> Vec<(u16, u16)> {
        pc.get(|s| s.shortcuts.iter().map(|(held, key)| (held[0], *key)).collect())
    }

    const CTRL: u16 = 0xA2;

    #[test]
    fn a_shortcut_is_sent_once() {
        // The keyboard composes the letter and confirms it later, or commits it right away.
        let ways: [&[(bool, &str)]; 4] =
            [&[(true, "c")], &[(false, "c"), (true, "c")], &[(false, "c"), (false, "c"), (true, "c ")], &[(false, "C"), (true, "C")]];
        for steps in ways {
            let (mut c, pc) = connected(Mode::Trackpad);
            c.modifier(0, 1.0, &pc);
            assert_eq!(c.flags() >> 8, 1);
            for (last, text) in steps {
                if *last { c.commit(text, &pc) } else { c.compose(text, &pc) }
            }
            assert_eq!(shortcuts(&pc), [(CTRL, 0x43)]);
            assert_eq!((c.flags() >> 8, pc.free()), (0, true));
            assert_eq!(pc.text().trim(), "");
        }
    }

    #[test]
    fn shortcuts_in_the_middle_of_a_word() {
        let (mut c, pc) = connected(Mode::Trackpad);
        c.compose("teh", &pc);
        c.modifier(0, 1.0, &pc);
        c.compose("teha", &pc);
        assert_eq!((shortcuts(&pc), pc.text()), (vec![(CTRL, 0x41)], "teh".into()));
        // Ctrl+A selected everything, and the backspace key has to work the first time.
        c.compose("teh", &pc);
        assert_eq!(pc.get(|s| s.backspaces), 1);

        // Autocorrect together with Ctrl+Space: no Ctrl+Backspace, no Ctrl+H.
        let (mut c, pc) = connected(Mode::Trackpad);
        c.compose("teh", &pc);
        c.modifier(0, 1.0, &pc);
        c.commit("the ", &pc);
        assert_eq!((shortcuts(&pc), pc.text()), (vec![(CTRL, 0x20)], "teh".into()));

        // The keyboard takes the letters of shortcuts for a word and corrects it.
        let (mut c, pc) = connected(Mode::Trackpad);
        c.commit("x", &pc);
        c.modifier(0, 1.0, &pc);
        c.compose("c", &pc);
        c.modifier(0, 2.0, &pc);
        c.compose("cv", &pc);
        c.commit("CV ", &pc);
        assert_eq!((shortcuts(&pc), pc.text(), pc.get(|s| s.backspaces)), (vec![(CTRL, 0x43), (CTRL, 0x56)], "x ".into(), 0));

        // Locked: each letter is a shortcut of its own.
        let (mut c, pc) = connected(Mode::Trackpad);
        c.modifier(0, 1.0, &pc);
        c.modifier(0, 1.1, &pc);
        for text in ["z", "zz", "zzy"] {
            c.compose(text, &pc);
        }
        assert_eq!((shortcuts(&pc), c.flags() >> 8), (vec![(CTRL, 0x5A), (CTRL, 0x5A), (CTRL, 0x59)], 2));
    }

    #[test]
    fn shift_makes_one_letter_large() {
        let (mut c, pc) = connected(Mode::Trackpad);
        c.modifier(2, 1.0, &pc);
        for text in ["h", "he", "hel"] {
            c.compose(text, &pc);
        }
        c.commit("hel ", &pc);
        assert_eq!((pc.text(), pc.free()), ("Hel ".into(), true));
        c.modifier(2, 2.0, &pc);
        c.modifier(2, 2.1, &pc);
        c.commit("wörld ß", &pc);
        assert_eq!(pc.text(), "Hel WÖRLD ß");
    }

    #[test]
    fn corrections_do_not_hit_what_the_caret_has_left() {
        type Leave = fn(&mut Control, &Fake);
        let ways: [Leave; 3] = [
            |c, pc| tap(c, pc, MIDDLE, 5.0),
            |c, pc| {
                c.key(0x25, true, pc);
                c.key(0x25, false, pc);
            },
            |c, pc| {
                // The keyboard goes on with its word after a lost connection.
                pc.lose();
                c.host(view(Status::Reconnecting, None), pc, 5.0);
                c.compose("tehx", pc);
                c.compose("teh", pc);
                pc.get(|s| s.lost = false);
                c.host(view(Status::Connected, None), pc, 6.0);
            },
        ];
        for leave in ways {
            let (mut c, pc) = connected(Mode::Trackpad);
            c.compose("teh", &pc);
            leave(&mut c, &pc);
            pc.get(|s| s.text = "elsewhere".into());
            c.commit("the ", &pc);
            assert_eq!((pc.text(), pc.get(|s| s.backspaces)), ("elsewhere ".into(), 0));

            let (mut c, pc) = connected(Mode::Trackpad);
            c.compose("teh", &pc);
            leave(&mut c, &pc);
            pc.get(|s| s.text = "elsewhere".into());
            // More of the word, which can be corrected, and then the backspace key.
            c.compose("tehab", &pc);
            c.compose("tehac", &pc);
            assert_eq!(pc.text(), "elsewhereac");
            for text in ["teha", "teh", "te"] {
                c.compose(text, &pc);
            }
            assert_eq!(pc.text(), "elsewher");
            // Deleting the whole word at once is one key as well.
            c.compose("", &pc);
            assert_eq!(pc.text(), "elsewhe");
        }
    }

    #[test]
    fn random_typing_ends_with_the_same_text() {
        const PARTS: [&str; 16] =
            ["a", "b", "the", " ", "é", "e\u{301}", "ß", "か", "漢字", "😀", "👍🏽", "👨\u{200D}👩\u{200D}👧", "🇩🇪", "\n", "\t", "'"];
        for seed in 1..=3000 {
            let mut d = Dice(seed * 0x9E37_79B9_7F4A_7C15);
            let (mut c, pc) = connected(Mode::Trackpad);
            let (mut done, mut open) = (String::new(), String::new());
            for _ in 0..40 {
                // Keep some of the word, and go on differently.
                let keep = if d.next(3) == 0 { d.next(open.chars().count() + 1) } else { usize::MAX };
                let mut new: String = open.chars().take(keep).collect();
                for _ in 0..d.next(4) {
                    new += PARTS[d.next(PARTS.len())];
                }
                let before = pc.get(|s| s.backspaces);
                let same = open.chars().zip(new.chars()).take_while(|(a, b)| a == b).count();
                let least = open.chars().count() - same;
                match d.next(6) {
                    0..=3 => {
                        c.compose(&new, &pc);
                        open = new;
                        assert_eq!(pc.get(|s| s.backspaces) - before, least);
                    }
                    4 => {
                        c.commit(&new, &pc);
                        done += &new;
                        open.clear();
                        assert_eq!(pc.get(|s| s.backspaces) - before, least);
                    }
                    _ => {
                        c.finish_composing();
                        done += &std::mem::take(&mut open);
                        let n = d.next(4).min(done.chars().count());
                        c.erase(n, &pc);
                        (0..n).for_each(|_| _ = done.pop());
                    }
                }
                assert_eq!(pc.text(), format!("{done}{open}"), "seed {seed}");
            }
            assert!(pc.free());
        }
    }
}
