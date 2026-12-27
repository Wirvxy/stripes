//! Handshake (X25519 + 256-bit pairing key) and per-packet AES-256-GCM with replay protection.
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::digest::{Context, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{hkdf, hmac};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::wire::{HDR, KIND_DATA, KIND_HELLO, KIND_WELCOME, TAG, VERSION};

/// HELLO and WELCOME have the same size, so the host can never be used to amplify traffic.
pub const HANDSHAKE_LEN: usize = 84;
const SIGNED: usize = 52;

pub type Psk = [u8; 32];

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    SystemRandom::new().fill(&mut b).expect("system RNG");
    b
}

struct Len(usize);
impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(ikm);
    let info = [info];
    let okm = prk.expand(&info, Len(out.len())).expect("hkdf length");
    okm.fill(out).expect("hkdf fill");
}

fn auth_key(psk: &Psk) -> hmac::Key {
    let mut k = [0u8; 32];
    hkdf_sha256(b"", psk, b"pcr1 auth", &mut k);
    hmac::Key::new(hmac::HMAC_SHA256, &k)
}

fn mac(key: &hmac::Key, parts: &[&[u8]]) -> hmac::Tag {
    let mut c = hmac::Context::with_key(key);
    for p in parts {
        c.update(p);
    }
    c.sign()
}

fn mac_ok(key: &hmac::Key, parts: &[&[u8]], tag: &[u8]) -> bool {
    hmac::verify(key, &parts.concat(), tag).is_ok()
}

/// Returns (client-to-host key, host-to-client key).
pub fn derive_keys(dh: &[u8], psk: &Psk, hello: &[u8], welcome: &[u8]) -> ([u8; 32], [u8; 32]) {
    let mut c = Context::new(&SHA256);
    c.update(hello);
    c.update(welcome);
    let salt = c.finish();
    let ikm = [dh, psk].concat();
    let mut okm = [0u8; 64];
    hkdf_sha256(salt.as_ref(), &ikm, b"pcr1 keys", &mut okm);
    (okm[..32].try_into().unwrap(), okm[32..].try_into().unwrap())
}

pub fn hello_tag(psk: &Psk, signed: &[u8]) -> [u8; 32] {
    mac(&auth_key(psk), &[b"pcr1 hello", signed]).as_ref().try_into().unwrap()
}

pub fn welcome_tag(psk: &Psk, hello: &[u8], signed: &[u8]) -> [u8; 32] {
    mac(&auth_key(psk), &[b"pcr1 welcome", hello, signed]).as_ref().try_into().unwrap()
}

fn body(kind: u8, public: &[u8]) -> [u8; HANDSHAKE_LEN] {
    let mut m = [0u8; HANDSHAKE_LEN];
    m[0] = kind;
    m[1] = VERSION;
    m[4..36].copy_from_slice(public);
    m[36..52].copy_from_slice(&random::<16>());
    m
}

pub struct ClientHandshake {
    private: EphemeralPrivateKey,
    pub hello: [u8; HANDSHAKE_LEN],
}

impl ClientHandshake {
    pub fn new(psk: &Psk) -> Self {
        let private = EphemeralPrivateKey::generate(&X25519, &SystemRandom::new()).expect("x25519");
        let public = private.compute_public_key().expect("x25519 public");
        let mut hello = body(KIND_HELLO, public.as_ref());
        let tag = hello_tag(psk, &hello[..SIGNED]);
        hello[SIGNED..].copy_from_slice(&tag);
        Self { private, hello }
    }

    pub fn is_welcome(&self, psk: &Psk, welcome: &[u8]) -> bool {
        welcome.len() == HANDSHAKE_LEN
            && welcome[0] == KIND_WELCOME
            && welcome[1] == VERSION
            && mac_ok(
                &auth_key(psk),
                &[b"pcr1 welcome", &self.hello, &welcome[..SIGNED]],
                &welcome[SIGNED..],
            )
    }

