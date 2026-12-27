//! Hardware H.264 / HEVC encoder through Media Foundation, tuned for one-in one-out latency.
use crate::closer;
use crate::gpu::{fail, stuck, wait_with_pause, Gpu, PATIENCE};
use std::mem::ManuallyDrop;
use std::sync::Mutex;
use std::time::Duration;
use windows::core::{Interface, Result, GUID};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

const NEED_INPUT: u32 = METransformNeedInput.0 as u32;
const HAVE_OUTPUT: u32 = METransformHaveOutput.0 as u32;

#[derive(Clone, Copy)]
enum WaitingFor {
    Input,
    Output,
}

impl WaitingFor {
    /// On the way out, every extra millisecond delays a frame that is ready for the phone.
    /// Only check more often for the first few milliseconds. Never spin on a slow encoder.
    fn pause(self, prior_pauses: u32) -> Duration {
        match self {
            Self::Output if prior_pauses < 24 => Duration::from_micros(300),
            _ => Duration::from_millis(1),
        }
    }
}

/// Call once on every thread that uses COM.
pub fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

static STARTED: Mutex<bool> = Mutex::new(false);

/// Call once on every thread that touches an encoder.
pub fn startup() -> Result<()> {
    com();
    let mut started = STARTED.lock().unwrap();
    if !*started {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        *started = true;
    }
    Ok(())
}

/// The counterpart, once for the whole program. Only when every encoder has been closed: Media
/// Foundation waits for those that are left.
pub fn shutdown() {
    if std::mem::take(&mut *STARTED.lock().unwrap()) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// An encoder has to be told to close, also when opening it fails halfway: until then its threads
/// keep it, and the graphics device, alive. Closing waits for the driver without a limit, see `closer`.
struct Transform(IMFTransform);

impl Drop for Transform {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.0.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.0.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

pub struct Encoder {
    api: ICodecAPI,
    events: IMFMediaEventGenerator,
    mft: Transform,
    dev: ID3D11Device,
    open: Announced,
    hevc: bool,
    fps: u32,
    kbps: u32,
    frame: i64,
    header: Vec<u8>,
    pub name: String,
}

/// What the encoder has announced and we have not acted on yet.
#[derive(Default)]
struct Announced {
    need: u32,
    have: u32,
}

impl Announced {
    /// Counts the events that `next` hands out, until there are no more.
    fn listen(&mut self, next: impl Fn() -> Result<IMFMediaEvent>) -> Result<()> {
        loop {
            let e = match next() {
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                r => r?,
            };
            unsafe {
                e.GetStatus()?.ok()?;
                match e.GetType()? {
                    NEED_INPUT => self.need += 1,
                    HAVE_OUTPUT => self.have += 1,
                    _ => {}
                }
            }
        }
    }
}

fn pair(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

pub fn media_type(sub: &GUID, (w, h): (u32, u32), fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, sub)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

/// The parameter sets the encoder advertises, for keyframes that lack them.
pub fn sequence_header(mft: &IMFTransform) -> Vec<u8> {
    unsafe {
        let Ok(t) = mft.GetOutputCurrentType(0) else { return Vec::new() };
        let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else { return Vec::new() };
        let mut b = vec![0; n as usize];
        t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut b, None).map_or(Vec::new(), |_| b)
    }
}

/// Copies an encoded frame out of its sample. Returns (Annex B data, keyframe).
pub fn bitstream(sample: &IMFSample, header: &[u8], hevc: bool) -> Result<(Vec<u8>, bool)> {
    unsafe {
        let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let buf = sample.ConvertToContiguousBuffer()?;
        let (mut p, mut n) = (std::ptr::null_mut(), 0);
        buf.Lock(&mut p, None, Some(&mut n))?;
        let bytes = if p.is_null() { &[][..] } else { unpadded(std::slice::from_raw_parts(p, n as usize)) };
        let mut data = Vec::with_capacity(bytes.len() + header.len());
        if key && !has_parameter_sets(bytes, hevc) {
            data.extend_from_slice(header);
        }
        data.extend_from_slice(bytes);
        let empty = bytes.is_empty();
        buf.Unlock()?;
        if empty {
            return Err(fail("the encoder returned an empty frame"));
        }
        Ok((data, key))
    }
}

/// Hardware encoders for the codec, best first.
fn candidates(hevc: bool) -> Result<Vec<IMFActivate>> {
    let out = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 },
    };
    let (mut list, mut n) = (std::ptr::null_mut::<Option<IMFActivate>>(), 0u32);
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&out),
            &mut list,
            &mut n,
        )?;
        let mut v = Vec::new();
        for i in 0..n as usize {
            v.extend(list.add(i).read());
        }
        CoTaskMemFree(Some(list as _));
        Ok(v)
    }
}

