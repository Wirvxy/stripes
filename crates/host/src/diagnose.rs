//! Runs one part of the video path on its own, gently and for a few seconds, to find out which one
//! upsets the graphics driver. Whatever happens it ends by itself, and it never tries anything twice.
use crate::encoder::{self, Encoder};
use crate::gpu::{wait_until, Converter, Gpu, Readback, PATIENCE};
use crate::recovery::{classify, Fault, STUCK};
use crate::soft::{Painter, SoftEncoder, Turn, MAX_KBPS};
use crate::{closer, diag, shutdown};
use std::io::Write as _;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use windows::core::{Error, Interface, Result, BOOL};
use windows::Win32::Foundation::E_ABORT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_MODE_ROTATION_IDENTITY};
use windows::Win32::Graphics::Dxgi::*;

pub const PARTS: &str = "capture, read, convert, encode, software";

const SIZE: (u32, u32) = (1920, 1080);

struct Limits {
    rounds: u32,
    time: Duration,
    /// From the start of one round to the start of the next.
    pace: Duration,
}

const GENTLE: Limits = Limits { rounds: 200, time: Duration::from_secs(10), pace: Duration::from_millis(50) };
/// Longer than anything that gives up by itself: encoding waits for the driver up to three times.
const SILENCE: Duration = Duration::from_secs(15);
const CLOSING: Duration = Duration::from_secs(10);

struct Failed {
    error: Error,
    /// Why Windows took the graphics device away, if it did.
    lost: Option<Error>,
}

/// What the thread that does the work tells the one that watches it.
enum Sign {
    Opened,
    /// A round is done. It took this long, or there was nothing to do.
    Round(Option<Duration>),
    End(std::result::Result<(), Failed>),
}

fn about(part: &str) -> Option<&'static str> {
    Some(match part {
        "capture" => "takes pictures of the screen from Windows and gives them back",
        "read" => "takes pictures of the screen and copies them into normal memory",
        "convert" => "changes the colours of a picture of its own on the graphics chip",
        "encode" => "compresses a picture of its own with the graphics chip's H.264 encoder",
        "software" => "draws and compresses pictures with the processor, without the graphics chip",
        _ => return None,
    })
}

/// `part` is one of `PARTS`.
pub fn run(monitor: usize, part: &str) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let Some(what) = about(part) else {
        return Err(format!("unknown part {part}, use one of: {PARTS}").into());
    };
    diag::start();
    say(&format!("Testing \"{part}\": {what}."));
    if part != "software" {
        let more = if on_screen(part) { " Move a window around meanwhile." } else { "" };
        say(&format!("This uses the graphics driver for up to 10 seconds. If the screen flickers or goes black, restart the PC.{more}"));
    }
    // If the PC goes down with the driver, this is all that is left.
    diag::flush();

    // On a thread of its own, as a stuck driver may never let go of it.
    let (tell, signs) = channel();
    let name = part.to_string();
    let worker = std::thread::Builder::new().name("diagnose".into()).spawn(move || {
        let end = work(&name, monitor, &GENTLE, |s| {
            let _ = tell.send(s);
        });
        let _ = tell.send(Sign::End(end));
    })?;
    // So that the end does not count as clean while this one is stuck.
    shutdown::wait_for("diagnose", worker);
    let seen = watch(&signs, SILENCE);
    let closed = !seen.silent && closer::finished(CLOSING);
    say(&report(part, &seen, closed));
    diag::flush();
    if !closed {
        // Something is still inside the driver, so this must not wait for it.
        shutdown::finish(1);
    }
    seen.end.map_err(|_| format!("The test of \"{part}\" did not pass.").into())
}

/// On the console and in the log. A console that is gone must not stop the test halfway.
fn say(text: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{text}");
    for line in text.lines() {
        diag::log!(important = true, "diagnose: {line}");
    }
}

fn on_screen(part: &str) -> bool {
    matches!(part, "capture" | "read")
}

