//! A small phone stand-in used by the tests and the latency probe.
use crate::assembler::{Assembler, Complete};
use crate::crypto::{ClientHandshake, Opener, Psk, Sealer};
use crate::server::{bind_udp, now_us};
use crate::wire::*;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const HELLO_INTERVAL: Duration = Duration::from_millis(100);
const HELLO_LIFETIME: Duration = Duration::from_secs(5);
/// Longer round trips are leftovers from a suspended app, not measurements.
const MAX_RTT_US: u64 = 5_000_000;

pub struct Client {
    sock: UdpSocket,
    peer: SocketAddr,
    tx: Sealer,
    rx: Opener,
    pub asm: Assembler,
    pub state: State,
    pub rtt_us: u32,
    /// Host clock minus client clock, from the fastest round trip so far.
    pub offset_us: i64,
    best_rtt: u32,
    highest: u64,
    received: u32,
    last_feedback: u64,
    pub config: Feedback,
    pending: Vec<Event>,
    next_event: u32,
    cursor: (u32, u16, u16),
    pub shape: CursorShape,
    /// One flag per SHAPE_CHUNK, so that repeated chunks are not counted twice.
    shape_have: Vec<bool>,
    /// Fraction of incoming packets to throw away, to imitate bad Wi-Fi.
    pub drop: f64,
    rng: u64,
}

impl Client {
    fn new(sock: UdpSocket, peer: SocketAddr, tx: Sealer, rx: Opener) -> Self {
        Self {
            sock,
            peer,
            tx,
            rx,
            asm: Assembler::default(),
            state: State::default(),
            rtt_us: 0,
            offset_us: 0,
            best_rtt: u32::MAX,
            highest: 0,
            received: 0,
            last_feedback: 0,
            config: Feedback::default(),
            pending: Vec::new(),
            next_event: 1,
            cursor: (0, 0, 0),
            shape: CursorShape::default(),
            shape_have: Vec::new(),
            drop: 0.0,
            rng: 0x9e37_79b9_7f4a_7c15,
        }
    }

    pub fn connect(addrs: &[SocketAddr], psk: &Psk, timeout: Duration) -> io::Result<Self> {
        Self::connect_with_config(addrs, psk, timeout, Feedback::default())
    }

    /// Apply stream limits on the first feedback packet, as the phone does. A change
    /// after connecting can cause the host to open the encoder twice during startup.
    pub fn connect_with_config(
        addrs: &[SocketAddr], psk: &Psk, timeout: Duration, config: Feedback,
    ) -> io::Result<Self> {
        let sock = bind_udp("0.0.0.0:0".parse().unwrap())?;
        sock.set_read_timeout(Some(Duration::from_millis(100)))?;
        let mut hs = ClientHandshake::new(psk);
        let (mut born, mut next_send) = (Instant::now(), Instant::now());
        let end = Instant::now() + timeout;
        let mut buf = [0u8; 2048];
        while Instant::now() < end {
            // The host forgets a handshake that is not completed, so do not cling to an old one.
            if born.elapsed() > HELLO_LIFETIME {
                hs = ClientHandshake::new(psk);
                born = Instant::now();
            }
            // Paced by the clock and not by what arrives, so nobody can make us flood.
            if Instant::now() >= next_send {
                next_send = Instant::now() + HELLO_INTERVAL;
                for a in addrs {
                    let _ = sock.send_to(&hs.hello, a);
                }
            }
            let (n, from) = match sock.recv_from(&mut buf) {
                Ok(x) => x,
                Err(e) => {
                    // Windows returns at once with "connection reset" when nobody listens there.
                    if !matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    continue;
                }
            };
            if !hs.is_welcome(psk, &buf[..n]) {
                continue;
            }
            let (tx, rx) = hs.finish(psk, &buf[..n]).ok_or(io::ErrorKind::InvalidData)?;
            sock.set_read_timeout(Some(Duration::from_millis(1)))?;
            let mut c = Self::new(sock, from, tx, rx);
            c.config = config;
            c.feedback();
            return Ok(c);
        }
        Err(io::ErrorKind::TimedOut.into())
    }

    fn send(&self, plain: &[u8]) {
        let mut b = Vec::with_capacity(MAX_DATAGRAM);
        self.tx.seal(plain, &mut b);
        let _ = self.sock.send_to(&b, self.peer);
    }

    fn feedback(&mut self) {
        let now = now_us();
        self.last_feedback = now;
        let f = Feedback {
            client_us: now,
            highest_seq: self.highest,
            received: self.received,
            rtt_us: self.rtt_us,
            have_shape: if self.has_shape() { self.shape.id } else { 0 },
            want_key: self.asm.want_key(),
            nacks: self.asm.nacks(now, self.rtt_us as u64, MAX_NACKS),
            ..self.config.clone()
        };
        let mut m = Vec::new();
        f.write(&mut m);
        self.send(&m);
        if !self.pending.is_empty() {
            self.input();
        }
    }

    fn input(&self) {
        let (cursor_seq, x, y) = self.cursor;
        let mut m = Vec::new();
        Input { cursor_seq, x, y, events: self.pending.clone() }.write(&mut m);
        self.send(&m);
    }

    pub fn move_to(&mut self, x: u16, y: u16) {
        self.cursor = (self.cursor.0 + 1, x, y);
        self.input();
    }

    pub fn event(&mut self, kind: u8, code: u16, value: i32) -> u32 {
        let id = self.next_event;
        self.next_event += 1;
        self.pending.push(Event { id, kind, code, value, x: self.cursor.1, y: self.cursor.2 });
        self.input();
        id
    }

