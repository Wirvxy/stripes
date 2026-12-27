//! The phone's side of scripts/test/e2e.py. One JSON line for each thing that happens:
//! connected (or refused), first, tick twice a second, end.
//!
//! e2e_client --addr 127.0.0.1:PORT --key-file PATH [--frames N] [--secs 10] [--end vanish]
//!
//! It stops after N frames or after that many seconds. "vanish" leaves without a goodbye, like a
//! phone that lost its network. The key comes from a file, because others can see a command line.
use mockhost::{arg, parse_psk};
use proto::client::Client;
use proto::wire::{FLAG_HEVC, FLAG_KEY};
use std::time::{Duration, Instant};

/// The kinds of the NAL units in a frame, to see that a keyframe can start a decoder.
fn units(data: &[u8], hevc: bool) -> Vec<u8> {
    let starts = data.windows(4).filter(|w| w[..3] == [0, 0, 1]);
    starts.map(|w| if hevc { w[3] >> 1 & 63 } else { w[3] & 31 }).collect()
}

fn main() {
    let addr = arg("--addr").expect("--addr").parse().expect("addr");
    let text = std::fs::read_to_string(arg("--key-file").expect("--key-file")).expect("key file");
    let psk = parse_psk(text.trim()).expect("a key of 64 hex digits");
    let number = |name: &str| arg(name).map(|v| v.parse::<f64>().expect(name));
    let (frames, secs) = (number("--frames").unwrap_or(f64::MAX), number("--secs").unwrap_or(10.0));
    let start = Instant::now();
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let Ok(mut c) = Client::connect(&[addr], &psk, Duration::from_secs_f64(secs.min(5.0))) else {
        println!(r#"{{"event":"refused","ms":{:.0}}}"#, ms(start));
        std::process::exit(1);
    };
    println!(r#"{{"event":"connected","ms":{:.0}}}"#, ms(start));
    let (mut out, mut n, mut keys, mut bytes) = (Vec::new(), 0u32, 0, 0);
    // The longest time without a frame after the first one, and the number of the last frame.
    let (mut longest, mut last, mut number, mut skipped) = (0f64, start, 0, 0);
    let mut tick = Instant::now();
    while start.elapsed().as_secs_f64() < secs && (n as f64) < frames {
        c.poll(&mut out);
        for f in out.drain(..) {
            let (key, hevc) = (f.flags & FLAG_KEY != 0, f.flags & FLAG_HEVC != 0);
            if n == 0 {
                let kinds = units(&f.data, hevc);
                println!(r#"{{"event":"first","ms":{:.0},"key":{key},"hevc":{hevc},"units":{kinds:?}}}"#, ms(start));
            } else {
                longest = longest.max(ms(last));
                skipped += f.frame.wrapping_sub(number).saturating_sub(1);
            }
            (last, number) = (Instant::now(), f.frame);
            n += 1;
            keys += key as u32;
            bytes += f.data.len();
        }
        if tick.elapsed() > Duration::from_millis(500) {
            tick = Instant::now();
            println!(r#"{{"event":"tick","frames":{n},"quiet_ms":{:.0}}}"#, ms(last));
        }
    }
    if arg("--end").as_deref() != Some("vanish") {
        c.bye();
    }
    let (w, h) = (c.state.width, c.state.height);
    println!(
        r#"{{"event":"end","ms":{:.0},"frames":{n},"keys":{keys},"bytes":{bytes},"longest_ms":{longest:.0},"skipped":{skipped},"width":{w},"height":{h}}}"#,
        ms(start)
    );
}
