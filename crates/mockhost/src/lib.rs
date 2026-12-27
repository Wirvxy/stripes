//! Helpers shared by the two test tools.
use proto::crypto::Psk;
use std::io;

/// Recorded clip: repeated `[len u32][flags u8][annex-b data]`.
pub fn read_clip(path: &str) -> io::Result<Vec<(u8, Vec<u8>)>> {
    let b = std::fs::read(path)?;
    let (mut i, mut v) = (0, Vec::new());
    while i + 5 <= b.len() {
        let n = u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
        let end = i + 5 + n;
        if end > b.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        v.push((b[i + 4], b[i + 5..end].to_vec()));
        i = end;
    }
    Ok(v)
}

pub fn write_frame(out: &mut impl io::Write, flags: u8, data: &[u8]) -> io::Result<()> {
    out.write_all(&(data.len() as u32).to_le_bytes())?;
    out.write_all(&[flags])?;
    out.write_all(data)
}

pub fn parse_psk(hex: &str) -> Option<Psk> {
    let v: Option<Vec<u8>> = (0..hex.len() / 2).map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()).collect();
    v?.try_into().ok()
}

pub fn arg(name: &str) -> Option<String> {
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        if x == name {
            return a.next();
        }
    }
    None
}
