//! Pretends to be the PC: streams a recorded test clip and logs the input it receives.
//! Used on GitHub's macOS machines, where there is no Windows PC to connect to.
//!
//! mockhost --clip pattern.pcrv --psk <64 hex> [--port 47800] [--log input.log]
use mockhost::{arg, parse_psk, read_clip};
use proto::server::{bind_udp, now_us, Handler, Server};
use proto::wire::*;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

struct Log {
    out: Mutex<Box<dyn Write + Send>>,
    server: OnceLock<Arc<Server>>,
}

impl Log {
    fn line(&self, s: String) {
        let mut o = self.out.lock().unwrap();
        let _ = writeln!(o, "{s}");
        let _ = o.flush();
    }
}

impl Handler for Log {
    fn cursor_to(&self, x: u16, y: u16) {
        self.line(format!("move {x} {y}"));
        if let Some(s) = self.server.get() {
            s.set_cursor_pos(true, x, y);
        }
    }
    fn event(&self, e: &Event) {
        self.line(format!("event {} kind={} code={} value={} at {} {}", e.id, e.kind, e.code, e.value, e.x, e.y));
    }
    fn connected(&self, _: SocketAddr) {
        self.line("connected".into());
    }
    fn disconnected(&self) {
        self.line("disconnected".into());
    }
}

/// A plain white arrow with a black edge.
fn arrow() -> CursorShape {
    let (w, h) = (20usize, 30usize);
    let mut bgra = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let edge = y * 2 / 3;
            if x <= edge && x < w {
                let c = if x == 0 || x + 1 >= edge || y + 2 >= h { 0 } else { 255 };
                bgra[(y * w + x) * 4..][..4].copy_from_slice(&[c, c, c, 255]);
            }
        }
    }
    CursorShape { id: 0, width: w as u16, height: h as u16, hot_x: 0, hot_y: 0, bgra }
}

fn main() {
    let clip = read_clip(&arg("--clip").expect("--clip")).expect("read clip");
    let psk = parse_psk(&arg("--psk").expect("--psk")).expect("psk must be 64 hex digits");
    let port: u16 = arg("--port").map_or(DEFAULT_PORT, |p| p.parse().unwrap());
    let out: Box<dyn Write + Send> = match arg("--log") {
        Some(p) => Box::new(std::fs::File::create(p).unwrap()),
        None => Box::new(std::io::stdout()),
    };
    let log = Arc::new(Log { out: Mutex::new(out), server: OnceLock::new() });
    let sock = bind_udp(SocketAddr::from(([127, 0, 0, 1], port))).expect("bind");
    let server = Server::new(sock, psk, log.clone());
    let _ = log.server.set(server.clone());
    server.set_size(1920, 1080);
    server.set_cursor_shape(arrow());
    server.set_cursor_pos(true, 32768, 32768);
    let net = server.clone();
    std::thread::spawn(move || net.run().expect("network"));
    println!("mock host on 127.0.0.1:{port}, {} frames", clip.len());
    loop {
        let s = server.wait_session();
        let mut i = 0;
        // Absolute times, because a sleep on GitHub's virtual Macs can take twice as long as asked.
        let mut due = now_us();
        while s.alive() {
            if s.take_key_request() {
                i = 0;
            }
            let (flags, data) = &clip[i % clip.len()];
            server.send_frame(&s, data.clone(), flags & FLAG_KEY != 0, flags & FLAG_HEVC != 0, now_us(), 0);
            i += 1;
            due = (due + 16_667).max(now_us().saturating_sub(50_000));
            std::thread::sleep(Duration::from_micros(due.saturating_sub(now_us())));
        }
    }
}
