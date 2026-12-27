//! Host side networking: pairing check, one active phone, input, retransmits, rate control.
use crate::assembler::MAX_FRAME;
use crate::crypto::{accept_hello, Opener, Psk, Sealer, HANDSHAKE_LEN};
use crate::video::Frame;
use crate::wire::*;
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::{HashSet, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

const SESSION_TIMEOUT_US: u64 = 3_000_000;
const HISTORY: usize = 64;
/// Handshakes that were answered but not yet proven. They expire, so that a withheld packet
/// cannot bring one back much later.
const MAX_PENDING: usize = 4;
const PENDING_TIMEOUT_US: u64 = 30_000_000;
/// Handshakes remembered to tell a replayed HELLO from a new one.
const SEEN_HELLOS: usize = 4096;
/// Shards that may be repeated in one go; the allowance refills at twice the video bitrate.
const RESEND_BURST: f64 = 1024.0;
const LIMIT_KBPS: u32 = 200_000;
const MAX_RTT_US: u32 = 1_000_000;
const RATE_WINDOW_US: u64 = 200_000;
/// The lowest round trip is remembered for one to two of these periods.
const BASELINE_US: u64 = 2_000_000;
pub const MIN_KBPS: u32 = 1_500;
pub const START_KBPS: u32 = 15_000;
// A long round trip is a reason to probe capacity more gently, not a bandwidth
// limit. Fast remote paths can still climb to the user's full quality setting.
const REMOTE_RTT_US: u32 = 18_000;
const REMOTE_START_KBPS: u32 = 5_000;
/// The handshake alone can be this slow on Wi-Fi that was asleep. It is only a first guess.
const REMOTE_HANDSHAKE_US: u64 = 35_000;
/// So quick a round trip is no other city, whatever the first ones looked like.
const NEARBY_RTT_US: u32 = 12_000;
pub const DEFAULT_MAX_KBPS: u32 = 40_000;

/// Microseconds on this process's monotonic clock (never 0).
pub fn now_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64 + 1
}

pub fn bind_udp(addr: SocketAddr) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    let _ = s.set_send_buffer_size(4 << 20);
    let _ = s.set_recv_buffer_size(4 << 20);
    s.bind(&addr.into())?;
    Ok(s.into())
}

/// Equivalent to ws2tcpip.h's inline WSASetUdpSendMessageSize. Windows 10 2004 and
/// newer can split one send into separate datagrams, the last one possibly shorter.
#[cfg(windows)]
fn segment_video(sock: &UdpSocket) -> bool {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(socket: usize, level: i32, option: i32, value: *const u8, len: i32) -> i32;
    }
    const IPPROTO_UDP: i32 = 17;
    const UDP_SEND_MSG_SIZE: i32 = 2;
    let size = MAX_DATAGRAM as u32;
    // SAFETY: this borrowed socket and the DWORD containing the segment length both
    // outlive the synchronous call. Other messages already fit in one segment.
    unsafe { setsockopt(sock.as_raw_socket() as usize, IPPROTO_UDP, UDP_SEND_MSG_SIZE, (&raw const size).cast(), 4) == 0 }
}

/// Implemented by the PC host (real input) and by the test hosts (records calls).
pub trait Handler: Send + Sync + 'static {
    fn cursor_to(&self, x: u16, y: u16);
    fn event(&self, e: &Event);
    fn connected(&self, peer: SocketAddr);
    /// Must release every key and button that is still held.
    fn disconnected(&self);
}

#[derive(Default)]
struct Cursor {
    visible: bool,
    x: u16,
    y: u16,
    shape: Arc<CursorShape>,
}

struct Rate {
    kbps: f64,
    /// The phone is far away. Changes at most twice per route, because the encoder follows it.
    far: bool,
    startup_samples: u8,
    loss: f64,
    /// Lowest round trip in the current and the previous baseline period.
    baseline: [u32; 2],
    baseline_start: u64,
    worst_rtt: u32,
    window_start: u64,
    highest: u64,
    received: u32,
    bytes: u64,
}

impl Rate {
    fn new() -> Self {
        Self {
            kbps: START_KBPS as f64,
            far: false,
            startup_samples: 0,
            loss: 0.001,
            baseline: [u32::MAX; 2],
            baseline_start: now_us(),
            worst_rtt: 0,
            window_start: now_us(),
            highest: 0,
            received: 0,
            bytes: 0,
        }
    }

    /// A first guess, before the phone has reported any round trip. Without it the first picture
    /// is far too big for a long route and blocks it for seconds.
    fn handshake(&mut self, took_us: u64) {
        if took_us >= REMOTE_HANDSHAKE_US {
            self.far = true;
            self.kbps = self.kbps.min(REMOTE_START_KBPS as f64);
        }
    }

    /// The phone moved to another network: old round trips say nothing about the new path.
    fn route_changed(&mut self) {
        self.baseline = [u32::MAX; 2];
        self.worst_rtt = 0;
        self.startup_samples = 0;
    }

