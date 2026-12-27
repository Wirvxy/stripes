//! The way around a graphics driver that cannot be trusted: colours are converted and frames encoded
//! by the processor. Slower, and H.264 only, but the video hardware is not used at all.
use crate::encoder::{bitstream, media_type, sequence_header, vbv_bits};
use crate::gpu::fail;
use std::mem::ManuallyDrop;
use windows::core::{Interface, Result, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VARIANT;

#[cfg(target_arch = "x86_64")]
mod avx2;

/// What the processor can keep up with while leaving the PC usable.
pub const FPS: u32 = 30;
pub const MAX_KBPS: u32 = 12_000;

/// Microsoft's H.264 encoder. Synchronous, and works in normal memory only.
pub struct SoftEncoder {
    mft: IMFTransform,
    api: ICodecAPI,
    size: (u32, u32),
    kbps: u32,
    frame: i64,
    header: Vec<u8>,
    /// Size of the output buffer we have to bring along; None if the encoder brings its own.
    room: Option<u32>,
}

impl SoftEncoder {
    pub fn new(size: (u32, u32), kbps: u32) -> Result<Self> {
        let kbps = kbps.min(MAX_KBPS);
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)?;
            let api: ICodecAPI = mft.cast()?;
            let set = |k: &GUID, v: VARIANT| api.SetValue(k, &v);
            // Without this it holds frames back.
            set(&CODECAPI_AVLowLatencyMode, true.into())?;
            set(&CODECAPI_AVEncCommonRateControlMode, (eAVEncCommonRateControlMode_CBR.0 as u32).into())?;
            set(&CODECAPI_AVEncCommonMeanBitRate, (kbps * 1000).into())?;
            let _ = set(&CODECAPI_AVEncCommonBufferSize, vbv_bits(kbps, FPS).into());
            let _ = set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());
            let _ = set(&CODECAPI_AVEncMPVGOPSize, u32::MAX.into());
            let _ = set(&CODECAPI_AVEncCommonQualityVsSpeed, 0u32.into());

            let out = media_type(&MFVideoFormat_H264, size, FPS)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, kbps * 1000)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
            mft.SetOutputType(0, &out, 0)?;
            mft.SetInputType(0, &media_type(&MFVideoFormat_NV12, size, FPS)?, 0)?;
            let info = mft.GetOutputStreamInfo(0)?;
            let own = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let header = sequence_header(&mft);
            let room = (!own).then_some(info.cbSize.max(nv12_len(size) as u32));
            Ok(Self { mft, api, size, kbps, frame: 0, header, room })
        }
    }

    pub fn set_kbps(&mut self, kbps: u32) {
        let kbps = kbps.min(MAX_KBPS);
        if kbps.abs_diff(self.kbps) * 20 < self.kbps {
            return;
        }
        self.kbps = kbps;
        unsafe {
            let _ = self.api.SetValue(&CODECAPI_AVEncCommonBufferSize, &vbv_bits(kbps, FPS).into());
            let _ = self.api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &(kbps * 1000).into());
        }
    }

    /// Encodes one tightly packed NV12 picture. Returns (Annex B data, keyframe).
    pub fn encode(&mut self, nv12: &[u8], force_key: bool) -> Result<(Vec<u8>, bool)> {
        if nv12.len() != nv12_len(self.size) {
            return Err(fail("picture has the wrong size"));
        }
        unsafe {
            if force_key {
                self.api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &1u32.into())?;
            }
            let sample = MFCreateSample()?;
            sample.AddBuffer(&memory(nv12)?)?;
            let dur = 10_000_000 / FPS as i64;
            sample.SetSampleTime(self.frame * dur)?;
            sample.SetSampleDuration(dur)?;
            self.frame += 1;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        // One picture in, one frame out; the second round is for a change of format.
        for _ in 0..2 {
            let own = match self.room {
                Some(n) => unsafe {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(n)?)?;
                    Some(s)
                },
                None => None,
            };
            let mut o = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(own), ..Default::default() }];
            let mut status = 0;
            let r = unsafe { self.mft.ProcessOutput(0, &mut o, &mut status) };
            let sample = unsafe {
                ManuallyDrop::drop(&mut o[0].pEvents);
                ManuallyDrop::take(&mut o[0].pSample)
            };
            match r {
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => unsafe {
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                    self.header = sequence_header(&self.mft);
                },
                Err(e) => return Err(e),
                Ok(()) => return bitstream(&sample.ok_or_else(|| fail("encoder returned no data"))?, &self.header, false),
            }
        }
        Err(fail("the software encoder keeps changing its format"))
    }
}