/// Whether this PC has a hardware encoder for the codec. Only looks at the list, opens nothing.
pub fn installed(hevc: bool) -> bool {
    candidates(hevc).is_ok_and(|c| !c.is_empty())
}

/// The interfaces of an encoder that is ready, and its parameter sets.
type Prepared = (ICodecAPI, IMFMediaEventGenerator, Vec<u8>);

impl Encoder {
    /// `ceiling` is the highest bitrate set_kbps() will ever ask for: raising it past the value
    /// the encoder was opened with makes Intel's insert a keyframe at every step.
    pub fn new(gpu: &Gpu, hevc: bool, (w, h): (u32, u32), fps: u32, kbps: u32, ceiling: u32) -> Result<Self> {
        let codec = if hevc { "H.265" } else { "H.264" };
        let mut why = String::from("none is installed; update the graphics driver");
        for a in candidates(hevc)? {
            // One that is still closing may be stuck in the driver, and this one would join it.
            if !closer::finished(PATIENCE) {
                return Err(stuck());
            }
            match Self::open(a, gpu, hevc, (w, h), fps, ceiling.max(kbps)) {
                Ok(mut e) => {
                    e.set_kbps(kbps);
                    return Ok(e);
                }
                Err(e) => {
                    // Without a device the others would fail too, and must not be asked.
                    gpu.check()?;
                    why = e.message();
                }
            }
        }
        Err(fail(format!("no usable hardware {codec} encoder: {why}")))
    }