    /// True once every part of the current cursor image has arrived.
    pub fn has_shape(&self) -> bool {
        !self.shape_have.is_empty() && self.shape_have.iter().all(|h| *h)
    }

    pub fn bye(&self) {
        for _ in 0..3 {
            self.send(&[MSG_BYE]);
        }
    }

    /// Handles at most one packet and keeps the feedback going.
    pub fn poll(&mut self, out: &mut Vec<Complete>) {
        let mut buf = [0u8; 2048];
        if let Ok((n, _)) = self.sock.recv_from(&mut buf) {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            let dropped = (self.rng % 1_000_000) as f64 / 1e6 < self.drop;
            if !dropped {
                if let Some((seq, m)) = self.rx.open(&mut buf[..n]) {
                    self.highest = self.highest.max(seq);
                    self.received = self.received.wrapping_add(1);
                    let m = m.to_vec();
                    self.message(&m, out);
                }
            }
        }
        if now_us() - self.last_feedback > 8_000 {
            self.feedback();
        }
    }

    fn message(&mut self, m: &[u8], out: &mut Vec<Complete>) {
        let now = now_us();
        let mut r = Reader::new(&m[1..]);
        match m[0] {
            MSG_VIDEO => {
                if let Some(h) = VideoHeader::read(&mut r) {
                    self.asm.shard(h, r.rest(), now, out);
                }
            }
            MSG_STATE => {
                let Some(s) = State::read(&mut r) else { return };
                if s.host_us < self.state.host_us {
                    return;
                }
                if s.echo_us != 0 {
                    let rtt = now.saturating_sub(s.echo_us).min(MAX_RTT_US) as u32;
                    self.rtt_us = if self.rtt_us == 0 { rtt } else { ((self.rtt_us as u64 * 7 + rtt as u64) / 8) as u32 };
                    // Age the record slowly, or clock drift would spoil the offset within an hour.
                    self.best_rtt = self.best_rtt.saturating_add(1);
                    if rtt <= self.best_rtt {
                        self.best_rtt = rtt;
                        self.offset_us = s.host_us as i64 - (now as i64 - rtt as i64 / 2);
                    }
                }
                self.pending.retain(|e| e.id > s.input_ack);
                self.asm.announce(s.last_frame, now);
                self.state = s;
            }
            MSG_CURSOR_SHAPE => {
                let mut f = || Some((r.u32()?, r.u16()?, r.u16()?, r.u16()?, r.u16()?, r.u32()?));
                let Some((id, w, h, hx, hy, off)) = f() else { return };
                // Ids only grow, so a lower one is a late packet of a cursor already replaced.
                if id < self.shape.id || w == 0 || h == 0 || w > MAX_SHAPE_SIDE || h > MAX_SHAPE_SIDE {
                    return;
                }
                let (d, len) = (r.rest(), w as usize * h as usize * 4);
                if id > self.shape.id {
                    self.shape = CursorShape { id, width: w, height: h, hot_x: hx, hot_y: hy, bgra: vec![0; len] };
                    self.shape_have = vec![false; len.div_ceil(SHAPE_CHUNK)];
                }
                let off = off as usize;
                if len == self.shape.bgra.len()
                    && off < len
                    && off % SHAPE_CHUNK == 0
                    && d.len() == (len - off).min(SHAPE_CHUNK)
                {
                    self.shape.bgra[off..off + d.len()].copy_from_slice(d);
                    self.shape_have[off / SHAPE_CHUNK] = true;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> Client {
        let any = [3u8; 32];
        let sock = bind_udp("127.0.0.1:0".parse().unwrap()).unwrap();
        Client::new(sock, "127.0.0.1:9".parse().unwrap(), Sealer::new(&any), Opener::new(&any))
    }

    #[test]
    fn a_ping_answered_after_a_long_sleep_does_not_overflow() {
        // The app was suspended for 15 minutes with an answer waiting in the socket.
        let mut c = client();
        c.rtt_us = 900_000_000;
        let mut m = Vec::new();
        State { echo_us: now_us(), host_us: 1, ..Default::default() }.write(&mut m);
        c.message(&m, &mut Vec::new());
        assert!(c.rtt_us < 900_000_000);
    }

    #[test]
    fn oversized_or_stale_cursor_images_are_ignored() {
        let mut c = client();
        let part = |c: &mut Client, id: u32, w: u16, h: u16, off: u32, n: usize| {
            let mut m = vec![MSG_CURSOR_SHAPE];
            m.extend(id.to_le_bytes());
            for v in [w, h, 0, 0] {
                m.extend(v.to_le_bytes());
            }
            m.extend(off.to_le_bytes());
            m.extend(vec![1; n]);
            c.message(&m, &mut Vec::new());
        };
        part(&mut c, 1, 20_000, 20_000, 0, SHAPE_CHUNK);
        assert!(c.shape.bgra.is_empty(), "reserved {} MB", c.shape.bgra.len() >> 20);
        part(&mut c, 3, 10, 10, 0, 400);
        assert!(c.has_shape());
        part(&mut c, 2, 32, 32, 0, SHAPE_CHUNK); // left over from an older cursor
        assert!(c.has_shape() && c.shape.id == 3);
        part(&mut c, 4, 32, 32, 7, 100); // not on a chunk boundary
        part(&mut c, 4, 32, 32, u32::MAX, 100);
        assert!(!c.has_shape());
    }
}