fn memory(bytes: &[u8]) -> Result<IMFMediaBuffer> {
    unsafe {
        let buf = MFCreateMemoryBuffer(bytes.len() as u32)?;
        let mut p = std::ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        buf.Unlock()?;
        buf.SetCurrentLength(bytes.len() as u32)?;
        Ok(buf)
    }
}

pub fn nv12_len((w, h): (u32, u32)) -> usize {
    w as usize * h as usize * 3 / 2
}

/// How far the captured surface has to be turned clockwise to be upright.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Turn {
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

/// Turns captured BGRA pictures into NV12 (BT.709, limited range) of another size.
pub struct Painter {
    from: (usize, usize),
    to: (usize, usize),
    turn: Turn,
    /// Only used when the picture has to be turned or resized.
    upright: Vec<u8>,
    resized: Vec<u8>,
    pub nv12: Vec<u8>,
}

/// Each takes its share of the rows.
const WORKERS: usize = 4;

impl Painter {
    /// `from` is the size as captured, before turning. `to` must have even sides.
    pub fn new(from: (u32, u32), to: (u32, u32), turn: Turn) -> Self {
        assert!(to.0 % 2 == 0 && to.1 % 2 == 0 && from.0 > 0 && from.1 > 0);
        let usizes = |(w, h): (u32, u32)| (w as usize, h as usize);
        Self { from: usizes(from), to: usizes(to), turn, upright: Vec::new(), resized: Vec::new(), nv12: vec![0; nv12_len(to)] }
    }

    /// `src` holds rows of `pitch` bytes each.
    pub fn paint(&mut self, src: &[u8], pitch: usize) -> Result<&[u8]> {
        let (w, h) = self.from;
        if pitch < w * 4 || src.len() < pitch * (h - 1) + w * 4 {
            return Err(fail("the captured picture is smaller than announced"));
        }
        let (mut now, mut size, mut row) = (src, (w, h), pitch);
        if self.turn != Turn::None {
            size = rotate(src, (w, h), pitch, self.turn, &mut self.upright);
            (now, row) = (&self.upright, size.0 * 4);
        }
        // Common iPhone width limit: shrink a 1920x1080 desktop to 1280x720.
        #[cfg(target_arch = "x86_64")]
        if size == (self.to.0 / 2 * 3, self.to.1 / 2 * 3) && self.to.0 >= 16 && std::is_x86_feature_detected!("avx2") {
            avx2::paint::<3>(now, row, self.to, &mut self.nv12);
            return Ok(&self.nv12);
        }
        if size != self.to {
            resize(now, size, row, self.to, &mut self.resized);
            (now, row) = (&self.resized, self.to.0 * 4);
        }
        to_nv12(now, row, self.to, &mut self.nv12);
        Ok(&self.nv12)
    }
}

fn rotate(src: &[u8], (w, h): (usize, usize), pitch: usize, turn: Turn, out: &mut Vec<u8>) -> (usize, usize) {
    let size = if turn == Turn::Half { (w, h) } else { (h, w) };
    out.resize(w * h * 4, 0);
    for (y, line) in out.chunks_exact_mut(size.0 * 4).enumerate() {
        for (x, px) in line.chunks_exact_mut(4).enumerate() {
            let (sx, sy) = match turn {
                Turn::None => (x, y),
                Turn::Quarter => (y, h - 1 - x),
                Turn::Half => (w - 1 - x, h - 1 - y),
                Turn::ThreeQuarters => (w - 1 - y, x),
            };
            px.copy_from_slice(&src[sy * pitch + sx * 4..][..4]);
        }
    }
    size
}