    /// Returns the (seal, open) pair for the client side.
    pub fn finish(self, psk: &Psk, welcome: &[u8]) -> Option<(Sealer, Opener)> {
        if !self.is_welcome(psk, welcome) {
            return None;
        }
        let peer = UnparsedPublicKey::new(&X25519, welcome[4..36].to_vec());
        let hello = self.hello;
        let (c2s, s2c) =
            agree_ephemeral(self.private, &peer, |dh| derive_keys(dh, psk, &hello, welcome)).ok()?;
        Some((Sealer::new(&c2s), Opener::new(&s2c)))
    }
}

/// Host side: checks a HELLO and answers it. `None` means "drop silently".
pub fn accept_hello(psk: &Psk, hello: &[u8]) -> Option<([u8; HANDSHAKE_LEN], Sealer, Opener)> {
    if hello.len() != HANDSHAKE_LEN || hello[0] != KIND_HELLO || hello[1] != VERSION {
        return None;
    }
    if !mac_ok(&auth_key(psk), &[b"pcr1 hello", &hello[..SIGNED]], &hello[SIGNED..]) {
        return None;
    }
    let private = EphemeralPrivateKey::generate(&X25519, &SystemRandom::new()).ok()?;
    let public = private.compute_public_key().ok()?;
    let mut welcome = body(KIND_WELCOME, public.as_ref());
    let tag = welcome_tag(psk, hello, &welcome[..SIGNED]);
    welcome[SIGNED..].copy_from_slice(&tag);
    let peer = UnparsedPublicKey::new(&X25519, hello[4..36].to_vec());
    let (c2s, s2c) = agree_ephemeral(private, &peer, |dh| derive_keys(dh, psk, hello, &welcome)).ok()?;
    Some((welcome, Sealer::new(&s2c), Opener::new(&c2s)))
}

fn nonce(seq: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&seq.to_le_bytes());
    Nonce::assume_unique_for_key(n)
}

fn key(k: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, k).expect("aes key"))
}

pub struct Sealer {
    key: LessSafeKey,
    seq: AtomicU64,
}

impl Sealer {
    pub fn new(k: &[u8; 32]) -> Self {
        Self { key: key(k), seq: AtomicU64::new(0) }
    }

    /// Encrypts `plain` into `out` as a complete datagram. Safe to call from several threads.
    pub fn seal(&self, plain: &[u8], out: &mut Vec<u8>) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        out.clear();
        out.push(KIND_DATA);
        out.extend_from_slice(&seq.to_le_bytes());
        let mut aad = [0u8; HDR];
        aad.copy_from_slice(out);
        out.extend_from_slice(plain);
        let tag = self
            .key
            .seal_in_place_separate_tag(nonce(seq), Aad::from(aad), &mut out[HDR..])
            .expect("seal");
        out.extend_from_slice(tag.as_ref());
        seq
    }

    pub fn sent(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }
}

pub struct Opener {
    key: LessSafeKey,
    window: ReplayWindow,
}

impl Opener {
    pub fn new(k: &[u8; 32]) -> Self {
        Self { key: key(k), window: ReplayWindow::default() }
    }

    /// Decrypts a datagram in place. Rejects forgeries, replays and very old packets.
    pub fn open<'a>(&mut self, pkt: &'a mut [u8]) -> Option<(u64, &'a [u8])> {
        if pkt.len() < HDR + TAG + 1 || pkt[0] != KIND_DATA {
            return None;
        }
        let seq = u64::from_le_bytes(pkt[1..HDR].try_into().unwrap());
        if !self.window.fresh(seq) {
            return None;
        }
        let mut aad = [0u8; HDR];
        aad.copy_from_slice(&pkt[..HDR]);
        // On failure ring may scramble the buffer, so callers that try two keys pass a copy.
        let plain = self.key.open_in_place(nonce(seq), Aad::from(aad), &mut pkt[HDR..]).ok()?;
        self.window.mark(seq);
        Some((seq, plain))
    }
}

/// Sliding window over the last 2048 sequence numbers.
pub struct ReplayWindow {
    top: u64,
    bits: [u64; 32],
}

impl Default for ReplayWindow {
    fn default() -> Self {
        Self { top: 0, bits: [0; 32] }
    }
}

impl ReplayWindow {
    const SIZE: u64 = 2048;

    pub fn fresh(&self, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        if seq > self.top {
            return true;
        }
        if self.top - seq >= Self::SIZE {
            return false;
        }
        let i = seq % Self::SIZE;
        self.bits[(i / 64) as usize] & (1 << (i % 64)) == 0
    }

