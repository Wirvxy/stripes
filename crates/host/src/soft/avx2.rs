//! Convert a pair of BGRA rows in one pass, with the same integer rounding as to_nv12_scalar.
use std::arch::x86_64::*;

/// Multiplies unsigned coefficients by signed samples. Centre the pixel bytes at zero so
/// even the largest two-term sum, (16 + 157) * 128, fits in a signed word.
#[target_feature(enable = "avx2")]
fn luma(a: __m256i, b: __m256i) -> __m256i {
    let weights = _mm256_set1_epi32(i32::from_le_bytes([16, 157, 47, 0]));
    let dot = |v| _mm256_maddubs_epi16(weights, _mm256_xor_si256(v, _mm256_set1_epi8(-128)));
    let sum = _mm256_hadd_epi16(dot(a), dot(b));
    // Restore the centre, round, and add the limited-range offset. The unsigned result
    // before shifting is in 4224..=60324.
    let bias = _mm256_set1_epi16(220 * 128 + 128 + 16 * 256);
    _mm256_srli_epi16::<8>(_mm256_add_epi16(sum, bias))
}

/// Eight pixels, grouped into pairs. In each 128-bit lane: U01, U23, V01, V23.
#[target_feature(enable = "avx2")]
fn chroma_row(pixels: __m256i) -> __m256i {
    let weights = |c: [i8; 4]| _mm256_set1_epi32(i32::from_le_bytes(c.map(|n| n as u8)));
    let u = _mm256_maddubs_epi16(pixels, weights([112, -86, -26, 0]));
    let v = _mm256_maddubs_epi16(pixels, weights([-10, -102, 112, 0]));
    // Individual chroma sums fit in +/-28560. Widen to 32 bits before adding pixels.
    _mm256_madd_epi16(_mm256_hadd_epi16(u, v), _mm256_set1_epi16(1))
}

#[target_feature(enable = "avx2")]
fn chroma(a: __m256i, b: __m256i) -> __m256i {
    let sum = _mm256_add_epi32(chroma_row(a), chroma_row(b));
    let bias = _mm256_set1_epi32(512 + 128 * 1024);
    _mm256_srli_epi32::<10>(_mm256_add_epi32(sum, bias))
}

/// Shrinking three pixels A B C into two samples at 1/4 and 1 3/4 gives integer
/// weights (3A+B, B+3C) before division. Do four such groups on 12 BGRA pixels.
#[target_feature(enable = "avx2")]
fn horizontal(row: &[u8]) -> [__m256i; 2] {
    let p = row.first_chunk::<48>().unwrap().as_ptr();
    // SAFETY: all four loads are within these 48 bytes. A lane contains either
    // ABCx or xABC. Put pairs of neighbouring channel values next to one another.
    let (left, right) = unsafe {
        let load = |offset| _mm_loadu_si128(p.add(offset).cast());
        (_mm256_set_m128i(load(24), load(0)), _mm256_set_m128i(load(32), load(8)))
    };
    let order = _mm_setr_epi8(0, 4, 1, 5, 2, 6, 3, 7, 4, 8, 5, 9, 6, 10, 7, 11);
    let first = _mm256_broadcastsi128_si256(order);
    let last = _mm256_add_epi8(first, _mm256_set1_epi8(4));
    let weights = _mm256_blend_epi32::<0x33>(_mm256_set1_epi16(0x0301), _mm256_set1_epi16(0x0103));
    [_mm256_maddubs_epi16(_mm256_shuffle_epi8(left, first), weights),
     _mm256_maddubs_epi16(_mm256_shuffle_epi8(right, last), weights)]
}

/// Apply the same weights vertically and round just once, exactly as in resize().
#[target_feature(enable = "avx2")]
fn shrink(a: &[u8], b: &[u8], c: &[u8]) -> (__m256i, __m256i) {
    let middle = horizontal(b);
    let vertical = |near: [__m256i; 2]| {
        let mix = |n, m| {
            let sum = _mm256_add_epi16(_mm256_mullo_epi16(n, _mm256_set1_epi16(3)), m);
            _mm256_srli_epi16::<4>(_mm256_add_epi16(sum, _mm256_set1_epi16(8)))
        };
        _mm256_packus_epi16(mix(near[0], middle[0]), mix(near[1], middle[1]))
    };
    (vertical(horizontal(a)), vertical(horizontal(c)))
}

