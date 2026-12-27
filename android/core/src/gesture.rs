//! Raw touches in, actions out. The same rules as ios/App/UI/PointerMath.swift, so both apps feel
//! alike. No clocks and no side effects. Lengths are in dp, times in seconds.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct P {
    pub x: f64,
    pub y: f64,
}

pub fn p(x: f64, y: f64) -> P {
    P { x, y }
}

impl std::ops::Sub for P {
    type Output = P;
    fn sub(self, o: P) -> P {
        p(self.x - o.x, self.y - o.y)
    }
}

impl std::ops::Mul<f64> for P {
    type Output = P;
    fn mul(self, k: f64) -> P {
        p(self.x * k, self.y * k)
    }
}

impl P {
    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }
    fn middle(self, o: P) -> P {
        p((self.x + o.x) / 2.0, (self.y + o.y) / 2.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// The whole screen is a trackpad; the finger does not have to be on the cursor.
    #[default]
    Trackpad,
    /// The cursor goes where the finger is.
    Touch,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// A finger landed: stop any scroll that is still coasting.
    StopMomentum,
    /// Remember the cursor position, so a slightly shaky tap can go back to it.
    Mark,
    Restore,
    /// Trackpad mode: finger travel.
    Move(P),
    /// Touch mode: put the cursor under this point.
    MoveTo { at: P, follow: bool },
    /// 0 left, 1 right.
    Click(u16),
    DragBegan,
    DragEnded,
    Scroll(P),
    /// With the speed at which the fingers left.
    ScrollEnded(P),
    Pinch(f64),
}

/// Speed from the samples of the last moments.
#[derive(Debug)]
pub struct Tracker(Vec<(f64, P)>);

impl Default for Tracker {
    fn default() -> Self {
        Self(Vec::with_capacity(Self::MOST))
    }
}

impl Tracker {
    /// Room for 0.1 s of the quickest touchscreens. It never grows, so adding allocates nothing.
    const MOST: usize = 128;

    pub fn reset(&mut self) {
        self.0.clear();
    }

    pub fn add(&mut self, at: P, time: f64) {
        self.0.retain(|s| time - s.0 <= 0.1);
        if self.0.len() == Self::MOST {
            self.0.remove(0);
        }
        self.0.push((time, at));
    }

    /// dp per second over the last `window` seconds, or over the last step if that took longer.
    pub fn speed(&self, window: f64) -> P {
        let [.., before, (end, last)] = self.0[..] else { return P::default() };
        let (start, first) = self.0.iter().find(|s| end - s.0 <= window && s.0 < end).copied().unwrap_or(before);
        if end - start < 0.003 {
            return P::default();
        }
        (last - first) * (1.0 / (end - start))
    }

    /// Zero when the finger rested before it was lifted.
    fn at_release(&self, time: f64) -> P {
        match (self.0.first(), self.0.last()) {
            (Some(a), Some(b)) if b.0 - a.0 > 0.01 && time - b.0 < 0.05 => (b.1 - a.1) * (1.0 / (b.0 - a.0)),
            _ => P::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Two {
    Undecided,
    Scroll,
    Pinch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    One,
    Two(Two),
    Ignore,
}

#[derive(Clone, Copy, Debug)]
struct Finger {
    id: i32,
    start: P,
    began: f64,
    last: P,
}

const TAP_SLOP: f64 = 7.0;
const TAP_TIME: f64 = 0.28;
const TWO_FINGER_TAP_TIME: f64 = 0.40;
/// A touch this soon after a tap, near the same spot, belongs to that tap.
const DOUBLE_TAP_GAP: f64 = 0.25;
const DOUBLE_TAP_DISTANCE: f64 = 45.0;
const DRAG_HOLD: f64 = 0.18;
const TWO_THRESHOLD: f64 = 8.0;
/// Enough for an obvious scroll once these fingers can no longer be a two-finger tap.
const SCROLL_THRESHOLD: f64 = 4.0;

#[derive(Default)]
pub struct Engine {
    pub mode: Mode,
    fingers: Vec<Finger>,
    phase: Phase,
    first: i32,
    second: i32,
    travelled: bool,
    may_tap: bool,
    follows_tap: bool,
    dragging: bool,
    last_tap: Option<(f64, P)>,
    starts: (P, P),
    centre: P,
    spread: f64,
    /// The finger that moves the cursor, or the middle of the two that scroll.
    tracker: Tracker,
}

impl Engine {
    fn finger(&self, id: i32) -> Option<Finger> {
        self.fingers.iter().find(|f| f.id == id).copied()
    }

    pub fn touching(&self) -> usize {
        self.fingers.len()
    }

    /// How quick the finger that moves the cursor is, in dp per second.
    pub fn speed(&self) -> P {
        self.tracker.speed(0.03)
    }

    /// When `tick` must be called: a second tap that is held turns into a drag.
    pub fn deadline(&self) -> Option<f64> {
        let waits = self.phase == Phase::One && self.follows_tap && !self.dragging;
        self.finger(self.first).filter(|_| waits).map(|f| f.began + DRAG_HOLD)
    }

    /// `stopping`: a scroll was still coasting, so this touch only stops it.
    pub fn down(&mut self, id: i32, at: P, time: f64, stopping: bool, out: &mut Vec<Action>) {
        // The end of an earlier touch got lost.
        if self.finger(id).is_some() {
            self.cancel(out);
        }
        self.fingers.push(Finger { id, start: at, began: time, last: at });
        match self.phase {
            Phase::Idle => {
                self.phase = Phase::One;
                self.first = id;
                self.travelled = false;
                self.dragging = false;
                self.may_tap = !stopping;
                self.follows_tap =
                    !stopping && self.last_tap.is_some_and(|(t, q)| time - t < DOUBLE_TAP_GAP && (q - at).length() < DOUBLE_TAP_DISTANCE);
                self.tracker.reset();
                self.tracker.add(at, time);
                out.push(Action::StopMomentum);
                // The second tap of a double tap must hit the same pixel as the first.
                if self.mode == Mode::Touch && !self.follows_tap {
                    out.push(Action::MoveTo { at, follow: false });
                }
                out.push(Action::Mark);
            }
            Phase::One => {
                // Extra fingers must not disturb a drag.
                let Some(f) = self.finger(self.first).filter(|_| !self.dragging) else { return };
                self.phase = Phase::Two(Two::Undecided);
                self.second = id;
                self.follows_tap = false;
                self.may_tap &= !self.travelled;
                self.starts = (f.last, at);
                self.tracker.reset();
            }
            Phase::Two(kind) => {
                if kind == Two::Scroll {
                    out.push(Action::ScrollEnded(P::default()));
                }
                self.phase = Phase::Ignore;
            }
            Phase::Ignore => {}
        }
    }

    /// Pass all fingers of one event together.
    pub fn moved(&mut self, touches: &[(i32, P)], time: f64, out: &mut Vec<Action>) {
        let old = self.finger(self.first);
        for (id, at) in touches {
            if let Some(f) = self.fingers.iter_mut().find(|f| f.id == *id) {
                f.last = *at;
            }
        }
        match (self.phase, old, self.finger(self.first)) {
            (Phase::One, Some(old), Some(now)) => {
                self.tracker.add(now.last, time);
                if old.last != now.last {
                    self.moved_one(old, now, out);
                }
            }
            (Phase::Two(kind), ..) => self.moved_two(kind, time, out),
            _ => {}
        }
    }

    fn moved_one(&mut self, old: Finger, now: Finger, out: &mut Vec<Action>) {
        self.travelled |= (now.last - now.start).length() > TAP_SLOP;
        // Between the second tap and the start of the drag the cursor stays put, so that the drag
        // picks up exactly what the first tap clicked.
        let mut from = old.last;
        if self.follows_tap && !self.dragging {
            if !self.travelled {
                return;
            }
            self.dragging = true;
            from = now.start;
            out.push(Action::DragBegan);
        }
        out.push(match self.mode {
            Mode::Trackpad => Action::Move(now.last - from),
            // At once, like the trackpad: a tap goes back to where it started. The picture must not
            // pan yet, though, or the target would slip away from under a shaky tap.
            Mode::Touch => Action::MoveTo { at: now.last, follow: self.travelled || self.dragging },
        });
    }

    fn moved_two(&mut self, kind: Two, time: f64, out: &mut Vec<Action>) {
        let (Some(a), Some(b)) = (self.finger(self.first), self.finger(self.second)) else { return };
        let mut kind = kind;
        if kind == Two::Undecided {
            let travel = (a.last.middle(b.last) - self.starts.0.middle(self.starts.1)).length();
            let apart = (self.starts.0 - self.starts.1).length();
            let spread = ((a.last - b.last).length() - apart).abs();
            let may_tap = self.may_tap && time - a.began.min(b.began) <= TWO_FINGER_TAP_TIME;
            kind = if !may_tap && travel >= SCROLL_THRESHOLD && spread * 2.0 <= travel {
                Two::Scroll
            } else if travel.max(spread) < TWO_THRESHOLD {
                return;
            } else if spread > travel * 1.2 {
                Two::Pinch
            } else {
                Two::Scroll
            };
            self.phase = Phase::Two(kind);
            self.centre = self.starts.0.middle(self.starts.1);
            self.spread = apart.max(1.0);
        }
        if kind == Two::Scroll {
            let c = a.last.middle(b.last);
            self.tracker.add(c, time);
            out.push(Action::Scroll(c - self.centre));
            self.centre = c;
        } else {
            let s = (a.last - b.last).length().max(1.0);
            out.push(Action::Pinch(s / self.spread));
            self.spread = s;
        }
    }

    pub fn up(&mut self, id: i32, at: P, time: f64, out: &mut Vec<Action>) {
        let Some(f) = self.finger(id) else { return };
        self.fingers.retain(|f| f.id != id);
        match self.phase {
            Phase::One if id == self.first => {
                if self.dragging {
                    self.dragging = false;
                    self.last_tap = None;
                    out.push(Action::DragEnded);
                } else if self.may_tap && !self.travelled && (at - f.start).length() <= TAP_SLOP && time - f.began <= TAP_TIME {
                    self.last_tap = Some((time, f.start));
                    out.extend([Action::Restore, Action::Click(0)]);
                }
                self.phase = Phase::Ignore;
            }
            Phase::Two(kind) if id == self.first || id == self.second => {
                let other = self.finger(if id == self.first { self.second } else { self.first });
                let start = other.map_or(f.began, |o| o.began.min(f.began));
                if kind == Two::Scroll {
                    out.push(Action::ScrollEnded(self.tracker.at_release(time)));
                } else if kind == Two::Undecided && self.may_tap && time - start <= TWO_FINGER_TAP_TIME {
                    out.extend([Action::Restore, Action::Click(1)]);
                }
                self.last_tap = None;
                self.phase = Phase::Ignore;
            }
            _ => {}
        }
        if self.fingers.is_empty() {
            self.phase = Phase::Idle;
        }
    }

    /// The system took the touches away, or the session ended. Never leaves a button held.
    pub fn cancel(&mut self, out: &mut Vec<Action>) {
        if self.dragging {
            out.push(Action::DragEnded);
        }
        if self.phase == Phase::Two(Two::Scroll) {
            out.push(Action::ScrollEnded(P::default()));
        }
        self.fingers.clear();
        self.phase = Phase::Idle;
        self.dragging = false;
        self.follows_tap = false;
        self.last_tap = None;
    }

    pub fn tick(&mut self, time: f64, out: &mut Vec<Action>) {
        if self.deadline().is_some_and(|d| time >= d - 0.001) {
            self.dragging = true;
            out.push(Action::DragBegan);
        }
    }
}

/// Slow movement is slightly slower than the finger for precision, quick swipes go further.
pub fn gain(speed: f64) -> f64 {
    0.9 + 1.9 * ((speed - 80.0).max(0.0) / 1400.0).min(1.0)
}

/// What is drawn now becomes visible one refresh later. Drawing the cursor where the finger will be
/// by then hides that delay. Only for drawing: the PC always gets the real position.
pub fn lead(speed: P, refresh: f64) -> P {
    // Up to 120 dp a second the user is aiming, and sees exactly what a tap will hit.
    let k = ((speed.length() - 120.0) / 240.0).clamp(0.0, 1.0);
    speed * (refresh.min(0.018) * k)
}

/// Finger travel to whole wheel units, 120 for one notch. Keeps the remainder.
#[derive(Default)]
pub struct Wheel(P);

impl Wheel {
    /// "Natural" moves the page with the finger. Returns horizontal and vertical units.
    pub fn add(&mut self, travel: P, natural: bool) -> Option<(i16, i16)> {
        let k = if natural { 3.0 } else { -3.0 };
        self.0 = p(self.0.x - travel.x * k, self.0.y + travel.y * k);
        // Smaller steps than this only cost packets.
        if self.0.x.abs() < 10.0 && self.0.y.abs() < 10.0 {
            return None;
        }
        let out = p(self.0.x.trunc(), self.0.y.trunc());
        self.0 = self.0 - out;
        Some((out.x as i16, out.y as i16))
    }

    pub fn reset(&mut self) {
        self.0 = P::default();
    }
}

/// Keeps a scroll coasting after the fingers left.
#[derive(Default)]
pub struct Momentum {
    velocity: P,
    at: f64,
}

impl Momentum {
    const TIME_CONSTANT: f64 = 0.325;

    pub fn active(&self) -> bool {
        self.velocity != P::default()
    }

    pub fn start(&mut self, velocity: P, time: f64) {
        let speed = velocity.length();
        self.at = time;
        self.velocity = if speed.is_finite() && speed > 150.0 { velocity * (6000.0 / speed).min(1.0) } else { P::default() };
    }

    pub fn stop(&mut self) {
        self.velocity = P::default();
    }

    /// How far it got since the last call.
    pub fn step(&mut self, time: f64) -> P {
        // The time of a picture can be just before that of the touch that started this.
        let decay = (-(time - self.at).max(0.0) / Self::TIME_CONSTANT).exp();
        self.at = self.at.max(time);
        let travel = self.velocity * (Self::TIME_CONSTANT * (1.0 - decay));
        self.velocity = self.velocity * decay;
        if self.velocity.length() < 40.0 {
            self.stop();
        }
        travel
    }
}

/// A place on the PC's screen, 0 to 1. Fractions of a pixel are kept, so slow movement is never lost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cursor {
    pub x: f64,
    pub y: f64,
}

impl Cursor {
    #[allow(clippy::manual_clamp)]
    pub fn new(x: f64, y: f64) -> Self {
        // Unlike `clamp`, this also turns "not a number" into a place on the screen.
        Self { x: x.max(0.0).min(1.0), y: y.max(0.0).min(1.0) }
    }
    pub fn from_wire(x: u16, y: u16) -> Self {
        Self::new(x as f64 / 65535.0, y as f64 / 65535.0)
    }
    pub fn wire(self) -> (u16, u16) {
        ((self.x * 65535.0).round() as u16, (self.y * 65535.0).round() as u16)
    }
}

/// Where the PC's picture sits on the phone: as large as fits, zoom 1 to 6, and panning that keeps
/// the cursor inside the part nothing covers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    size: P,
    /// Top and bottom of the part that is not covered, such as by the keyboard.
    clear: (f64, f64),
    /// In PC pixels.
    pub screen: P,
    zoom: f64,
    pub origin: P,
}

impl Default for Viewport {
    fn default() -> Self {
        Self { size: P::default(), clear: (0.0, 0.0), screen: P::default(), zoom: 1.0, origin: P::default() }
    }
}

impl Viewport {
    pub fn ready(&self) -> bool {
        self.size.x > 0.0 && self.size.y > 0.0 && self.screen.x > 0.0 && self.screen.y > 0.0
    }

    /// dp for one PC pixel.
    pub fn scale(&self) -> f64 {
        if !self.ready() {
            return 1.0;
        }
        (self.size.x / self.screen.x).min(self.size.y / self.screen.y) * self.zoom
    }

    fn last(&self) -> P {
        p((self.screen.x - 1.0).max(1.0), (self.screen.y - 1.0).max(1.0))
    }

    pub fn point(&self, c: Cursor) -> P {
        let (s, l) = (self.scale(), self.last());
        p(self.origin.x + c.x * l.x * s, self.origin.y + c.y * l.y * s)
    }

    pub fn cursor(&self, at: P) -> Cursor {
        let (s, l) = (self.scale(), self.last());
        Cursor::new((at.x - self.origin.x) / s / l.x, (at.y - self.origin.y) / s / l.y)
    }

    /// The nearest place on the phone that nothing covers.
    pub fn inside(&self, at: P) -> P {
        p(at.x.min(self.size.x).max(0.0), at.y.min(self.clear.1).max(self.clear.0))
    }

    /// Moved by a distance in PC pixels, stopping at the edges.
    pub fn shifted(&self, c: Cursor, by: P) -> Cursor {
        let l = self.last();
        if !(by.x.is_finite() && by.y.is_finite()) {
            return c;
        }
        Cursor::new(c.x + by.x / l.x, c.y + by.y / l.y)
    }

    pub fn set_layout(&mut self, size: P, clear: (f64, f64)) {
        self.size = size;
        self.clear = clear;
        self.clamp();
    }

    pub fn set_screen(&mut self, screen: P) {
        self.screen = screen;
        self.clamp();
    }

    /// The cursor stays where it is on the phone, as far as the edges allow.
    pub fn zoom(&mut self, factor: f64, keeping: Cursor) {
        if !self.ready() || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let before = self.point(keeping);
        self.zoom = (self.zoom * factor).clamp(1.0, 6.0);
        let after = self.point(keeping);
        self.origin = p(self.origin.x + before.x - after.x, self.origin.y + before.y - after.y);
        self.follow(keeping);
    }

    /// Pans just enough to keep the cursor away from the edges.
    pub fn follow(&mut self, c: Cursor) {
        if !self.ready() {
            return;
        }
        let at = self.point(c);
        let pan = |at: f64, low: f64, high: f64| {
            let margin = ((high - low) * 0.25).min(56.0);
            (low + margin - at).max(0.0) - (at - (high - margin)).max(0.0)
        };
        self.origin.x += pan(at.x, 0.0, self.size.x);
        self.origin.y += pan(at.y, self.clear.0, self.clear.1);
        self.clamp();
    }

    fn clamp(&mut self) {
        if !self.ready() {
            return;
        }
        // Centres what fits; otherwise allows panning without showing a gap.
        let fit = |value: f64, length: f64, low: f64, high: f64| {
            if length <= high - low {
                low + (high - low - length) / 2.0
            } else {
                value.max(high - length).min(low)
            }
        };
        let s = self.scale();
        self.origin.x = fit(self.origin.x, self.screen.x * s, 0.0, self.size.x);
        self.origin.y = fit(self.origin.y, self.screen.y * s, self.clear.0, self.clear.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    fn near(a: f64, b: f64, tolerance: f64) {
        assert!((a - b).abs() <= tolerance, "{a} is not {b}");
    }

    // Cursor and picture, from ios/Tests/PointerMathTests.swift

    const SCREEN: P = P { x: 1600.0, y: 900.0 };

    fn viewport() -> Viewport {
        let mut v = Viewport::default();
        v.set_layout(p(800.0, 400.0), (0.0, 400.0));
        v.set_screen(SCREEN);
        v
    }

    fn end(v: &Viewport) -> P {
        p(v.origin.x + v.screen.x * v.scale(), v.origin.y + v.screen.y * v.scale())
    }

    #[test]
    fn cursor_keeps_every_wire_value() {
        for v in 0..=u16::MAX {
            assert_eq!(Cursor::from_wire(v, u16::MAX - v).wire(), (v, u16::MAX - v));
        }
    }

    #[test]
    fn cursor_stops_at_the_edges() {
        let v = viewport();
        let c = v.shifted(Cursor::new(0.5, 0.5), p(99_999.0, -99_999.0));
        assert_eq!(c.wire(), (65535, 0));
        assert_eq!(v.shifted(c, p(f64::NAN, f64::INFINITY)), c);
        assert_eq!(Cursor::new(f64::NAN, f64::INFINITY), Cursor { x: 0.0, y: 1.0 });
    }

    #[test]
    fn slow_movement_is_not_rounded_away() {
        let v = viewport();
        let mut c = Cursor::new(0.0, 0.0);
        for _ in 0..100 {
            c = v.shifted(c, p(0.1, 0.05));
        }
        near(c.x * 1599.0, 10.0, 0.001);
        near(c.y * 899.0, 5.0, 0.001);
    }

    #[test]
    fn picture_is_fitted_and_centred() {
        assert!(!Viewport::default().ready());
        let v = viewport();
        let size = end(&v) - v.origin;
        near(size.y, 400.0, 0.01);
        near(size.x, 711.11, 0.01);
        near(v.origin.x + size.x / 2.0, 400.0, 0.01);
        near(v.origin.y + size.y / 2.0, 200.0, 0.01);
    }

    #[test]
    fn point_and_cursor_are_inverse() {
        let mut v = viewport();
        v.zoom(2.5, Cursor::new(0.3, 0.7));
        let c = Cursor::new(0.35, 0.66);
        let back = v.cursor(v.point(c));
        near(back.x, c.x, 1e-6);
        near(back.y, c.y, 1e-6);
        assert_eq!(v.cursor(p(-99_999.0, 99_999.0)), Cursor { x: 0.0, y: 1.0 });
    }

    #[test]
    fn zoom_is_limited() {
        let (mut v, c) = (viewport(), Cursor::new(0.5, 0.5));
        v.zoom(100.0, c);
        assert_eq!(v.zoom, 6.0);
        v.zoom(0.0001, c);
        assert_eq!(v.zoom, 1.0);
        let before = v;
        for useless in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            v.zoom(useless, c);
        }
        assert_eq!(v, before);
    }

    #[test]
    fn zoom_keeps_the_cursor_in_place() {
        let (mut v, c) = (viewport(), Cursor::new(0.5, 0.5));
        let before = v.point(c);
        v.zoom(2.0, c);
        assert!((v.point(c) - before).length() < 0.01);
    }

    #[test]
    fn corners_can_be_reached_without_a_gap() {
        for (x, y) in [(0.0, 0.0), (0.0, 1.0), (1.0, 0.0), (1.0, 1.0)] {
            let mut v = viewport();
            v.zoom(3.0, Cursor::new(0.5, 0.5));
            let corner = Cursor::new(x, y);
            v.follow(corner);
            let at = v.point(corner);
            assert!((-0.01..=800.01).contains(&at.x) && (-0.01..=400.01).contains(&at.y), "cursor at {at:?}");
            assert!(v.origin.x <= 0.01 && v.origin.y <= 0.01);
            assert!(end(&v).x >= 799.99 && end(&v).y >= 399.99);
        }
    }

    #[test]
    fn cursor_stays_above_the_keyboard() {
        let mut v = viewport();
        v.set_layout(p(800.0, 400.0), (0.0, 200.0));
        let bottom = Cursor::new(0.5, 1.0);
        v.follow(bottom);
        assert!(v.point(bottom).y <= 200.01);
        // Even if nothing is left, the numbers stay sound.
        v.set_layout(p(800.0, 400.0), (300.0, 100.0));
        v.follow(bottom);
        assert!(v.origin.x.is_finite() && v.origin.y.is_finite());
    }

    // Speed and scrolling

    #[test]
    fn gain_grows_with_speed_and_is_limited() {
        near(gain(0.0), 0.9, 1e-9);
        for v in 0..60 {
            assert!(gain(v as f64 * 50.0) <= gain(v as f64 * 50.0 + 50.0));
        }
        near(gain(3000.0), 2.8, 1e-9);
    }

    #[test]
    fn cursor_is_drawn_ahead_only_when_the_finger_is_quick() {
        let refresh = 1.0 / 60.0;
        assert_eq!(lead(p(60.0, 0.0), refresh), P::default(), "aiming");
        let all = lead(p(360.0, -480.0), refresh);
        near(all.x, 6.0, 1e-9);
        near(all.y, -8.0, 1e-9);
        near(lead(p(240.0, 0.0), refresh).x, 2.0, 1e-9);
        near(lead(p(1000.0, 0.0), 0.05).x, 18.0, 1e-9);
    }

    #[test]
    fn scroll_direction_and_remainder() {
        let mut w = Wheel::default();
        assert_eq!(w.add(p(0.0, 1.0), true), None, "too small to be worth a packet");
        // The finger pulls the page down, which is the wheel turning up.
        assert_eq!(w.add(p(0.0, 10.0), true), Some((0, 33)));
        w.reset();
        assert_eq!(w.add(p(0.0, 10.0), false), Some((0, -30)));
        w.reset();
        assert_eq!(w.add(p(10.0, 0.0), true), Some((-30, 0)));
        w.reset();
        let total: i32 = (0..100).filter_map(|_| w.add(p(0.0, 1.7), true)).map(|s| s.1 as i32).sum();
        assert!((500..=510).contains(&total), "nothing may be lost to rounding: {total}");
    }

    #[test]
    fn speed_at_release() {
        let mut t = Tracker::default();
        assert_eq!(t.at_release(0.0), P::default());
        for i in 0..3 {
            t.add(p(0.0, 10.0 * i as f64), 0.02 * i as f64);
        }
        near(t.at_release(0.05).y, 500.0, 0.001);
        assert_eq!(t.at_release(0.2), P::default(), "the finger rested before it was lifted");
    }

    #[test]
    fn speed_comes_from_the_last_moments() {
        let mut t = Tracker::default();
        assert_eq!(t.speed(0.03), P::default());
        t.add(p(0.0, 0.0), 0.0);
        assert_eq!(t.speed(0.03), P::default());
        // Slow at first, then 1000 dp a second, with times rounded to whole milliseconds.
        t.add(p(1.0, 0.0), 0.050);
        for i in 1..=12 {
            t.add(p(1.0 + i as f64 * 25.0 / 3.0, 0.0), 0.050 + (i as f64 * 25.0 / 3.0).round() / 1000.0);
        }
        near(t.speed(0.03).x, 1000.0, 40.0);

        // A busy phone reports rarely. The last step then says how quick the finger is.
        t.reset();
        t.add(p(0.0, 0.0), 1.0);
        t.add(p(0.0, 50.0), 1.05);
        near(t.speed(0.03).y, 1000.0, 1e-6);

        // Two reports in one millisecond, or a clock that goes back, must not give wild numbers.
        t.reset();
        t.add(p(0.0, 0.0), 2.0);
        t.add(p(5.0, 0.0), 2.0);
        assert_eq!(t.speed(0.03), P::default());
        t.add(p(9.0, 0.0), 1.9);
        assert_eq!(t.speed(0.03), P::default());
    }

    #[test]
    fn samples_have_a_limit() {
        let mut t = Tracker::default();
        let room = t.0.capacity();
        for i in 0..10_000 {
            t.add(p(i as f64, 0.0), i as f64 * 1e-6);
        }
        assert_eq!((t.0.len(), t.0.capacity()), (Tracker::MOST, room));
    }

    #[test]
    fn momentum_slows_down_and_ends() {
        let mut m = Momentum::default();
        m.start(p(100.0, 0.0), 0.0);
        assert!(!m.active(), "a slow release does not coast");
        m.start(p(0.0, f64::NAN), 0.0);
        assert!(!m.active());
        m.start(p(0.0, 1000.0), 0.0);
        let (mut travel, mut steps) = (0.0, 0);
        while m.active() && steps < 1000 {
            steps += 1;
            travel += m.step(steps as f64 / 60.0).y;
        }
        assert!(!m.active());
        near(travel, 312.0, 2.0);
        m.start(p(100_000.0, 0.0), 0.0);
        near(m.velocity.x, 6000.0, 0.001);
        m.stop();
        assert_eq!(m.step(1.0), P::default());
    }

    #[test]
    fn momentum_counts_no_time_twice() {
        let mut m = Momentum::default();
        m.start(p(0.0, 1000.0), 10.0);
        assert_eq!(m.step(9.99), P::default(), "the picture began just before the finger left");
        near(m.step(10.01).y, 9.85, 0.01);
    }

    // Raw touches in, actions out. No stray clicks, and no button left held.

    #[derive(Default)]
    struct Hand(Engine);

    impl Hand {
        fn new(mode: Mode) -> Self {
            Self(Engine { mode, ..Default::default() })
        }
        fn down(&mut self, id: i32, x: f64, y: f64, time: f64) -> Vec<Action> {
            let mut out = Vec::new();
            self.0.down(id, p(x, y), time, false, &mut out);
            out
        }
        fn moved(&mut self, touches: &[(i32, f64, f64)], time: f64) -> Vec<Action> {
            let touches: Vec<_> = touches.iter().map(|t| (t.0, p(t.1, t.2))).collect();
            let mut out = Vec::new();
            self.0.moved(&touches, time, &mut out);
            out
        }
        fn up(&mut self, id: i32, x: f64, y: f64, time: f64) -> Vec<Action> {
            let mut out = Vec::new();
            self.0.up(id, p(x, y), time, &mut out);
            out
        }
        fn cancel(&mut self) -> Vec<Action> {
            let mut out = Vec::new();
            self.0.cancel(&mut out);
            out
        }
        fn tick(&mut self, time: f64) -> Vec<Action> {
            let mut out = Vec::new();
            self.0.tick(time, &mut out);
            out
        }
        fn after_one_tap(mode: Mode) -> Self {
            let mut h = Self::new(mode);
            h.down(1, 100.0, 100.0, 0.0);
            assert_eq!(h.up(1, 100.0, 100.0, 0.1), [Restore, Click(0)]);
            h
        }
    }

    #[test]
    fn tap_is_a_left_click() {
        let mut h = Hand::default();
        assert_eq!(h.down(1, 100.0, 100.0, 0.0), [StopMomentum, Mark]);
        assert_eq!(h.up(1, 100.0, 100.0, 0.1), [Restore, Click(0)]);
    }

    #[test]
    fn shaky_tap_still_clicks_where_it_started() {
        let mut h = Hand::default();
        h.down(1, 100.0, 100.0, 0.0);
        assert_eq!(h.moved(&[(1, 103.0, 101.0)], 0.02), [Move(p(3.0, 1.0))]);
        assert_eq!(h.up(1, 103.0, 101.0, 0.1), [Restore, Click(0)]);
    }

    #[test]
    fn resting_and_moving_do_not_click() {
        let mut h = Hand::default();
        h.down(1, 100.0, 100.0, 0.0);
        assert_eq!(h.up(1, 100.0, 100.0, 0.6), [], "a long rest is not a tap");
        h.down(1, 100.0, 100.0, 2.0);
        assert_eq!(h.moved(&[(1, 120.0, 95.0)], 2.02), [Move(p(20.0, -5.0))]);
        near(h.0.speed().length(), 1030.8, 0.1);
        assert_eq!(h.up(1, 120.0, 95.0, 2.1), []);
        // Back at the start does not count either.
        h.down(1, 100.0, 100.0, 3.0);
        h.moved(&[(1, 120.0, 100.0)], 3.02);
        h.moved(&[(1, 100.0, 100.0)], 3.04);
        assert_eq!(h.up(1, 100.0, 100.0, 3.05), []);
        // The finger can jump at the very end.
        h.down(1, 100.0, 100.0, 4.0);
        assert_eq!(h.up(1, 120.0, 100.0, 4.05), []);
    }

    #[test]
    fn events_without_movement_say_nothing() {
        let mut h = Hand::default();
        h.down(1, 100.0, 100.0, 0.0);
        assert_eq!(h.moved(&[(1, 100.0, 100.0)], 0.01), []);
        assert_eq!(h.moved(&[(7, 5.0, 5.0)], 0.01), [], "an unknown finger");
        assert_eq!(h.up(7, 5.0, 5.0, 0.02), []);
        assert_eq!(h.0.touching(), 1);
    }

    #[test]
    fn two_finger_tap_is_one_right_click() {
        let mut h = Hand::default();
        h.down(1, 100.0, 100.0, 0.0);
        h.down(2, 200.0, 100.0, 0.03);
        assert_eq!(h.up(1, 100.0, 100.0, 0.12), [Restore, Click(1)]);
        assert_eq!(h.up(2, 200.0, 100.0, 0.15), []);
        // Also when the second finger leaves first, and not after too long.
        h.down(1, 100.0, 100.0, 2.0);
        h.down(2, 200.0, 100.0, 2.0);
        assert_eq!(h.up(2, 200.0, 100.0, 2.1), [Restore, Click(1)]);
        assert_eq!(h.up(1, 100.0, 100.0, 2.1), []);
        h.down(1, 100.0, 100.0, 4.0);
        h.down(2, 200.0, 100.0, 4.3);
        assert_eq!(h.up(2, 200.0, 100.0, 4.41), []);
    }

    #[test]
    fn two_finger_tap_stays_a_right_click_when_shaky() {
        let mut h = Hand::default();
        h.down(1, 100.0, 100.0, 0.0);
        h.down(2, 200.0, 100.0, 0.0);
        assert_eq!(h.moved(&[(1, 100.0, 105.0), (2, 200.0, 105.0)], 0.1), []);
        assert_eq!(h.up(1, 100.0, 105.0, 0.2), [Restore, Click(1)]);
    }

    #[test]
    fn two_fingers_scroll() {
        let mut h = Hand::default();
        h.down(1, 100.0, 100.0, 0.0);
        h.down(2, 200.0, 100.0, 0.0);
        assert_eq!(h.moved(&[(1, 100.0, 120.0), (2, 200.0, 120.0)], 0.02), [Scroll(p(0.0, 20.0))]);
        assert_eq!(h.moved(&[(1, 100.0, 125.0), (2, 200.0, 125.0)], 0.04), [Scroll(p(0.0, 5.0))]);
        assert_eq!(h.up(1, 100.0, 125.0, 0.05), [ScrollEnded(p(0.0, 250.0))]);
        assert_eq!(h.moved(&[(2, 300.0, 300.0)], 0.055), [], "the finger that is left does nothing");
        assert_eq!(h.up(2, 200.0, 125.0, 0.06), []);
    }

    #[test]
    fn slow_scroll_starts_sooner_once_it_cannot_be_a_tap() {
        let both = [(1, 100.0, 105.0), (2, 200.0, 105.0)];
        let mut h = Hand::default();
        h.down(1, 100.0, 100.0, 0.0);
        h.down(2, 200.0, 100.0, 0.0);
        assert_eq!(h.moved(&both, 0.2), [], "a shaky two-finger tap");
        assert_eq!(h.moved(&both, 0.5), [Scroll(p(0.0, 5.0))]);
        assert_eq!(h.up(1, 100.0, 105.0, 0.6), [ScrollEnded(P::default())]);
        // Only one finger moved so far. That is how many pinches begin.
        let mut h = Hand::default();
        h.down(1, 100.0, 100.0, 0.0);
        h.down(2, 200.0, 100.0, 0.0);
        assert_eq!(h.moved(&[(1, 93.0, 100.0), (2, 200.0, 100.0)], 0.5), []);
    }

    #[test]
    fn two_fingers_pinch() {
        let mut h = Hand::default();
        h.down(1, 100.0, 100.0, 0.0);
        h.down(2, 200.0, 100.0, 0.0);
        let out = h.moved(&[(1, 80.0, 100.0), (2, 220.0, 100.0)], 0.02);
        let [Pinch(factor)] = out[..] else { panic!("{out:?}") };
        near(factor, 1.4, 1e-9);
        // It stays a pinch, whatever the fingers do next.
        assert_eq!(h.moved(&[(1, 80.0, 200.0), (2, 220.0, 200.0)], 0.04), [Pinch(1.0)]);
        assert_eq!(h.moved(&[(1, 150.0, 200.0), (2, 150.0, 200.0)], 0.05), [Pinch(1.0 / 140.0)]);
        assert_eq!(h.up(1, 80.0, 100.0, 0.1), []);
        assert_eq!(h.up(2, 220.0, 100.0, 0.1), []);
    }

    #[test]
    fn double_tap_is_two_clicks() {
        let mut h = Hand::after_one_tap(Mode::Trackpad);
        h.down(1, 102.0, 100.0, 0.2);
        assert_eq!(h.up(1, 102.0, 100.0, 0.3), [Restore, Click(0)]);
    }

    #[test]
    fn double_tap_and_hold_drags() {
        let mut h = Hand::after_one_tap(Mode::Trackpad);
        assert_eq!(h.0.deadline(), None);
        h.down(2, 102.0, 100.0, 0.2);
        near(h.0.deadline().unwrap(), 0.38, 1e-9);
        assert_eq!(h.tick(0.3), []);
        assert_eq!(h.tick(0.39), [DragBegan]);
        assert_eq!(h.0.deadline(), None);
        assert_eq!(h.tick(0.5), [], "the button goes down only once");
        assert_eq!(h.moved(&[(2, 130.0, 100.0)], 0.6), [Move(p(28.0, 0.0))]);
        assert_eq!(h.up(2, 130.0, 100.0, 0.8), [DragEnded]);
        h.down(2, 130.0, 100.0, 0.85);
        assert_eq!(h.0.deadline(), None, "a drag is no tap that another could follow");
    }

    #[test]
    fn double_tap_and_move_drags_without_waiting() {
        let mut h = Hand::after_one_tap(Mode::Trackpad);
        h.down(2, 100.0, 100.0, 0.2);
        assert_eq!(h.moved(&[(2, 105.0, 100.0)], 0.22), [], "still on what the first tap clicked");
        assert_eq!(h.moved(&[(2, 120.0, 100.0)], 0.25), [DragBegan, Move(p(20.0, 0.0))]);
        assert_eq!(h.up(2, 120.0, 100.0, 0.4), [DragEnded]);
    }

    #[test]
    fn extra_fingers_do_not_disturb_a_drag() {
        let mut h = Hand::after_one_tap(Mode::Trackpad);
        h.down(1, 100.0, 100.0, 0.2);
        h.moved(&[(1, 120.0, 100.0)], 0.22);
        assert_eq!(h.down(2, 300.0, 300.0, 0.23), []);
        assert_eq!(h.moved(&[(1, 130.0, 100.0), (2, 310.0, 300.0)], 0.24), [Move(p(10.0, 0.0))]);
        near(h.0.speed().x, 500.0, 1e-6);
        assert_eq!(h.moved(&[(1, 130.0, 100.0), (2, 330.0, 300.0)], 0.26), []);
        assert_eq!(h.up(2, 330.0, 300.0, 0.27), []);
        assert_eq!(h.moved(&[(1, 135.0, 100.0)], 0.28), [Move(p(5.0, 0.0))]);
        assert_eq!(h.down(3, 1.0, 1.0, 0.29), []);
        assert_eq!(h.up(1, 135.0, 100.0, 0.3), [DragEnded]);
        assert_eq!(h.moved(&[(3, 50.0, 50.0)], 0.32), []);
        assert_eq!(h.up(3, 50.0, 50.0, 0.33), []);
        assert_eq!(h.down(1, 0.0, 0.0, 1.0), [StopMomentum, Mark], "works again afterwards");
    }

    #[test]
    fn late_or_distant_second_tap_does_not_drag() {
        let mut late = Hand::after_one_tap(Mode::Trackpad);
        late.down(2, 100.0, 100.0, 0.9);
        assert_eq!(late.0.deadline(), None);
        let mut far = Hand::after_one_tap(Mode::Trackpad);
        far.down(2, 300.0, 100.0, 0.2);
        assert_eq!(far.0.deadline(), None);
    }

    #[test]
    fn interrupted_drag_lets_go_of_the_button() {
        let mut h = Hand::after_one_tap(Mode::Trackpad);
        h.down(2, 100.0, 100.0, 0.2);
        h.tick(0.4);
        assert_eq!(h.cancel(), [DragEnded]);
        assert_eq!(h.up(2, 100.0, 100.0, 0.5), []);
        assert_eq!(h.cancel(), []);
        h.down(3, 100.0, 100.0, 2.0);
        assert_eq!(h.up(3, 100.0, 100.0, 2.1), [Restore, Click(0)], "works again afterwards");
    }

    #[test]
    fn a_lost_end_of_a_touch_leaves_nothing_held() {
        let mut h = Hand::after_one_tap(Mode::Trackpad);
        h.down(1, 100.0, 100.0, 0.2);
        h.tick(0.4);
        assert_eq!(h.down(1, 50.0, 50.0, 0.9), [DragEnded, StopMomentum, Mark]);
        assert_eq!(h.0.touching(), 1);
        assert_eq!(h.up(1, 50.0, 50.0, 1.0), [Restore, Click(0)]);
    }

    #[test]
    fn touch_that_stops_scrolling_does_not_click() {
        let mut h = Hand::after_one_tap(Mode::Trackpad);
        let mut out = Vec::new();
        h.0.down(1, p(100.0, 100.0), 0.2, true, &mut out);
        assert_eq!(h.0.deadline(), None);
        assert_eq!(h.up(1, 100.0, 100.0, 0.3), []);
    }

    #[test]
    fn third_finger_cancels_the_tap_and_ends_a_scroll() {
        let mut h = Hand::default();
        for id in 1..=3 {
            h.down(id, 100.0 * id as f64, 100.0, 0.0);
        }
        for id in 1..=3 {
            assert_eq!(h.up(id, 100.0 * id as f64, 100.0, 0.1), []);
        }
        h.down(1, 100.0, 100.0, 1.0);
        h.down(2, 200.0, 100.0, 1.0);
        h.moved(&[(1, 100.0, 150.0), (2, 200.0, 150.0)], 1.02);
        assert_eq!(h.down(3, 300.0, 100.0, 1.03), [ScrollEnded(P::default())]);
        assert_eq!(h.cancel(), []);
    }

    #[test]
    fn touch_mode_puts_the_cursor_under_the_finger() {
        let mut h = Hand::new(Mode::Touch);
        assert_eq!(h.down(1, 100.0, 100.0, 0.0), [StopMomentum, MoveTo { at: p(100.0, 100.0), follow: false }, Mark]);
        assert_eq!(h.moved(&[(1, 130.0, 100.0)], 0.02), [MoveTo { at: p(130.0, 100.0), follow: true }]);
    }

    #[test]
    fn touch_mode_follows_at_once_and_a_shaky_tap_goes_back() {
        let mut h = Hand::new(Mode::Touch);
        h.down(1, 100.0, 100.0, 0.0);
        // No pan before it is clearly a movement.
        assert_eq!(h.moved(&[(1, 102.0, 100.0)], 0.01), [MoveTo { at: p(102.0, 100.0), follow: false }]);
        assert_eq!(h.up(1, 102.0, 100.0, 0.1), [Restore, Click(0)]);
        // The second tap of a double tap stays on the pixel of the first.
        assert_eq!(h.down(2, 104.0, 100.0, 0.2), [StopMomentum, Mark]);
        assert_eq!(h.moved(&[(2, 106.0, 100.0)], 0.21), []);
        assert_eq!(h.up(2, 106.0, 100.0, 0.3), [Restore, Click(0)]);
    }
}
