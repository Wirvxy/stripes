//! Finds the PC, keeps the encrypted connection alive and moves video, state and input over it.
//! Behaves like ios/App/Net/Connection.swift; keep the two in step.
use crate::udp::{never_wait_to_send, prioritise, Inbox};
use proto::assembler::{Assembler, Complete};
use proto::crypto::{ClientHandshake, Opener, Sealer};
use proto::server::{bind_udp, now_us};
use proto::wire::*;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

/// Silence after which the connection counts as dead.
const SILENCE_US: u64 = 2_000_000;
/// Regular feedback also keeps the phone's Wi-Fi from dozing off.
const FEEDBACK_US: u64 = 8_000;
const PATIENCE_US: u64 = 6_000_000;
const HELLO_US: u64 = 100_000;
/// The PC forgets a handshake that is not completed, so do not cling to an old one.
const HANDSHAKE_US: u64 = 5_000_000;
/// The PC may confirm a move just before it reports the new position.
const MOVE_SETTLES_US: u64 = 150_000;
/// Longer round trips are leftovers from a suspended app, not measurements.
const MAX_RTT_US: u64 = 5_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// 0 = automatic.
    pub max_kbps: u32,
    /// 0 = same as the PC.
    pub max_width: u16,
    pub hevc: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Connecting = 0,
    Connected = 1,
    Reconnecting = 2,
    /// No answer for a while; still trying.
    Unreachable = 3,
}

/// Takes finished frames in decoding order, on the network thread.
pub trait Sink: Send {
    fn frame(&mut self, frame: Complete);
    /// Called again and again. True while frames wait for the decoder.
    fn pump(&mut self) -> bool {
        false
    }
    /// True once after every problem that only a keyframe solves.
    fn failed(&mut self) -> bool {
        false
    }
    /// The connection is gone, and what was still waiting with it.
    fn reset(&mut self) {}
}

/// How the network thread reaches the interface.
pub trait Hooks: Send + Sync {
    /// There is something new for `Link::view`. Not repeated until it was called.
    fn wake(&self);
    fn thread_starts(&self) {}
    fn thread_ends(&self) {}
}

#[derive(Default)]
struct Sums {
    since: u64,
    shown: u32,
    bytes: u64,
    rtt_us: u32,
    /// PC clock minus phone clock.
    offset_us: Option<i64>,
    delay_us: (u64, u32),
    decode_us: (u64, u32),
    on_screen: bool,
    last: Stats,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub fps: f64,
    pub mbps: f64,
    pub rtt_ms: f64,
    /// From the PC's screen to this one; 0 until known.
    pub delay_ms: f64,
    pub decode_ms: f64,
    /// Android has confirmed when the pictures were visible. Otherwise the delay ends when a
    /// picture was handed to the display.
    pub on_screen: bool,
}

/// Collects the figures from the network and video threads.
#[derive(Default)]
pub struct Meter(Mutex<Sums>);

impl Meter {
    /// A new connection must not be measured from when the last one ended.
    fn restart(&self) {
        *self.0.lock().unwrap() = Sums { since: now_us(), ..Default::default() };
    }

    /// The PC may have been restarted, and its clock with it.
    fn forget_clock(&self) {
        self.0.lock().unwrap().offset_us = None;
    }

    fn received(&self, bytes: usize) {
        self.0.lock().unwrap().bytes += bytes as u64;
    }

    fn clock(&self, rtt_us: u32, offset_us: i64) {
        let mut s = self.0.lock().unwrap();
        (s.rtt_us, s.offset_us) = (rtt_us, Some(offset_us));
    }

    pub fn decoded(&self, took_us: u64) {
        let mut s = self.0.lock().unwrap();
        s.decode_us.0 += took_us;
        s.decode_us.1 += 1;
    }

    /// `at_us` is on the phone's clock, `capture_us` on the PC's.
    pub fn shown(&self, at_us: u64, capture_us: u64, on_screen: bool) {
        let mut s = self.0.lock().unwrap();
        s.shown += 1;
        s.on_screen = on_screen;
        let Some(offset) = s.offset_us else { return };
        let delay = at_us as i64 + offset - capture_us as i64;
        // Anything else is a clock that has not settled yet.
        if (0..10_000_000).contains(&delay) {
            s.delay_us.0 += delay as u64;
            s.delay_us.1 += 1;
        }
    }