    /// `bytes` = everything sent to the phone so far.
    fn on_feedback(&mut self, f: &Feedback, now: u64, max: u32, bytes: u64) {
        if f.rtt_us > 0 {
            if now.saturating_sub(self.baseline_start) > BASELINE_US {
                self.baseline = [u32::MAX, self.baseline[0]];
                self.baseline_start = now;
            }
            self.baseline[0] = self.baseline[0].min(f.rtt_us);
            self.worst_rtt = self.worst_rtt.max(f.rtt_us);
            // Feedback normally arrives during encoder setup. Wait for more
            // than one report so an isolated slow start on Wi-Fi can clear.
            if self.startup_samples < 3 {
                self.startup_samples += 1;
                if self.startup_samples == 3 && self.baseline[0].min(self.baseline[1]) >= REMOTE_RTT_US {
                    self.far = true;
                    self.kbps = self.kbps.min(REMOTE_START_KBPS as f64);
                }
            }
            if self.far && self.startup_samples == 3 && self.baseline[0] < NEARBY_RTT_US {
                self.far = false;
                self.kbps = self.kbps.max((START_KBPS as f64).min(max as f64));
            }
        }
        let elapsed = now.saturating_sub(self.window_start);
        if elapsed >= RATE_WINDOW_US && f.highest_seq >= self.highest {
            let expected = (f.highest_seq - self.highest) as f64;
            let got = f.received.wrapping_sub(self.received) as f64;
            let loss = if expected > 0.0 { (1.0 - got / expected).clamp(0.0, 1.0) } else { 0.0 };
            self.loss = self.loss * 0.7 + loss * 0.3;
            // One lost packet out of twenty on an idle screen is chance, not a trend.
            let loss = if expected < 50.0 { 0.0 } else { loss };
            let base = self.baseline[0].min(self.baseline[1]);
            let remote = (REMOTE_RTT_US..u32::MAX).contains(&base);
            let queueing = self.worst_rtt.saturating_sub(base);
            // On a long route, a whole extra 60 Hz frame in the queue is already
            // expensive. Back off before retries and subsequent frames pile up.
            if remote && queueing > 30_000 {
                self.kbps *= 0.65;
            } else if queueing > 40_000 || loss > 0.10 {
                self.kbps *= 0.75;
            } else if remote && queueing > 12_000 {
                self.kbps *= 0.85;
            } else if loss > 0.04 && queueing > 10_000 {
                self.kbps *= 0.9;
            } else if loss <= 0.04 && queueing < (if remote { 7_000 } else { 15_000 }) {
                let start = if remote { REMOTE_START_KBPS } else { START_KBPS } as f64;
                let used = bytes.saturating_sub(self.bytes) as f64 * 8000.0 / elapsed as f64;
                if used * 3.0 >= self.kbps {
                    self.kbps *= if self.kbps < START_KBPS as f64 { 1.08 } else { 1.04 };
                } else if self.kbps < start {
                    // A quiet screen proves nothing about bandwidth: return to the start value only.
                    self.kbps = (self.kbps * 1.08).min(start);
                }
            }
            // Otherwise hold: loss without a growing queue is radio noise, and repair handles it.
            self.window_start = now;
            self.highest = f.highest_seq;
            self.received = f.received;
            self.bytes = bytes;
            self.worst_rtt = 0;
        }
        self.kbps = self.kbps.clamp(MIN_KBPS as f64, max.max(MIN_KBPS) as f64);
    }

    fn fec_group(&self) -> usize {
        match self.loss {
            l if l < 0.0005 => 0,
            l if l < 0.01 => 10,
            l if l < 0.04 => 5,
            _ => 3,
        }
    }
}

/// A sent frame, kept for repeats, with the time each shard last left.
struct Sent {
    frame: Arc<Frame>,
    at: Vec<u64>,
}

struct Allowance {
    shards: f64,
    updated: u64,
}

/// What the phone has said about the connection since somebody last asked, for the log.
#[derive(Default)]
struct Reports {
    round_trips: Vec<u32>,
    /// Highest packet number and number of packets received: now, and when last asked.
    now: (u64, u32),
    before: (u64, u32),
}

impl Reports {
    /// More than the phone reports between two lines of the log. Without anybody asking, it ends here.
    const MOST: usize = 4096;

    fn add(&mut self, f: &Feedback) {
        if f.rtt_us > 0 && self.round_trips.len() < Self::MOST {
            self.round_trips.push(f.rtt_us);
        }
        // Reports can overtake each other.
        if f.highest_seq >= self.now.0 {
            self.now = (f.highest_seq, f.received);
        }
    }

    fn take(&mut self) -> LinkReport {
        let packets = self.now.0 - self.before.0;
        let got = self.now.1.wrapping_sub(self.before.1) as u64;
        self.before = self.now;
        LinkReport { round_trips: std::mem::take(&mut self.round_trips), packets, lost: packets.saturating_sub(got) }
    }
}

pub struct LinkReport {
    /// To the phone and back, in microseconds, as smoothed by the phone.
    pub round_trips: Vec<u32>,
    /// Packets that the phone knows of, and how many of them have not arrived.
    pub packets: u64,
    pub lost: u64,
}

pub struct Session {
    tx: Sealer,
    peer: RwLock<SocketAddr>,
    frames: Mutex<VecDeque<Sent>>,
    resend: Mutex<Allowance>,
    bytes: AtomicU64,
    last_frame: AtomicU32,
    want_key: AtomicBool,
    last_key: AtomicU64,
    last_key_len: AtomicU64,
    input_ack: AtomicU32,
    cursor_ack: AtomicU32,
    last_rx: AtomicU64,
    shape_sent: Mutex<(u32, u64)>,
    max_width: AtomicU32,
    max_kbps: AtomicU32,
    hevc: AtomicBool,
    kbps: AtomicU32,
    far: AtomicBool,
    rate: Mutex<Rate>,
    link: Mutex<Reports>,
    alive: AtomicBool,
}

