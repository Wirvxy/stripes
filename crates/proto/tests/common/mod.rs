//! Test bench: a recording host, a hand-driven phone and a UDP relay that misbehaves on demand.
#![allow(dead_code)]
use proto::crypto::{random, ClientHandshake, Opener, Psk, Sealer};
use proto::server::{bind_udp, Handler, Server};
use proto::wire::*;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    pub fn chance(&mut self, p: f64) -> bool {
        (self.next() % 1_000_000) as f64 / 1e6 < p
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    Move(u16, u16),
    Event(Event),
    Up,
    Down,
}

#[derive(Default)]
pub struct Recorder(pub Mutex<Vec<Call>>);

impl Recorder {
    pub fn calls(&self) -> Vec<Call> {
        self.0.lock().unwrap().clone()
    }
    pub fn events(&self) -> Vec<u32> {
        self.calls().iter().filter_map(|c| if let Call::Event(e) = c { Some(e.id) } else { None }).collect()
    }
    /// The Up and Down calls only.
    pub fn sessions(&self) -> Vec<Call> {
        self.calls().into_iter().filter(|c| matches!(c, Call::Up | Call::Down)).collect()
    }
}

impl Handler for Recorder {
    fn cursor_to(&self, x: u16, y: u16) {
        self.0.lock().unwrap().push(Call::Move(x, y));
    }
    fn event(&self, e: &Event) {
        self.0.lock().unwrap().push(Call::Event(*e));
    }
    fn connected(&self, _: SocketAddr) {
        self.0.lock().unwrap().push(Call::Up);
    }
    fn disconnected(&self) {
        self.0.lock().unwrap().push(Call::Down);
    }
}

pub struct Host {
    pub server: Arc<Server>,
    pub log: Arc<Recorder>,
    pub addr: SocketAddr,
    pub psk: Psk,
}

pub fn local() -> UdpSocket {
    bind_udp("127.0.0.1:0".parse().unwrap()).unwrap()
}

pub fn host() -> Host {
    let psk = random::<32>();
    let sock = local();
    let addr = sock.local_addr().unwrap();
    let log = Arc::new(Recorder::default());
    let server = Server::new(sock, psk, log.clone());
    let s = server.clone();
    std::thread::spawn(move || s.run().unwrap());
    Host { server, log, addr, psk }
}

