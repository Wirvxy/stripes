//! Client side of video delivery: reorder, repair, re-request and hand out frames in decode order.
//! The Swift app has a line-for-line port (ios/App/Net/FrameAssembler.swift); keep them in step.
use crate::video::parity_len;
use crate::wire::{VideoHeader, ALL_SHARDS, FLAG_KEY, SHARD};
use std::collections::BTreeMap;

pub const MAX_FRAME: usize = 8 << 20;
/// Upper limit for all unfinished frames together.
const MAX_HELD: usize = 4 * MAX_FRAME;
/// Further behind than this, a fresh keyframe is quicker than catching up.
const MAX_AHEAD: u32 = 120;
/// Packets this close together may just be reordered, so wait before asking again.
const REORDER_US: u64 = 2_000;
/// Silence after which the end of a frame counts as lost. A quarter round trip is added, because
/// on a slow link the gap between two packets of one frame is several milliseconds.
const QUIET_US: u64 = 3_000;

pub struct Complete {
    pub frame: u32,
    pub flags: u8,
    pub capture_us: u64,
    pub encode_us: u32,
    pub data: Vec<u8>,
}

#[derive(Default)]
struct Partial {
    header: Option<VideoHeader>,
    data: Vec<u8>,
    have: Vec<bool>,
    parity: Vec<Option<Vec<u8>>>,
    group_missing: Vec<u16>,
    nacked: Vec<u64>,
    missing: usize,
    top: u16,
    born: u64,
    last_rx: u64,
    nacked_all: u64,
}

impl Partial {
    fn complete(&self) -> bool {
        self.header.is_some() && self.missing == 0
    }

    fn is_key(&self) -> bool {
        self.header.is_some_and(|h| h.flags & FLAG_KEY != 0)
    }

    fn init(&mut self, h: VideoHeader) {
        let (n, p) = (h.count as usize, h.parity as usize);
        self.data = vec![0; h.len as usize];
        self.have = vec![false; n];
        self.nacked = vec![0; n];
        self.missing = n;
        self.parity = vec![None; p];
        self.group_missing = (0..p).map(|j| (n - j).div_ceil(p) as u16).collect();
        self.header = Some(h);
    }

    fn put(&mut self, i: usize, bytes: &[u8]) {
        let a = i * SHARD;
        self.data[a..a + bytes.len()].copy_from_slice(bytes);
        self.have[i] = true;
        self.missing -= 1;
        if !self.parity.is_empty() {
            let j = i % self.parity.len();
            self.group_missing[j] -= 1;
        }
    }

    /// Rebuilds the one missing shard of group `j` if its parity has arrived.
    fn repair(&mut self, j: usize) {
        if self.group_missing[j] != 1 || self.parity[j].is_none() {
            return;
        }
        let p = self.parity.len();
        let mut acc = self.parity[j].take().unwrap();
        let mut hole = 0;
        for i in (j..self.have.len()).step_by(p) {
            if self.have[i] {
                let a = i * SHARD;
                let b = (a + SHARD).min(self.data.len());
                for (d, s) in acc.iter_mut().zip(&self.data[a..b]) {
                    *d ^= s;
                }
            } else {
                hole = i;
            }
        }
        let n = (self.data.len() - hole * SHARD).min(SHARD);
        self.put(hole, &acc[..n]);
    }
}

fn valid(h: &VideoHeader, payload: usize) -> bool {
    let len = h.len as usize;
    if h.frame == u32::MAX || len == 0 || len > MAX_FRAME || h.count as usize != len.div_ceil(SHARD) || h.parity > h.count {
        return false;
    }
    if h.shard < h.count {
        payload == (len - h.shard as usize * SHARD).min(SHARD)
    } else {
        h.shard - h.count < h.parity && payload == parity_len(len)
    }
}

pub struct Assembler {
    frames: BTreeMap<u32, Partial>,
    /// Next frame to hand out; `None` while waiting for a keyframe.
    next: Option<u32>,
    newest: u32,
    /// Last frame handed out. Nothing at or before it is ever accepted again.
    shown: u32,
    /// Frames given up on; each one cost a keyframe.
    pub lost: u32,
}

impl Default for Assembler {
    fn default() -> Self {
        Self { frames: BTreeMap::new(), next: None, newest: 0, shown: 0, lost: 0 }
    }
}

impl Assembler {
    pub fn want_key(&self) -> bool {
        self.next.is_none()
    }

    /// The host says it has sent frames up to `last`; notice any we never heard of.
    pub fn announce(&mut self, last: u32, now: u64) {
        if last > self.newest {
            if let Some(next) = self.next {
                if last - next > MAX_AHEAD {
                    self.give_up();
                } else {
                    for f in self.newest.max(next.saturating_sub(1)) + 1..=last {
                        self.frames.entry(f).or_insert_with(|| Partial { born: now, last_rx: now, ..Default::default() });
                    }
                }
            }
            self.newest = last;
        }
    }

