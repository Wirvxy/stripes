//! Desktop Duplication: hands over each new desktop image and tracks the cursor.
use crate::cursor;
use crate::gpu::{fail, Gpu};
use proto::server::{now_us, Server};
use windows::core::{Interface, Result};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_ROTATE90};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

pub struct Capture {
    dup: IDXGIOutputDuplication,
    /// Desktop size as the user sees it.
    pub size: (u32, u32),
    /// Size of the captured image, before rotation.
    pub raw: (u32, u32),
    pub rotation: DXGI_MODE_ROTATION,
    pub hz: u32,
    freq: i64,
    shape: Vec<u8>,
    /// We have a frame that Windows wants back.
    held: bool,
}

impl Capture {
    pub fn new(gpu: &Gpu) -> Result<Self> {
        let dup = unsafe { gpu.output.DuplicateOutput(&gpu.dev)? };
        // Changed since the device was opened: all sizes would be wrong, and nothing would tell us.
        if !gpu.current() {
            return Err(DXGI_ERROR_ACCESS_LOST.into());
        }
        let d = unsafe { dup.GetDesc() };
        let size = ((gpu.rect.right - gpu.rect.left) as u32, (gpu.rect.bottom - gpu.rect.top) as u32);
        let sideways = d.Rotation == DXGI_MODE_ROTATION_ROTATE90 || d.Rotation == DXGI_MODE_ROTATION_ROTATE270;
        let raw = if sideways { (size.1, size.0) } else { size };
        let r = d.ModeDesc.RefreshRate;
        let hz = if r.Denominator > 0 { (r.Numerator + r.Denominator / 2) / r.Denominator } else { 60 };
        let mut freq = 0;
        unsafe { QueryPerformanceFrequency(&mut freq)? };
        Ok(Self { dup, size, raw, rotation: d.Rotation, hz: hz.max(1), freq, shape: Vec::new(), held: false })
    }

    /// Microsoft asks to keep a frame until right before the next one: the conversion that reads it
    /// may not have run yet, and Windows need not copy changes that nobody has asked for.
    fn give_back(&mut self) -> Result<()> {
        if std::mem::take(&mut self.held) {
            unsafe { self.dup.ReleaseFrame()? };
        }
        Ok(())
    }

    /// Waits for a change. Calls `on_image` with the new desktop image, if there is one, and
    /// returns when it was put on screen (on the `now_us` clock).
    pub fn grab(
        &mut self,
        gpu: &Gpu,
        server: &Server,
        timeout_ms: u32,
        on_image: impl FnOnce(&ID3D11Texture2D) -> Result<()>,
    ) -> Result<Option<u64>> {
        self.give_back()?;
        let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
        match unsafe { self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            r => r?,
        }
        self.held = true;
        self.handle(gpu, server, &info, res, on_image)
    }

    fn handle(
        &mut self,
        gpu: &Gpu,
        server: &Server,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        res: Option<IDXGIResource>,
        on_image: impl FnOnce(&ID3D11Texture2D) -> Result<()>,
    ) -> Result<Option<u64>> {
        if info.LastMouseUpdateTime != 0 {
            self.pointer(gpu, server, info);
        }
        if info.LastPresentTime == 0 {
            return Ok(None);
        }
        let tex: ID3D11Texture2D = res.ok_or_else(|| fail("no desktop image"))?.cast()?;
        let mut qpc = 0;
        unsafe { QueryPerformanceCounter(&mut qpc)? };
        let age = ((qpc - info.LastPresentTime).max(0) as i128 * 1_000_000 / self.freq as i128) as u64;
        let at = now_us().saturating_sub(age).max(1);
        on_image(&tex)?;
        Ok(Some(at))
    }

    fn pointer(&mut self, gpu: &Gpu, server: &Server, info: &DXGI_OUTDUPL_FRAME_INFO) {
        if info.PointerShapeBufferSize > 0 {
            self.shape.resize(info.PointerShapeBufferSize as usize, 0);
            let (mut n, mut s) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
            let got = unsafe { self.dup.GetFramePointerShape(self.shape.len() as u32, self.shape.as_mut_ptr() as _, &mut n, &mut s) };
            if got.is_ok() {
                let h = if s.Type == cursor::MONO { s.Height / 2 } else { s.Height };
                let hot = (s.HotSpot.x, s.HotSpot.y);
                if let Some(c) = cursor::convert(s.Type, s.Width as usize, h as usize, s.Pitch as usize, hot, &self.shape) {
                    server.set_cursor_shape(c);
                }
            }
        }
        let mut p = POINT::default();
        if unsafe { GetCursorPos(&mut p) }.is_ok() {
            let r = gpu.rect;
            server.set_cursor_pos(info.PointerPosition.Visible.as_bool(), scale(p.x, r.left, r.right), scale(p.y, r.top, r.bottom));
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.give_back();
    }
}

/// Pixel on the captured monitor to 0..=65535.
fn scale(v: i32, lo: i32, hi: i32) -> u16 {
    let max = (hi - lo - 1).max(1) as i64;
    ((v - lo).clamp(0, max as i32) as i64 * 65535 / max) as u16
}

#[cfg(test)]
mod tests {
    use super::scale;

    #[test]
    fn cursor_scale_covers_the_monitor() {
        assert_eq!((scale(0, 0, 1920), scale(1919, 0, 1920)), (0, 65535));
        assert_eq!((scale(1920, 1920, 3840), scale(5000, 1920, 3840), scale(-9, 0, 100)), (0, 65535, 0));
    }
}