/// Opens the part, runs it and hands everything over to be closed.
fn work(part: &str, monitor: usize, limits: &Limits, mut tell: impl FnMut(Sign)) -> std::result::Result<(), Failed> {
    let plain = |error| Failed { error, lost: None };
    // Ctrl+C is a reason to stop as well.
    let wanted = || if shutdown::requested() { Err(Error::from(E_ABORT)) } else { Ok(()) };
    encoder::startup().map_err(plain)?;
    if part == "software" {
        let mut round = software().map_err(plain)?;
        tell(Sign::Opened);
        return repeat(limits, || wanted().and_then(|_| round()), || Ok(()), |t| tell(Sign::Round(t)));
    }
    let gpu = Gpu::new(monitor).map_err(plain)?;
    let mut opened = open(part, &gpu);
    let end = match &mut opened {
        Ok(round) => {
            tell(Sign::Opened);
            repeat(limits, || wanted().and_then(|_| round(&gpu)), || gpu.check(), |t| tell(Sign::Round(t)))
        }
        Err(e) => Err(Failed { error: e.clone(), lost: gpu.check().err() }),
    };
    // Safety: this was all there is, and it goes in one piece, what was made from the device first.
    unsafe { closer::close((opened, gpu)) };
    end
}

/// Calls `round` until a limit is reached or something fails, and `check` after each. A round says
/// whether it had anything to do. After a failure `round` is never called again.
fn repeat(
    limits: &Limits,
    mut round: impl FnMut() -> Result<bool>,
    mut check: impl FnMut() -> Result<()>,
    mut done: impl FnMut(Option<Duration>),
) -> std::result::Result<(), Failed> {
    let start = Instant::now();
    for _ in 0..limits.rounds {
        let begin = Instant::now();
        let worked = round().map_err(|error| Failed { error, lost: check().err() })?;
        let took = begin.elapsed();
        check().map_err(|e| Failed { error: e.clone(), lost: Some(e) })?;
        done(worked.then_some(took));
        // A slow round is not made up for: the next one never starts earlier than planned.
        let rest = limits.pace.saturating_sub(begin.elapsed());
        if start.elapsed() + rest >= limits.time {
            break;
        }
        std::thread::sleep(rest);
    }
    Ok(())
}

type Round = Box<dyn FnMut(&Gpu) -> Result<bool>>;

/// Opens what the part needs, and nothing else.
fn open(part: &str, gpu: &Gpu) -> Result<Round> {
    Ok(match part {
        "capture" => {
            let mut frames = Frames::new(gpu)?;
            Box::new(move |_| Ok(frames.next()?.is_some()))
        }
        "read" => {
            let (mut frames, mut reader, mut memory) = (Frames::new(gpu)?, None, Vec::new());
            Box::new(move |gpu| {
                let Some(tex) = frames.next()? else { return Ok(false) };
                let mut d = D3D11_TEXTURE2D_DESC::default();
                unsafe { tex.GetDesc(&mut d) };
                let reader = match &reader {
                    Some(r) => r,
                    None => reader.insert(Readback::new(gpu, (d.Width, d.Height))?),
                };
                reader.read(gpu, &tex, |rows, _| {
                    memory.clear();
                    memory.extend_from_slice(rows);
                    Ok(true)
                })
            })
        }
        "convert" => {
            let mut converter = Converter::new(gpu, SIZE, SIZE, DXGI_MODE_ROTATION_IDENTITY)?;
            let (picture, mark) = (gpu.picture(SIZE)?, Mark::new(gpu)?);
            Box::new(move |gpu| {
                converter.convert(gpu, &picture)?;
                mark.wait(gpu)?;
                Ok(true)
            })
        }
        _ => {
            let picture = gpu.texture(SIZE.0, SIZE.1, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET | D3D11_BIND_VIDEO_ENCODER)?;
            // As the stream opens it, but with a modest bitrate.
            let mut enc = Encoder::new(gpu, false, SIZE, 60, 10_000, proto::server::DEFAULT_MAX_KBPS)?;
            say(&format!("Encoder: {}", enc.name));
            // Waits for the result, so there is never more than one picture on its way.
            Box::new(move |_| enc.encode(&picture, false).map(|_| true))
        }
    })
}

/// Desktop Duplication and nothing else. `Capture` would also follow the mouse, and needs a server.
struct Frames {
    dup: IDXGIOutputDuplication,
    /// We have a frame that Windows wants back.
    held: bool,
}