    pub fn shard(&mut self, h: VideoHeader, payload: &[u8], now: u64, out: &mut Vec<Complete>) {
        if !valid(&h, payload.len()) || h.frame <= self.shown {
            return;
        }
        self.announce(h.frame, now);
        // Keep what follows a keyframe that is still arriving; anything else is undecodable.
        if self.next.is_none() && h.flags & FLAG_KEY == 0 && !self.frames.range(..h.frame).any(|(_, p)| p.is_key()) {
            return;
        }
        if !self.frames.get(&h.frame).is_some_and(|p| p.header.is_some()) {
            let held: usize = self.frames.values().map(|p| p.data.len()).sum();
            if held + h.len as usize > MAX_HELD {
                self.give_up();
                self.frames.clear();
                return;
            }
        }
        let p = self.frames.entry(h.frame).or_insert_with(|| Partial { born: now, ..Default::default() });
        match p.header {
            None => p.init(h),
            Some(old) if (old.len, old.parity) != (h.len, h.parity) => return,
            _ => {}
        }
        p.last_rx = now;
        if p.complete() {
            return;
        }
        if h.shard < h.count {
            p.top = p.top.max(h.shard);
            if p.have[h.shard as usize] {
                return;
            }
            p.put(h.shard as usize, payload);
            if h.parity > 0 {
                p.repair((h.shard % h.parity) as usize);
            }
        } else {
            p.top = h.count;
            let j = (h.shard - h.count) as usize;
            if p.group_missing[j] > 0 {
                p.parity[j] = Some(payload.to_vec());
                p.repair(j);
            }
        }
        if self.frames[&h.frame].complete() {
            self.drain(out);
        }
    }

    fn drain(&mut self, out: &mut Vec<Complete>) {
        loop {
            let ready = match self.next {
                Some(n) if self.frames.get(&n).is_some_and(|p| p.complete()) => Some(n),
                // A finished keyframe makes everything before it irrelevant.
                _ => self.frames.iter().rev().find(|(_, p)| p.is_key() && p.complete()).map(|(f, _)| *f),
            };
            let Some(f) = ready else { return };
            let p = self.frames.remove(&f).unwrap();
            self.frames = self.frames.split_off(&f);
            self.shown = f;
            self.next = Some(f + 1);
            if self.newest - f > MAX_AHEAD {
                self.give_up();
            } else {
                for g in f + 1..=self.newest {
                    self.frames.entry(g).or_insert_with(|| Partial { born: p.last_rx, last_rx: p.last_rx, ..Default::default() });
                }
            }
            let h = p.header.unwrap();
            out.push(Complete { frame: f, flags: h.flags, capture_us: h.capture_us, encode_us: h.encode_us, data: p.data });
        }
    }

    /// Something is still incomplete, so call `nacks` often.
    pub fn waiting(&self) -> bool {
        !self.frames.is_empty()
    }

    fn give_up(&mut self) {
        self.lost += 1;
        self.require_key();
    }

    /// Also for a decoder that reports an error: nothing but a keyframe helps then.
    pub fn require_key(&mut self) {
        self.next = None;
        self.frames.retain(|_, p| p.is_key());
    }

    /// Call every few milliseconds. Returns the shards to ask for again.
    pub fn nacks(&mut self, now: u64, rtt_us: u64, max: usize) -> Vec<(u32, u16)> {
        let mut want = Vec::new();
        if let Some(n) = self.next {
            let deadline = 60_000 + 3 * rtt_us;
            if self.frames.get(&n).is_some_and(|p| now.saturating_sub(p.born) > deadline) {
                self.give_up();
            }
        }
        let again = rtt_us + 2 * REORDER_US;
        let newest = self.newest;
        for (&f, p) in self.frames.iter_mut() {
            if p.complete() {
                continue;
            }
            let quiet = now.saturating_sub(p.last_rx) > QUIET_US + rtt_us / 4;
            if p.header.is_none() {
                if quiet && (p.nacked_all == 0 || now.saturating_sub(p.nacked_all) > again) {
                    p.nacked_all = now;
                    want.push((f, ALL_SHARDS));
                }
                continue;
            }
            let end = if quiet || f < newest { p.have.len() } else { p.top as usize };
            for i in 0..end {
                if !p.have[i] && (p.nacked[i] == 0 || now.saturating_sub(p.nacked[i]) > again) {
                    if want.len() == max {
                        return want;
                    }
                    p.nacked[i] = now;
                    want.push((f, i as u16));
                }
            }
            if want.len() >= max {
                break;
            }
        }
        want.truncate(max);
        want
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::Frame;
    use crate::wire::Reader;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn chance(&mut self, p: f64) -> bool {
            (self.next() % 1_000_000) as f64 / 1e6 < p
        }
    }

