//! Prepares keyframes for Android's decoders.
//!
//! The PC never sends pictures out of order. Its H.264 header does not say so in a place every
//! decoder looks at, and one that is unsure holds pictures back, each a whole frame of delay. So
//! the header is completed here: no reordering, and no more stored pictures than are referenced.

/// Start of the next start code at or after `from`, and the start of the unit behind it.
fn next_unit(b: &[u8], from: usize) -> Option<(usize, usize)> {
    let i = from + b.get(from..)?.windows(3).position(|w| w == [0, 0, 1])?;
    let start = if i > from && b[i - 1] == 0 { i - 1 } else { i };
    Some((start, i + 3))
}

pub struct Header {
    /// What the decoder gets before the first picture: SPS and PPS, or VPS, SPS and PPS together.
    pub config: Vec<Vec<u8>>,
    /// Only known for H.264.
    pub size: Option<(u32, u32)>,
    /// Where the picture itself starts.
    pub body: usize,
}

/// Reads the parameter sets in front of a keyframe. `None` if there are none.
pub fn read(frame: &[u8], hevc: bool) -> Option<Header> {
    let (mut sets, mut size) = (Vec::new(), None);
    let mut unit = next_unit(frame, 0);
    while let Some((start, at)) = unit {
        let first = *frame.get(at)?;
        let kind = if hevc { first >> 1 & 63 } else { first & 31 };
        if if hevc { kind < 32 } else { (1..=5).contains(&kind) } {
            let config = match (sets.len(), hevc) {
                (0, _) => return None,
                (_, true) => vec![sets.concat()],
                (_, false) => sets,
            };
            return Some(Header { config, size, body: start });
        }
        let following = next_unit(frame, at);
        let mut end = following.map_or(frame.len(), |f| f.0);
        while end > at && frame[end - 1] == 0 {
            end -= 1;
        }
        let bytes = &frame[at..end];
        if if hevc { (32..=34).contains(&kind) } else { kind == 7 || kind == 8 } {
            let mut set = vec![0, 0, 0, 1];
            match if !hevc && kind == 7 { without_delay(bytes) } else { None } {
                Some((better, dimensions)) => {
                    set.extend(better);
                    size = Some(dimensions);
                }
                None => set.extend(bytes),
            }
            sets.push(set);
        }
        unit = following;
    }
    None
}

struct Bits<'a>(&'a [u8], usize);

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let b = *self.0.get(self.1 >> 3)? >> (7 - (self.1 & 7)) & 1;
        self.1 += 1;
        Some(b as u32)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        self.1 += n;
        (self.1 <= self.0.len() * 8).then_some(())
    }
    fn u(&mut self, n: usize) -> Option<u32> {
        (0..n).try_fold(0, |v, _| Some(v << 1 | self.bit()?))
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1) as u32 + self.u(zeros)?)
    }
    fn hrd(&mut self) -> Option<()> {
        let n = self.ue()? + 1;
        self.skip(8)?;
        for _ in 0..n.min(33) {
            self.ue()?;
            self.ue()?;
            self.skip(1)?;
        }
        self.skip(20)
    }
}

#[derive(Default)]
struct Out(Vec<u8>, usize);

impl Out {
    fn bit(&mut self, b: u32) {
        if self.1 & 7 == 0 {
            self.0.push(0);
        }
        *self.0.last_mut().unwrap() |= (b as u8) << (7 - (self.1 & 7));
        self.1 += 1;
    }
    fn ue(&mut self, v: u32) {
        let bits = 32 - (v + 1).leading_zeros();
        for _ in 1..bits {
            self.bit(0);
        }
        for i in (0..bits).rev() {
            self.bit((v + 1) >> i & 1);
        }
    }
}

