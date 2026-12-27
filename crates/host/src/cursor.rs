//! Turns Windows cursor shapes into premultiplied BGRA for the phone to draw.
use proto::wire::CursorShape;

pub const MONO: u32 = 1;
pub const COLOR: u32 = 2;
pub const MASKED: u32 = 4;

const CLEAR: [u8; 4] = [0, 0, 0, 0];
const BLACK: [u8; 4] = [0, 0, 0, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];

/// The phone ignores larger cursors.
const MAX_SIDE: usize = 512;

/// `h` is the visible height; a monochrome buffer holds two masks of that height.
pub fn convert(kind: u32, w: usize, h: usize, pitch: usize, hot: (i32, i32), b: &[u8]) -> Option<CursorShape> {
    let rows = if kind == MONO { h * 2 } else { h };
    let row = if kind == MONO { w.div_ceil(8) } else { w * 4 };
    if w == 0 || h == 0 || w > 4096 || h > 4096 || pitch < row || b.len() < (rows - 1) * pitch + row {
        return None;
    }
    let mut px = vec![CLEAR; w * h];
    let mut invert = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if kind == MONO {
                let bit = |r: usize| b[r * pitch + x / 8] >> (7 - x % 8) & 1 == 1;
                match (bit(y), bit(y + h)) {
                    (false, false) => px[i] = BLACK,
                    (false, true) => px[i] = WHITE,
                    (true, false) => {}
                    (true, true) => invert[i] = true,
                }
                continue;
            }
            let p: [u8; 4] = b[y * pitch + x * 4..][..4].try_into().unwrap();
            match kind {
                COLOR => {
                    let mul = |c: u8| ((c as u32 * p[3] as u32 + 127) / 255) as u8;
                    px[i] = [mul(p[0]), mul(p[1]), mul(p[2]), p[3]];
                }
                MASKED if p[3] == 0 => px[i] = [p[0], p[1], p[2], 255],
                MASKED => invert[i] = p[..3] != [0, 0, 0],
                _ => return None,
            }
        }
    }
    // The phone cannot invert the video under the cursor (the text I-beam does that), so show
    // those pixels black with a white edge: visible on any background.
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if invert[i] {
                px[i] = BLACK;
            } else if px[i] == CLEAR {
                let near = (y.saturating_sub(1)..=(y + 1).min(h - 1))
                    .any(|v| (x.saturating_sub(1)..=(x + 1).min(w - 1)).any(|u| invert[v * w + u]));
                if near {
                    px[i] = WHITE;
                }
            }
        }
    }
    let hot = (hot.0.clamp(0, w as i32 - 1) as usize, hot.1.clamp(0, h as i32 - 1) as usize);
    let n = w.max(h).div_ceil(MAX_SIDE);
    let (px, w, h) = shrink(px, w, h, n);
    Some(CursorShape {
        id: 0,
        width: w as u16,
        height: h as u16,
        hot_x: (hot.0 / n) as u16,
        hot_y: (hot.1 / n) as u16,
        bgra: px.concat(),
    })
}

/// Averages blocks of `n` x `n` pixels. Correct because the colours are premultiplied.
fn shrink(px: Vec<[u8; 4]>, w: usize, h: usize, n: usize) -> (Vec<[u8; 4]>, usize, usize) {
    if n <= 1 {
        return (px, w, h);
    }
    let (sw, sh) = (w.div_ceil(n), h.div_ceil(n));
    let mut out = Vec::with_capacity(sw * sh);
    for y in 0..sh {
        for x in 0..sw {
            let mut sum = [0u32; 4];
            for v in (y * n..(y + 1) * n).take_while(|v| *v < h) {
                for p in &px[v * w + x * n..v * w + ((x + 1) * n).min(w)] {
                    (0..4).for_each(|c| sum[c] += p[c] as u32);
                }
            }
            // Pixels past the edge count as transparent.
            out.push(sum.map(|c| (c / (n * n) as u32) as u8));
        }
    }
    (out, sw, sh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &CursorShape, x: usize, y: usize) -> [u8; 4] {
        s.bgra[(y * s.width as usize + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn monochrome() {
        // 8x2: AND masks, then XOR masks. Row 0: black, white, clear, clear, invert, clear...
        let b = [0b0011_1111, 0xFF, 0b0100_1000, 0x00];
        let s = convert(MONO, 8, 2, 1, (4, 0), &b).unwrap();
        assert_eq!((s.width, s.height, s.hot_x), (8, 2, 4));
        assert_eq!([at(&s, 0, 0), at(&s, 1, 0), at(&s, 2, 0)], [BLACK, WHITE, CLEAR]);
        assert_eq!([at(&s, 3, 0), at(&s, 4, 0), at(&s, 5, 1), at(&s, 6, 0)], [WHITE, BLACK, WHITE, CLEAR]);
    }

    #[test]
    fn color_is_premultiplied() {
        let s = convert(COLOR, 1, 1, 4, (0, 0), &[200, 100, 0, 128]).unwrap();
        assert_eq!(at(&s, 0, 0), [100, 50, 0, 128]);
    }

    #[test]
    fn masked_color() {
        let b = [1, 2, 3, 0, 0, 0, 0, 255, 255, 255, 255, 255];
        let s = convert(MASKED, 3, 1, 12, (9, -4), &b).unwrap();
        assert_eq!([at(&s, 0, 0), at(&s, 1, 0), at(&s, 2, 0)], [[1, 2, 3, 255], WHITE, BLACK]);
        assert_eq!((s.hot_x, s.hot_y), (2, 0));
    }

    #[test]
    fn huge_cursors_are_scaled_down() {
        let (w, h) = (1025, 700);
        let s = convert(COLOR, w, h, w * 4, (900, 600), &[200, 100, 50, 255].repeat(w * h)).unwrap();
        assert_eq!((s.width, s.height, s.hot_x, s.hot_y), (342, 234, 300, 200));
        assert_eq!(s.bgra.len(), 342 * 234 * 4);
        assert_eq!(at(&s, 100, 100), [200, 100, 50, 255]);
        let s = convert(COLOR, 512, 512, 2048, (1, 1), &vec![255; 512 * 2048]).unwrap();
        assert_eq!((s.width, s.height), (512, 512));
    }

    #[test]
    fn short_buffers_are_refused() {
        assert!(convert(COLOR, 32, 32, 128, (0, 0), &[0; 100]).is_none());
        assert!(convert(MONO, 32, 32, 4, (0, 0), &[0; 128]).is_none());
    }
}
