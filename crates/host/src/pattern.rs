//! Synthetic picture for tests: four coloured quadrants and a moving black square.
use crate::encoder::Encoder;
use crate::gpu::{Converter, Gpu};
use proto::wire::{FLAG_HEVC, FLAG_KEY};
use windows::core::Result;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY};

pub struct Pattern {
    pub size: (u32, u32),
    tex: ID3D11Texture2D,
    pixels: Vec<u8>,
}

/// Left edge of the square in frame `n`: it crosses the picture in 120 frames.
fn square_x(n: u32, w: u32) -> u32 {
    n % 120 * (w - 60) / 119
}

fn quadrant(x: u32, y: u32, (w, h): (u32, u32)) -> [u8; 4] {
    match (x < w / 2, y < h / 2) {
        (true, true) => [0, 0, 255, 255],
        (false, true) => [0, 255, 0, 255],
        (true, false) => [255, 0, 0, 255],
        (false, false) => [255, 255, 255, 255],
    }
}

impl Pattern {
    pub fn new(gpu: &Gpu, size: (u32, u32)) -> Result<Self> {
        let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        let tex = gpu.texture(size.0, size.1, DXGI_FORMAT_B8G8R8A8_UNORM, bind)?;
        let pixels = (0..size.1).flat_map(|y| (0..size.0).flat_map(move |x| quadrant(x, y, size))).collect();
        Ok(Self { size, tex, pixels })
    }

    pub fn draw(&mut self, gpu: &Gpu, n: u32) -> &ID3D11Texture2D {
        let (w, h) = self.size;
        let left = square_x(n, w);
        for y in h / 2 - 30..h / 2 + 30 {
            for x in 0..w {
                let c = if (left..left + 60).contains(&x) { [0, 0, 0, 255] } else { quadrant(x, y, self.size) };
                self.pixels[((y * w + x) * 4) as usize..][..4].copy_from_slice(&c);
            }
        }
        unsafe { gpu.ctx.UpdateSubresource(&self.tex, 0, None, self.pixels.as_ptr() as _, w * 4, 0) };
        &self.tex
    }
}

/// A demanding picture for benchmarks, the same on every run: a page of dense text that scrolls
/// quickly, with a noisy video in its corner. Only the GPU copies pixels per frame.
pub struct Busy {
    pub size: (u32, u32),
    tex: ID3D11Texture2D,
    /// The page twice, one below the other, so that scrolling can wrap around.
    page: ID3D11Texture2D,
    clips: Vec<ID3D11Texture2D>,
}

const CLIP: (u32, u32) = (640, 360);
const SCROLL: u32 = 18;

struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

fn page((w, h): (u32, u32)) -> Vec<u8> {
    let mut r = Random(0x1234_5678);
    let mut px = [250u8, 250, 250, 255].repeat((w * h) as usize);
    for row in 0..h / 20 {
        let ink = if row % 9 == 0 { [180, 60, 20, 255] } else { [40, 40, 40, 255] };
        let mut x = 40;
        while x + 60 < w {
            for _ in 0..2 + r.next() % 8 {
                let glyph = (r.next(), r.next(), r.next());
                for i in 0..84u32 {
                    let bits = [glyph.0, glyph.1, glyph.2][(i / 32) as usize];
                    if bits >> (i % 32) & 1 == 1 {
                        let at = (((row * 20 + 4 + i / 7) * w + x + i % 7) * 4) as usize;
                        px[at..at + 4].copy_from_slice(&ink);
                    }
                }
                x += 8;
                if x + 60 >= w {
                    break;
                }
            }
            x += 8;
        }
    }
    px
}

fn clip(n: u32) -> Vec<u8> {
    let mut r = Random(0x9E37_79B9 ^ (n + 1));
    let (w, h) = CLIP;
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let grain = (r.next() % 24) as f32;
            let wave = |k: f32| (((x as f32 * k + n as f32 * 9.0) * 0.03).sin() * ((y as f32 + n as f32 * 5.0) * 0.04).cos() * 90.0 + 118.0 + grain) as u8;
            px.extend_from_slice(&[wave(1.0), wave(0.7), wave(1.4), 255]);
        }
    }
    px
}

