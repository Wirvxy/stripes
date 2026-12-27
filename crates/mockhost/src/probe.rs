//! Connects like the phone does and reports what it measures.
//!
//! probe --addr 127.0.0.1:47800 --psk <64 hex> [--secs 5] [--drop 0.02] [--save out.pcrv]
//!       [--kbps N] [--width N] [--hevc 1] [--wiggle 1]
//!       [--input 1]   left click, right click and "hi": only for the mock host, it types!
use mockhost::{arg, parse_psk, write_frame};
use proto::client::Client;
use proto::server::now_us;
use proto::wire::{EV_BUTTON_DOWN, EV_BUTTON_UP, EV_CHAR, FLAG_KEY};
use std::time::{Duration, Instant};

fn pct(v: &mut [i64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p) as usize] as f64 / 1000.0
}

fn main() {
    let addr = arg("--addr").unwrap_or("127.0.0.1:47800".into()).parse().expect("addr");
    let psk = parse_psk(&arg("--psk").expect("--psk")).expect("psk");
    let secs: f64 = arg("--secs").map_or(5.0, |s| s.parse().unwrap());
    let mut c = match Client::connect(&[addr], &psk, Duration::from_secs(5)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("could not connect: {e}");
            std::process::exit(1);
        }
    };
    c.drop = arg("--drop").map_or(0.0, |s| s.parse().unwrap());
    c.config.max_kbps = arg("--kbps").map_or(0, |s| s.parse().unwrap());
    c.config.max_width = arg("--width").map_or(0, |s| s.parse().unwrap());
    c.config.hevc = arg("--hevc").is_some();
    let wiggle = arg("--wiggle").is_some();
    if arg("--input").is_some() {
        c.move_to(20_000, 30_000);
        for button in [0, 1] {
            c.event(EV_BUTTON_DOWN, button, 0);
            c.event(EV_BUTTON_UP, button, 0);
        }
        for ch in "hi".encode_utf16() {
            c.event(EV_CHAR, ch, 0);
        }
    }
    let mut save = arg("--save").map(|p| std::io::BufWriter::new(std::fs::File::create(p).unwrap()));
    let (mut enc, mut net, mut total) = (vec![], vec![], vec![]);
    let (mut n, mut keys, mut bytes, mut out) = (0, 0, 0, Vec::new());
    let (start, mut moved) = (Instant::now(), Instant::now());
    while start.elapsed().as_secs_f64() < secs {
        c.poll(&mut out);
        for f in out.drain(..) {
            let age = now_us() as i64 + c.offset_us - f.capture_us as i64;
            enc.push(f.encode_us as i64);
            total.push(age);
            net.push(age - f.encode_us as i64);
            n += 1;
            keys += (f.flags & FLAG_KEY) as usize;
            bytes += f.data.len();
            if let Some(o) = save.as_mut() {
                write_frame(o, f.flags, &f.data).unwrap();
            }
        }
        if wiggle && moved.elapsed() > Duration::from_millis(16) {
            moved = Instant::now();
            let t = start.elapsed().as_secs_f64() * 4.0;
            c.move_to((32768.0 + 9000.0 * t.cos()) as u16, (32768.0 + 9000.0 * t.sin()) as u16);
        }
    }
    c.bye();
    println!("screen {}x{}, host bitrate target {} kbps", c.state.width, c.state.height, c.state.kbps);
    println!("frames {n} ({:.1}/s), keyframes {keys}, given up {}, {:.1} Mbit/s", n as f64 / secs, c.asm.lost, bytes as f64 * 8e-6 / secs);
    println!("round trip {:.2} ms", c.rtt_us as f64 / 1000.0);
    for (name, v) in [("capture+encode", &mut enc), ("send+receive", &mut net), ("capture to ready-to-decode", &mut total)] {
        println!("{name:>27}: median {:.2} ms, p95 {:.2} ms, max {:.2} ms", pct(v, 0.5), pct(v, 0.95), pct(v, 1.0));
    }
}