/// Bilinear. Good enough down to half the size, which is as small as phones ask for.
fn resize(src: &[u8], (w, h): (usize, usize), pitch: usize, (tw, th): (usize, usize), out: &mut Vec<u8>) {
    out.resize(tw * th * 4, 0);
    // Centre of each target pixel in the source, in 1/256 pixels: left neighbour and weight of the right one.
    let place = |i: usize, n: usize, t: usize| {
        let at = (((2 * i + 1) * n * 128) / t).saturating_sub(128).min((n - 1) * 256);
        (at >> 8, (at & 255) as u32)
    };
    let across: Vec<(usize, usize, u32)> = (0..tw)
        .map(|x| {
            let (a, f) = place(x, w, tw);
            (a * 4, (a + 1).min(w - 1) * 4, f)
        })
        .collect();
    let across = &across;
    let rows = th.div_ceil(WORKERS);
    std::thread::scope(|s| {
        for (part, chunk) in out.chunks_mut(rows * tw * 4).enumerate() {
            s.spawn(move || {
                for (i, line) in chunk.chunks_exact_mut(tw * 4).enumerate() {
                    let (y, fy) = place(part * rows + i, h, th);
                    let (up, down) = (&src[y * pitch..], &src[(y + 1).min(h - 1) * pitch..]);
                    for (px, &(a, b, fx)) in line.chunks_exact_mut(4).zip(across) {
                        for c in 0..3 {
                            let mix = |r: &[u8]| r[a + c] as u32 * (256 - fx) + r[b + c] as u32 * fx;
                            px[c] = ((mix(up) * (256 - fy) + mix(down) * fy + 32_768) >> 16) as u8;
                        }
                    }
                }
            });
        }
    });
}

fn to_nv12(src: &[u8], pitch: usize, size: (usize, usize), out: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if size.0 >= 16 && std::is_x86_feature_detected!("avx2") {
        avx2::paint::<2>(src, pitch, size, out);
        return;
    }
    to_nv12_scalar(src, pitch, size, out);
}

