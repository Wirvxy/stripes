//! Compares two builds of the PC app under the same conditions.
//!
//! bench --before HOST.exe --after HOST.exe [--rounds 3] [--secs 4] [--only NAME] [--csv out.csv]
//!
//! Both builds take turns, so that heat, clock speed and background work affect them alike. They
//! stream the same picture to the same client over an imitated network, on 127.0.0.1 only and
//! with input switched off.
use mockhost::{arg, parse_psk};
use proto::client::Client;
use proto::crypto::Psk;
use proto::server::now_us;
use proto::wire::{Feedback, FLAG_KEY};
use std::collections::BinaryHeap;
use std::io::Write;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type Fail = Box<dyn std::error::Error>;

/// What happens to packets on their way from the PC to the phone.
#[derive(Clone, Copy)]
struct Link {
    delay_us: u64,
    /// 0 = unlimited.
    kbps: u64,
    /// A full queue drops packets, as a router does.
    queue_us: u64,
    loss: f64,
}

struct Case {
    name: &'static str,
    host: &'static str,
    hevc: bool,
    link: Link,
}

const DIRECT: Link = Link { delay_us: 0, kbps: 0, queue_us: 0, loss: 0.0 };

const CASES: [Case; 7] = [
    Case { name: "simple-h264", host: "--test-pattern", hevc: false, link: DIRECT },
    Case { name: "busy-h264", host: "--busy", hevc: false, link: DIRECT },
    Case { name: "busy-h265", host: "--busy", hevc: true, link: DIRECT },
    // Good home Wi-Fi with some interference.
    Case { name: "wifi-2%loss", host: "--busy", hevc: false, link: Link { delay_us: 1_500, kbps: 120_000, queue_us: 60_000, loss: 0.02 } },
    // A VPN over a slow uplink.
    Case { name: "vpn-12mbit", host: "--busy", hevc: false, link: Link { delay_us: 12_000, kbps: 12_000, queue_us: 150_000, loss: 0.002 } },
    // Another city: a VPN that connects directly, and one that goes through a relay. The relay's
    // delay is what Tailscale measured on 27 December; the speeds and losses are assumptions.
    Case { name: "city-direct", host: "--busy", hevc: false, link: Link { delay_us: 20_000, kbps: 20_000, queue_us: 100_000, loss: 0.002 } },
    Case { name: "city-relay", host: "--busy", hevc: false, link: Link { delay_us: 55_000, kbps: 8_000, queue_us: 200_000, loss: 0.005 } },
];

struct Packet {
    due: u64,
    n: u64,
    data: Vec<u8>,
}
impl PartialEq for Packet {
    fn eq(&self, o: &Self) -> bool {
        (self.due, self.n) == (o.due, o.n)
    }
}
impl Eq for Packet {}
impl PartialOrd for Packet {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Packet {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        // The heap returns the largest, and the earliest is wanted.
        (o.due, o.n).cmp(&(self.due, self.n))
    }
}

/// One direction of the imitated network: `rx` takes packets in, `tx` sends them on to `to`.
fn carry(rx: UdpSocket, tx: UdpSocket, to: Arc<Mutex<Option<SocketAddr>>>, from: Option<Arc<Mutex<Option<SocketAddr>>>>, link: Link, stop: Arc<AtomicBool>) {
    let queue: Arc<(Mutex<BinaryHeap<Packet>>, Condvar)> = Default::default();
    let (q, done) = (queue.clone(), stop.clone());
    std::thread::spawn(move || {
        while !done.load(Relaxed) {
            let mut h = q.0.lock().unwrap();
            let due = h.peek().map(|p| p.due);
            match due {
                None => drop(q.1.wait_timeout(h, Duration::from_millis(50)).unwrap()),
                Some(d) if d > now_us() => {
                    drop(h);
                    // Never waits long, because a packet with an earlier time cannot follow.
                    std::thread::sleep(Duration::from_micros((d - now_us().min(d)).min(2_000)));
                }
                Some(_) => {
                    let p = h.pop().unwrap();
                    drop(h);
                    if let Some(a) = *to.lock().unwrap() {
                        let _ = tx.send_to(&p.data, a);
                    }
                }
            }
        }
    });
    rx.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let (mut buf, mut free, mut n, mut rng) = ([0u8; 2048], 0u64, 0u64, 0x9e37_79b9_7f4a_7c15u64);
    while !stop.load(Relaxed) {
        let Ok((len, a)) = rx.recv_from(&mut buf) else { continue };
        if let Some(f) = &from {
            *f.lock().unwrap() = Some(a);
        }
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let now = now_us();
        let start = free.max(now);
        if (rng % 1_000_000) as f64 / 1e6 < link.loss || (link.kbps > 0 && start - now > link.queue_us) {
            continue;
        }
        // 28 bytes of IP and UDP header travel with every packet.
        free = if link.kbps > 0 { start + (len as u64 + 28) * 8_000 / link.kbps } else { now };
        n += 1;
        queue.0.lock().unwrap().push(Packet { due: free + link.delay_us, n, data: buf[..len].to_vec() });
        queue.1.notify_one();
    }
}