impl Session {
    fn new(tx: Sealer, peer: SocketAddr) -> Self {
        Self {
            tx,
            peer: RwLock::new(peer),
            frames: Default::default(),
            resend: Mutex::new(Allowance { shards: RESEND_BURST, updated: now_us() }),
            bytes: AtomicU64::new(0),
            last_frame: AtomicU32::new(0),
            want_key: AtomicBool::new(true),
            last_key: AtomicU64::new(0),
            last_key_len: AtomicU64::new(0),
            input_ack: AtomicU32::new(0),
            cursor_ack: AtomicU32::new(0),
            last_rx: AtomicU64::new(now_us()),
            shape_sent: Mutex::new((0, 0)),
            max_width: AtomicU32::new(0),
            max_kbps: AtomicU32::new(DEFAULT_MAX_KBPS),
            hevc: AtomicBool::new(false),
            kbps: AtomicU32::new(START_KBPS),
            far: AtomicBool::new(false),
            rate: Mutex::new(Rate::new()),
            link: Default::default(),
            alive: AtomicBool::new(true),
        }
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Relaxed)
    }
    /// True once per request; the caller must then produce a keyframe.
    pub fn take_key_request(&self) -> bool {
        self.want_key.swap(false, Relaxed)
    }
    pub fn key_requested(&self) -> bool {
        self.want_key.load(Relaxed)
    }
    pub fn request_key(&self) {
        self.want_key.store(true, Relaxed);
    }
    /// The highest bitrate kbps() can reach with the phone's current setting.
    pub fn max_kbps(&self) -> u32 {
        self.max_kbps.load(Relaxed)
    }

    pub fn kbps(&self) -> u32 {
        self.kbps.load(Relaxed)
    }
    pub fn max_width(&self) -> u32 {
        self.max_width.load(Relaxed)
    }
    /// The phone is not on this network: big pictures take too long to get there.
    pub fn far(&self) -> bool {
        self.far.load(Relaxed)
    }
    fn adopt(&self, rate: &Rate) {
        self.kbps.store(rate.kbps as u32, Relaxed);
        self.far.store(rate.far, Relaxed);
    }
    pub fn hevc(&self) -> bool {
        self.hevc.load(Relaxed)
    }
    /// How the connection has been since the last call.
    pub fn take_link(&self) -> LinkReport {
        self.link.lock().unwrap().take()
    }
    /// How long `len` bytes need to reach the phone and be confirmed. Repeating something big
    /// sooner than that only fills the queue of a slow link.
    fn delivery_us(&self, len: u64, rtt_us: u32) -> u64 {
        2 * rtt_us as u64 + (len * 8_000 / self.kbps().max(1) as u64).min(2_000_000)
    }
}

struct Pending {
    hello: [u8; HANDSHAKE_LEN],
    welcome: [u8; HANDSHAKE_LEN],
    /// Taken when the phone proves it knows the keys.
    session: Option<(Arc<Session>, Opener)>,
    born: u64,
    /// When the answer left. The phone's proof comes one round trip later.
    answered: u64,
}

/// Remembers the nonces of genuine HELLOs.
#[derive(Default)]
struct Seen {
    order: VecDeque<[u8; 16]>,
    set: HashSet<[u8; 16]>,
}

impl Seen {
    fn nonce(hello: &[u8]) -> [u8; 16] {
        hello[36..52].try_into().unwrap()
    }
    fn contains(&self, hello: &[u8]) -> bool {
        self.set.contains(&Self::nonce(hello))
    }
    fn insert(&mut self, hello: &[u8]) {
        if self.order.len() == SEEN_HELLOS {
            let oldest = self.order.pop_front().unwrap();
            self.set.remove(&oldest);
        }
        let n = Self::nonce(hello);
        if self.set.insert(n) {
            self.order.push_back(n);
        }
    }
}

struct Current {
    session: Arc<Session>,
    rx: Opener,
    /// Highest sequence number so far; only a newer packet may move the phone's address.
    top: u64,
}

pub struct Server {
    sock: UdpSocket,
    #[cfg(windows)]
    segment: AtomicBool,
    psk: Mutex<Psk>,
    /// Set when the key was replaced, until the network thread has dropped everybody.
    new_key: AtomicBool,
    /// No phone gets in while this is set.
    closed: AtomicBool,
    stopping: AtomicBool,
    handler: Arc<dyn Handler>,
    active: Mutex<Option<Arc<Session>>>,
    changed: Condvar,
    cursor: Mutex<Cursor>,
    size: AtomicU32,
}

impl Server {
    pub fn new(sock: UdpSocket, psk: Psk, handler: Arc<dyn Handler>) -> Arc<Self> {
        Arc::new(Self {
            #[cfg(windows)]
            segment: AtomicBool::new(segment_video(&sock)),
            sock,
            psk: Mutex::new(psk),
            new_key: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            handler,
            active: Mutex::new(None),
            changed: Condvar::new(),
            cursor: Default::default(),
            size: AtomicU32::new(0),
        })
    }

    /// Replaces the pairing key. Phones that know only the old one are cut off, within 200 ms.
    pub fn set_key(&self, psk: Psk) {
        let mut k = self.psk.lock().unwrap();
        *k = psk;
        self.new_key.store(true, SeqCst);
    }

    pub fn session(&self) -> Option<Arc<Session>> {
        self.active.lock().unwrap().clone()
    }

    /// Waits for a phone. None once `stop` has been called.
    pub fn next_session(&self) -> Option<Arc<Session>> {
        let mut g = self.active.lock().unwrap();
        loop {
            if self.stopping() {
                return None;
            }
            // One that has ended is about to be removed, and its successor will wake us.
            if let Some(s) = g.as_ref().filter(|s| s.alive()) {
                return Some(s.clone());
            }
            g = self.changed.wait(g).unwrap();
        }
    }

    /// The same for programs that never stop.
    pub fn wait_session(&self) -> Arc<Session> {
        self.next_session().expect("the server was stopped")
    }