impl Busy {
    pub fn new(gpu: &Gpu, size: (u32, u32)) -> Result<Self> {
        let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        let make = |(w, h): (u32, u32)| gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, bind);
        let fill = |t: &ID3D11Texture2D, px: &[u8], w: u32| unsafe { gpu.ctx.UpdateSubresource(t, 0, None, px.as_ptr() as _, w * 4, 0) };
        let sheet = make((size.0, size.1 * 2))?;
        let once = page(size);
        fill(&sheet, &[&once[..], &once[..]].concat(), size.0);
        let mut clips = Vec::new();
        for n in 0..16 {
            let t = make(CLIP)?;
            fill(&t, &clip(n), CLIP.0);
            clips.push(t);
        }
        Ok(Self { size, tex: make(size)?, page: sheet, clips })
    }

    pub fn draw(&mut self, gpu: &Gpu, n: u32) -> &ID3D11Texture2D {
        let (w, h) = self.size;
        let top = n * SCROLL % h;
        let part = D3D11_BOX { left: 0, top, front: 0, right: w, bottom: top + h, back: 1 };
        unsafe {
            gpu.ctx.CopySubresourceRegion(&self.tex, 0, 0, 0, 0, &self.page, 0, Some(&part));
            gpu.ctx.CopySubresourceRegion(&self.tex, 0, w - CLIP.0 - 40, 40, 0, &self.clips[n as usize % 16], 0, None);
        }
        &self.tex
    }
}

/// A test picture for the processor alone: a page of text that scrolls slowly, with a black square
/// that moves across it.
pub struct Drawn {
    pub size: (u32, u32),
    page: Vec<u8>,
    pixels: Vec<u8>,
}

impl Drawn {
    pub fn new(size: (u32, u32)) -> Self {
        let page = page(size);
        Self { size, pixels: page.clone(), page }
    }

    /// Returns tightly packed BGRA rows.
    pub fn draw(&mut self, n: u32) -> &[u8] {
        let (w, h) = self.size;
        let row = w as usize * 4;
        let cut = (n * 2 % h) as usize * row;
        let (top, bottom) = self.pixels.split_at_mut(self.page.len() - cut);
        top.copy_from_slice(&self.page[cut..]);
        bottom.copy_from_slice(&self.page[..cut]);
        let left = square_x(n, w) as usize * 4;
        for line in self.pixels.chunks_exact_mut(row).skip(h as usize / 2 - 30).take(60) {
            line[left..left + 60 * 4].copy_from_slice(&[[0, 0, 0, 255]; 60].as_flattened());
        }
        &self.pixels
    }
}

/// Writes the 120-frame clip used as a test fixture by the iPhone app.
pub fn record(gpu: &Gpu, path: &str, hevc: bool) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let size = (1280, 720);
    let mut pattern = Pattern::new(gpu, size)?;
    let mut conv = Converter::new(gpu, size, size, DXGI_MODE_ROTATION_IDENTITY)?;
    let mut enc = Encoder::new(gpu, hevc, size, 60, 4_000, 4_000)?;
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut bytes = 0;
    for n in 0..120 {
        let nv12 = conv.convert(gpu, pattern.draw(gpu, n))?;
        let (data, key) = enc.encode(&nv12, n == 0)?;
        if key != (n == 0) {
            return Err(format!("frame {n}: keyframe = {key}").into());
        }
        let flags = if key { FLAG_KEY } else { 0 } | if hevc { FLAG_HEVC } else { 0 };
        mockhost::write_frame(&mut out, flags, &data)?;
        bytes += data.len();
    }
    println!("{path}: 120 frames, {bytes} bytes, {}", enc.name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drawn_picture_moves_and_wraps_around() {
        let mut d = Drawn::new((320, 200));
        let first = d.draw(0).to_vec();
        assert_eq!(first.len(), 320 * 200 * 4);
        assert_eq!(first[100 * 320 * 4..][..4], [0, 0, 0, 255], "the square starts at the left");
        assert_ne!(d.draw(1), first);
        // Both the page and the square are back where they began after 600 frames.
        assert_eq!(d.draw(600), first);
    }
}