impl Frames {
    fn new(gpu: &Gpu) -> Result<Self> {
        Ok(Self { dup: unsafe { gpu.output.DuplicateOutput(&gpu.dev)? }, held: false })
    }

    /// Like the stream, keeps a frame until right before the next one, which is the least work for Windows.
    fn give_back(&mut self) -> Result<()> {
        if std::mem::take(&mut self.held) {
            unsafe { self.dup.ReleaseFrame()? };
        }
        Ok(())
    }

    /// The new picture of the screen, if it changes soon.
    fn next(&mut self) -> Result<Option<ID3D11Texture2D>> {
        self.give_back()?;
        let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
        match unsafe { self.dup.AcquireNextFrame(30, &mut info, &mut res) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            r => r?,
        }
        self.held = true;
        // Without a time only the mouse has moved.
        res.filter(|_| info.LastPresentTime != 0).map(|r| r.cast()).transpose()
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        let _ = self.give_back();
    }
}

/// Tells when the graphics chip has done all it was asked for.
struct Mark(ID3D11Query);

impl Mark {
    fn new(gpu: &Gpu) -> Result<Self> {
        let mut q = None;
        unsafe { gpu.dev.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut q))? };
        Ok(Self(q.unwrap()))
    }

    fn wait(&self, gpu: &Gpu) -> Result<()> {
        unsafe {
            gpu.ctx.End(&self.0);
            gpu.ctx.Flush();
        }
        let done = || {
            // "Not yet" is no error, it just leaves this as it is.
            let mut yes = BOOL(0);
            let size = size_of::<BOOL>() as u32;
            unsafe { gpu.ctx.GetData(&self.0, Some(&raw mut yes as _), size, D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32)? };
            Ok(yes.as_bool())
        };
        wait_until(done, || gpu.check(), PATIENCE)
    }
}

fn software() -> Result<impl FnMut() -> Result<bool>> {
    let mut enc = SoftEncoder::new(SIZE, MAX_KBPS)?;
    let mut paint = Painter::new(SIZE, SIZE, Turn::None);
    let pitch = SIZE.0 as usize * 4;
    let (mut picture, mut n) = (vec![0; pitch * SIZE.1 as usize], 0);
    Ok(move || {
        draw(&mut picture, pitch, n);
        n += 1;
        enc.encode(paint.paint(&picture, pitch)?, false)?;
        Ok(true)
    })
}

/// Colour slopes and a bar that moves with `n`.
fn draw(picture: &mut [u8], pitch: usize, n: usize) {
    let bar = n * 16 % (pitch / 4);
    for (y, line) in picture.chunks_exact_mut(pitch).enumerate() {
        for (x, px) in line.chunks_exact_mut(4).enumerate() {
            let c = if (bar..bar + 80).contains(&x) { [30, 60, 220, 255] } else { [(x / 8) as u8, (y / 5) as u8, 90, 255] };
            px.copy_from_slice(&c);
        }
    }
}

struct Seen {
    opened: bool,
    times: Vec<Duration>,
    /// Rounds in which there was nothing to do.
    idle: usize,
    end: std::result::Result<(), Failed>,
    /// It never came to an end, and may still be inside the driver.
    silent: bool,
}

/// Follows the work to its end, or until there has been no sign of it for as long as `silence`.
fn watch(signs: &Receiver<Sign>, silence: Duration) -> Seen {
    let mut seen = Seen { opened: false, times: Vec::new(), idle: 0, end: Ok(()), silent: false };
    loop {
        match signs.recv_timeout(silence) {
            Ok(Sign::Opened) => {
                seen.opened = true;
                diag::log!(important = true, "diagnose: opened");
            }
            Ok(Sign::Round(took)) => {
                match took {
                    Some(t) => seen.times.push(t),
                    None => seen.idle += 1,
                }
                let n = seen.times.len() + seen.idle;
                if n % 20 == 0 {
                    diag::log!(important = true, "diagnose: {n} rounds");
                }
            }
            Ok(Sign::End(end)) => {
                seen.end = end;
                return seen;
            }
            Err(_) => {
                let error = Error::new(STUCK, format!("no answer for {} seconds", silence.as_secs()));
                (seen.end, seen.silent) = (Err(Failed { error, lost: None }), true);
                return seen;
            }
        }
    }
}