    /// Whether phones may connect. Closing ends the present session at once, even if the host opens
    /// again right away; the handler hears of it within 200 ms.
    pub fn set_open(&self, open: bool) {
        self.refuse(&self.closed, !open);
    }

    /// Ends the session and `next_session` at once and for good, and `run` within 200 ms.
    pub fn stop(&self) {
        self.refuse(&self.stopping, true);
    }

    /// Under the lock that `admit` takes too, so that no phone slips in between, and so that nobody
    /// misses the call between looking and falling asleep in `next_session`.
    fn refuse(&self, flag: &AtomicBool, on: bool) {
        let g = self.active.lock().unwrap();
        flag.store(on, SeqCst);
        if let Some(s) = g.as_ref().filter(|_| on) {
            s.alive.store(false, Relaxed);
        }
        self.changed.notify_all();
    }

    /// Makes this the active session, unless the host was stopped or closed in the meantime.
    fn admit(&self, s: &Arc<Session>) -> bool {
        let mut g = self.active.lock().unwrap();
        if self.stopping() || self.closed.load(SeqCst) {
            return false;
        }
        *g = Some(s.clone());
        self.changed.notify_all();
        true
    }

    pub fn stopping(&self) -> bool {
        self.stopping.load(SeqCst)
    }

    pub fn set_size(&self, w: u32, h: u32) {
        self.size.store(w << 16 | h, Relaxed);
    }

    pub fn set_cursor_pos(&self, visible: bool, x: u16, y: u16) {
        let mut c = self.cursor.lock().unwrap();
        if (c.visible, c.x, c.y) != (visible, x, y) {
            (c.visible, c.x, c.y) = (visible, x, y);
            drop(c);
            if let Some(s) = self.session() {
                self.send_state(&s, 0);
            }
        }
    }

    pub fn set_cursor_shape(&self, mut shape: CursorShape) {
        let (w, h) = (shape.width, shape.height);
        // The phone refuses these, and would keep asking for them.
        if w == 0 || h == 0 || w > MAX_SHAPE_SIDE || h > MAX_SHAPE_SIDE || shape.bgra.len() != w as usize * h as usize * 4 {
            return;
        }
        {
            let mut c = self.cursor.lock().unwrap();
            shape.id = c.shape.id;
            if *c.shape == shape {
                return;
            }
            shape.id += 1;
            c.shape = Arc::new(shape);
        }
        if let Some(s) = self.session() {
            self.send_shape(&s);
            self.send_state(&s, 0);
        }
    }

    fn send(&self, s: &Session, plain: &[u8], buf: &mut Vec<u8>) {
        s.tx.seal(plain, buf);
        s.bytes.fetch_add(buf.len() as u64, Relaxed);
        let peer = *s.peer.read().unwrap();
        // A full buffer or a vanished route is just packet loss; the protocol recovers.
        let _ = self.sock.send_to(buf, peer);
    }

    /// Batch only the initial frame sends. State and loss repairs keep their own direct sends.
    /// Every shard is sealed separately so packet boundaries and retransmissions are unchanged.
    #[cfg(windows)]
    fn send_batch(&self, s: &Session, batch: &[u8]) {
        s.bytes.fetch_add(batch.len() as u64, Relaxed);
        let peer = *s.peer.read().unwrap();
        if self.sock.send_to(batch, peer).is_err() && batch.len() > MAX_DATAGRAM {
            // A route may reject segmentation even if the socket accepted the option.
            self.segment.store(false, Relaxed);
            for packet in batch.chunks(MAX_DATAGRAM) {
                let _ = self.sock.send_to(packet, peer);
            }
        }
    }

    fn send_state(&self, s: &Session, echo_us: u64) {
        let size = self.size.load(Relaxed);
        let state = {
            let c = self.cursor.lock().unwrap();
            State {
                echo_us,
                host_us: now_us(),
                input_ack: s.input_ack.load(Relaxed),
                cursor_ack: s.cursor_ack.load(Relaxed),
                last_frame: s.last_frame.load(Relaxed),
                cursor_visible: c.visible,
                cursor_shape: c.shape.id,
                cursor_x: c.x,
                cursor_y: c.y,
                width: (size >> 16) as u16,
                height: size as u16,
                kbps: s.kbps(),
            }
        };
        let mut m = Vec::with_capacity(64);
        state.write(&mut m);
        self.send(s, &m, &mut Vec::with_capacity(128));
    }

    fn send_shape(&self, s: &Session) {
        let shape = self.cursor.lock().unwrap().shape.clone();
        if shape.id == 0 {
            return;
        }
        *s.shape_sent.lock().unwrap() = (shape.id, now_us());
        let mut buf = Vec::with_capacity(MAX_DATAGRAM);
        for c in shape.chunks() {
            self.send(s, &c, &mut buf);
        }
    }