    fn open(a: IMFActivate, gpu: &Gpu, hevc: bool, size: (u32, u32), fps: u32, kbps: u32) -> Result<Self> {
        unsafe {
            let mut name = [0u16; 128];
            let mut len = 0;
            let _ = a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut name, Some(&mut len));
            let name = String::from_utf16_lossy(name.get(..len as usize).unwrap_or(&name));

            let owner = Transform(a.ActivateObject()?);
            match Self::prepare(&owner.0, gpu, hevc, size, fps, kbps) {
                Ok((api, events, header)) => {
                    let (dev, open) = (gpu.dev.clone(), Announced::default());
                    Ok(Self { api, events, mft: owner, dev, open, hevc, fps, kbps, frame: 0, header, name })
                }
                Err(e) => {
                    // Safety: nobody else has them, and `a` keeps a reference to the encoder.
                    closer::close((owner, a));
                    Err(e)
                }
            }
        }
    }

    fn prepare(mft: &IMFTransform, gpu: &Gpu, hevc: bool, (w, h): (u32, u32), fps: u32, kbps: u32) -> Result<Prepared> {
        unsafe {
            let attrs = mft.GetAttributes()?;
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

            let (mut token, mut mgr) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
            let mgr = mgr.unwrap();
            mgr.ResetDevice(&gpu.dev, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)?;

            let api: ICodecAPI = mft.cast()?;
            let set = |k: &GUID, v: VARIANT| api.SetValue(k, &v);
            set(&CODECAPI_AVLowLatencyMode, true.into()).map_err(|e| fail(format!("low latency mode refused: {}", e.message())))?;
            // Not constant bitrate: in that mode Intel's driver accepts a new bitrate, reports success
            // and ignores it. Here it follows within a few frames, without a keyframe.
            let mode = |m: eAVEncCommonRateControlMode| set(&CODECAPI_AVEncCommonRateControlMode, (m.0 as u32).into());
            mode(eAVEncCommonRateControlMode_UnconstrainedVBR).or_else(|_| mode(eAVEncCommonRateControlMode_CBR))?;
            set(&CODECAPI_AVEncCommonMeanBitRate, (kbps * 1000).into())?;
            // Best effort from here: drivers differ in what they let us set.
            let _ = set(&CODECAPI_AVEncCommonBufferSize, vbv_bits(kbps, fps).into());
            let _ = set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());
            let _ = set(&CODECAPI_AVEncMPVGOPSize, u32::MAX.into());
            let _ = set(&CODECAPI_AVEncCommonQualityVsSpeed, 0u32.into());

            let out = media_type(if hevc { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 }, (w, h), fps)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, kbps * 1000)?;
            let profile = if hevc { eAVEncH265VProfile_Main_420_8.0 } else { eAVEncH264VProfile_High.0 };
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            mft.SetOutputType(0, &out, 0)?;
            mft.SetInputType(0, &media_type(&MFVideoFormat_NV12, (w, h), fps)?, 0)?;

            let events = mft.cast::<IMFMediaEventGenerator>()?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok((api, events, sequence_header(mft)))
        }
    }

    pub fn set_kbps(&mut self, kbps: u32) {
        // Skip tiny steps: each change makes the rate controller start adapting again.
        if kbps.abs_diff(self.kbps) * 20 < self.kbps {
            return;
        }
        self.kbps = kbps;
        unsafe {
            let _ = self.api.SetValue(&CODECAPI_AVEncCommonBufferSize, &vbv_bits(kbps, self.fps).into());
            let _ = self.api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &(kbps * 1000).into());
        }
    }

    /// Counts what the encoder has announced since the last look.
    fn listen(&mut self) -> Result<()> {
        self.open.listen(|| unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) })
    }

    /// Waits for one announcement of the requested kind and uses it up.
    fn wait(&mut self, wanted: WaitingFor) -> Result<()> {
        let dev = self.dev.clone();
        let done = || {
            self.listen()?;
            let n = match wanted {
                WaitingFor::Input => &mut self.open.need,
                WaitingFor::Output => &mut self.open.have,
            };
            let there = *n > 0;
            *n -= there as u32;
            Ok(there)
        };
        let mut pauses = 0;
        wait_with_pause(done, || unsafe { dev.GetDeviceRemovedReason() }, PATIENCE, || {
            std::thread::sleep(wanted.pause(pauses));
            pauses += 1;
        })
    }

    /// Encodes one NV12 texture and waits for its bitstream. Returns (Annex B data, keyframe).
    pub fn encode(&mut self, tex: &ID3D11Texture2D, force_key: bool) -> Result<(Vec<u8>, bool)> {
        self.wait(WaitingFor::Input)?;
        unsafe {
            if force_key {
                self.api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &1u32.into())?;
            }
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
            let len = buf.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
            buf.SetCurrentLength(len)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            let dur = 10_000_000 / self.fps as i64;
            sample.SetSampleTime(self.frame * dur)?;
            sample.SetSampleDuration(dur)?;
            self.frame += 1;
            self.mft.0.ProcessInput(0, &sample, 0)?;
        }
        loop {
            self.wait(WaitingFor::Output)?;
            if let Some(r) = self.output()? {
                return Ok(r);
            }
        }
    }

    fn output(&mut self) -> Result<Option<(Vec<u8>, bool)>> {
        let mut o = [MFT_OUTPUT_DATA_BUFFER::default()];
        let mut status = 0;
        let r = unsafe { self.mft.0.ProcessOutput(0, &mut o, &mut status) };
        let sample = unsafe {
            ManuallyDrop::drop(&mut o[0].pEvents);
            ManuallyDrop::take(&mut o[0].pSample)
        };
        match r {
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                unsafe {
                    let t = self.mft.0.GetOutputAvailableType(0, 0)?;
                    self.mft.0.SetOutputType(0, &t, 0)?;
                }
                self.header = sequence_header(&self.mft.0);
                return Ok(None);
            }
            r => r?,
        }
        let Some(sample) = sample else {
            // Intel's reports success without a frame when it fails. The reason is among the events.
            self.listen()?;
            return Err(fail("encoder returned no data"));
        };
        bitstream(&sample, &self.header, self.hevc).map(Some)
    }
}