/// Median, 95th percentile and maximum.
fn spread(times: &[Duration]) -> Option<[Duration; 3]> {
    let mut t = times.to_vec();
    t.sort_unstable();
    let rank = |percent: usize| t[(t.len() * percent).div_ceil(100) - 1];
    (!t.is_empty()).then(|| [rank(50), rank(95), rank(100)])
}

fn report(part: &str, seen: &Seen, closed: bool) -> String {
    let mut lines = vec![format!("Part: {part}")];
    let rounds = seen.times.len() + seen.idle;
    lines.push(match (seen.opened, on_screen(part)) {
        (false, _) => "Rounds done: 0, it could not be opened".into(),
        (true, true) => format!("Rounds done: {rounds}, {} of them with a new picture", seen.times.len()),
        (true, false) => format!("Rounds done: {rounds}"),
    });
    if let Some([median, most, max]) = spread(&seen.times).map(|t| t.map(|d| d.as_secs_f64() * 1000.0)) {
        let note = if on_screen(part) { ", waiting for the picture included" } else { "" };
        lines.push(format!("Time per round: median {median:.1} ms, 95 % within {most:.1} ms, longest {max:.1} ms{note}"));
    }
    lines.push(match &seen.end {
        Ok(()) => "Result: OK".into(),
        Err(f) => format!("Result: {}", diag::describe(&f.error)),
    });
    if part != "software" {
        lines.push(match &seen.end {
            Err(Failed { lost: Some(e), .. }) => format!("Graphics device: taken away by Windows, {}", diag::describe(e)),
            _ if seen.silent => "Graphics device: unknown, it does not answer".into(),
            _ => "Graphics device: not taken away".into(),
        });
        if !seen.silent {
            let limit = CLOSING.as_secs();
            lines.push(if closed { "Closing: OK".into() } else { format!("Closing: not finished after {limit} seconds") });
        }
    }
    lines.push(advice(&seen.end, closed).into());
    lines.join("\n")
}

