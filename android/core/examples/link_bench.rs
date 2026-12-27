//! How long pictures and input take between the real PC side and `Link`, over loopback, without decoder.
//!
//!     cargo run --release --example link_bench -- [seconds per test, default 8]
use proto::assembler::Complete;
use proto::server::{bind_udp, now_us, Handler, Server};
use proto::wire::Event;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use stripes_core::link::{Hooks, Link, Settings, Sink, Status};

/// Counts allocations of each thread.
struct Counting;

thread_local!(static ALLOCATED: Cell<u64> = const { Cell::new(0) });

fn allocated() -> u64 {
    ALLOCATED.with(Cell::get)
}

// SAFETY: passes everything on to the system's allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let _ = ALLOCATED.try_with(|c| c.set(c.get() + 1));
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l)
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// Processor time of the calling thread, in arbitrary units on Windows and nanoseconds elsewhere.
#[cfg(windows)]
fn thread_time() -> u64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> isize;
        fn QueryThreadCycleTime(thread: isize, cycles: *mut u64) -> i32;
    }
    let mut cycles = 0;
    // SAFETY: the pseudo handle needs no closing, and the number outlives the call.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) };
    cycles
}

#[cfg(unix)]
fn thread_time() -> u64 {
    // SAFETY: all-zero is a valid timespec, and it outlives the call.
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// Units of `thread_time` in one busy second. The highest value is the one with the least interruption.
fn units_per_second() -> f64 {
    let once = || {
        let (at, units) = (Instant::now(), thread_time());
        while at.elapsed() < Duration::from_millis(10) {
            std::hint::spin_loop();
        }
        (thread_time() - units) as f64 / at.elapsed().as_secs_f64()
    };
    (0..15).map(|_| once()).fold(0.0, f64::max)
}

const MOVES: usize = 60_000;

struct Pc {
    /// When `move_to` was called, by position.
    called: Vec<AtomicU64>,
    took: Mutex<Vec<u64>>,
}

impl Handler for Pc {
    fn cursor_to(&self, x: u16, _: u16) {
        let now = now_us();
        let at = self.called.get(x as usize).map_or(0, |c| c.swap(0, SeqCst));
        if at != 0 {
            self.took.lock().unwrap().push(now - at);
        }
    }
    fn event(&self, _: &Event) {}
    fn connected(&self, _: SocketAddr) {}
    fn disconnected(&self) {}
}

struct Screen(Arc<Mutex<Vec<u64>>>);

impl Sink for Screen {
    fn frame(&mut self, f: Complete) {
        let took = now_us() - f.capture_us;
        self.0.lock().unwrap().push(took);
    }
}

/// Processor time and allocations of the network thread.
#[derive(Default)]
struct Costs(AtomicU64, AtomicU64);

struct Quiet(Arc<Costs>);

impl Hooks for Quiet {
    fn wake(&self) {}
    fn thread_starts(&self) {
        self.0 .0.store(thread_time(), SeqCst);
        self.0 .1.store(allocated(), SeqCst);
    }
    fn thread_ends(&self) {
        self.0 .1.store(allocated() - self.0 .1.load(SeqCst), SeqCst);
        self.0 .0.store(thread_time() - self.0 .0.load(SeqCst), SeqCst);
    }
}

fn line(what: &str, mut v: Vec<u64>, unit: f64) {
    v.sort_unstable();
    let at = |q: f64| v.get(((v.len() as f64 * q) as usize).min(v.len().saturating_sub(1))).map_or(f64::NAN, |x| *x as f64 / unit);
    println!("  {what:<34} median {:7.1}   p95 {:7.1}   max {:8.1} µs   ({} samples)", at(0.5), at(0.95), at(1.0), v.len());
}

fn test(mbps: f64, seconds: f64, units: f64) {
    let key = [7u8; 32];
    let socket = bind_udp("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = socket.local_addr().unwrap().port();
    let pc = Arc::new(Pc { called: (0..MOVES).map(|_| AtomicU64::new(0)).collect(), took: Default::default() });
    let server = Server::new(socket, key, pc.clone());
    server.set_size(1920, 1080);
    let running = server.clone();
    let server_thread = std::thread::spawn(move || running.run());

    let (pictures, costs) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Costs::default()));
    let (sink, hooks) = (Box::new(Screen(pictures.clone())), Box::new(Quiet(costs.clone())));
    let (link, thread) = Link::start(key, port, vec!["127.0.0.1".into()], Settings::default(), Default::default(), sink, hooks);
    while link.view().status != Status::Connected {
        std::thread::sleep(Duration::from_millis(1));
    }
    let session = server.wait_session();

    // A finger moving at 120 Hz.
    let (finger, called) = (link.clone(), pc.clone());
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    let moving = std::thread::spawn(move || {
        let (start, mut calls, mut n) = (Instant::now(), Vec::new(), 0);
        let mut ours = 0;
        while Instant::now() < until && n < MOVES {
            let (count, t) = (allocated(), Instant::now());
            called.called[n].store(now_us(), SeqCst);
            finger.move_to(n as u16, 0);
            let took = t.elapsed().as_nanos() as u64;
            ours += allocated() - count;
            calls.push(took);
            n += 1;
            std::thread::sleep((start + Duration::from_micros(n as u64 * 8_333)).saturating_duration_since(Instant::now()));
        }
        (calls, ours as f64 / n as f64)
    });

    let average = mbps * 1e6 / 8.0 / 60.0;
    let (start, mut n, mut keys) = (Instant::now(), 0u32, 0);
    while Instant::now() < until {
        // After a stall of this machine the phone may give up on a picture, and then needs a new start.
        let key = session.take_key_request();
        keys += key as u32;
        // Every tenth picture is big and the rest are smaller, as when windows move.
        let size = if key { 300_000.0 } else if n % 10 == 0 { average * 2.8 } else { average * 0.8 };
        let picture: Vec<u8> = (0..size as usize).map(|i| (i as u32 ^ n) as u8).collect();
        server.send_frame(&session, picture, key, false, now_us(), 4_000);
        n += 1;
        std::thread::sleep((start + Duration::from_micros(n as u64 * 16_667)).saturating_duration_since(Instant::now()));
    }
    let lasted = start.elapsed().as_secs_f64();
    let (calls, per_call) = moving.join().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    link.stop();
    thread.join().unwrap();
    server.stop();
    server_thread.join().unwrap().unwrap();

    println!("{mbps} Mbit/s, 60 pictures a second for {lasted:.0} s");
    let shown = std::mem::take(&mut *pictures.lock().unwrap());
    println!("  pictures sent {n}, received {}, keyframes {keys}", shown.len());
    line("send_frame -> Sink::frame", shown, 1.0);
    line("Link::move_to -> PC's handler", std::mem::take(&mut *pc.took.lock().unwrap()), 1.0);
    line("Link::move_to, the call itself", calls, 1000.0);
    println!(
        "  network thread: {:.1} ms processor time and {:.0} allocations per second; move_to: {per_call:.2} allocations\n",
        costs.0.load(SeqCst) as f64 / units / lasted * 1000.0,
        costs.1.load(SeqCst) as f64 / lasted,
    );
}

fn main() {
    let seconds = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(8.0);
    let units = units_per_second();
    for mbps in [15.0, 40.0] {
        test(mbps, seconds, units);
    }
}