/// The same H.264 sequence header, but saying that no picture has to wait for a later one.
fn without_delay(unit: &[u8]) -> Option<(Vec<u8>, (u32, u32))> {
    // Take out the bytes that keep start codes from appearing by chance.
    let mut raw = Vec::with_capacity(unit.len());
    let mut zeros = 0;
    for &b in unit {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        raw.push(b);
    }
    let mut r = Bits(&raw, 8);
    let profile = r.u(8)?;
    r.skip(16)?;
    r.ue()?;
    let mut chroma = 1;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128].contains(&profile) {
        chroma = r.ue()?;
        if chroma == 3 {
            r.skip(1)?;
        }
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
        if r.bit()? == 1 {
            return None; // Scaling lists: no encoder here uses them.
        }
    }
    r.ue()?;
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => return None,
        _ => {}
    }
    let references = r.ue()?;
    r.skip(1)?;
    let mut width = (r.ue()? + 1) * 16;
    let map_units = r.ue()? + 1;
    let frames_only = r.bit()?;
    let mut height = map_units * 16 * (2 - frames_only);
    if frames_only == 0 {
        r.skip(1)?;
    }
    r.skip(1)?;
    if r.bit()? == 1 {
        let (x, y) = (if chroma == 1 || chroma == 2 { 2 } else { 1 }, if chroma == 1 { 2 } else { 1 } * (2 - frames_only));
        width = width.checked_sub(x * (r.ue()? + r.ue()?))?;
        height = height.checked_sub(y * (r.ue()? + r.ue()?))?;
    }

    let mut o = Out::default();
    let copy = |o: &mut Out, from: usize, to: usize| {
        let mut b = Bits(&raw, from);
        for _ in from..to {
            o.bit(b.bit().unwrap());
        }
    };
    copy(&mut o, 0, r.1);
    let has_vui = r.bit()? == 1;
    o.bit(1);
    if has_vui {
        let from = r.1;
        if r.bit()? == 1 && r.u(8)? == 255 {
            r.skip(32)?;
        }
        if r.bit()? == 1 {
            r.skip(1)?;
        }
        if r.bit()? == 1 {
            r.skip(4)?;
            if r.bit()? == 1 {
                r.skip(24)?;
            }
        }
        if r.bit()? == 1 {
            r.ue()?;
            r.ue()?;
        }
        if r.bit()? == 1 {
            r.skip(65)?;
        }
        let nal = r.bit()? == 1;
        if nal {
            r.hrd()?;
        }
        let vcl = r.bit()? == 1;
        if vcl {
            r.hrd()?;
        }
        if nal || vcl {
            r.skip(1)?;
        }
        r.skip(1)?;
        copy(&mut o, from, r.1);
    } else {
        for _ in 0..8 {
            o.bit(0);
        }
    }
    o.bit(1); // There are limits, and here they are:
    o.bit(1); // motion vectors may point outside the picture,
    for v in [2, 1, 15, 15] {
        o.ue(v); // the usual sizes,
    }
    o.ue(0); // nothing is out of order,
    o.ue(references.max(1)); // and nothing else is worth keeping.
    o.bit(1);

    let mut out = Vec::with_capacity(o.0.len() + 8);
    let mut zeros = 0;
    for b in o.0 {
        if zeros == 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    Some((out, (width, height)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::formats::YUVSource;

    fn clip(name: &str) -> Vec<(u8, Vec<u8>)> {
        let b = std::fs::read(format!("{}/../../ios/Tests/Fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let (mut i, mut v) = (0, Vec::new());
        while i < b.len() {
            let n = u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
            v.push((b[i + 4], b[i + 5..i + 5 + n].to_vec()));
            i += 5 + n;
        }
        v
    }

    fn pictures(frames: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut d = openh264::decoder::Decoder::new().unwrap();
        let mut out = Vec::new();
        for f in frames {
            if let Some(p) = d.decode(f).unwrap() {
                out.push([p.y(), p.u(), p.v()].concat());
            }
        }
        out
    }

    #[test]
    fn a_completed_header_changes_no_picture() {
        let clip = clip("pattern_h264.pcrv");
        let before: Vec<_> = clip.iter().map(|f| f.1.clone()).collect();
        let mut keys = 0;
        let after: Vec<_> = clip
            .iter()
            .map(|(flags, f)| {
                if flags & 1 == 0 {
                    return f.clone();
                }
                keys += 1;
                let h = read(f, false).unwrap();
                assert_eq!((h.size, h.config.len()), (Some((1280, 720)), 2));
                [h.config.concat(), f[h.body..].to_vec()].concat()
            })
            .collect();
        assert!(keys > 0);
        let (a, b) = (pictures(&before), pictures(&after));
        assert!(a.len() >= clip.len() - 1, "only {} of {} pictures", a.len(), clip.len());
        assert!(a == b, "the pictures differ");
    }

    #[test]
    fn completing_it_twice_is_the_same_as_once() {
        let clip = clip("pattern_h264.pcrv");
        let once = read(&clip[0].1, false).unwrap();
        let sps = &once.config[0][4..];
        let twice = without_delay(sps).unwrap();
        assert_eq!((twice.0.as_slice(), twice.1), (sps, (1280, 720)));
    }

    #[test]
    fn hevc_sets_are_kept_as_they_are() {
        let clip = clip("pattern_hevc.pcrv");
        let h = read(&clip[0].1, true).unwrap();
        assert_eq!(h.config.len(), 1);
        assert_eq!(h.config[0].windows(4).filter(|w| *w == [0, 0, 0, 1]).count(), 3);
        assert!(clip[0].1[h.body..].starts_with(&[0, 0]));
        assert!(clip.iter().filter(|f| f.0 & 1 == 0).all(|f| read(&f.1, true).is_none()));
    }

    #[test]
    fn broken_headers_do_not_panic() {
        let clip = clip("pattern_h264.pcrv");
        for n in 0..200 {
            read(&clip[0].1[..n], false);
            read(&clip[0].1[..n], true);
        }
        let mut f = clip[0].1.clone();
        for i in 0..60 {
            for v in [0, 1, 3, 0x80, 0xFF] {
                let old = std::mem::replace(&mut f[i], v);
                read(&f, false);
                f[i] = old;
            }
        }
    }
}