    /// Since the last call. The delays keep their last value while nothing moves on the PC.
    pub fn take(&self) -> Stats {
        let mut s = self.0.lock().unwrap();
        let now = now_us();
        let seconds = (now - s.since).max(1) as f64 / 1e6;
        let average = |(sum, n): (u64, u32), old: f64| if n > 0 { sum as f64 / n as f64 / 1000.0 } else { old };
        let new = Stats {
            fps: s.shown as f64 / seconds,
            mbps: s.bytes as f64 * 8.0 / seconds / 1e6,
            rtt_ms: s.rtt_us as f64 / 1000.0,
            delay_ms: average(s.delay_us, s.last.delay_ms),
            decode_ms: average(s.decode_us, s.last.decode_ms),
            on_screen: s.on_screen,
        };
        *s = Sums { since: now, rtt_us: s.rtt_us, offset_us: s.offset_us, on_screen: s.on_screen, last: new, ..Default::default() };
        new
    }
}

/// Measures the round trip and works out the PC's clock. The fastest round trip had the least
/// waiting in it, so its middle is the best guess.
struct Clock {
    rtt_us: u32,
    best_us: u32,
    offset_us: i64,
}

impl Clock {
    fn add(&mut self, echo_us: u64, host_us: u64, now: u64) {
        let sample = now.saturating_sub(echo_us).min(MAX_RTT_US) as u32;
        self.rtt_us = if self.rtt_us == 0 { sample } else { ((self.rtt_us as u64 * 7 + sample as u64) / 8) as u32 };
        // Age the record slowly, or clock drift would spoil the offset within an hour.
        self.best_us = self.best_us.saturating_add(1);
        if sample <= self.best_us {
            self.best_us = sample;
            self.offset_us = host_us as i64 - (now as i64 - sample as i64 / 2);
        }
    }
}

/// Puts the picture of the cursor together.
#[derive(Default)]
struct Shape {
    image: CursorShape,
    have: Vec<bool>,
}

impl Shape {
    fn complete(&self) -> bool {
        !self.have.is_empty() && self.have.iter().all(|h| *h)
    }

    /// True if this part completed the picture.
    fn add(&mut self, r: &mut Reader) -> bool {
        let mut fields = || Some((r.u32()?, r.u16()?, r.u16()?, r.u16()?, r.u16()?, r.u32()?));
        let Some((id, width, height, hot_x, hot_y, offset)) = fields() else { return false };
        let side = 1..=MAX_SHAPE_SIDE;
        // Ids only grow, so a lower one is a late packet of a cursor already replaced.
        if id < self.image.id || !side.contains(&width) || !side.contains(&height) {
            return false;
        }
        let (part, size, at) = (r.rest(), width as usize * height as usize * 4, offset as usize);
        if id > self.image.id {
            self.image = CursorShape { id, width, height, hot_x, hot_y, bgra: vec![0; size] };
            self.have = vec![false; size.div_ceil(SHAPE_CHUNK)];
        }
        let fits = size == self.image.bgra.len() && at < size && at % SHAPE_CHUNK == 0 && part.len() == (size - at).min(SHAPE_CHUNK);
        if !fits || self.have[at / SHAPE_CHUNK] {
            return false;
        }
        self.image.bgra[at..at + part.len()].copy_from_slice(part);
        self.have[at / SHAPE_CHUNK] = true;
        self.complete()
    }
}

struct Peer {
    socket: UdpSocket,
    address: SocketAddr,
    sealer: Sealer,
}

impl Peer {
    /// `packet` is only memory to work in.
    fn send(&self, message: &[u8], packet: &mut Vec<u8>) {
        self.sealer.seal(message, packet);
        let _ = self.socket.send_to(packet, self.address);
    }
}

/// Memory for one message and its packet, used again and again: nothing is allocated while a finger moves.
struct Outbox {
    message: Vec<u8>,
    packet: Vec<u8>,
}

impl Default for Outbox {
    fn default() -> Self {
        Self { message: Vec::with_capacity(MAX_DATAGRAM), packet: Vec::with_capacity(MAX_DATAGRAM) }
    }
}

#[derive(Default)]
struct Inner {
    stopped: bool,
    status: Status,
    /// A session ended and `view` has not said so yet.
    lost: bool,
    /// `view` has said so late, and has to be called again for the present status.
    again: bool,
    peer: Option<Arc<Peer>>,
    settings: Settings,
    state: Option<State>,
    shape: Option<Arc<CursorShape>>,
    /// Sent but not confirmed yet, oldest first.
    pending: Vec<Event>,
    next_event: u32,
    cursor: (u32, u16, u16),
    moved_at: u64,
}