fn advice(end: &std::result::Result<(), Failed>, closed: bool) -> &'static str {
    const RESTART: &str = "STOP TESTING AND RESTART THE PC. Do not start another part before that.";
    match end {
        _ if !closed => RESTART,
        Ok(()) => "This part works.",
        Err(f) if f.lost.is_some() => RESTART,
        Err(f) if f.error.code() == E_ABORT => "Stopped early, so this says nothing about the part.",
        Err(f) => match classify(&f.error) {
            Fault::Driver => RESTART,
            Fault::Away => "Windows did not let us at the screen just now, for example because it was locked. The driver is not to blame.",
            Fault::Other => "This part failed. Stop testing here and keep the log.",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::fail;
    use std::cell::Cell;

    const FAST: Limits = Limits { rounds: 5, time: Duration::from_secs(60), pace: Duration::ZERO };

    fn failed(code: windows::core::HRESULT) -> std::result::Result<(), Failed> {
        Err(Failed { error: code.into(), lost: None })
    }

    #[test]
    fn the_load_is_gentle() {
        assert!(GENTLE.rounds <= 200 && GENTLE.time <= Duration::from_secs(10) && GENTLE.pace >= Duration::from_millis(50));
        assert!(SILENCE > PATIENCE * 3);
    }

    #[test]
    fn stops_after_the_rounds() {
        let (mut rounds, mut checks, mut done) = (0, 0, Vec::new());
        let round = || {
            rounds += 1;
            Ok(rounds != 2)
        };
        let check = || {
            checks += 1;
            Ok(())
        };
        assert!(repeat(&FAST, round, check, |t| done.push(t.is_some())).is_ok());
        assert_eq!((rounds, checks), (5, 5));
        assert_eq!(done, [true, false, true, true, true]);
    }

    #[test]
    fn stops_when_the_time_is_over_and_keeps_the_pace() {
        let limits = Limits { rounds: u32::MAX, time: Duration::from_millis(200), pace: Duration::from_millis(20) };
        let (start, mut starts) = (Instant::now(), Vec::new());
        let round = || {
            starts.push(Instant::now());
            // Slower than the pace once; the time lost must not be made up for.
            std::thread::sleep(Duration::from_millis(if starts.len() == 2 { 50 } else { 0 }));
            Ok(true)
        };
        assert!(repeat(&limits, round, || Ok(()), |_| ()).is_ok());
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!((2..=10).contains(&starts.len()), "{} rounds", starts.len());
        assert!(starts.windows(2).all(|w| w[1] - w[0] >= limits.pace));
    }

    #[test]
    fn stops_at_the_first_error_and_asks_for_the_reason_once() {
        let (mut rounds, checks, mut done) = (0, Cell::new(0), 0);
        let round = || {
            rounds += 1;
            if rounds == 3 { Err(fail("no")) } else { Ok(true) }
        };
        let check = || {
            checks.set(checks.get() + 1);
            if checks.get() == 3 { Err(DXGI_ERROR_DEVICE_HUNG.into()) } else { Ok(()) }
        };
        let f = repeat(&FAST, round, check, |_| done += 1).unwrap_err();
        assert_eq!((rounds, checks.get(), done), (3, 3, 2));
        assert_eq!(f.error.message(), "no");
        assert_eq!(f.lost.as_ref().unwrap().code(), DXGI_ERROR_DEVICE_HUNG);
        assert!(advice(&Err(f), true).contains("RESTART THE PC"));
    }

    #[test]
    fn leaves_a_lost_device_alone_even_if_the_round_went_well() {
        let mut rounds = 0;
        let round = || {
            rounds += 1;
            Ok(true)
        };
        let f = repeat(&FAST, round, || Err(DXGI_ERROR_DEVICE_RESET.into()), |_| panic!("counted")).unwrap_err();
        assert_eq!(rounds, 1);
        assert_eq!((f.error.code(), f.lost.unwrap().code()), (DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_RESET));
    }

    #[test]
    fn work_that_never_answers_is_given_up() {
        let (tell, signs) = channel();
        tell.send(Sign::Opened).unwrap();
        tell.send(Sign::Round(Some(Duration::from_millis(3)))).unwrap();
        let start = Instant::now();
        let seen = watch(&signs, Duration::from_millis(100));
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(seen.silent && seen.opened && seen.times.len() == 1);
        let text = report("encode", &seen, false);
        assert!(text.contains("Rounds done: 1") && text.contains("RESTART THE PC"), "{text}");
    }

    #[test]
    fn says_when_to_restart() {
        let restart = |end, closed| advice(&end, closed).contains("RESTART THE PC");
        assert!(!restart(Ok(()), true));
        assert!(restart(Ok(()), false), "a driver that does not close is stuck");
        for code in [STUCK, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_HUNG] {
            assert!(restart(failed(code), true));
        }
        for code in [DXGI_ERROR_ACCESS_LOST, E_ABORT, DXGI_ERROR_UNSUPPORTED] {
            assert!(!restart(failed(code), true));
        }
    }

    #[test]
    fn times_are_summed_up() {
        let ms = Duration::from_millis;
        let times: Vec<_> = (1..=100).rev().map(ms).collect();
        assert_eq!(spread(&times), Some([ms(50), ms(95), ms(100)]));
        assert_eq!(spread(&[ms(7)]), Some([ms(7); 3]));
        assert_eq!(spread(&[]), None);
    }

    #[test]
    fn every_part_is_known_and_nothing_else() {
        assert!(PARTS.split(", ").all(|p| about(p).is_some()));
        assert!(run(0, "everything").unwrap_err().to_string().contains(PARTS));
    }

    /// The only part that may run in a test: it does without the graphics chip.
    #[test]
    fn the_software_part_runs() {
        let (mut opened, mut rounds) = (0, 0);
        let tell = |s| match s {
            Sign::Opened => opened += 1,
            Sign::Round(t) => rounds += t.is_some() as u32,
            Sign::End(_) => unreachable!(),
        };
        if let Err(f) = work("software", 0, &FAST, tell) {
            panic!("{}", diag::describe(&f.error));
        }
        assert_eq!((opened, rounds), (1, FAST.rounds));
    }
}