pub fn wait(what: &str, limit: Duration, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + limit;
    while !ok() {
        assert!(Instant::now() < end, "timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A phone whose every datagram is under the test's control.
pub struct Raw {
    pub sock: UdpSocket,
    pub host: SocketAddr,
    pub tx: Sealer,
    pub rx: Opener,
}

pub fn recv(sock: &UdpSocket, ms: u64) -> Option<Vec<u8>> {
    sock.set_read_timeout(Some(Duration::from_millis(ms))).unwrap();
    let mut b = [0u8; 2048];
    sock.recv_from(&mut b).ok().map(|(n, _)| b[..n].to_vec())
}

impl Raw {
    pub fn finish(sock: UdpSocket, host: SocketAddr, hs: ClientHandshake, psk: &Psk, welcome: &[u8]) -> Self {
        let (tx, rx) = hs.finish(psk, welcome).expect("welcome must verify");
        Self { sock, host, tx, rx }
    }

    /// HELLO and WELCOME only: the host still counts this phone as unproven.
    pub fn handshake(h: &Host) -> Self {
        let (sock, hs) = (local(), ClientHandshake::new(&h.psk));
        sock.send_to(&hs.hello, h.addr).unwrap();
        let welcome = recv(&sock, 1000).expect("welcome");
        Self::finish(sock, h.addr, hs, &h.psk, &welcome)
    }

    pub fn connect(h: &Host) -> Self {
        let mut r = Self::handshake(h);
        r.feedback(Feedback::default());
        assert!(r.recv(1000).is_some(), "no answer to the first feedback");
        r
    }

    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        self.tx.seal(plain, &mut b);
        b
    }

    pub fn send(&self, plain: &[u8]) {
        self.sock.send_to(&self.seal(plain), self.host).unwrap();
    }

    pub fn feedback(&self, f: Feedback) {
        let mut m = Vec::new();
        f.write(&mut m);
        self.send(&m);
    }

    pub fn recv(&mut self, ms: u64) -> Option<Vec<u8>> {
        self.recv_seq(ms).map(|(_, m)| m)
    }

    pub fn recv_seq(&mut self, ms: u64) -> Option<(u64, Vec<u8>)> {
        let mut b = recv(&self.sock, ms)?;
        self.rx.open(&mut b).map(|(s, m)| (s, m.to_vec()))
    }

    pub fn drain(&mut self, quiet_ms: u64) -> Vec<Vec<u8>> {
        let mut v = Vec::new();
        while let Some(m) = self.recv(quiet_ms) {
            v.push(m);
        }
        v
    }
}

#[derive(Clone, Copy, Default)]
pub struct Rules {
    pub drop: f64,
    pub duplicate: f64,
    /// Each packet waits a random time in this range, which also reorders.
    pub delay_us: (u64, u64),
    pub blackhole: bool,
}

/// Sits between phone and host.
pub struct Relay {
    pub addr: SocketAddr,
    pub rules: Arc<Mutex<Rules>>,
    roam: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl Relay {
    pub fn new(host: SocketAddr, rules: Rules) -> Self {
        let front = local();
        front.set_nonblocking(true).unwrap();
        let addr = front.local_addr().unwrap();
        let rules = Arc::new(Mutex::new(rules));
        let (roam, stop) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (r, ro, st) = (rules.clone(), roam.clone(), stop.clone());
        std::thread::spawn(move || {
            let fresh = || {
                let s = local();
                s.set_nonblocking(true).unwrap();
                s
            };
            let mut back = fresh();
            let mut phone: Option<SocketAddr> = None;
            let mut rng = Rng(0x0dd_ba11_5eed);
            let mut air: Vec<(Instant, bool, Vec<u8>)> = Vec::new();
            let mut b = [0u8; 2048];
            while !st.load(Relaxed) {
                if ro.swap(false, Relaxed) {
                    back = fresh();
                }
                let rules = *r.lock().unwrap();
                let mut busy = false;
                for up in [true, false] {
                    while let Ok((n, from)) = if up { front.recv_from(&mut b) } else { back.recv_from(&mut b) } {
                        busy = true;
                        if up {
                            phone = Some(from);
                        }
                        if rules.blackhole || rng.chance(rules.drop) {
                            continue;
                        }
                        for _ in 0..1 + rng.chance(rules.duplicate) as usize {
                            let (lo, hi) = rules.delay_us;
                            let wait = lo + rng.below(hi - lo + 1);
                            air.push((Instant::now() + Duration::from_micros(wait), up, b[..n].to_vec()));
                        }
                    }
                }
                let now = Instant::now();
                let mut i = 0;
                while i < air.len() {
                    if air[i].0 <= now {
                        let (_, up, p) = air.remove(i);
                        if up {
                            let _ = back.send_to(&p, host);
                        } else if let Some(a) = phone {
                            let _ = front.send_to(&p, a);
                        }
                    } else {
                        i += 1;
                    }
                }
                if !busy {
                    std::thread::sleep(Duration::from_micros(200));
                }
            }
        });
        Self { addr, rules, roam, stop }
    }

    /// From now on the host sees the phone at a new address, and the old one is gone.
    pub fn roam(&self) {
        self.roam.store(true, Relaxed);
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

pub fn picture(id: u32, len: usize) -> Vec<u8> {
    let mut r = Rng(0x9e37_79b9 ^ (id as u64) << 20 | 1);
    (0..len).map(|_| r.next() as u8).collect()
}