/// N is the number of input rows per output pair. Two keeps the original size.
/// Three fuses the 3:2 bilinear resize with conversion, without a temporary frame.
pub(super) fn paint<const N: usize>(src: &[u8], pitch: usize, (w, h): (usize, usize), out: &mut [u8]) {
    assert!(std::is_x86_feature_detected!("avx2"));
    let (luma, chroma) = out.split_at_mut(w * h);
    let workers = if w * h < 1_000_000 && N == 2 { 1 } else { super::WORKERS };
    let pairs = (h / 2).div_ceil(workers);
    std::thread::scope(|s| {
        let mut chunks = luma.chunks_mut(2 * pairs * w).zip(chroma.chunks_mut(pairs * w)).enumerate();
        // Give the calling thread a share too.
        let first = chunks.next();
        let convert = |(part, (y, uv)): (usize, (&mut [u8], &mut [u8]))| {
            // SAFETY: AVX2 support was checked above.
            unsafe { rows::<N>(&src[part * pairs * N * pitch..], pitch, w, y, uv) }
        };
        for chunk in chunks {
            s.spawn(move || convert(chunk));
        }
        if let Some(chunk) = first {
            convert(chunk);
        }
    });
}

#[target_feature(enable = "avx2")]
unsafe fn rows<const N: usize>(src: &[u8], pitch: usize, w: usize, y: &mut [u8], uv: &mut [u8]) {
    assert!(N == 2 || N == 3);
    assert!(w >= 16 && w % 2 == 0);
    for (i, (yy, uv)) in y.chunks_exact_mut(2 * w).zip(uv.chunks_exact_mut(w)).enumerate() {
        let row = |j: usize| &src[(N * i + j) * pitch..][..w * 2 * N];
        let (a, b) = (row(0), row(1));
        let (ya, yb) = yy.split_at_mut(w);
        for x in (0..w).step_by(16) {
            // Overlap the last block on short tails. Its even starting column preserves
            // the two-by-two chroma groups, and no row padding is read or written.
            let x = x.min(w - 16);
            // SAFETY: x..x+16 is contained in each of the w-pixel rows above.
            let (a0, a1, b0, b1) = if N == 3 {
                let c = row(2);
                let block = |k: usize| shrink(&a[k..], &b[k..], &c[k..]);
                let (a0, b0) = block(6 * x);
                let (a1, b1) = block(6 * x + 48);
                (a0, a1, b0, b1)
            } else {
                let pa = a.as_ptr().add(4 * x).cast::<__m256i>();
                let pb = b.as_ptr().add(4 * x).cast::<__m256i>();
                (_mm256_loadu_si256(pa), _mm256_loadu_si256(pa.add(1)),
                 _mm256_loadu_si256(pb), _mm256_loadu_si256(pb.add(1)))
            };
            // Horizontal sums and packs work separately in each 128-bit lane.
            let yy = _mm256_packus_epi16(luma(a0, a1), luma(b0, b1));
            let yy = _mm256_permutevar8x32_epi32(yy, _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7));
            _mm_storeu_si128(ya.as_mut_ptr().add(x).cast(), _mm256_castsi256_si128(yy));
            _mm_storeu_si128(yb.as_mut_ptr().add(x).cast(), _mm256_extracti128_si256::<1>(yy));

            let pairs = _mm256_packs_epi32(chroma(a0, b0), chroma(a1, b1));
            let order = _mm_setr_epi8(0, 4, 2, 6, 8, 12, 10, 14, -1, -1, -1, -1, -1, -1, -1, -1);
            let interleaved = _mm256_shuffle_epi8(pairs, _mm256_broadcastsi128_si256(order));
            let packed = _mm256_permutevar8x32_epi32(interleaved, _mm256_setr_epi32(0, 4, 1, 5, 0, 0, 0, 0));
            _mm_storeu_si128(uv.as_mut_ptr().add(x).cast(), _mm256_castsi256_si128(packed));
        }
    }
}