impl Inner {
    /// Writes the position and the oldest unconfirmed events, as many as fit.
    fn input(&mut self, message: &mut Vec<u8>) {
        let (cursor_seq, x, y) = self.cursor;
        let input = Input { cursor_seq, x, y, events: std::mem::take(&mut self.pending) };
        message.clear();
        input.write(message);
        self.pending = input.events;
    }
}

/// What the interface shows.
#[derive(Clone, Default)]
pub struct View {
    pub status: Status,
    pub state: Option<State>,
    /// The PC has applied every move sent so far, so its position may be adopted.
    pub settled: bool,
    pub shape: Option<Arc<CursorShape>>,
}

/// Names are looked up on a thread of their own, because that can take half a minute.
#[derive(Default)]
struct Names {
    found: Mutex<Vec<SocketAddr>>,
    looking: AtomicBool,
}

pub struct Link {
    key: [u8; 32],
    port: u16,
    /// Addresses, or names to look up.
    hosts: Vec<String>,
    names: Arc<Names>,
    /// For the threads of the interface; the network thread has its own. Lock it before `inner`.
    outbox: Mutex<Outbox>,
    inner: Mutex<Inner>,
    posted: AtomicBool,
    hooks: Box<dyn Hooks>,
    pub meter: Arc<Meter>,
}

