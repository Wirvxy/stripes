//! Direct3D device, monitor lookup and the GPU colour converter / scaler.
use crate::recovery::STUCK;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};
use windows::core::{Error, Interface, Result, BOOL};
use windows::Win32::Foundation::{E_FAIL, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};

pub fn fail(msg: impl AsRef<str>) -> Error {
    Error::new(E_FAIL, msg.as_ref())
}

pub struct Gpu {
    factory: IDXGIFactory1,
    monitor: HMONITOR,
    pub dev: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub output: IDXGIOutput1,
    /// Position of the captured monitor on the virtual desktop, in physical pixels.
    pub rect: RECT,
}

/// Every monitor attached to the desktop, in system order.
fn monitors(factory: &IDXGIFactory1) -> Result<Vec<(IDXGIAdapter1, IDXGIOutput1, DXGI_OUTPUT_DESC)>> {
    let mut all = Vec::new();
    let mut a = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(a) } {
        a += 1;
        let mut o = 0;
        while let Ok(output) = unsafe { adapter.EnumOutputs(o) } {
            o += 1;
            let desc = unsafe { output.GetDesc()? };
            if desc.AttachedToDesktop.as_bool() {
                all.push((adapter.clone(), output.cast()?, desc));
            }
        }
    }
    Ok(all)
}

impl Gpu {
    pub fn new(monitor: usize) -> Result<Self> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut all = monitors(&factory)?;
        if monitor >= all.len() {
            let why = format!("monitor {monitor} not found, this PC has {} (0 is the first)", all.len());
            return Err(Error::new(DXGI_ERROR_NOT_FOUND, why));
        }
        let (adapter, output, desc) = all.swap_remove(monitor);
        let (mut dev, mut ctx) = (None, None);
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )?;
        }
        let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
        unsafe {
            // The encoder drives this device from its own threads. The priority of our work on the
            // graphics chip stays normal: the desktop is drawn by the same chip and comes first.
            let _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        }
        Ok(Self { factory, monitor: desc.Monitor, dev, ctx, output, rect: desc.DesktopCoordinates })
    }

    /// Fails with the reason once Windows has taken the device away from us.
    pub fn check(&self) -> Result<()> {
        unsafe { self.dev.GetDeviceRemovedReason() }
    }

    /// False once the monitor moved, changed its size or went away.
    pub fn current(&self) -> bool {
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe { self.factory.IsCurrent().as_bool() && GetMonitorInfoW(self.monitor, &mut m).as_bool() && m.rcMonitor == self.rect }
    }

    /// An empty picture in the format of the desktop.
    pub fn picture(&self, (w, h): (u32, u32)) -> Result<ID3D11Texture2D> {
        self.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE)
    }

    pub fn texture(&self, w: u32, h: u32, format: DXGI_FORMAT, bind: D3D11_BIND_FLAG) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            ..Default::default()
        };
        let mut t = None;
        unsafe { self.dev.CreateTexture2D(&desc, None, Some(&mut t))? };
        Ok(t.unwrap())
    }
}

/// BGRA (any size, any rotation) to NV12 in BT.709 limited range, on the GPU's video engine.
pub struct Converter {
    dev: ID3D11VideoDevice,
    ctx: ID3D11VideoContext1,
    modes: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    targets: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    turn: usize,
    from: (u32, u32),
    copy: Option<ID3D11Texture2D>,
}

impl Converter {
    pub fn new(gpu: &Gpu, from: (u32, u32), to: (u32, u32), rotation: DXGI_MODE_ROTATION) -> Result<Self> {
        let dev: ID3D11VideoDevice = gpu.dev.cast()?;
        let ctx: ID3D11VideoContext1 = gpu.ctx.cast()?;
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: from.0,
            InputHeight: from.1,
            OutputFrameRate: rate,
            OutputWidth: to.0,
            OutputHeight: to.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        unsafe {
            let modes = dev.CreateVideoProcessorEnumerator(&desc)?;
            let vp = dev.CreateVideoProcessor(&modes, 0)?;
            ctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // No driver "enhancements": they would alter text and cost time.
            ctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            ctx.VideoProcessorSetStreamColorSpace1(&vp, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            ctx.VideoProcessorSetOutputColorSpace1(&vp, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            let turn = match rotation {
                DXGI_MODE_ROTATION_ROTATE90 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_90),
                DXGI_MODE_ROTATION_ROTATE180 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_180),
                DXGI_MODE_ROTATION_ROTATE270 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_270),
                _ => None,
            };
            if let Some(r) = turn {
                ctx.VideoProcessorSetStreamRotation(&vp, 0, true, r);
            }
            let mut targets = Vec::new();
            for _ in 0..3 {
                let t = gpu.texture(to.0, to.1, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET | D3D11_BIND_VIDEO_ENCODER)?;
                let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut v = None;
                dev.CreateVideoProcessorOutputView(&t, &modes, &desc, Some(&mut v))?;
                targets.push((t, v.unwrap()));
            }
            Ok(Self { dev, ctx, modes, vp, targets, turn: 0, from, copy: None })
        }
    }

    fn view(&self, tex: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView> {
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut v = None;
        unsafe { self.dev.CreateVideoProcessorInputView(tex, &self.modes, &desc, Some(&mut v))? };
        v.ok_or_else(|| fail("no input view"))
    }

    fn blit(&self, tex: &ID3D11Texture2D) -> Result<()> {
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: BOOL(1),
            pInputSurface: ManuallyDrop::new(Some(self.view(tex)?)),
            ..Default::default()
        };
        let r = unsafe { self.ctx.VideoProcessorBlt(&self.vp, &self.targets[self.turn].1, 0, std::slice::from_ref(&stream)) };
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        r
    }

    /// Converts `tex` and returns the NV12 texture holding the result.
    pub fn convert(&mut self, gpu: &Gpu, tex: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        self.turn = (self.turn + 1) % self.targets.len();
        if self.copy.is_none() && self.blit(tex).is_err() {
            // A lost device fails too, and must not be asked for anything more.
            gpu.check()?;
            // Some drivers refuse the duplicated surface as video input; go through our own.
            self.copy = Some(gpu.picture(self.from)?);
        }
        if let Some(c) = &self.copy {
            unsafe { gpu.ctx.CopyResource(c, tex) };
            self.blit(c)?;
        }
        Ok(self.targets[self.turn].0.clone())
    }
}