    /// Encrypts and sends one encoded frame. Call from a single thread.
    pub fn send_frame(&self, s: &Session, data: Vec<u8>, key: bool, hevc: bool, capture_us: u64, encode_us: u32) {
        if data.is_empty() {
            return;
        }
        if data.len() > MAX_FRAME {
            // The phone would refuse it, so later frames need a new starting point.
            s.request_key();
            return;
        }
        let id = s.last_frame.load(Relaxed) + 1;
        let flags = if key { FLAG_KEY } else { 0 } | if hevc { FLAG_HEVC } else { 0 };
        let group = s.rate.lock().unwrap().fec_group();
        let frame = Arc::new(Frame::new(id, flags, capture_us, encode_us, data, group));
        {
            let mut h = s.frames.lock().unwrap();
            if h.len() == HISTORY {
                h.pop_front();
            }
            h.push_back(Sent { at: vec![now_us(); frame.shards() as usize], frame: frame.clone() });
        }
        if key {
            s.last_key_len.store(frame.data.len() as u64, Relaxed);
            s.last_key.store(now_us(), Relaxed);
        }
        let (mut plain, mut buf) = (Vec::with_capacity(MAX_DATAGRAM), Vec::with_capacity(MAX_DATAGRAM));
        #[cfg(windows)]
        let mut batch = Vec::new();
        for i in 0..frame.shards() {
            plain.clear();
            frame.write_shard(i, &mut plain);
            #[cfg(windows)]
            if !batch.is_empty() || (frame.header.count > 1 && self.segment.load(Relaxed)) {
                // Limit the burst and time to the first send, even on a large keyframe.
                const GROUP: usize = 16;
                if batch.capacity() == 0 {
                    batch.reserve_exact(GROUP.min(frame.shards() as usize) * MAX_DATAGRAM);
                }
                s.tx.seal(&plain, &mut buf);
                batch.extend_from_slice(&buf);
                // A short data shard must end its batch, even if parity follows.
                if buf.len() < MAX_DATAGRAM || batch.len() == GROUP * MAX_DATAGRAM || i + 1 == frame.shards() {
                    self.send_batch(s, &batch);
                    batch.clear();
                }
                continue;
            }
            self.send(s, &plain, &mut buf);
        }
        // Announce it last, or the phone would ask again for what is still on its way.
        s.last_frame.store(id, Relaxed);
    }

