//! Draws the window: the tiger painting or the pairing code on top, a coloured panel below.
//!
//! Everything goes through Direct2D's software renderer, so the window never competes with the
//! video encoder for the graphics chip.
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

/// Size of the window's inside, in units of 1/96 inch like every length here.
pub const WIDTH: f32 = 380.0;
pub const HEIGHT: f32 = 616.0;
const ART: f32 = 332.0;
pub const MARGIN: f32 = 32.0;
const BODY: f32 = 60.0;

// All taken from the painting.
const PAPER: u32 = 0xF2EFE4;
const PLUM: u32 = 0x200B21;
const RED: u32 = 0xA2362A;

static TIGER: &[u8] = include_bytes!("../../../assets/icon/tiger.jpg");
/// Parts of the 1024-pixel painting: all of the tiger, and its face.
const WHOLE: (i32, i32, i32, i32) = (0, 66, 1024, 895);
const FACE: (i32, i32, i32, i32) = (150, 414, 480, 419);

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    /// Nobody is connected.
    Calm,
    /// A phone sees or controls this PC.
    Live,
}

pub enum Art<'a> {
    Tiger,
    Code(&'a Modules),
}

/// A QR code: side length, and which modules are dark.
pub struct Modules(pub usize, pub Vec<bool>);

pub struct Scene<'a> {
    pub tone: Tone,
    pub art: Art<'a>,
    pub heading: &'a str,
    pub body: &'a str,
    pub network: &'a str,
    pub vpn: &'a str,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Main,
    Plain,
    Check(bool),
}

#[derive(Clone, Copy, Default)]
pub struct Look {
    pub hot: bool,
    pub down: bool,
    pub focus: bool,
}

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

fn color(rgb: u32, alpha: f32) -> D2D1_COLOR_F {
    let c = |shift: u32| (rgb >> shift & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: c(16), g: c(8), b: c(0), a: alpha }
}

fn panel(tone: Tone) -> u32 {
    if tone == Tone::Live { RED } else { PLUM }
}

struct Fonts {
    heading: IDWriteTextFormat,
    body: IDWriteTextFormat,
    label: IDWriteTextFormat,
    button: IDWriteTextFormat,
    small: IDWriteTextFormat,
    small_right: IDWriteTextFormat,
    tick: IDWriteTextFormat,
}

pub struct Painter {
    #[cfg(test)]
    write: IDWriteFactory,
    d2d: ID2D1Factory,
    wic: IWICImagingFactory,
    fonts: Fonts,
    dc: Option<ID2D1DCRenderTarget>,
    /// The scaled painting: which part, for how many pixels per unit.
    picture: Option<(Tone, u32, IWICFormatConverter)>,
}