/// Places the imitated network in front of the host and returns the address to connect to.
fn network(host: SocketAddr, link: Link, stop: &Arc<AtomicBool>) -> Result<SocketAddr, Fail> {
    if link.delay_us == 0 && link.kbps == 0 && link.loss == 0.0 {
        return Ok(host);
    }
    let near = proto::server::bind_udp("127.0.0.1:0".parse()?)?;
    let far = proto::server::bind_udp("127.0.0.1:0".parse()?)?;
    let addr = near.local_addr()?;
    let phone = Arc::new(Mutex::new(None));
    let (a, b, s, p) = (near.try_clone()?, far.try_clone()?, stop.clone(), phone.clone());
    let up = Link { delay_us: link.delay_us, ..DIRECT };
    std::thread::spawn(move || carry(a, b, Arc::new(Mutex::new(Some(host))), Some(p), up, s));
    let s = stop.clone();
    std::thread::spawn(move || carry(far, near, phone, None, link, s));
    Ok(addr)
}

/// Ends the host even when a measurement fails.
struct Host(Child, PathBuf);
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_file(&self.1);
    }
}

fn start(exe: &str, case: &Case, dir: &Path) -> Result<(Host, SocketAddr, Psk), Fail> {
    let port = UdpSocket::bind("127.0.0.1:0")?.local_addr()?.port();
    let key = dir.join(format!("bench-{port}.key"));
    let child = Command::new(exe)
        .args(["--bind", "127.0.0.1", "--view-only", case.host, "--port", &port.to_string(), "--config"])
        .arg(&key)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let host = Host(child, key);
    for _ in 0..200 {
        if let Some(k) = std::fs::read_to_string(&host.1).ok().and_then(|t| parse_psk(t.trim())) {
            return Ok((host, SocketAddr::from(([127, 0, 0, 1], port)), k));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(format!("{exe} did not start").into())
}

/// Everything in milliseconds unless the name says otherwise.
#[derive(Default, Clone)]
struct Outcome {
    encode: Vec<f64>,
    network: Vec<f64>,
    total: Vec<f64>,
    gaps: Vec<f64>,
    first: Vec<f64>,
    fps: Vec<f64>,
    mbps: Vec<f64>,
    lost: usize,
    keys: usize,
}

impl Outcome {
    fn add(&mut self, o: Outcome) {
        self.encode.extend(o.encode);
        self.network.extend(o.network);
        self.total.extend(o.total);
        self.gaps.extend(o.gaps);
        self.first.extend(o.first);
        self.fps.extend(o.fps);
        self.mbps.extend(o.mbps);
        self.lost += o.lost;
        self.keys += o.keys;
    }
}

fn measure(exe: &str, case: &Case, secs: f64, dir: &Path) -> Result<Outcome, Fail> {
    let (_host, addr, psk) = start(exe, case, dir)?;
    sample(addr, psk, case, secs)
}

fn sample(addr: SocketAddr, psk: Psk, case: &Case, secs: f64) -> Result<Outcome, Fail> {
    let stop = Arc::new(AtomicBool::new(false));
    let r = (|| {
        // Let start-up work finish, so that the time to the first picture is the connection's own.
        std::thread::sleep(Duration::from_millis(400));
        let via = network(addr, case.link, &stop)?;
        let config = Feedback {
            hevc: case.hevc,
            max_width: arg("--width").map_or(Ok(0), |s| s.parse())?,
            max_kbps: arg("--kbps").map_or(Ok(0), |s| s.parse())?,
            ..Feedback::default()
        };
        let begin = Instant::now();
        let mut c = Client::connect_with_config(&[via], &psk, Duration::from_secs(5), config)?;
        let (mut o, mut out, mut last) = (Outcome::default(), Vec::new(), None);
        // The bitrate needs a moment to settle; only what follows is counted.
        let warm = 1.0;
        let (mut n, mut bytes) = (0, 0);
        while begin.elapsed().as_secs_f64() < warm + secs {
            c.poll(&mut out);
            let counted = begin.elapsed().as_secs_f64() >= warm;
            for f in out.drain(..) {
                let now = now_us();
                if o.first.is_empty() {
                    o.first.push(begin.elapsed().as_secs_f64() * 1000.0);
                }
                if !counted {
                    continue;
                }
                let age = now as i64 + c.offset_us - f.capture_us as i64;
                o.encode.push(f.encode_us as f64 / 1000.0);
                o.total.push(age as f64 / 1000.0);
                o.network.push((age - f.encode_us as i64) as f64 / 1000.0);
                if let Some(l) = last {
                    o.gaps.push((now - l) as f64 / 1000.0);
                }
                last = Some(now);
                n += 1;
                bytes += f.data.len();
                o.keys += (f.flags & FLAG_KEY != 0) as usize;
            }
        }
        o.fps.push(n as f64 / secs);
        o.mbps.push(bytes as f64 * 8e-6 / secs);
        o.lost = c.asm.lost as usize;
        c.bye();
        if o.first.is_empty() {
            return Err("no first frame during the measurement".into());
        }
        if n == 0 {
            return Err("no video during the measurement".into());
        }
        Ok(o)
    })();
    stop.store(true, Relaxed);
    r
}

fn pct(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut v = v.to_vec();
    v.sort_unstable_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

fn main() -> Result<(), Fail> {
    // scripts/test/compare_hosts.py owns the child process, its temporary profile and
    // orderly shutdown. Emit individual samples so each round can be audited separately.
    if let Some(port) = arg("--sample-port") {
        let case = CASES.iter().find(|c| Some(c.name) == arg("--only").as_deref()).ok_or("unknown --only case")?;
        let key = std::fs::read_to_string(arg("--key-file").ok_or("--key-file")?)?;
        let psk = parse_psk(key.trim()).ok_or("invalid temporary key")?;
        let secs: f64 = arg("--secs").ok_or("--secs")?.parse()?;
        if !secs.is_finite() || secs <= 0.0 {
            return Err("expected a positive duration".into());
        }
        let o = sample(SocketAddr::from(([127, 0, 0, 1], port.parse::<u16>()?)), psk, case, secs)?;
        println!("frames,first_ms,encode_ms,net_ms,total_ms,p95_ms,p99_ms,gap_max_ms,fps,mbps,lost,keys");
        println!("{},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.3},{:.4},{},{}",
            o.total.len(), o.first[0], pct(&o.encode, 0.5), pct(&o.network, 0.5),
            pct(&o.total, 0.5), pct(&o.total, 0.95), pct(&o.total, 0.99), pct(&o.gaps, 1.0),
            o.fps[0], o.mbps[0], o.lost, o.keys);
        return Ok(());
    }
    let hosts = [("before", arg("--before").ok_or("--before HOST.exe")?), ("after", arg("--after").ok_or("--after HOST.exe")?)];
    let rounds: usize = arg("--rounds").map_or(Ok(3), |s| s.parse())?;
    let secs: f64 = arg("--secs").map_or(Ok(4.0), |s| s.parse())?;
    let only = arg("--only");
    let mut csv = arg("--csv").map(std::fs::File::create).transpose()?;
    if let Some(f) = &mut csv {
        writeln!(f, "case,build,metric,value,unit")?;
    }
    let dir = std::env::temp_dir();
    for case in CASES.iter().filter(|c| only.as_ref().is_none_or(|o| o == c.name)) {
        let mut sums = [Outcome::default(), Outcome::default()];
        for r in 0..rounds {
            // Whoever starts alternates too.
            for i in if r % 2 == 0 { [0, 1] } else { [1, 0] } {
                sums[i].add(measure(&hosts[i].1, case, secs, &dir).map_err(|e| format!("{} {}: {e}", case.name, hosts[i].0))?);
            }
        }
        let [b, a] = &sums;
        println!("\n{} ({} and {} frames)", case.name, b.total.len(), a.total.len());
        println!("  {:<34}{:>10}{:>10}{:>9}", "", "before", "after", "change");
        let mut row = |name: &str, unit: &str, f: &dyn Fn(&Outcome) -> f64| -> Result<(), Fail> {
            let (x, y) = (f(b), f(a));
            let change = if x != 0.0 { format!("{:+.0} %", (y / x - 1.0) * 100.0) } else { "-".into() };
            println!("  {:<34}{x:>10.2}{y:>10.2}{change:>9}", format!("{name}, {unit}"));
            if let Some(o) = &mut csv {
                writeln!(o, "{},before,{name},{x:.4},{unit}\n{},after,{name},{y:.4},{unit}", case.name, case.name)?;
            }
            Ok(())
        };
        row("capture+encode median", "ms", &|o| pct(&o.encode, 0.5))?;
        row("capture+encode p95", "ms", &|o| pct(&o.encode, 0.95))?;
        row("send+receive median", "ms", &|o| pct(&o.network, 0.5))?;
        row("send+receive p95", "ms", &|o| pct(&o.network, 0.95))?;
        row("total median", "ms", &|o| pct(&o.total, 0.5))?;
        row("total p95", "ms", &|o| pct(&o.total, 0.95))?;
        row("total p99", "ms", &|o| pct(&o.total, 0.99))?;
        row("longest pause", "ms", &|o| pct(&o.gaps, 1.0))?;
        row("first picture", "ms", &|o| pct(&o.first, 0.5))?;
        row("frame rate", "fps", &|o| mean(&o.fps))?;
        row("video", "Mbit/s", &|o| mean(&o.mbps))?;
        row("frames given up", "count", &|o| o.lost as f64)?;
        row("keyframes", "count", &|o| o.keys as f64)?;
    }
    Ok(())
}