    pub fn mark(&mut self, seq: u64) {
        if seq > self.top {
            if seq - self.top >= Self::SIZE {
                self.bits = [0; 32];
            } else {
                for s in self.top + 1..=seq {
                    let i = s % Self::SIZE;
                    self.bits[(i / 64) as usize] &= !(1 << (i % 64));
                }
            }
            self.top = seq;
        }
        let i = seq % Self::SIZE;
        self.bits[(i / 64) as usize] |= 1 << (i % 64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_and_data() {
        let psk = random::<32>();
        let c = ClientHandshake::new(&psk);
        let (welcome, hs, mut ho) = accept_hello(&psk, &c.hello).unwrap();
        let (cs, mut co) = c.finish(&psk, &welcome).unwrap();
        let mut buf = Vec::new();
        cs.seal(b"input", &mut buf);
        let copy = buf.clone();
        assert_eq!(ho.open(&mut buf).unwrap().1, b"input");
        assert!(ho.open(&mut copy.clone()).is_none(), "replay must be rejected");
        hs.seal(b"video", &mut buf);
        let mut bad = buf.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(co.open(&mut bad).is_none(), "tampering must be rejected");
        assert_eq!(co.open(&mut buf).unwrap().1, b"video");
    }

    #[test]
    fn wrong_key_is_ignored() {
        let c = ClientHandshake::new(&random::<32>());
        assert!(accept_hello(&random::<32>(), &c.hello).is_none());
        let psk = random::<32>();
        let c = ClientHandshake::new(&psk);
        let (mut welcome, _, _) = accept_hello(&psk, &c.hello).unwrap();
        welcome[10] ^= 1;
        assert!(c.finish(&psk, &welcome).is_none());
    }

    #[test]
    fn forged_hellos_are_cheap_to_refuse() {
        let psk = random::<32>();
        let (good, forged) = (ClientHandshake::new(&psk).hello, ClientHandshake::new(&random::<32>()).hello);
        let time = |h: &[u8]| {
            let t = std::time::Instant::now();
            for _ in 0..300 {
                std::hint::black_box(accept_hello(&psk, h));
            }
            t.elapsed().as_secs_f64() / 300.0 * 1e6
        };
        let (g, f) = (time(&good), time(&forged));
        println!("genuine {g:.1} us, forged {f:.1} us");
        assert!(f < g, "forged HELLOs must be refused before the expensive key exchange");
    }

    #[test]
    fn replay_window() {
        let mut w = ReplayWindow::default();
        assert!(!w.fresh(0));
        for s in [1u64, 3, 2, 5000, 4999, 2953] {
            assert!(w.fresh(s), "{s}");
            w.mark(s);
            assert!(!w.fresh(s), "{s}");
        }
        assert!(!w.fresh(2952));
        assert!(w.fresh(4000));
    }

    /// Fixed vectors, checked by the Swift tests too (ios/Tests/VectorTests.swift).
    #[test]
    fn vectors() {
        let psk: Psk = core::array::from_fn(|i| i as u8);
        let dh: [u8; 32] = core::array::from_fn(|i| 0xA0 ^ i as u8);
        let hello: Vec<u8> = (0..84).map(|i| i as u8 ^ 0x11).collect();
        let welcome: Vec<u8> = (0..84).map(|i| i as u8 ^ 0x22).collect();
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let (c2s, s2c) = derive_keys(&dh, &psk, &hello, &welcome);
        let mut pkt = Vec::new();
        Sealer::new(&c2s).seal(b"hello from rust", &mut pkt);
        let got = [
            hex(&hello_tag(&psk, &hello[..SIGNED])),
            hex(&welcome_tag(&psk, &hello, &welcome[..SIGNED])),
            hex(&c2s),
            hex(&s2c),
            hex(&pkt),
        ]
        .join("\n");
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/vectors.txt");
        if std::env::var_os("UPDATE_VECTORS").is_some() {
            std::fs::write(path, &got).unwrap();
        }
        assert_eq!(std::fs::read_to_string(path).unwrap().replace('\r', ""), got);
    }
}