fn to_nv12_scalar(src: &[u8], pitch: usize, (w, h): (usize, usize), out: &mut [u8]) {
    let (luma, chroma) = out.split_at_mut(w * h);
    // Whole pairs of rows per worker, as two rows share their colours.
    let rows = (h / 2).div_ceil(WORKERS) * 2;
    std::thread::scope(|s| {
        for (part, (luma, chroma)) in luma.chunks_mut(rows * w).zip(chroma.chunks_mut(rows / 2 * w)).enumerate() {
            let src = &src[part * rows * pitch..];
            s.spawn(move || {
                for (y, line) in luma.chunks_exact_mut(w).enumerate() {
                    for (l, p) in line.iter_mut().zip(src[y * pitch..][..w * 4].chunks_exact(4)) {
                        *l = ((16 * p[0] as u32 + 157 * p[1] as u32 + 47 * p[2] as u32 + 128) >> 8) as u8 + 16;
                    }
                }
                for (y, line) in chroma.chunks_exact_mut(w).enumerate() {
                    let (a, b) = (&src[2 * y * pitch..][..w * 4], &src[(2 * y + 1) * pitch..][..w * 4]);
                    for ((uv, a), b) in line.chunks_exact_mut(2).zip(a.chunks_exact(8)).zip(b.chunks_exact(8)) {
                        let sum = |c: usize| a[c] as i32 + a[c + 4] as i32 + b[c] as i32 + b[c + 4] as i32;
                        let (b, g, r) = (sum(0), sum(1), sum(2));
                        uv[0] = (((112 * b - 86 * g - 26 * r + 512) >> 10) + 128) as u8;
                        uv[1] = (((-10 * b - 102 * g + 112 * r + 512) >> 10) + 128) as u8;
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::startup;
    use std::time::Instant;

    fn picture((w, h): (usize, usize), pitch: usize, n: usize) -> Vec<u8> {
        let mut v = vec![0xEE; pitch * h];
        for y in 0..h {
            for x in 0..w {
                // Slopes, a moving block and text-like stripes.
                let block = (x + w - n * 8 % w) % w < 80 && (40..120).contains(&y);
                let stripes = y > h * 3 / 4 && (x / 3 + y / 7) % 3 == 0;
                let px = if block { [30, 60, 220] } else if stripes { [240, 240, 240] } else { [(x * 200 / w) as u8, (y * 200 / h) as u8, 90] };
                v[y * pitch + x * 4..][..3].copy_from_slice(&px);
            }
        }
        v
    }

    #[test]
    fn known_colours_come_out_right() {
        // B, G, R in; Y, U, V of BT.709 limited range out.
        for (px, yuv) in [
            ([0, 0, 0], [16, 128, 128]),
            ([255, 255, 255], [235, 128, 128]),
            ([0, 0, 255], [63, 102, 240]),
            ([0, 255, 0], [173, 42, 26]),
            ([255, 0, 0], [32, 240, 118]),
        ] {
            let src: Vec<u8> = [px[0], px[1], px[2], 255].repeat(16);
            let mut p = Painter::new((4, 4), (4, 4), Turn::None);
            let out = p.paint(&src, 16).unwrap();
            for (got, want) in [(out[0], yuv[0]), (out[16], yuv[1]), (out[17], yuv[2])] {
                assert!((got as i32 - want).abs() <= 2, "{px:?}: {got} instead of {want}");
            }
        }
    }

    #[test]
    fn nv12_matches_scalar_with_padding_and_partial_blocks() {
        let mut rng = 12345u32;
        for (w, h) in (1..=48).map(|n| (n * 2, 18)).chain([(16, 2), (1366, 768), (1920, 1080)]) {
            let pitch = w * 4 + 7;
            // The final row has no padding. A one-byte offset forces unaligned pixel loads.
            let mut src = vec![0; 1 + pitch * (h - 1) + w * 4];
            for byte in &mut src {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                *byte = (rng >> 24) as u8;
            }
            let mut expected = vec![0; w * h * 3 / 2];
            let mut got = vec![0xEE; expected.len() + 2];
            to_nv12_scalar(&src[1..], pitch, (w, h), &mut expected);
            to_nv12(&src[1..], pitch, (w, h), &mut got[1..=expected.len()]);
            assert!(got[1..=expected.len()] == expected, "{w}x{h}");
            assert_eq!((got[0], got[expected.len() + 1]), (0xEE, 0xEE));
            if w % 6 == 0 {
                let to = (w / 3 * 2, (h / 3 * 2).max(2));
                let mut resized = Vec::new();
                resize(&src[1..], (w, h), pitch, to, &mut resized);
                expected.resize(to.0 * to.1 * 3 / 2, 0);
                to_nv12_scalar(&resized, to.0 * 4, to, &mut expected);
                let mut paint = Painter::new((w as u32, h as u32), (to.0 as u32, to.1 as u32), Turn::None);
                assert!(paint.paint(&src[1..], pitch).unwrap() == expected, "{w}x{h} -> {to:?}");
            }
        }
    }

    /// CPU only. Compare the 9e42921 converter with the current one using the same six
    /// frames and alternate their order. Excludes screen capture, encoding and networking.
    #[test]
    #[ignore = "run in release mode with --ignored --nocapture --test-threads=1"]
    fn bench_nv12() {
        use std::hint::black_box;
        #[cfg(target_arch = "x86_64")]
        println!("AVX2 available: {}", std::is_x86_feature_detected!("avx2"));
        for ((w, h), to) in [((1280, 720), (1280, 720)), ((1920, 1080), (1920, 1080)), ((1920, 1080), (1280, 720))] {
            let pitch = w * 4;
            let pictures: Vec<_> = (0..6).map(|n| picture((w, h), pitch, n)).collect();
            let mut before = vec![0; to.0 * to.1 * 3 / 2];
            let mut resized = Vec::new();
            let mut after = Painter::new((w as u32, h as u32), (to.0 as u32, to.1 as u32), Turn::None);
            let mut old = Vec::new();
            let mut new = Vec::new();
            for n in 0..132 {
                let src = black_box(&pictures[n % pictures.len()]);
                for previous in [n % 2 == 0, n % 2 != 0] {
                    let start = Instant::now();
                    if previous {
                        if (w, h) == to {
                            to_nv12_scalar(src, pitch, to, &mut before);
                        } else {
                            resize(src, (w, h), pitch, to, &mut resized);
                            to_nv12_scalar(&resized, to.0 * 4, to, &mut before);
                        }
                    } else {
                        after.paint(src, pitch).unwrap();
                    }
                    let us = start.elapsed().as_nanos() as f64 / 1000.0;
                    if n >= 12 {
                        if previous { old.push(us); } else { new.push(us); }
                    }
                }
                assert!(before == after.nv12, "frame {n}");
            }
            old.sort_by(f64::total_cmp);
            new.sort_by(f64::total_cmp);
            println!("{w}x{h} -> {to:?} (120 pairs, microseconds) median {:.1} -> {:.1} ({:.2}x), p95 {:.1} -> {:.1}",
                     old[60], new[60], old[60] / new[60], old[113], new[113]);
        }
    }

    #[test]
    fn turns_the_right_way() {
        // 2 x 1 pixels: 1, 2. Turned clockwise the left one ends up on top.
        let src = [1, 1, 1, 1, 2, 2, 2, 2];
        let mut out = Vec::new();
        assert_eq!(rotate(&src, (2, 1), 8, Turn::Quarter, &mut out), (1, 2));
        assert_eq!(out, [1, 1, 1, 1, 2, 2, 2, 2]);
        assert_eq!(rotate(&src, (2, 1), 8, Turn::ThreeQuarters, &mut out), (1, 2));
        assert_eq!(out, [2, 2, 2, 2, 1, 1, 1, 1]);
        assert_eq!(rotate(&src, (2, 1), 8, Turn::Half, &mut out), (2, 1));
        assert_eq!(out, [2, 2, 2, 2, 1, 1, 1, 1]);
    }

    #[test]
    fn odd_sizes_and_wide_rows_stay_inside_the_picture() {
        for from in [(1, 1), (3, 5), (1366, 768), (17, 1081)] {
            for turn in [Turn::None, Turn::Quarter, Turn::Half, Turn::ThreeQuarters] {
                for to in [(2, 2), (320, 180), (642, 362)] {
                    let pitch = from.0 * 4 + 28;
                    let src = vec![255; pitch * (from.1 - 1) + from.0 * 4];
                    let mut p = Painter::new((from.0 as u32, from.1 as u32), to, turn);
                    let out = p.paint(&src, pitch).unwrap();
                    assert!(out[..(to.0 * to.1) as usize].iter().all(|y| *y == 236 || *y == 235));
                }
            }
        }
        assert!(Painter::new((4, 4), (4, 4), Turn::None).paint(&[0; 60], 16).is_err());
    }

    /// Windows' decoder, without a graphics device, so it runs on the processor.
    struct Decoder(IMFTransform);

    impl Decoder {
        fn new(size: (u32, u32)) -> Self {
            unsafe {
                let d: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER).unwrap();
                d.cast::<ICodecAPI>().unwrap().SetValue(&CODECAPI_AVLowLatencyMode, &1u32.into()).unwrap();
                d.SetInputType(0, &media_type(&MFVideoFormat_H264, size, FPS).unwrap(), 0).unwrap();
                let s = Self(d);
                s.choose();
                s
            }
        }

        fn choose(&self) {
            unsafe {
                for i in 0.. {
                    let t = self.0.GetOutputAvailableType(0, i).unwrap();
                    if t.GetGUID(&MF_MT_SUBTYPE).unwrap() == MFVideoFormat_NV12 {
                        return self.0.SetOutputType(0, &t, 0).unwrap();
                    }
                }
            }
        }

        /// Returns the brightness plane and its row length.
        fn decode(&self, data: &[u8], n: i64) -> Option<(Vec<u8>, usize)> {
            unsafe {
                let s = MFCreateSample().unwrap();
                s.AddBuffer(&memory(data).unwrap()).unwrap();
                s.SetSampleTime(n * 333_333).unwrap();
                self.0.ProcessInput(0, &s, 0).unwrap();
                loop {
                    let out = MFCreateSample().unwrap();
                    out.AddBuffer(&MFCreateMemoryBuffer(self.0.GetOutputStreamInfo(0).unwrap().cbSize).unwrap()).unwrap();
                    let mut o = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(Some(out)), ..Default::default() }];
                    let mut status = 0;
                    let r = self.0.ProcessOutput(0, &mut o, &mut status);
                    ManuallyDrop::drop(&mut o[0].pEvents);
                    let out = ManuallyDrop::take(&mut o[0].pSample).unwrap();
                    match r {
                        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose(),
                        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return None,
                        r => {
                            r.unwrap();
                            let row = (self.0.GetOutputCurrentType(0).unwrap().GetUINT64(&MF_MT_FRAME_SIZE).unwrap() >> 32) as usize;
                            let buf = out.ConvertToContiguousBuffer().unwrap();
                            let (mut p, mut n) = (std::ptr::null_mut(), 0);
                            buf.Lock(&mut p, None, Some(&mut n)).unwrap();
                            let v = std::slice::from_raw_parts(p, n as usize).to_vec();
                            buf.Unlock().unwrap();
                            return Some((v, row));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn what_goes_in_comes_out_again() {
        startup().unwrap();
        let (w, h) = (640usize, 360usize);
        let mut paint = Painter::new((640, 360), (640, 360), Turn::None);
        let mut enc = SoftEncoder::new((640, 360), 4_000).unwrap();
        let dec = Decoder::new((640, 360));
        let mut seen = 0;
        for n in 0..40 {
            let nv12 = paint.paint(&picture((w, h), w * 4 + 64, n), w * 4 + 64).unwrap().to_vec();
            let force = n == 25;
            let (data, key) = enc.encode(&nv12, force).unwrap();
            assert_eq!(key, n == 0 || force, "frame {n}");
            assert!(data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1]));
            if key {
                assert!(crate::encoder::has_parameter_sets(&data, false), "a phone cannot start with frame {n}");
            }
            if n == 20 {
                enc.set_kbps(1_500);
            }
            if let Some((got, row)) = dec.decode(&data, n as i64) {
                seen += 1;
                let mut err = 0u64;
                for y in 0..h {
                    for x in 0..w {
                        err += (got[y * row + x] as i64 - nv12[y * w + x] as i64).pow(2) as u64;
                    }
                }
                let psnr = 10.0 * (255.0f64 * 255.0 * (w * h) as f64 / err.max(1) as f64).log10();
                assert!(psnr > 30.0, "frame {n} looks wrong: {psnr:.1} dB");
            }
        }
        assert!(seen >= 38, "only {seen} of 40 frames could be decoded");
    }

    /// Prints how long a frame takes; run with --nocapture.
    #[test]
    fn is_fast_enough() {
        startup().unwrap();
        for (from, to) in [((1920, 1080), (1920, 1080)), ((1920, 1080), (1280, 720))] {
            let (mut paint, mut enc) = (Painter::new(from, to, Turn::None), SoftEncoder::new(to, MAX_KBPS).unwrap());
            let pitch = from.0 as usize * 4;
            let pictures: Vec<_> = (0..6).map(|n| picture((from.0 as usize, from.1 as usize), pitch, n)).collect();
            let (mut a, mut b) = (Vec::new(), Vec::new());
            for n in 0..60 {
                let t = Instant::now();
                let nv12 = paint.paint(&pictures[n % 6], pitch).unwrap();
                a.push(t.elapsed().as_micros());
                let t = Instant::now();
                enc.encode(nv12, false).unwrap();
                b.push(t.elapsed().as_micros());
            }
            a.sort();
            b.sort();
            println!("{to:?}: colours {} us, encoding {} us (95 %: {} and {})", a[30], b[30], a[57], b[57]);
        }
    }
}