/// Brings pictures from the graphics chip into normal memory. Needs nothing from the driver but a
/// plain copy, so it is the way to go when the video hardware is not trusted.
pub struct Readback {
    memory: ID3D11Texture2D,
}

impl Readback {
    pub fn new(gpu: &Gpu, (w, h): (u32, u32)) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut t = None;
        unsafe { gpu.dev.CreateTexture2D(&desc, None, Some(&mut t))? };
        Ok(Self { memory: t.unwrap() })
    }

    /// Calls `f` with the rows of `tex` and their length in bytes.
    pub fn read<R>(&self, gpu: &Gpu, tex: &ID3D11Texture2D, f: impl FnOnce(&[u8], usize) -> Result<R>) -> Result<R> {
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            self.memory.GetDesc(&mut d);
            gpu.ctx.CopyResource(&self.memory, tex);
            gpu.ctx.Flush();
            // Never waits inside the driver, so a stuck one cannot take this thread with it.
            wait_until(
                || match gpu.ctx.Map(&self.memory, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut m)) {
                    Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(false),
                    r => r.map(|_| true),
                },
                || gpu.check(),
                PATIENCE,
            )?;
            let r = if m.pData.is_null() {
                Err(fail("the picture could not be read"))
            } else {
                // The last row may end where the picture does.
                let len = m.RowPitch as usize * (d.Height as usize - 1) + d.Width as usize * 4;
                f(std::slice::from_raw_parts(m.pData as *const u8, len), m.RowPitch as usize)
            };
            gpu.ctx.Unmap(&self.memory, 0);
            r
        }
    }
}

/// How long the driver may take to answer. Windows resets a driver that hangs for 2 seconds, and
/// starting anything new before that would only add to its trouble.
pub const PATIENCE: Duration = Duration::from_secs(4);
const CHECK_EVERY: Duration = Duration::from_millis(100);

pub fn stuck() -> Error {
    Error::new(STUCK, "the graphics driver stopped responding")
}

/// Asks `done` about every millisecond. Gives up with the reason once `alive` fails, and with
/// `STUCK` when the time is over.
pub fn wait_until(done: impl FnMut() -> Result<bool>, alive: impl FnMut() -> Result<()>, limit: Duration) -> Result<()> {
    wait_with_pause(done, alive, limit, || std::thread::sleep(Duration::from_millis(1)))
}

/// Keep the same device checks and timeout when the encoder varies its polling interval.
pub(crate) fn wait_with_pause(
    mut done: impl FnMut() -> Result<bool>,
    mut alive: impl FnMut() -> Result<()>,
    limit: Duration,
    mut pause: impl FnMut(),
) -> Result<()> {
    // The time is counted in checks: the clock also runs while the PC sleeps, and closing the lid
    // must not look like a driver that hangs.
    let (mut checked, mut waited) = (Instant::now(), Duration::ZERO);
    loop {
        if done()? {
            return Ok(());
        }
        if checked.elapsed() >= CHECK_EVERY {
            checked = Instant::now();
            waited += CHECK_EVERY;
            alive()?;
            if waited >= limit {
                return Err(stuck());
            }
        }
        pause();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_ends_with_the_answer() {
        let mut n = 0;
        let done = || {
            n += 1;
            Ok(n == 5)
        };
        assert!(wait_until(done, || Ok(()), PATIENCE).is_ok());
        assert_eq!(n, 5);
    }

    #[test]
    fn pause_only_after_an_unanswered_poll() {
        for failed in [false, true] {
            let answer = if failed { Err(DXGI_ERROR_DEVICE_REMOVED.into()) } else { Ok(true) };
            let mut attempts = [Ok(false), Ok(false), answer].into_iter();
            let mut pauses = 0;
            let result = wait_with_pause(|| attempts.next().unwrap(), || Ok(()), PATIENCE, || pauses += 1);
            assert_eq!(pauses, 2);
            assert_eq!(result.err().map(|e| e.code()), failed.then_some(DXGI_ERROR_DEVICE_REMOVED));
        }
    }

    #[test]
    fn a_silent_driver_is_given_up_after_windows_has_had_its_chance() {
        assert!(PATIENCE > Duration::from_secs(2));
        let start = Instant::now();
        let e = wait_until(|| Ok(false), || Ok(()), Duration::from_millis(250)).unwrap_err();
        assert_eq!(e.code(), STUCK);
        assert!(start.elapsed() >= Duration::from_millis(250));
    }

    #[test]
    fn a_pc_that_slept_is_no_stuck_driver() {
        let mut n = 0;
        let done = || {
            n += 1;
            if n == 1 {
                std::thread::sleep(Duration::from_millis(400));
            }
            Ok(n == 5)
        };
        assert!(wait_until(done, || Ok(()), Duration::from_millis(250)).is_ok());
    }

    #[test]
    fn a_lost_device_is_noticed_while_waiting() {
        let start = Instant::now();
        let e = wait_until(|| Ok(false), || Err(DXGI_ERROR_DEVICE_HUNG.into()), PATIENCE).unwrap_err();
        assert_eq!(e.code(), DXGI_ERROR_DEVICE_HUNG);
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
