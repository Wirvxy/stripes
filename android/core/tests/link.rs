//! `Link` against the real PC side of the protocol, over loopback. Everything the interface learns, it
//! learns here the way the app does: it looks only after it was woken, so a lost wake-up fails a test.
use proto::assembler::Complete;
use proto::server::{bind_udp, now_us, Handler, Server, Session};
use proto::wire::*;
use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use stripes_core::link::{Hooks, Link, Settings, Sink, Status, View};

const KEY: [u8; 32] = [42; 32];
/// Far more than anything here needs, for a machine that is busy with something else.
const LONG: Duration = Duration::from_secs(15);

/// Polls until `f` is true.
#[track_caller]
fn wait(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < limit, "still waiting after {limit:?}: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

// The PC

#[derive(Clone, Copy, Debug, PartialEq)]
enum Did {
    Connected,
    Disconnected,
    Moved(u16, u16),
    Event(Event),
}

#[derive(Default)]
struct Log(Mutex<Vec<Did>>);

impl Log {
    fn all(&self) -> Vec<Did> {
        self.0.lock().unwrap().clone()
    }
    fn events(&self) -> Vec<Event> {
        self.all().iter().filter_map(|d| if let Did::Event(e) = d { Some(*e) } else { None }).collect()
    }
    fn moves(&self) -> Vec<(u16, u16)> {
        self.all().iter().filter_map(|d| if let Did::Moved(x, y) = d { Some((*x, *y)) } else { None }).collect()
    }
    fn count(&self, what: Did) -> usize {
        self.all().iter().filter(|d| **d == what).count()
    }
}

impl Handler for Log {
    fn cursor_to(&self, x: u16, y: u16) {
        self.0.lock().unwrap().push(Did::Moved(x, y));
    }
    fn event(&self, e: &Event) {
        self.0.lock().unwrap().push(Did::Event(*e));
    }
    fn connected(&self, _: SocketAddr) {
        self.0.lock().unwrap().push(Did::Connected);
    }
    fn disconnected(&self) {
        self.0.lock().unwrap().push(Did::Disconnected);
    }
}

struct Pc {
    server: Arc<Server>,
    log: Arc<Log>,
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl Pc {
    fn new(key: [u8; 32]) -> Self {
        Self::on(0, key)
    }

    fn on(port: u16, key: [u8; 32]) -> Self {
        let socket = bind_udp(SocketAddr::from(([127, 0, 0, 1], port))).unwrap();
        let port = socket.local_addr().unwrap().port();
        let log = Arc::new(Log::default());
        let server = Server::new(socket, key, log.clone());
        server.set_size(1920, 1080);
        let running = server.clone();
        let thread = std::thread::spawn(move || running.run().unwrap());
        Self { server, log, port, thread: Some(thread) }
    }

    fn session(&self) -> Arc<Session> {
        let mut found = None;
        wait("the PC has a session", LONG, || {
            found = self.server.session().filter(|s| s.alive());
            found.is_some()
        });
        found.unwrap()
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        self.server.stop();
        let _ = self.thread.take().unwrap().join();
    }
}

// The phone

#[derive(Default)]
struct Screen {
    frames: Mutex<Vec<Complete>>,
    fail: AtomicBool,
    resets: AtomicU32,
}

struct Feed(Arc<Screen>);

impl Sink for Feed {
    fn frame(&mut self, f: Complete) {
        self.0.frames.lock().unwrap().push(f);
    }
    fn failed(&mut self) -> bool {
        self.0.fail.swap(false, SeqCst)
    }
    fn reset(&mut self) {
        self.0.resets.fetch_add(1, SeqCst);
    }
}

struct Bell(Mutex<Sender<()>>);

impl Hooks for Bell {
    fn wake(&self) {
        let _ = self.0.lock().unwrap().send(());
    }
}

struct Phone {
    link: Arc<Link>,
    thread: Option<JoinHandle<()>>,
    woken: Receiver<()>,
    view: View,
    /// Every status the interface has seen, without repeats.
    seen: Vec<Status>,
    screen: Arc<Screen>,
}

impl Phone {
    fn new(key: [u8; 32], port: u16) -> Self {
        Self::with(key, port, &["127.0.0.1"])
    }

    fn with(key: [u8; 32], port: u16, hosts: &[&str]) -> Self {
        let (bell, woken) = channel();
        let screen = Arc::new(Screen::default());
        let hosts = hosts.iter().map(|h| h.to_string()).collect();
        let (sink, hooks) = (Box::new(Feed(screen.clone())), Box::new(Bell(Mutex::new(bell))));
        let (link, thread) = Link::start(key, port, hosts, Settings::default(), Default::default(), sink, hooks);
        let view = link.view();
        Self { link, thread: Some(thread), woken, seen: vec![view.status], view, screen }
    }

    /// Looks at the news if there is a wake-up within `limit`. Returns whether there was.
    fn look(&mut self, limit: Duration) -> bool {
        let woken = self.woken.recv_timeout(limit).is_ok();
        if woken {
            self.view = self.link.view();
            if self.seen.last() != Some(&self.view.status) {
                self.seen.push(self.view.status);
            }
        }
        woken
    }

    #[track_caller]
    fn until(&mut self, what: &str, f: impl Fn(&View) -> bool) {
        let start = Instant::now();
        while !f(&self.view) {
            let left = LONG.saturating_sub(start.elapsed());
            assert!(self.look(left), "no news within {LONG:?}: {what}; seen {:?}", self.seen);
        }
    }

    #[track_caller]
    fn status(&mut self, s: Status) {
        self.until(&format!("{s:?}"), |v| v.status == s);
    }

    /// Returns how long it took until the network thread was gone.
    fn stop(&mut self) -> Duration {
        let start = Instant::now();
        self.link.stop();
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
        start.elapsed()
    }

    fn click(&self, code: u16) {
        self.link.send(&[(EV_BUTTON_DOWN, code, 0), (EV_BUTTON_UP, code, 0)]);
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        self.stop();
    }
}

// The network between them

#[derive(Default)]
struct Rules {
    /// Out of a thousand.
    loss: AtomicU32,
    delay_ms: AtomicU32,
    cut_to_pc: AtomicBool,
    cut_to_phone: AtomicBool,
    /// Lets handshakes through even when cut.
    handshakes: AtomicBool,
    done: AtomicBool,
    hellos: AtomicU32,
    data: AtomicU32,
}

struct Relay {
    rules: Arc<Rules>,
    port: u16,
    threads: Vec<JoinHandle<()>>,
}

impl Relay {
    fn new(pc: u16) -> Self {
        let local = || bind_udp("127.0.0.1:0".parse().unwrap()).unwrap();
        let (outside, inside) = (local(), local());
        let port = outside.local_addr().unwrap().port();
        let rules = Arc::new(Rules::default());
        let phone = Arc::new(Mutex::new(None));
        let pc = SocketAddr::from(([127, 0, 0, 1], pc));
        let mut threads = Vec::new();
        for to_pc in [true, false] {
            let (from, to) = if to_pc { (&outside, &inside) } else { (&inside, &outside) };
            let (from, to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
            let (rules, phone) = (rules.clone(), phone.clone());
            threads.push(std::thread::spawn(move || Self::carry(&from, &to, to_pc, pc, &phone, &rules)));
        }
        Self { rules, port, threads }
    }

    fn carry(from: &UdpSocket, to: &UdpSocket, to_pc: bool, pc: SocketAddr, phone: &Mutex<Option<SocketAddr>>, rules: &Rules) {
        let mut rng = Rng(if to_pc { 0x1234_5678_9abc } else { 0xfedc_ba98_7654 });
        let mut air: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
        let mut buffer = [0u8; 2048];
        while !rules.done.load(SeqCst) {
            let rest = air.front().map_or(Duration::from_millis(20), |a| a.0.saturating_duration_since(Instant::now()));
            from.set_read_timeout(Some(rest.max(Duration::from_millis(1)))).unwrap();
            if let Ok((n, sender)) = from.recv_from(&mut buffer) {
                let hello = buffer[0] != KIND_DATA;
                if to_pc {
                    *phone.lock().unwrap() = Some(sender);
                    if hello { &rules.hellos } else { &rules.data }.fetch_add(1, SeqCst);
                }
                let cut = if to_pc { &rules.cut_to_pc } else { &rules.cut_to_phone }.load(SeqCst);
                let passes = !cut || (hello && rules.handshakes.load(SeqCst));
                if passes && rng.next() % 1000 >= rules.loss.load(SeqCst) as u64 {
                    let delay = Duration::from_millis(rules.delay_ms.load(SeqCst) as u64);
                    air.push_back((Instant::now() + delay, buffer[..n].to_vec()));
                }
            }
            while air.front().is_some_and(|a| a.0 <= Instant::now()) {
                let (_, packet) = air.pop_front().unwrap();
                let target = if to_pc { Some(pc) } else { *phone.lock().unwrap() };
                if let Some(t) = target {
                    let _ = to.send_to(&packet, t);
                }
            }
        }
    }

    fn cut(&self, on: bool) {
        self.rules.cut_to_pc.store(on, SeqCst);
        self.rules.cut_to_phone.store(on, SeqCst);
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.rules.done.store(true, SeqCst);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

// Video

fn picture(n: u32) -> Vec<u8> {
    let mut rng = Rng(n as u64 + 1);
    let size = match n % 8 {
        0 => 1 + rng.next() % 40,
        1 => 200_000 + rng.next() % 100_000,
        // Around the edges of a packet.
        2 => SHARD as u64 * (1 + rng.next() % 3) + rng.next() % 3 - 1,
        _ => 20_000 + rng.next() % 40_000,
    };
    (0..size).map(|_| rng.next() as u8).collect()
}

/// Sends pictures like the PC program, with keyframes on request, until enough have arrived. Checks that
/// they are unchanged, in order, and that only a keyframe ever follows a gap.
fn stream(pc: &Pc, phone: &Phone, enough: usize) -> u32 {
    let session = pc.session();
    let start = Instant::now();
    let mut sent = Vec::new();
    while phone.screen.frames.lock().unwrap().len() < enough {
        assert!(start.elapsed() < LONG, "only {} pictures", phone.screen.frames.lock().unwrap().len());
        let n = sent.len() as u32 + 1;
        let (key, at) = (session.take_key_request(), now_us());
        pc.server.send_frame(&session, picture(n), key, n % 2 == 0, at, n * 3);
        sent.push((key, at));
        std::thread::sleep(Duration::from_millis(4));
    }
    let frames = phone.screen.frames.lock().unwrap();
    let mut last = 0;
    for f in frames.iter() {
        let (key, at) = sent[f.frame as usize - 1];
        assert!(f.frame == last + 1 || (key && f.frame > last), "picture {} came after {last}", f.frame);
        assert_eq!((f.flags & FLAG_KEY != 0, f.flags & FLAG_HEVC != 0), (key, f.frame % 2 == 0));
        assert_eq!((f.capture_us, f.encode_us), (at, f.frame * 3));
        assert!(f.data == picture(f.frame), "picture {} was changed on the way", f.frame);
        last = f.frame;
    }
    assert!(frames[0].flags & FLAG_KEY != 0);
    sent.len() as u32
}

#[test]
fn pictures_arrive_in_order_and_unchanged() {
    let pc = Pc::new(KEY);
    let mut phone = Phone::new(KEY, pc.port);
    phone.status(Status::Connected);
    assert_eq!(phone.seen, [Status::Connecting, Status::Connected]);
    phone.until("the PC's screen size", |v| v.state.is_some_and(|s| (s.width, s.height) == (1920, 1080)));
    let sent = stream(&pc, &phone, 150);
    println!("{sent} sent for 150");
    let stats = phone.link.meter.take();
    assert!(stats.mbps > 1.0 && stats.rtt_ms > 0.0, "{stats:?}");
}

#[test]
fn pictures_survive_a_bad_link() {
    let pc = Pc::new(KEY);
    let relay = Relay::new(pc.port);
    relay.rules.loss.store(30, SeqCst);
    relay.rules.delay_ms.store(5, SeqCst);
    let mut phone = Phone::new(KEY, relay.port);
    phone.status(Status::Connected);
    let sent = stream(&pc, &phone, 100);
    println!("{sent} sent for 100");
}

#[test]
fn a_name_is_looked_up() {
    let pc = Pc::new(KEY);
    let mut phone = Phone::with(KEY, pc.port, &["localhost"]);
    phone.status(Status::Connected);
}

#[test]
fn a_wrong_key_never_connects_but_keeps_trying() {
    let pc = Pc::new([1; 32]);
    let relay = Relay::new(pc.port);
    let start = Instant::now();
    let mut phone = Phone::new(KEY, relay.port);
    phone.status(Status::Unreachable);
    let took = start.elapsed();
    assert!(took >= Duration::from_secs(6), "gave up after {took:?}");
    assert_eq!(phone.seen, [Status::Connecting, Status::Unreachable]);
    assert!(pc.log.all().is_empty() && pc.server.session().is_none());
    // Ten times a second, neither a flood nor a trickle.
    let hellos = relay.rules.hellos.load(SeqCst);
    assert!((20..=70).contains(&hellos), "{hellos} attempts in {took:?}");
    // Still trying: with the right key it gets in.
    pc.server.set_key(KEY);
    phone.status(Status::Connected);
}

#[test]
fn input_arrives_once_and_in_order() {
    let pc = Pc::new(KEY);
    let mut phone = Phone::new(KEY, pc.port);
    phone.status(Status::Connected);
    for i in 1..=100u16 {
        phone.link.move_to(i, 1000 + i);
        phone.click(i);
    }
    phone.link.move_to(7, 8);
    wait("the last move", LONG, || pc.log.moves().last() == Some(&(7, 8)));
    // One packet holds 70 events, so the newest position may overtake the last clicks.
    wait("the last click", LONG, || pc.log.events().len() >= 200);
    phone.until("the PC confirmed everything", |v| v.settled);
    check_clicks(&pc.log.events(), 100);
    // Nothing is repeated once it is confirmed.
    let before = pc.log.all().len();
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(pc.log.all().len(), before);
}

fn check_clicks(events: &[Event], clicks: u16) {
    assert_eq!(events.len(), clicks as usize * 2);
    for (n, e) in events.iter().enumerate() {
        let (i, kind) = (n as u16 / 2 + 1, if n % 2 == 0 { EV_BUTTON_DOWN } else { EV_BUTTON_UP });
        assert_eq!((e.id, e.kind, e.code, e.x, e.y), (n as u32 + 1, kind, i, i, 1000 + i));
    }
}

#[test]
fn input_survives_a_bad_link() {
    let pc = Pc::new(KEY);
    let relay = Relay::new(pc.port);
    relay.rules.loss.store(250, SeqCst);
    relay.rules.delay_ms.store(10, SeqCst);
    let mut phone = Phone::new(KEY, relay.port);
    phone.status(Status::Connected);
    for i in 1..=200u16 {
        phone.link.move_to(i, 1000 + i);
        phone.click(i);
        std::thread::sleep(Duration::from_millis(2));
    }
    phone.link.move_to(201, 1201);
    wait("the last move", LONG, || pc.log.moves().last() == Some(&(201, 1201)));
    wait("the last click", LONG, || pc.log.events().len() >= 400);
    check_clicks(&pc.log.events(), 200);
    // Positions may be skipped, but the cursor never jumps back.
    assert!(pc.log.moves().windows(2).all(|w| w[0].0 <= w[1].0));
    phone.until("the PC confirmed everything", |v| v.settled);
}

/// More events at once than one packet holds.
#[test]
fn a_long_text_arrives_whole() {
    let pc = Pc::new(KEY);
    let mut phone = Phone::new(KEY, pc.port);
    phone.status(Status::Connected);
    let text: Vec<_> = (0..500u16).map(|c| (EV_CHAR, c, 0)).collect();
    phone.link.send(&text);
    wait("the whole text", LONG, || pc.log.events().len() >= 500);
    assert!(pc.log.events().iter().map(|e| e.code).eq(0..500));
}

#[test]
fn after_a_silence_it_reconnects_without_old_clicks() {
    let pc = Pc::new(KEY);
    let relay = Relay::new(pc.port);
    let mut phone = Phone::new(KEY, relay.port);
    phone.status(Status::Connected);
    stream(&pc, &phone, 5);
    phone.link.move_to(300, 400);
    phone.click(1);
    wait("the first click", LONG, || pc.log.events().len() == 2);

    relay.cut(true);
    let start = Instant::now();
    phone.link.move_to(500, 600);
    phone.click(2);
    phone.status(Status::Reconnecting);
    let noticed = start.elapsed();
    assert!(noticed > Duration::from_millis(1500), "gave up after {noticed:?}");
    assert_eq!(phone.screen.resets.load(SeqCst), 1);
    phone.click(3);
    phone.screen.frames.lock().unwrap().clear();
    relay.cut(false);

    phone.status(Status::Connected);
    assert_eq!(phone.seen, [Status::Connecting, Status::Connected, Status::Reconnecting, Status::Connected]);
    phone.link.move_to(700, 800);
    phone.click(4);
    wait("the click after it", LONG, || pc.log.events().len() >= 4);
    std::thread::sleep(Duration::from_millis(50));
    let events: Vec<_> = pc.log.events().iter().map(|e| (e.kind, e.code, e.x, e.y)).collect();
    let click = |code, x, y| [(EV_BUTTON_DOWN, code, x, y), (EV_BUTTON_UP, code, x, y)];
    assert_eq!(events, [click(1, 300, 400), click(4, 700, 800)].concat());
    assert_eq!(pc.log.count(Did::Moved(500, 600)), 0);
    assert_eq!((pc.log.count(Did::Connected), pc.log.count(Did::Disconnected)), (2, 1));
    // The new session starts with a keyframe again.
    stream(&pc, &phone, 5);
}

/// The interface was busy while the connection dropped and came back. It still has to hear of it,
/// because the PC has let go of every key and button.
#[test]
fn a_short_loss_is_not_hidden_from_a_busy_interface() {
    let pc = Pc::new(KEY);
    let relay = Relay::new(pc.port);
    let mut phone = Phone::new(KEY, relay.port);
    phone.status(Status::Connected);
    phone.until("the first state", |v| v.state.is_some());
    while phone.look(Duration::from_millis(100)) {}
    relay.cut(true);
    wait("the connection is lost", LONG, || phone.screen.resets.load(SeqCst) == 1);
    relay.cut(false);
    wait("it is back", LONG, || pc.log.count(Did::Connected) == 2);
    std::thread::sleep(Duration::from_millis(100));
    phone.status(Status::Reconnecting);
    phone.status(Status::Connected);
}

/// A click in the moment before the PC's first answer must not land in the corner of the screen.
#[test]
fn a_first_click_lands_where_the_cursor_was() {
    let pc = Pc::new(KEY);
    let relay = Relay::new(pc.port);
    relay.rules.cut_to_phone.store(true, SeqCst);
    let phone = Phone::new(KEY, relay.port);
    wait("it is looking for the PC", LONG, || relay.rules.hellos.load(SeqCst) > 0);
    phone.link.move_to(100, 200);
    phone.click(9); // Dropped: there is no connection.
    relay.rules.handshakes.store(true, SeqCst);
    wait("the phone has a session", LONG, || relay.rules.data.load(SeqCst) > 0);
    phone.click(1);
    wait("the click", LONG, || pc.log.events().len() >= 2);
    let events: Vec<_> = pc.log.events().iter().map(|e| (e.code, e.x, e.y)).collect();
    assert_eq!(events, [(1, 100, 200); 2]);
}

#[test]
fn a_restarted_pc_is_found_again() {
    let pc = Pc::new(KEY);
    pc.server.set_cursor_shape(shape(8, 1));
    let mut phone = Phone::new(KEY, pc.port);
    phone.until("the cursor", |v| v.shape.as_ref().is_some_and(|s| s.bgra == shape(8, 1).bgra));
    let port = pc.port;
    drop(pc);
    let pc = Pc::on(port, KEY);
    // The new program counts its cursors from the start again, so this one has the old number.
    pc.server.set_cursor_shape(shape(8, 2));
    phone.status(Status::Reconnecting);
    phone.status(Status::Connected);
    phone.until("the new cursor", |v| v.shape.as_ref().is_some_and(|s| s.bgra == shape(8, 2).bgra));
    assert_eq!(phone.view.shape.as_ref().unwrap().id, 1);
}

#[test]
fn settings_change_while_streaming() {
    let pc = Pc::new(KEY);
    let mut phone = Phone::new(KEY, pc.port);
    phone.status(Status::Connected);
    let session = pc.session();
    assert_eq!((session.max_width(), session.hevc()), (0, false));
    for (max_kbps, max_width, hevc) in [(8_000, 1280, true), (20_000, 0, false)] {
        phone.link.set(Settings { max_kbps, max_width, hevc });
        wait("the PC knows the settings", LONG, || {
            (session.max_kbps(), session.max_width(), session.hevc()) == (max_kbps, max_width as u32, hevc)
        });
    }
    assert!(session.alive() && pc.log.count(Did::Connected) == 1);
}

fn shape(side: u16, seed: u8) -> CursorShape {
    let bgra = (0..side as usize * side as usize * 4).map(|i| (i / 7) as u8 ^ seed).collect();
    CursorShape { id: 0, width: side, height: side, hot_x: 3, hot_y: 4, bgra }
}

#[test]
fn the_cursor_arrives() {
    let pc = Pc::new(KEY);
    let relay = Relay::new(pc.port);
    relay.rules.loss.store(100, SeqCst);
    let mut phone = Phone::new(KEY, relay.port);
    // 15 packets, one of which is likely to be lost.
    for (n, side) in [(1, 64), (2, 32), (3, 128)] {
        pc.server.set_cursor_shape(shape(side, n));
        phone.until("the cursor's picture", |v| v.shape.as_ref().is_some_and(|s| s.id == n as u32));
        assert_eq!(**phone.view.shape.as_ref().unwrap(), CursorShape { id: n as u32, ..shape(side, n) });
    }
    pc.server.set_cursor_pos(true, 1111, 2222);
    phone.until("its position", |v| {
        v.settled && v.state.is_some_and(|s| (s.cursor_visible, s.cursor_x, s.cursor_y) == (true, 1111, 2222))
    });
    // Without news the interface is left alone.
    while phone.look(Duration::from_millis(100)) {}
    assert!(!phone.look(Duration::from_millis(300)));
    // A click goes where the PC says the cursor is, even if it was not this phone that moved it.
    phone.click(0);
    wait("the click", LONG, || pc.log.events().len() >= 2);
    assert_eq!((pc.log.events()[0].x, pc.log.events()[0].y), (1111, 2222));
}

#[test]
fn a_broken_decoder_gets_a_keyframe() {
    let pc = Pc::new(KEY);
    let mut phone = Phone::new(KEY, pc.port);
    phone.status(Status::Connected);
    let sent = stream(&pc, &phone, 20);
    let session = pc.session();
    session.take_key_request();
    phone.screen.fail.store(true, SeqCst);
    wait("the phone noticed", LONG, || !phone.screen.fail.load(SeqCst));
    // Undecodable now, so the decoder must not see it.
    pc.server.send_frame(&session, vec![1; 5000], false, false, now_us(), 0);
    wait("the request", LONG, || session.take_key_request());
    pc.server.send_frame(&session, vec![2; 5000], true, false, now_us(), 0);
    wait("the keyframe", LONG, || phone.screen.frames.lock().unwrap().last().is_some_and(|f| f.frame == sent + 2));
    let frames = phone.screen.frames.lock().unwrap();
    let new = frames.last().unwrap();
    assert!(new.flags & FLAG_KEY != 0 && new.data == [2; 5000]);
    assert!(frames.iter().all(|f| f.frame != sent + 1));
}

/// Long before the PC would notice the silence by itself, which takes three seconds.
const AT_ONCE: Duration = Duration::from_millis(1500);

#[track_caller]
fn stops(what: &str, phone: &mut Phone) {
    let took = phone.stop();
    println!("stopped in {took:?} while {what}");
    assert!(took < Duration::from_secs(1), "{took:?} while {what}");
    // Whatever the interface still does must be harmless.
    phone.link.move_to(1, 1);
    phone.click(1);
    phone.link.stop();
}

#[test]
fn stopping_is_quick_in_every_phase() {
    let nobody = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut phone = Phone::new(KEY, nobody.local_addr().unwrap().port());
    stops("starting", &mut phone);
    let mut phone = Phone::new(KEY, nobody.local_addr().unwrap().port());
    std::thread::sleep(Duration::from_millis(150));
    stops("looking for the PC", &mut phone);

    let pc = Pc::new(KEY);
    let mut phone = Phone::new(KEY, pc.port);
    phone.status(Status::Connected);
    phone.link.send(&[(EV_BUTTON_DOWN, 0, 0)]);
    stops("connected", &mut phone);
    wait("the PC hears the goodbye", AT_ONCE, || pc.log.all().last() == Some(&Did::Disconnected));

    let pc = Pc::new(KEY);
    let relay = Relay::new(pc.port);
    let mut phone = Phone::new(KEY, relay.port);
    phone.status(Status::Connected);
    stream(&pc, &phone, 10);
    let (session, server) = (pc.session(), pc.server.clone());
    let sending = std::thread::spawn(move || {
        while session.alive() {
            server.send_frame(&session, vec![5; 80_000], false, false, now_us(), 0);
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    std::thread::sleep(Duration::from_millis(100));
    stops("streaming", &mut phone);
    wait("the PC hears the goodbye", AT_ONCE, || pc.log.all().last() == Some(&Did::Disconnected));
    sending.join().unwrap();

    let mut phone = Phone::new(KEY, relay.port);
    phone.status(Status::Connected);
    relay.cut(true);
    std::thread::sleep(Duration::from_millis(100));
    stops("the PC is silent", &mut phone);
    relay.cut(false);

    let mut phone = Phone::new(KEY, relay.port);
    phone.status(Status::Connected);
    relay.cut(true);
    phone.status(Status::Reconnecting);
    stops("reconnecting", &mut phone);
}

/// The first figures must not be spread over the time before the connection was started.
#[test]
fn figures_start_with_the_connection() {
    now_us();
    std::thread::sleep(Duration::from_millis(400));
    let start = Instant::now();
    let phone = Phone::new(KEY, 9);
    for _ in 0..60 {
        phone.link.meter.shown(now_us(), 0, true);
    }
    std::thread::sleep(Duration::from_millis(50));
    let (stats, seconds) = (phone.link.meter.take(), start.elapsed().as_secs_f64());
    assert!(stats.fps * seconds >= 59.0, "{} pictures a second after {seconds} s", stats.fps);
}