    /// Repeats what the phone asks for, within limits: a shard not twice per round trip, and in
    /// total no more than the allowance.
    fn resend(&self, s: &Session, nacks: &[(u32, u16)], rtt_us: u32) {
        if nacks.is_empty() {
            return;
        }
        let now = now_us();
        let mut allowance = s.resend.lock().unwrap();
        let refill = s.kbps() as f64 * 2.0 / 8.0 * 1000.0 / MAX_DATAGRAM as f64 / 1e6;
        allowance.shards = (allowance.shards + now.saturating_sub(allowance.updated) as f64 * refill).min(RESEND_BURST);
        allowance.updated = now;
        let wait = (rtt_us as u64 * 3 / 4).max(1_000);
        let mut todo = Vec::new();
        {
            let mut frames = s.frames.lock().unwrap();
            'all: for &(id, shard) in nacks {
                let Some(sent) = frames.iter_mut().find(|f| f.frame.header.frame == id) else { continue };
                let range = if shard == ALL_SHARDS { 0..sent.frame.header.count } else { shard..shard.saturating_add(1) };
                for i in range {
                    let Some(at) = sent.at.get_mut(i as usize) else { break };
                    if now.saturating_sub(*at) < wait {
                        continue;
                    }
                    if allowance.shards < 1.0 {
                        break 'all;
                    }
                    allowance.shards -= 1.0;
                    *at = now;
                    todo.push((sent.frame.clone(), i));
                }
            }
        }
        drop(allowance);
        let (mut plain, mut buf) = (Vec::with_capacity(MAX_DATAGRAM), Vec::with_capacity(MAX_DATAGRAM));
        for (frame, i) in todo {
            plain.clear();
            frame.write_shard(i, &mut plain);
            self.send(s, &plain, &mut buf);
        }
    }

    fn end(&self, s: &Arc<Session>) {
        s.alive.store(false, Relaxed);
        let mut g = self.active.lock().unwrap();
        if g.as_ref().is_some_and(|a| Arc::ptr_eq(a, s)) {
            *g = None;
            drop(g);
            self.handler.disconnected();
        }
    }

    fn on_message(&self, s: &Arc<Session>, m: &[u8]) {
        let mut r = Reader::new(&m[1..]);
        match m[0] {
            MSG_INPUT => {
                let Some(i) = Input::read(&mut r) else { return };
                let mut applied = false;
                for e in &i.events {
                    if e.id > s.input_ack.load(Relaxed) {
                        self.handler.event(e);
                        s.input_ack.store(e.id, Relaxed);
                        applied = true;
                    }
                }
                // A click is made where it happened, so put the cursor back afterwards even if
                // this position was already known.
                let ack = s.cursor_ack.load(Relaxed);
                if i.cursor_seq > ack || (applied && i.cursor_seq == ack && ack != 0) {
                    self.handler.cursor_to(i.x, i.y);
                    s.cursor_ack.store(i.cursor_seq, Relaxed);
                }
                if !i.events.is_empty() {
                    self.send_state(s, 0);
                }
            }
            MSG_FEEDBACK => {
                let Some(mut f) = Feedback::read(&mut r) else { return };
                f.rtt_us = f.rtt_us.min(MAX_RTT_US);
                self.send_state(s, f.client_us);
                self.resend(s, &f.nacks, f.rtt_us);
                let max = if f.max_kbps == 0 { DEFAULT_MAX_KBPS } else { f.max_kbps.min(LIMIT_KBPS) };
                s.max_kbps.store(max, Relaxed);
                s.max_width.store(f.max_width as u32, Relaxed);
                s.hevc.store(f.hevc, Relaxed);
                let now = now_us();
                // A count beyond what was sent is nonsense and would freeze the rate control.
                if f.highest_seq <= s.tx.sent() {
                    s.link.lock().unwrap().add(&f);
                    let mut rate = s.rate.lock().unwrap();
                    rate.on_feedback(&f, now, max, s.bytes.load(Relaxed));
                    s.adopt(&rate);
                }
                // The video thread may stamp these after `now` was read, hence saturating_sub.
                let key_age = now.saturating_sub(s.last_key.load(Relaxed));
                if f.want_key && key_age > 80_000 + s.delivery_us(s.last_key_len.load(Relaxed), f.rtt_us) {
                    s.request_key();
                }
                let (id, len) = {
                    let c = self.cursor.lock().unwrap();
                    (c.shape.id, c.shape.bgra.len() as u64)
                };
                if f.have_shape != id {
                    let (sent, at) = *s.shape_sent.lock().unwrap();
                    if sent != id || now.saturating_sub(at) > 50_000 + s.delivery_us(len, f.rtt_us) {
                        self.send_shape(s);
                    }
                }
            }
            MSG_BYE => self.end(s),
            _ => {}
        }
    }

    /// Receive loop; runs until `stop` or until the socket breaks. Give it a high-priority thread.
    pub fn run(self: &Arc<Self>) -> io::Result<()> {
        self.sock.set_read_timeout(Some(Duration::from_millis(200)))?;
        let mut buf = [0u8; 2048];
        let mut pending: VecDeque<Pending> = VecDeque::new();
        let mut seen = Seen::default();
        let mut current: Option<Current> = None;
        let mut failures = 0;
        loop {
            let now = now_us();
            if let Some(c) = &current {
                if now.saturating_sub(c.session.last_rx.load(Relaxed)) > SESSION_TIMEOUT_US {
                    self.end(&c.session);
                    current = None;
                }
            }
            while pending.front().is_some_and(|p| now.saturating_sub(p.born) > PENDING_TIMEOUT_US) {
                pending.pop_front();
            }
            let received = self.sock.recv_from(&mut buf);
            let stopping = self.stopping();
            let closed = stopping || self.closed.load(SeqCst);
            let reset = self.new_key.swap(false, SeqCst) || closed;
            if reset {
                pending.clear();
            }
            // Checked after the wait, so that a packet of a session that has just been ended does
            // nothing any more.
            if let Some(c) = current.take_if(|c| reset || !c.session.alive()) {
                self.end(&c.session);
            }
            if stopping {
                return Ok(());
            }
            let (n, from) = match received {
                Ok(x) => {
                    failures = 0;
                    x
                }
                Err(e) => match e.kind() {
                    // Windows reports ICMP "port unreachable" from a past send as a receive error,
                    // and an oversized datagram as WSAEMSGSIZE (10040). Neither concerns us.
                    io::ErrorKind::WouldBlock
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::Interrupted => continue,
                    _ if e.raw_os_error() == Some(10040) => continue,
                    // Networks come and go when a laptop sleeps or changes Wi-Fi.
                    _ if failures < 200 => {
                        failures += 1;
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    _ => {
                        // Never leave with a key held down.
                        if let Some(c) = &current {
                            self.end(&c.session);
                        }
                        return Err(e);
                    }
                },
            };
            let pkt = &mut buf[..n];
            match pkt.first() {
                Some(&KIND_HELLO) if n == HANDSHAKE_LEN && !closed => {
                    // The phone tries every known address at once, so the same HELLO may arrive
                    // several times over different routes and must get the same answer.
                    if let Some(p) = pending.iter().find(|p| p.hello[..] == *pkt) {
                        let _ = self.sock.send_to(&p.welcome, from);
                    } else if seen.contains(pkt) {
                        // A recording of an old handshake.
                    } else if let Some((welcome, tx, rx)) = {
                        let k = *self.psk.lock().unwrap();
                        accept_hello(&k, pkt)
                    } {
                        let _ = self.sock.send_to(&welcome, from);
                        seen.insert(pkt);
                        if pending.len() == MAX_PENDING {
                            pending.pop_front();
                        }
                        pending.push_back(Pending {
                            hello: (&*pkt).try_into().unwrap(),
                            welcome,
                            session: Some((Arc::new(Session::new(tx, from)), rx)),
                            born: now,
                            answered: now_us(),
                        });
                    }
                }
                Some(&KIND_DATA) => {
                    let mut copy = [0u8; 2048];
                    copy[..n].copy_from_slice(pkt);
                    if let Some(c) = current.as_mut() {
                        if let Some((seq, m)) = c.rx.open(pkt) {
                            let s = c.session.clone();
                            s.last_rx.store(now_us(), Relaxed);
                            if seq > c.top {
                                c.top = seq;
                                if *s.peer.read().unwrap() != from {
                                    *s.peer.write().unwrap() = from;
                                    s.rate.lock().unwrap().route_changed();
                                }
                            }
                            self.on_message(&s, m);
                            continue;
                        }
                    }
                    for i in 0..pending.len() {
                        let Some((_, rx)) = pending[i].session.as_mut() else { continue };
                        let mut attempt = copy;
                        let Some((seq, m)) = rx.open(&mut attempt[..n]) else { continue };
                        let (s, rx) = pending[i].session.take().unwrap();
                        // Older unfinished handshakes must not take over later.
                        for p in pending.iter_mut().take(i) {
                            p.session = None;
                        }
                        s.last_rx.store(now_us(), Relaxed);
                        *s.peer.write().unwrap() = from;
                        {
                            let mut rate = s.rate.lock().unwrap();
                            rate.handshake(now_us().saturating_sub(pending[i].answered));
                            s.adopt(&rate);
                        }
                        if let Some(old) = current.take() {
                            self.end(&old.session);
                        }
                        if !self.admit(&s) {
                            break;
                        }
                        current = Some(Current { session: s.clone(), rx, top: seq });
                        self.handler.connected(from);
                        self.on_message(&s, m);
                        break;
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Quiet;
    impl Handler for Quiet {
        fn cursor_to(&self, _: u16, _: u16) {}
        fn event(&self, _: &Event) {}
        fn connected(&self, _: SocketAddr) {}
        fn disconnected(&self) {}
    }

    fn setup() -> (Arc<Server>, Arc<Session>) {
        let sock = bind_udp("127.0.0.1:0".parse().unwrap()).unwrap();
        let peer = sock.local_addr().unwrap();
        now_us();
        std::thread::sleep(Duration::from_millis(5));
        (Server::new(sock, [1; 32], Arc::new(Quiet)), Arc::new(Session::new(Sealer::new(&[2; 32]), peer)))
    }

    #[cfg(windows)]
    mod video_send;
    mod rate_bench;

    fn feedback(srv: &Server, s: &Arc<Session>, f: Feedback) {
        let mut m = Vec::new();
        f.write(&mut m);
        srv.on_message(s, &m);
    }

    #[test]
    fn keyframe_sent_this_instant_is_not_requested_again() {
        // The video thread may stamp the keyframe after this thread read the clock.
        let (srv, s) = setup();
        s.take_key_request();
        s.last_key.store(now_us() + 50_000, Relaxed);
        feedback(&srv, &s, Feedback { want_key: true, ..Default::default() });
        assert!(!s.key_requested());
        *s.shape_sent.lock().unwrap() = (0, now_us() + 50_000);
        feedback(&srv, &s, Feedback { have_shape: 9, ..Default::default() });
    }

    #[test]
    fn a_far_phone_is_noticed_at_once_and_a_near_one_is_not_kept_small() {
        let say = |r: &mut Rate, rtt_us| r.on_feedback(&Feedback { rtt_us, ..Default::default() }, now_us(), DEFAULT_MAX_KBPS, 0);
        // Another city.
        let mut r = Rate::new();
        r.handshake(110_000);
        assert!(r.far && r.kbps == REMOTE_START_KBPS as f64);
        (0..5).for_each(|_| say(&mut r, 110_000));
        assert!(r.far && r.kbps <= REMOTE_START_KBPS as f64);
        // The same Wi-Fi, only asleep during the handshake.
        let mut r = Rate::new();
        r.handshake(90_000);
        say(&mut r, 60_000);
        say(&mut r, 9_000);
        assert!(r.far, "one report is not enough");
        say(&mut r, 4_000);
        assert!(!r.far && r.kbps == START_KBPS as f64);
        // Later delays are a full queue and not another city.
        (0..50).for_each(|_| say(&mut r, 80_000));
        assert!(!r.far);
        // Until the phone moves to another network.
        r.route_changed();
        (0..3).for_each(|_| say(&mut r, 80_000));
        assert!(r.far);
        // The ordinary case never becomes small.
        let mut r = Rate::new();
        r.handshake(6_000);
        (0..5).for_each(|_| say(&mut r, 3_000));
        assert!(!r.far && r.kbps == START_KBPS as f64);
    }

    #[test]
    fn the_log_learns_how_the_connection_is() {
        let mut l = Reports::default();
        let mut hear = |highest_seq, received, rtt_us| l.add(&Feedback { highest_seq, received, rtt_us, ..Default::default() });
        // The phone does not know the round trip yet.
        hear(10, 10, 0);
        hear(100, 97, 5_000);
        // This one was overtaken.
        hear(50, 50, 7_000);
        let r = l.take();
        assert_eq!((r.round_trips, r.packets, r.lost), (vec![5_000, 7_000], 100, 3));
        // Late packets can make up for more than was lost since.
        l.add(&Feedback { highest_seq: 110, received: 110, rtt_us: 6_000, ..Default::default() });
        let r = l.take();
        assert_eq!((r.round_trips, r.packets, r.lost), (vec![6_000], 10, 0));
        let r = l.take();
        assert_eq!((r.round_trips.len(), r.packets, r.lost), (0, 0, 0));
        for _ in 0..2 * Reports::MOST {
            l.add(&Feedback { rtt_us: 1, ..Default::default() });
        }
        assert_eq!(l.take().round_trips.len(), Reports::MOST);
    }

    #[test]
    fn slow_link_gets_time_to_deliver_a_keyframe() {
        let (srv, s) = setup();
        s.take_key_request();
        s.kbps.store(MIN_KBPS, Relaxed);
        s.rate.lock().unwrap().kbps = MIN_KBPS as f64;
        // 150 KB at 1.5 Mbit/s takes 800 ms; asking for more keyframes meanwhile only adds load.
        srv.send_frame(&s, vec![0; 150_000], true, false, 0, 0);
        std::thread::sleep(Duration::from_millis(200));
        feedback(&srv, &s, Feedback { want_key: true, rtt_us: 20_000, ..Default::default() });
        assert!(!s.key_requested());
    }

    #[test]
    fn a_phone_that_comes_too_late_is_not_admitted() {
        // stop() and set_open() may come between a phone's last packet and its session.
        let (srv, s) = setup();
        srv.set_open(false);
        assert!(!srv.admit(&s) && srv.session().is_none());
        srv.set_open(true);
        assert!(srv.admit(&s) && s.alive());
        srv.stop();
        assert!(!s.alive() && srv.next_session().is_none());
        srv.end(&s);
        assert!(!srv.admit(&s) && srv.session().is_none());
    }

    #[test]
    fn absurd_limits_are_clamped() {
        let (srv, s) = setup();
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(210));
            feedback(&srv, &s, Feedback { max_kbps: u32::MAX, rtt_us: u32::MAX, highest_seq: u64::MAX, ..Default::default() });
        }
        s.rate.lock().unwrap().kbps = 1e12;
        std::thread::sleep(Duration::from_millis(210));
        feedback(&srv, &s, Feedback { max_kbps: u32::MAX, rtt_us: 1000, highest_seq: 1, received: 1, ..Default::default() });
        assert!(s.kbps().checked_mul(1000).is_some(), "{} kbit/s overflows in bit/s", s.kbps());
        // A wrecked rtt value must not switch keyframes off for good.
        s.take_key_request();
        s.last_key.store(1, Relaxed);
        while now_us() < 2_500_000 {
            std::thread::sleep(Duration::from_millis(50));
        }
        feedback(&srv, &s, Feedback { want_key: true, rtt_us: u32::MAX, ..Default::default() });
        assert!(s.key_requested());
    }

    /// Feeds the rate control one report per 10 ms for `secs`.
    struct Link {
        rate: Rate,
        now: u64,
        seq: u64,
        got: f64,
        bytes: u64,
    }

    impl Link {
        fn new() -> Self {
            let (_, s) = setup();
            let s = Arc::into_inner(s).unwrap();
            let mut rate = s.rate.into_inner().unwrap();
            rate.window_start = 0;
            Self { rate, now: 1_000_000, seq: 0, got: 0.0, bytes: 0 }
        }
        /// `load` = share of the target bitrate that is really being sent.
        fn run(&mut self, secs: f64, rtt_ms: f64, loss: f64, load: f64) -> f64 {
            for _ in 0..(secs * 100.0) as u32 {
                self.now += 10_000;
                self.seq += 20;
                self.got += 20.0 * (1.0 - loss);
                self.bytes += (self.rate.kbps * load * 1.25) as u64; // 10 ms worth
                let f = Feedback { highest_seq: self.seq, received: self.got as u32, rtt_us: (rtt_ms * 1000.0) as u32, ..Default::default() };
                self.report(&f);
                assert!(self.rate.kbps.is_finite());
            }
            self.rate.kbps
        }
        fn report(&mut self, f: &Feedback) {
            self.rate.on_feedback(f, self.now, DEFAULT_MAX_KBPS, self.bytes);
        }
    }

    #[test]
    fn long_routes_probe_under_load_and_still_reach_full_quality() {
        let mut l = Link::new();
        assert_eq!(l.run(1.0, 24.0, 0.0, 0.01), REMOTE_START_KBPS as f64);
        assert_eq!(l.run(15.0, 24.0, 0.0, 0.9), DEFAULT_MAX_KBPS as f64);
        let before = l.rate.kbps;
        assert!(l.run(0.3, 40.0, 0.0, 0.9) < before);
        l.rate.route_changed();
        for _ in 0..3 {
            l.report(&Feedback { rtt_us: 31_000, ..Default::default() });
        }
        assert!(l.rate.kbps <= REMOTE_START_KBPS as f64);
    }

    #[test]
    fn startup_obeys_user_cap_and_does_not_throttle_lan_jitter() {
        let mut l = Link::new();
        l.report(&Feedback { rtt_us: 25_000, ..Default::default() });
        l.report(&Feedback { rtt_us: 3_000, ..Default::default() });
        l.report(&Feedback { rtt_us: 20_000, ..Default::default() });
        assert_eq!(l.rate.kbps, START_KBPS as f64);
        l.rate.route_changed();
        for _ in 0..3 {
            l.rate.on_feedback(&Feedback { rtt_us: 20_000, ..Default::default() }, l.now, 3_000, 0);
        }
        assert_eq!(l.rate.kbps, 3_000.0);
    }

    #[test]
    fn good_link_reaches_full_quality_when_needed() {
        assert_eq!(Link::new().run(12.0, 3.0, 0.0, 0.9), DEFAULT_MAX_KBPS as f64);
    }

    #[test]
    fn recovers_after_a_loss_burst() {
        let mut l = Link::new();
        l.run(2.0, 5.0, 0.3, 0.9);
        assert!(l.rate.kbps < 5_000.0);
        assert!(l.run(10.0, 5.0, 0.0, 0.9) >= START_KBPS as f64);
    }

    #[test]
    fn random_wifi_loss_does_not_ruin_the_picture() {
        // Loss without any queue is radio noise, not congestion; repair handles it.
        assert!(Link::new().run(15.0, 5.0, 0.06, 0.9) >= START_KBPS as f64 * 0.8);
    }

    #[test]
    fn a_queue_slows_the_stream_down() {
        let mut l = Link::new();
        l.run(1.0, 10.0, 0.0, 0.9);
        assert!(l.run(1.0, 120.0, 0.0, 0.9) < 6_000.0);
    }

    #[test]
    fn longer_route_is_not_mistaken_for_a_queue_forever() {
        // Tailscale may switch from a direct path to a relay under an unchanged address.
        let mut l = Link::new();
        l.run(5.0, 3.0, 0.0, 0.9);
        assert!(l.run(15.0, 70.0, 0.0, 0.9) >= START_KBPS as f64 * 0.8, "{}", l.rate.kbps);
    }

    #[test]
    fn idle_screen_does_not_prove_bandwidth() {
        assert!(Link::new().run(30.0, 40.0, 0.0, 0.01) <= START_KBPS as f64);
    }

    #[test]
    fn counters_may_wrap() {
        let mut l = Link::new();
        l.got = u32::MAX as f64 - 500.0;
        l.rate.received = u32::MAX - 500;
        let before = l.rate.kbps;
        for _ in 0..200 {
            l.now += 10_000;
            l.seq += 20;
            l.got += 20.0;
            let f = Feedback { highest_seq: l.seq, received: l.got as u64 as u32, rtt_us: 3000, ..Default::default() };
            l.report(&f);
        }
        assert!(l.rate.kbps >= before);
    }
}