impl Link {
    pub fn start(
        key: [u8; 32], port: u16, hosts: Vec<String>, settings: Settings, meter: Arc<Meter>, sink: Box<dyn Sink>, hooks: Box<dyn Hooks>,
    ) -> (Arc<Self>, JoinHandle<()>) {
        meter.restart();
        let inner = Mutex::new(Inner { settings, next_event: 1, ..Default::default() });
        let (names, outbox, posted) = Default::default();
        let link = Arc::new(Self { key, port, hosts, names, outbox, inner, posted, hooks, meter });
        let running = link.clone();
        let thread = std::thread::Builder::new().name("Stripes network".into()).spawn(move || {
            hurry(-10);
            running.hooks.thread_starts();
            running.run(sink);
            running.hooks.thread_ends();
        });
        (link, thread.expect("no thread"))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    /// Says goodbye, which also makes the PC let go of everything still held. Wait for the thread after this.
    pub fn stop(&self) {
        let peer = {
            let mut g = self.lock();
            g.stopped = true;
            g.peer.take()
        };
        if let Some(p) = peer {
            for _ in 0..3 {
                p.send(&[MSG_BYE], &mut Vec::with_capacity(HDR + 1 + TAG));
            }
        }
    }

    /// Takes effect while streaming.
    pub fn set(&self, settings: Settings) {
        self.lock().settings = settings;
    }

    pub fn view(&self) -> View {
        self.posted.store(false, SeqCst);
        let mut g = self.lock();
        let mut status = g.status;
        // Back again before the interface had time to look. It must hear of it all the same, because
        // the PC has let go of every key and button.
        if std::mem::take(&mut g.lost) && status == Status::Connected {
            status = Status::Reconnecting;
            g.again = true;
        }
        let settled = g.state.is_some_and(|s| s.cursor_ack == g.cursor.0);
        View { status, state: g.state, settled, shape: g.shape.clone() }
    }

    pub fn move_to(&self, x: u16, y: u16) {
        let out = &mut *self.outbox.lock().unwrap();
        let peer = {
            let mut g = self.lock();
            (g.cursor.1, g.cursor.2) = (x, y);
            // With nobody to confirm this move it must not be counted.
            let Some(peer) = g.peer.clone() else { return };
            g.cursor.0 += 1;
            g.moved_at = now_us();
            g.input(&mut out.message);
            peer
        };
        peer.send(&out.message, &mut out.packet);
    }

    /// Sends events at the last cursor position, at once. Without a connection they are dropped:
    /// a click must not land seconds later.
    pub fn send(&self, events: &[(u8, u16, i32)]) {
        let out = &mut *self.outbox.lock().unwrap();
        let peer = {
            let mut g = self.lock();
            let Some(peer) = g.peer.clone().filter(|_| !events.is_empty()) else { return };
            for &(kind, code, value) in events {
                let e = Event { id: g.next_event, kind, code, value, x: g.cursor.1, y: g.cursor.2 };
                g.next_event += 1;
                g.pending.push(e);
            }
            g.input(&mut out.message);
            peer
        };
        peer.send(&out.message, &mut out.packet);
    }

    fn wake(&self) {
        if !self.posted.swap(true, SeqCst) {
            self.hooks.wake();
        }
    }

    fn report(&self, status: Status) {
        let new = {
            let mut g = self.lock();
            if g.stopped {
                return;
            }
            g.lost |= status == Status::Reconnecting;
            std::mem::replace(&mut g.status, status) != status
        };
        if new {
            self.wake();
        }
    }

    fn stopped(&self) -> bool {
        self.lock().stopped
    }

    fn run(&self, mut sink: Box<dyn Sink>) {
        let mut inbox = Inbox::default();
        let mut silent_since = now_us();
        while let Some((peer, opener)) = self.connect(silent_since) {
            {
                let mut g = self.lock();
                if g.stopped {
                    return;
                }
                // The PC starts every session with empty counters. The position stays, so that a click
                // before its first answer does not land in the corner of the screen.
                *g = Inner {
                    settings: g.settings,
                    status: g.status,
                    lost: g.lost,
                    again: g.again,
                    peer: Some(peer.clone()),
                    next_event: 1,
                    cursor: (0, g.cursor.1, g.cursor.2),
                    ..Default::default()
                };
            }
            self.meter.forget_clock();
            let heard = self.stream(&peer, opener, &mut inbox, &mut *sink);
            self.lock().peer = None;
            sink.reset();
            if heard {
                silent_since = now_us();
                self.report(Status::Reconnecting);
            }
        }
    }

    fn look_up_names(&self) {
        let names: Vec<_> = self.hosts.iter().filter(|h| h.parse::<std::net::IpAddr>().is_err()).cloned().collect();
        // Without a network the last search may still be going on. One at a time is enough.
        if names.is_empty() || self.names.looking.swap(true, SeqCst) {
            return;
        }
        let (port, all) = (self.port, self.names.clone());
        let started = std::thread::Builder::new().name("Stripes names".into()).spawn(move || {
            let found: Vec<_> = names.iter().filter_map(|n| (n.as_str(), port).to_socket_addrs().ok()).flatten().filter(|a| a.is_ipv4()).collect();
            if !found.is_empty() {
                *all.found.lock().unwrap() = found;
            }
            all.looking.store(false, SeqCst);
        });
        if started.is_err() {
            self.names.looking.store(false, SeqCst);
        }
    }

    /// Sends the same HELLO to every known address until one answers. The first answer comes over
    /// the fastest route, so this also chooses between the local network and a VPN.
    /// Returns nothing once `stop` was called.
    fn connect(&self, silent_since: u64) -> Option<(Arc<Peer>, Opener)> {
        let fixed: Vec<SocketAddr> = self.hosts.iter().filter_map(|h| Some(SocketAddr::new(h.parse().ok()?, self.port))).collect();
        let mut buffer = [0u8; 2048];
        'round: while !self.stopped() {
            // A new socket every round: the old one may be tied to a network that is gone.
            let Ok(socket) = bind_udp("0.0.0.0:0".parse().unwrap()) else {
                self.check_patience(silent_since);
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            prioritise(&socket);
            let _ = socket.set_read_timeout(Some(Duration::from_millis(20)));
            self.look_up_names();
            let handshake = ClientHandshake::new(&self.key);
            let round = now_us();
            while !self.stopped() && now_us() - round < HANDSHAKE_US {
                // Paced by the clock and not by what arrives, so nobody can make us flood.
                let sent = now_us();
                let extra = self.names.found.lock().unwrap().clone();
                for a in fixed.iter().chain(&extra) {
                    let _ = socket.send_to(&handshake.hello, a);
                }
                while now_us() - sent < HELLO_US && !self.stopped() {
                    match socket.recv_from(&mut buffer) {
                        Ok((n, address)) if handshake.is_welcome(&self.key, &buffer[..n]) => {
                            let Some((sealer, opener)) = handshake.finish(&self.key, &buffer[..n]) else { continue 'round };
                            never_wait_to_send(&socket);
                            return Some((Arc::new(Peer { socket, address, sealer }), opener));
                        }
                        Err(e) if !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        _ => {}
                    }
                }
                self.check_patience(silent_since);
            }
        }
        None
    }

    fn check_patience(&self, silent_since: u64) {
        if now_us() - silent_since > PATIENCE_US {
            self.report(Status::Unreachable);
        }
    }

    /// Returns when the PC has gone silent or `stop` was called; true if it was heard at all.
    fn stream(&self, peer: &Peer, mut opener: Opener, inbox: &mut Inbox, sink: &mut dyn Sink) -> bool {
        let mut frames = Assembler::default();
        let mut shape = Shape::default();
        let mut clock = Clock { rtt_us: 0, best_us: u32::MAX, offset_us: 0 };
        let (mut highest, mut received, mut newest_host) = (0u64, 0u32, 0u64);
        let (mut heard, mut last_rx, mut last_feedback) = (false, now_us(), 0u64);
        let (mut done, mut out, mut input) = (Vec::new(), Outbox::default(), Vec::with_capacity(MAX_DATAGRAM));
        let (mut decoder_waits, mut asked_for_key) = (false, false);

        while !self.stopped() {
            let idle = now_us() - last_feedback;
            let rest = FEEDBACK_US.saturating_sub(idle).div_ceil(1000) as u32;
            let soon = if decoder_waits { 1 } else if frames.waiting() { 2 } else { rest };
            let n = inbox.receive(&peer.socket, rest.min(soon));
            let (mut video, mut news) = (0, false);
            for i in 0..n {
                let Some((seq, message)) = opener.open(inbox.packet(i)) else { continue };
                let Some((&kind, body)) = message.split_first() else { continue };
                let now = now_us();
                last_rx = now;
                highest = highest.max(seq);
                received = received.wrapping_add(1);
                if !heard {
                    heard = true;
                    self.report(Status::Connected);
                }
                let mut r = Reader::new(body);
                match kind {
                    MSG_VIDEO => {
                        video += message.len();
                        if let Some(h) = VideoHeader::read(&mut r) {
                            frames.shard(h, r.rest(), now, &mut done);
                            for f in done.drain(..) {
                                sink.frame(f);
                            }
                        }
                    }
                    MSG_STATE => {
                        // Packets can overtake each other; an older state must not undo a newer one.
                        let Some(s) = State::read(&mut r).filter(|s| s.host_us >= newest_host) else { continue };
                        newest_host = s.host_us;
                        if s.echo_us != 0 {
                            clock.add(s.echo_us, s.host_us, now);
                            self.meter.clock(clock.rtt_us, clock.offset_us);
                        }
                        frames.announce(s.last_frame, now);
                        news |= self.apply(s, now);
                    }
                    MSG_CURSOR_SHAPE => {
                        if shape.add(&mut r) {
                            self.lock().shape = Some(Arc::new(shape.image.clone()));
                            news = true;
                        }
                    }
                    _ => {}
                }
            }
            if news {
                self.wake();
            }
            if video > 0 {
                self.meter.received(video);
            }
            decoder_waits = sink.pump();
            if sink.failed() {
                frames.require_key();
            }
            let now = now_us();
            if now - last_rx > SILENCE_US {
                return heard;
            }

            // Losses are reported as soon as they are noticed, everything else on schedule.
            let nacks = frames.nacks(now, clock.rtt_us as u64, MAX_NACKS);
            let want_key = frames.want_key();
            let due = now - last_feedback >= FEEDBACK_US;
            if !due && nacks.is_empty() && want_key <= asked_for_key {
                continue;
            }
            asked_for_key = want_key;
            let settings = {
                let mut g = self.lock();
                input.clear();
                if due && (!g.pending.is_empty() || g.cursor.0 != g.state.map_or(0, |s| s.cursor_ack)) {
                    g.input(&mut input);
                }
                g.settings
            };
            out.message.clear();
            Feedback {
                client_us: now,
                highest_seq: highest,
                received,
                rtt_us: clock.rtt_us,
                have_shape: if shape.complete() { shape.image.id } else { 0 },
                want_key,
                max_width: settings.max_width,
                max_kbps: settings.max_kbps,
                hevc: settings.hevc,
                nacks,
            }
            .write(&mut out.message);
            peer.send(&out.message, &mut out.packet);
            if !input.is_empty() {
                peer.send(&input, &mut out.packet);
            }
            if due {
                last_feedback = now;
            }
        }
        heard
    }

    /// True if the interface has to hear about it.
    fn apply(&self, s: State, now: u64) -> bool {
        let mut g = self.lock();
        g.pending.retain(|e| e.id > s.input_ack);
        if s.cursor_ack == g.cursor.0 && now > g.moved_at + MOVE_SETTLES_US {
            // Clicks must land where the PC's cursor is, even if somebody moved the real mouse.
            (g.cursor.1, g.cursor.2) = (s.cursor_x, s.cursor_y);
        }
        let shown = |s: &State| (s.cursor_ack, s.cursor_visible, s.cursor_x, s.cursor_y, s.width, s.height);
        let new = g.state.as_ref().map(shown) != Some(shown(&s));
        g.state = Some(s);
        new | std::mem::take(&mut g.again)
    }
}

/// Lets this thread run before others. The number is Linux's "nice" value.
pub fn hurry(nice: i32) {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    // SAFETY: only changes the calling thread's own priority. Being refused is harmless.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, nice);
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = nice;
}