impl Painter {
    pub fn new() -> Result<Self> {
        // SAFETY: plain factory calls; COM has been started by the caller.
        unsafe {
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            // Windows falls back to Segoe UI by itself where a font is missing.
            let font = |family: PCWSTR, weight, stretch, size: f32| {
                write.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, stretch, size, w!("en-us"))
            };
            let bahn = w!("Bahnschrift");
            let (regular, semi) = (DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD);
            let normal = DWRITE_FONT_STRETCH_NORMAL;
            let fonts = Fonts {
                heading: font(bahn, semi, DWRITE_FONT_STRETCH_SEMI_CONDENSED, 27.0)?,
                body: font(bahn, regular, normal, 14.5)?,
                label: font(bahn, regular, normal, 14.5)?,
                button: font(bahn, semi, normal, 14.5)?,
                small: font(bahn, regular, normal, 12.5)?,
                small_right: font(bahn, regular, normal, 12.5)?,
                tick: font(w!("Segoe MDL2 Assets"), regular, normal, 13.0)?,
            };
            fonts.body.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 20.0, 15.5)?;
            fonts.small_right.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            for f in [&fonts.button, &fonts.tick] {
                f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            }
            for f in [&fonts.button, &fonts.tick, &fonts.label] {
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            }
            for f in [&fonts.heading, &fonts.label, &fonts.button, &fonts.small, &fonts.small_right] {
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            }
            Ok(Self {
                #[cfg(test)]
                write,
                d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                wic: CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?,
                fonts,
                dc: None,
                picture: None,
            })
        }
    }

    fn properties(dpi: u32) -> D2D1_RENDER_TARGET_PROPERTIES {
        D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            dpiX: dpi as f32,
            dpiY: dpi as f32,
            ..Default::default()
        }
    }

    /// Lets `draw` paint on a window's device context.
    pub fn on_dc(&mut self, hdc: HDC, area: &RECT, dpi: u32, draw: impl FnOnce(&mut Self, &ID2D1RenderTarget) -> Result<()>) -> Result<()> {
        // SAFETY: `hdc` is valid for the duration of the paint message that called this.
        unsafe {
            let dc = match self.dc.take() {
                Some(d) => d,
                None => self.d2d.CreateDCRenderTarget(&Self::properties(dpi))?,
            };
            dc.SetDpi(dpi as f32, dpi as f32);
            dc.BindDC(hdc, area)?;
            dc.BeginDraw();
            let drawn = draw(self, &dc);
            // On failure the target is dropped, and the next paint makes a new one.
            dc.EndDraw(None, None)?;
            drawn?;
            self.dc = Some(dc);
            Ok(())
        }
    }

    /// Cut out and reduced with a good filter; Direct2D's own would turn brush strokes to grit.
    fn picture(&mut self, tone: Tone, dpi: u32) -> Result<IWICFormatConverter> {
        if let Some((t, d, p)) = &self.picture {
            if (*t, *d) == (tone, dpi) {
                return Ok(p.clone());
            }
        }
        let (x, y, w, h) = if tone == Tone::Live { FACE } else { WHOLE };
        let px = |v: f32| (v * dpi as f32 / 96.0).round() as u32;
        // SAFETY: ordinary calls on objects created here; the picture is static memory.
        let p = unsafe {
            let stream = self.wic.CreateStream()?;
            stream.InitializeFromMemory(TIGER)?;
            let frame = self.wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?.GetFrame(0)?;
            let part = self.wic.CreateBitmapClipper()?;
            part.Initialize(&frame, &WICRect { X: x, Y: y, Width: w, Height: h })?;
            let scaled = self.wic.CreateBitmapScaler()?;
            scaled.Initialize(&part, px(WIDTH), px(ART), WICBitmapInterpolationModeFant)?;
            // Kept as finished pixels, or every repaint would decode the picture again.
            let ready = self.wic.CreateBitmapFromSource(&scaled, WICBitmapCacheOnLoad)?;
            let c = self.wic.CreateFormatConverter()?;
            c.Initialize(&ready, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            c
        };
        self.picture = Some((tone, dpi, p.clone()));
        Ok(p)
    }

    pub fn scene(&mut self, rt: &ID2D1RenderTarget, s: &Scene) -> Result<()> {
        // SAFETY: `rt` is between BeginDraw and EndDraw, and every argument outlives its call.
        unsafe {
            let fill = |rgb, alpha| rt.CreateSolidColorBrush(&color(rgb, alpha), None);
            let (mut dpi, mut unused) = (0.0, 0.0);
            rt.GetDpi(&mut dpi, &mut unused);
            rt.Clear(Some(&color(panel(s.tone), 1.0)));
            match &s.art {
                Art::Tiger => {
                    let p = self.picture(s.tone, dpi.round() as u32)?;
                    let bitmap = rt.CreateBitmapFromWicBitmap(&p, None)?;
                    rt.DrawBitmap(&bitmap, Some(&rect(0.0, 0.0, WIDTH, ART)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                }
                Art::Code(Modules(side, dark)) => {
                    rt.FillRectangle(&rect(0.0, 0.0, WIDTH, ART), &fill(PAPER, 1.0)?);
                    let ink = fill(PLUM, 1.0)?;
                    // Whole pixels, so that no module is blurred, and the four empty modules around
                    // the code that readers rely on.
                    let scale = dpi / 96.0;
                    let m = (ART * scale / (*side + 8) as f32).floor().max(1.0) / scale;
                    let snap = |v: f32| (v * scale).round() / scale;
                    let (left, top) = (snap((WIDTH - m * *side as f32) / 2.0), snap((ART - m * *side as f32) / 2.0));
                    rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
                    for (i, _) in dark.iter().enumerate().filter(|(_, d)| **d) {
                        rt.FillRectangle(&rect(left + (i % side) as f32 * m, top + (i / side) as f32 * m, m, m), &ink);
                    }
                    rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                }
            }
            let (strong, soft) = (fill(PAPER, 1.0)?, fill(PAPER, 0.86)?);
            let inner = WIDTH - 2.0 * MARGIN;
            self.text(rt, s.heading, &self.fonts.heading, rect(MARGIN, ART + 18.0, inner, 36.0), &strong);
            self.text(rt, s.body, &self.fonts.body, rect(MARGIN, ART + 54.0, inner, BODY), &soft);
            self.text(rt, s.network, &self.fonts.small, rect(MARGIN, HEIGHT - 34.0, inner, 18.0), &soft);
            self.text(rt, s.vpn, &self.fonts.small_right, rect(MARGIN, HEIGHT - 34.0, inner, 18.0), &soft);
            Ok(())
        }
    }

    unsafe fn text(&self, rt: &ID2D1RenderTarget, s: &str, f: &IDWriteTextFormat, at: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        let t: Vec<u16> = s.encode_utf16().collect();
        rt.DrawText(&t, f, &at, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
    }

    /// A push button or a checkbox with its label, filling `at`.
    pub fn control(&mut self, rt: &ID2D1RenderTarget, tone: Tone, at: D2D_RECT_F, label: &str, kind: Kind, look: Look) -> Result<()> {
        // SAFETY: as in `scene`.
        unsafe {
            let fill = |rgb, alpha| rt.CreateSolidColorBrush(&color(rgb, alpha), None);
            rt.FillRectangle(&at, &fill(panel(tone), 1.0)?);
            let round = |r: D2D_RECT_F, radius| D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
            let paper = fill(PAPER, 1.0)?;
            match kind {
                Kind::Check(on) => {
                    let (side, y) = (18.0, (at.top + at.bottom) / 2.0 - 9.0);
                    let square = rect(at.left, y, side, side);
                    if on {
                        rt.FillRoundedRectangle(&round(square, 3.0), &paper);
                        self.text(rt, "\u{E73E}", &self.fonts.tick, square, &fill(panel(tone), 1.0)?);
                    } else {
                        let line = D2D_RECT_F { left: square.left + 0.75, top: square.top + 0.75, right: square.right - 0.75, bottom: square.bottom - 0.75 };
                        rt.DrawRoundedRectangle(&round(line, 2.5), &fill(PAPER, if look.hot { 1.0 } else { 0.7 })?, 1.5, None);
                    }
                    self.text(rt, label, &self.fonts.label, D2D_RECT_F { left: at.left + side + 11.0, ..at }, &paper);
                }
                Kind::Main | Kind::Plain => {
                    let main = kind == Kind::Main;
                    let strength = match (main, look.down, look.hot) {
                        (true, true, _) => 0.8,
                        (true, _, true) => 0.92,
                        (true, ..) => 1.0,
                        (false, true, _) => 0.08,
                        (false, _, true) => 0.22,
                        (false, ..) => 0.14,
                    };
                    rt.FillRoundedRectangle(&round(at, 5.0), &fill(PAPER, strength)?);
                    let ink = if main { fill(panel(tone), 1.0)? } else { paper.clone() };
                    self.text(rt, label, &self.fonts.button, at, &ink);
                }
            }
            if look.focus {
                let r = D2D_RECT_F { left: at.left + 1.0, top: at.top + 1.0, right: at.right - 1.0, bottom: at.bottom - 1.0 };
                let ring = if kind == Kind::Main { fill(panel(tone), 1.0)? } else { paper };
                let r = if kind == Kind::Main { D2D_RECT_F { left: r.left + 2.0, top: r.top + 2.0, right: r.right - 2.0, bottom: r.bottom - 2.0 } } else { r };
                rt.DrawRoundedRectangle(&round(r, 4.0), &ring, 2.0, None);
            }
            Ok(())
        }
    }

    #[cfg(test)]
    unsafe fn size(&self, s: &str, f: &IDWriteTextFormat, width: f32) -> (f32, f32) {
        let t: Vec<u16> = s.encode_utf16().collect();
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = self.write.CreateTextLayout(&t, f, width, 1000.0).and_then(|l| l.GetMetrics(&mut m));
        (m.widthIncludingTrailingWhitespace, m.height)
    }
}

#[cfg(test)]
impl Painter {
    pub fn heading_fits(&self, s: &str) -> bool {
        unsafe { self.size(s, &self.fonts.heading, 1000.0) }.0 <= WIDTH - 2.0 * MARGIN
    }
    pub fn body_fits(&self, s: &str) -> bool {
        unsafe { self.size(s, &self.fonts.body, WIDTH - 2.0 * MARGIN) }.1 <= BODY
    }
    pub fn footer_fits(&self, a: &str, b: &str) -> bool {
        unsafe { self.size(a, &self.fonts.small, 1000.0).0 + self.size(b, &self.fonts.small, 1000.0).0 + 12.0 <= WIDTH - 2.0 * MARGIN }
    }

    /// Draws into memory instead of a window, as rows of BGRA pixels.
    pub fn pixels(&mut self, dpi: u32, draw: impl FnOnce(&mut Self, &ID2D1RenderTarget) -> Result<()>) -> Result<Vec<u8>> {
        let px = |v: f32| (v * dpi as f32 / 96.0).round() as u32;
        // SAFETY: ordinary calls on objects created here.
        unsafe {
            let (w, h) = (px(WIDTH), px(HEIGHT));
            let bitmap = self.wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
            let mut p = Self::properties(dpi);
            p.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let rt = self.d2d.CreateWicBitmapRenderTarget(&bitmap, &p)?;
            rt.BeginDraw();
            draw(self, &rt)?;
            rt.EndDraw(None, None)?;
            let mut out = vec![0; (w * h * 4) as usize];
            bitmap.CopyPixels(std::ptr::null(), w * 4, &mut out)?;
            Ok(out)
        }
    }
}