/// Room for about two average frames, so no single frame can clog the link.
pub fn vbv_bits(kbps: u32, fps: u32) -> u32 {
    (kbps as u64 * 1000 * 2 / fps as u64) as u32
}

/// In constant-bitrate mode encoders fill every frame up to the bitrate with zeros. A NAL unit always ends in a
/// non-zero byte, so they carry nothing, and sending them would keep the link busy for no gain.
fn unpadded(b: &[u8]) -> &[u8] {
    &b[..b.iter().rposition(|x| *x != 0).map_or(0, |i| i + 1)]
}

/// NAL unit types in an Annex B buffer.
fn nal_types(b: &[u8], hevc: bool) -> impl Iterator<Item = u8> + '_ {
    b.windows(4).filter(|w| w[..3] == [0, 0, 1]).map(move |w| if hevc { w[3] >> 1 & 0x3f } else { w[3] & 0x1f })
}

pub fn has_parameter_sets(b: &[u8], hevc: bool) -> bool {
    nal_types(b, hevc).take(6).any(|t| t == if hevc { 33 } else { 7 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_output_polls_use_a_bounded_short_wait() {
        for n in 0..24 {
            assert_eq!(WaitingFor::Output.pause(n), Duration::from_micros(300));
        }
        for n in [24, 25, 100, u32::MAX] {
            assert_eq!(WaitingFor::Output.pause(n), Duration::from_millis(1));
        }
        for n in [0, 1, 23, 24, u32::MAX] {
            assert_eq!(WaitingFor::Input.pause(n), Duration::from_millis(1));
        }
    }

    #[test]
    fn padding_is_dropped() {
        assert_eq!(unpadded(&[0, 0, 1, 0x41, 0, 0x80, 0, 0, 0]), [0, 0, 1, 0x41, 0, 0x80]);
        assert_eq!(unpadded(&[0, 0, 1, 0x41]), [0, 0, 1, 0x41]);
        assert!(unpadded(&[0, 0]).is_empty());
    }

    /// With Microsoft's event queue, which is what Intel's encoder uses inside.
    #[test]
    fn announcements_are_counted_and_errors_reported() {
        startup().unwrap();
        unsafe {
            let queue = MFCreateEventQueue().unwrap();
            let tell = |kind: u32, status| queue.QueueEventParamVar(kind, &GUID::zeroed(), status, std::ptr::null()).unwrap();
            let next = || queue.GetEvent(MF_EVENT_FLAG_NO_WAIT.0 as u32);
            let mut a = Announced::default();
            a.listen(next).unwrap();
            assert_eq!((a.need, a.have), (0, 0));
            for kind in [NEED_INPUT, HAVE_OUTPUT, NEED_INPUT] {
                tell(kind, windows::Win32::Foundation::S_OK);
            }
            a.listen(next).unwrap();
            assert_eq!((a.need, a.have), (2, 1));
            tell(MEError.0 as u32, MF_E_HW_MFT_FAILED_START_STREAMING);
            assert_eq!(a.listen(next).unwrap_err().code(), MF_E_HW_MFT_FAILED_START_STREAMING);
            queue.Shutdown().unwrap();
            assert_eq!(a.listen(next).unwrap_err().code(), MF_E_SHUTDOWN);
        }
    }

    #[test]
    fn finds_parameter_sets() {
        let h264 = [0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 9];
        assert_eq!(nal_types(&h264, false).collect::<Vec<_>>(), [7, 8, 5]);
        assert!(has_parameter_sets(&h264, false));
        assert!(!has_parameter_sets(&h264[10..], false));
        let hevc = [0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1, 0, 0, 1, 0x26, 1];
        assert_eq!(nal_types(&hevc, true).collect::<Vec<_>>(), [32, 33, 19]);
        assert!(has_parameter_sets(&hevc, true));
    }
}
