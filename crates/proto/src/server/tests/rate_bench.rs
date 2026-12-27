//! Deterministic, virtual time. Compile the same file against both versions of Rate.
//! No sockets, encoder, display, random loss, retransmits or decoder dependencies.
use super::*;

const FPS: u64 = 60;
const SECONDS: u64 = 20;
const SETUP_US: u64 = 250_000;
const FIFO_US: u64 = 150_000;
const IP_UDP: usize = 28;

struct Route {
    kbps: u64,
    propagation: u64,
    free: u64,
    seq: u64,
    bytes: u64,
    drops: u64,
    // When the packet reaches the phone, sequence number and optional feedback echo.
    inflight: VecDeque<(u64, u64, Option<u64>)>,
}

impl Route {
    fn serialization(&self, bytes: usize) -> u64 {
        ((bytes + IP_UDP) as u64 * 8_000).div_ceil(self.kbps)
    }

    fn send(&mut self, now: u64, bytes: usize, echo: Option<u64>) -> Option<u64> {
        self.seq += 1;
        self.bytes += bytes as u64;
        let finish = self.free.max(now) + self.serialization(bytes);
        if finish - now > FIFO_US {
            self.drops += 1;
            return None;
        }
        self.free = finish;
        let at = finish + self.propagation;
        self.inflight.push_back((at, self.seq, echo));
        Some(at)
    }

    /// All shards of a frame leave in a burst. With FIFO delivery, one missing packet
    /// per interleaved group can be recovered when that group's parity arrives.
    fn picture(&mut self, now: u64, frame: &Frame) -> Option<u64> {
        let groups = frame.header.parity as usize;
        let mut holes = vec![0; groups.max(1)];
        let mut last = now;
        let mut plain = Vec::with_capacity(MAX_DATAGRAM);
        for i in 0..frame.shards() {
            plain.clear();
            assert!(frame.write_shard(i, &mut plain));
            let arrival = self.send(now, HDR + plain.len() + TAG, None);
            if i < frame.header.count {
                if let Some(at) = arrival {
                    last = at;
                } else {
                    holes[i as usize % groups.max(1)] += 1;
                }
            } else if let Some(at) = arrival {
                let gap = &mut holes[(i - frame.header.count) as usize];
                if *gap == 1 {
                    *gap = 0;
                    last = at;
                }
            }
        }
        holes.iter().all(|&n| n == 0).then_some(last - now)
    }
}

fn simulate(name: &str, kbps: u64, propagation: u64) {
    let mut link = Route { kbps, propagation, free: 0, seq: 0, bytes: 0, drops: 0, inflight: VecDeque::new() };
    let mut rate = Rate::new();
    rate.window_start = 0;
    rate.baseline_start = 0;
    let mut report = Feedback::default();
    let mut bytes = Vec::new();
    report.write(&mut bytes);
    // The reverse path carries only feedback, so it never builds a queue.
    let upstream = propagation + link.serialization(HDR + bytes.len() + TAG);
    bytes.clear();
    State::default().write(&mut bytes);
    let state_bytes = HDR + bytes.len() + TAG;
    let mut report_at = 1;
    let mut delays = Vec::new();
    let (mut offered, mut complete) = (0usize, 0usize);
    for id in 0..FPS * SECONDS {
        let now = SETUP_US + id * 1_000_000 / FPS;
        while report_at + upstream <= now {
            // Snapshot at phone send time. All forward arrivals through that time
            // are already known, even if video was sent while the report travelled.
            while link.inflight.front().is_some_and(|p| p.0 <= report_at) {
                let (at, seq, echo) = link.inflight.pop_front().unwrap();
                report.highest_seq = seq;
                report.received += 1;
                if let Some(sent) = echo {
                    let rtt = (at - sent) as u32;
                    report.rtt_us = if report.rtt_us == 0 { rtt } else { (7 * report.rtt_us + rtt) / 8 };
                }
            }
            report.client_us = report_at;
            let at = report_at + upstream;
            link.send(at, state_bytes, Some(report_at));
            rate.on_feedback(&report, at, DEFAULT_MAX_KBPS, link.bytes);
            report_at += 8_000;
        }
        // Busy encoder tracks the target immediately. First picture is three
        // ordinary frames in size, then alternate 75% and 125% of the target.
        let scale = if id == 0 { 3.0 } else if id % 2 == 1 { 0.75 } else { 1.25 };
        let len = (rate.kbps * scale * 125.0 / FPS as f64).round() as usize;
        let frame = Frame::new(id as u32 + 1, if id == 0 { FLAG_KEY } else { 0 }, now, 0, vec![0; len], rate.fec_group());
        offered += len;
        if let Some(delay) = link.picture(now, &frame) {
            delays.push(delay);
            complete += len;
        }
    }
    delays.sort_unstable();
    assert!(!delays.is_empty(), "{name}: no complete frames");
    if name == "lan" {
        assert_eq!(link.drops, 0);
        assert_eq!(delays.len() as u64, FPS * SECONDS);
    }
    let ms = |p: usize| delays[(delays.len() * p).div_ceil(100) - 1] as f64 / 1_000.0;
    let mbps = |n: usize| n as f64 * 8.0 / (SECONDS as f64 * 1e6);
    println!("{name},{kbps},{:.3},{:.3},{:.3},{},{},{},{:.3},{:.3}",
             ms(50), ms(95), ms(99), link.drops, link.seq, FPS * SECONDS - delays.len() as u64, mbps(offered), mbps(complete));
}

#[test]
#[ignore = "manual: cargo test --locked --release -p proto --lib rate_bench -- --ignored --nocapture"]
fn simulated_rate() {
    println!("case,kbps,median_ms,p95_ms,p99_ms,dropped_packets,sent_packets,incomplete_frames,offered_video_mbps,complete_video_mbps");
    simulate("lan", 120_000, 1_500);
    simulate("vpn50", 50_000, 12_000);
    simulate("vpn25", 25_000, 12_000);
    simulate("vpn12", 12_000, 12_000);
    simulate("vpn8", 8_000, 20_000);
    simulate("vpn6", 6_000, 20_000);
    simulate("vpn4", 4_000, 20_000);
}