    fn payload(f: u32, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u32).wrapping_mul(31).wrapping_add(f * 7) as u8).collect()
    }

    fn feed(a: &mut Assembler, frame: &Frame, shard: u16, now: u64, out: &mut Vec<Complete>) {
        let mut m = Vec::new();
        assert!(frame.write_shard(shard, &mut m));
        let mut r = Reader::new(&m[1..]);
        let h = VideoHeader::read(&mut r).unwrap();
        a.shard(h, r.rest(), now, out);
    }

    #[test]
    fn parity_repairs_any_single_loss() {
        for len in [1, 500, SHARD, SHARD + 1, 5 * SHARD - 3, 23 * SHARD + 17] {
            for group in [1, 3, 10] {
                let f = Frame::new(1, FLAG_KEY, 9, 8, payload(1, len), group);
                for lost in 0..f.header.count {
                    let (mut a, mut out) = (Assembler::default(), Vec::new());
                    for s in (0..f.shards()).filter(|s| *s != lost) {
                        feed(&mut a, &f, s, 100, &mut out);
                    }
                    assert_eq!(out.len(), 1, "len {len} group {group} lost {lost}");
                    assert_eq!(out[0].data, f.data);
                }
            }
        }
    }

    /// Simulates a lossy, reordering link with a host that answers NACKs and key requests.
    fn simulate(loss: f64, group: usize) -> (Vec<Complete>, u32, u32) {
        let mut rng = Rng(0x1234_5678_9abc_def1);
        let (mut a, mut out) = (Assembler::default(), Vec::new());
        let mut sent: Vec<Frame> = Vec::new();
        let mut air: Vec<(u64, u32, u16)> = Vec::new();
        let rtt = 6_000u64;
        let (mut keys, mut last_key) = (0, 0u64);
        let total = 600u32;
        for ms in 0..total as u64 * 16 + 400 {
            let now = 1_000_000 + ms * 1000;
            if ms % 16 == 0 && (sent.len() as u32) < total {
                let id = sent.len() as u32 + 1;
                // Same spacing as Server::on_message.
                let key = a.want_key() && now - last_key > 80_000 + 2 * rtt;
                if key {
                    keys += 1;
                    last_key = now;
                }
                let len = 1 + (rng.next() % if key { 150_000 } else { 40_000 }) as usize;
                let f = Frame::new(id, key as u8, 0, 0, payload(id, len), group);
                for s in 0..f.shards() {
                    air.push((now + rtt / 2 + rng.next() % 1500, id, s));
                }
                sent.push(f);
            }
            air.sort_by_key(|x| x.0);
            let n = air.partition_point(|x| x.0 <= now);
            for (_, f, s) in air.drain(..n).collect::<Vec<_>>() {
                if !rng.chance(loss) {
                    feed(&mut a, &sent[f as usize - 1], s, now, &mut out);
                }
            }
            a.announce(sent.len() as u32, now);
            for (f, s) in a.nacks(now, rtt, 180) {
                let shards = if s == ALL_SHARDS { 0..sent[f as usize - 1].header.count } else { s..s + 1 };
                for s in shards {
                    air.push((now + rtt, f, s));
                }
            }
        }
        for c in &out {
            assert_eq!(c.data, sent[c.frame as usize - 1].data, "frame {} corrupted", c.frame);
        }
        // Every delivered frame is either a keyframe or directly follows the previous one.
        for w in out.windows(2) {
            assert!(w[1].frame == w[0].frame + 1 || w[1].flags & FLAG_KEY != 0);
        }
        (out, keys, a.lost)
    }

    #[test]
    fn clean_link_delivers_everything() {
        let (out, keys, lost) = simulate(0.0, 0);
        assert_eq!((out.len(), keys, lost), (600, 1, 0));
    }

    #[test]
    fn five_percent_loss_never_needs_a_keyframe() {
        for group in [0, 5] {
            let (out, keys, lost) = simulate(0.05, group);
            assert_eq!((out.len(), keys, lost), (600, 1, 0), "group {group}");
        }
    }

    #[test]
    fn heavy_loss_recovers() {
        let (out, ..) = simulate(0.30, 3);
        assert!(out.len() > 500, "{}", out.len());
        assert!(out.last().unwrap().frame >= 599);
    }

    #[test]
    fn rejects_malformed_headers() {
        let good = VideoHeader { flags: 1, frame: 1, shard: 0, count: 1, parity: 0, len: 10, capture_us: 0, encode_us: 0 };
        let (mut a, mut out) = (Assembler::default(), Vec::new());
        for h in [
            VideoHeader { count: 0, ..good },
            VideoHeader { count: 2, ..good },
            VideoHeader { shard: 1, ..good },
            VideoHeader { len: 0, ..good },
            VideoHeader { len: u32::MAX, ..good },
            VideoHeader { parity: 2, ..good },
        ] {
            a.shard(h, &[0; 10], 0, &mut out);
        }
        a.shard(good, &[0; 9], 0, &mut out);
        assert!(out.is_empty());
        a.shard(good, &[0; 10], 0, &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn a_late_old_keyframe_is_not_shown_again() {
        let (mut a, mut out) = (Assembler::default(), Vec::new());
        let key = Frame::new(1, FLAG_KEY, 0, 0, payload(1, 100), 0);
        feed(&mut a, &key, 0, 1000, &mut out);
        a.announce(5, 2000);
        a.nacks(500_000, 0, 10); // frame 2 never came: give up
        assert!(a.want_key());
        feed(&mut a, &key, 0, 500_100, &mut out);
        assert_eq!(out.len(), 1, "went back in time");
        assert!(a.want_key());
    }

    #[test]
    fn a_jump_in_frame_numbers_does_not_eat_memory() {
        let (mut a, mut out) = (Assembler::default(), Vec::new());
        a.announce(300_000, 1000);
        feed(&mut a, &Frame::new(5, FLAG_KEY, 0, 0, payload(5, 100), 0), 0, 1000, &mut out);
        assert!(a.frames.len() < 200, "{} placeholders", a.frames.len());
        // The last possible frame number must not overflow.
        feed(&mut a, &Frame::new(u32::MAX, FLAG_KEY, 0, 0, payload(5, 100), 0), 0, 1000, &mut out);
        a.nacks(2000, 0, 10);
    }

    #[test]
    fn claimed_sizes_are_limited_in_total() {
        let mut a = Assembler::default();
        feed(&mut a, &Frame::new(1, FLAG_KEY, 0, 0, payload(1, 10), 0), 0, 1, &mut Vec::new());
        for f in 2..100 {
            let len = MAX_FRAME as u32;
            let h = VideoHeader { flags: 0, frame: f, shard: 0, count: len.div_ceil(SHARD as u32) as u16, parity: 0, len, capture_us: 0, encode_us: 0 };
            a.shard(h, &[0; SHARD], 2, &mut Vec::new());
        }
        let held: usize = a.frames.values().map(|p| p.data.len()).sum();
        assert!(held <= 4 * MAX_FRAME, "{} MB held", held >> 20);
    }

    /// A slow but loss-free link must cause no re-requests: they would double the load and
    /// choke it. 3 Mbit/s, 60 ms round trip, first frame 60 KB.
    #[test]
    fn slow_link_without_loss_is_not_flooded_with_requests() {
        let (mut a, mut out) = (Assembler::default(), Vec::new());
        let frames: Vec<Frame> = (1..=60).map(|i| Frame::new(i, (i == 1) as u8, 0, 0, payload(i, if i == 1 { 60_000 } else { 5_000 }), 0)).collect();
        let (mut free, mut air) = (0u64, std::collections::VecDeque::new());
        for (i, f) in frames.iter().enumerate() {
            free = free.max(1_000_000 + i as u64 * 16_667);
            for s in 0..f.shards() {
                free += 3_200;
                air.push_back((free + 30_000, i, s));
            }
        }
        let mut asked = 0;
        for ms in 0..2500u64 {
            let now = 1_000_000 + ms * 1000;
            while air.front().is_some_and(|x| x.0 <= now) {
                let (_, i, s) = air.pop_front().unwrap();
                feed(&mut a, &frames[i], s, now, &mut out);
            }
            asked += a.nacks(now, 60_000, 180).len();
        }
        assert_eq!((out.len(), asked, a.lost), (60, 0, 0));
    }

    #[test]
    fn random_headers_never_panic() {
        let mut rng = Rng(77);
        let (mut a, mut out) = (Assembler::default(), Vec::new());
        for i in 0..200_000u64 {
            let len = 1 + (rng.next() % 5_000) as u32;
            let count = len.div_ceil(SHARD as u32) as u16;
            let parity = (rng.next() % (count as u64 + 1)) as u16;
            let shard = (rng.next() % (count + parity) as u64) as u16;
            let near = [1, 1_000, u32::MAX - 40][(i / 70_000) as usize];
            let h = VideoHeader { flags: rng.chance(0.1) as u8, frame: near.wrapping_add((rng.next() % 40) as u32), shard, count, parity, len, capture_us: 0, encode_us: 0 };
            let n = if shard < count { (len as usize - shard as usize * SHARD).min(SHARD) } else { parity_len(len as usize) };
            a.shard(h, &vec![0; n], i * 300, &mut out);
            if i % 5 == 0 {
                a.nacks(i * 300, rng.next() % 50_000, 180);
            }
            if i % 50 == 0 {
                a.announce(near.wrapping_add((rng.next() % 300) as u32), i * 300);
            }
        }
    }
}
