//! Splits an encoded frame into datagram-sized shards plus XOR parity.
use crate::wire::{VideoHeader, SHARD};

pub struct Frame {
    pub header: VideoHeader,
    pub data: Vec<u8>,
    parity: Vec<u8>,
}

fn xor(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d ^= s;
    }
}

/// Size of a parity shard: a full shard, or the whole frame when it is smaller than one.
pub fn parity_len(len: usize) -> usize {
    len.min(SHARD)
}

impl Frame {
    /// `group` = data shards protected by one parity shard; 0 turns parity off.
    /// Shards are interleaved, so a burst of up to `parity` lost packets is repaired.
    pub fn new(frame: u32, flags: u8, capture_us: u64, encode_us: u32, data: Vec<u8>, group: usize) -> Self {
        assert!(!data.is_empty());
        let count = data.len().div_ceil(SHARD);
        assert!(count < 0x8000, "frame too large");
        let parity = if group == 0 { 0 } else { count.div_ceil(group) };
        let plen = parity_len(data.len());
        let mut p = vec![0u8; parity * plen];
        if parity > 0 {
            for (i, s) in data.chunks(SHARD).enumerate() {
                let j = i % parity;
                xor(&mut p[j * plen..(j + 1) * plen], s);
            }
        }
        let header = VideoHeader {
            flags,
            frame,
            shard: 0,
            count: count as u16,
            parity: parity as u16,
            len: data.len() as u32,
            capture_us,
            encode_us,
        };
        Self { header, data, parity: p }
    }

    pub fn shards(&self) -> u16 {
        self.header.count + self.header.parity
    }

    /// Writes the plaintext message for one shard.
    pub fn write_shard(&self, shard: u16, out: &mut Vec<u8>) -> bool {
        if shard >= self.shards() {
            return false;
        }
        VideoHeader { shard, ..self.header }.write(out);
        if shard < self.header.count {
            let a = shard as usize * SHARD;
            out.extend_from_slice(&self.data[a..(a + SHARD).min(self.data.len())]);
        } else {
            let plen = parity_len(self.data.len());
            let a = (shard - self.header.count) as usize * plen;
            out.extend_from_slice(&self.parity[a..a + plen]);
        }
        true
    }
}
