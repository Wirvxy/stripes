//! Ends the program in an orderly way, and in limited time whatever the graphics driver does.
//!
//! The last step is always TerminateProcess, as Microsoft recommends when other libraries may still
//! have threads. ExitProcess stops those first and then runs everybody's clean-up, thread-local
//! objects included: that is how the program used to crash.
use crate::ui::Permission;
use crate::{closer, diag, encoder};
use proto::server::Server;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess, WaitForSingleObject};

/// For everything to stop. Windows itself waits about 5 s when its user signs out or closes a console.
const LIMIT: Duration = Duration::from_millis(4000);
/// Then the process ends wherever `finish` may hang.
const WATCHDOG: Duration = Duration::from_millis(4500);
/// For the main thread to notice that Windows wants the program to end.
const NOTICE: Duration = Duration::from_millis(1000);
const POLL: Duration = Duration::from_millis(5);

static ASKED: AtomicBool = AtomicBool::new(false);
static PARTS: Mutex<Parts> = Mutex::new(Parts { serving: None, threads: Vec::new(), ending: None, step: "" });

struct Parts {
    serving: Option<(Arc<Permission>, Arc<Server>)>,
    /// Entries stay, so that a handle is valid for as long as somebody may look at it.
    threads: Vec<Thread>,
    /// The one thread that ends the program, and since when.
    ending: Option<(ThreadId, Instant)>,
    /// What that thread is doing, for the log.
    step: &'static str,
}

struct Thread {
    name: &'static str,
    id: ThreadId,
    /// None for the main thread, which nobody can wait for.
    handle: Option<JoinHandle<()>>,
    /// It came to `finish` too, and does nothing any more.
    waits: bool,
}

impl Thread {
    /// Asks Windows, not `is_finished`: that is true a little before the thread is really gone.
    fn ended(&self) -> bool {
        let gone = |h: &JoinHandle<()>| unsafe { WaitForSingleObject(HANDLE(h.as_raw_handle()), 0) } == WAIT_OBJECT_0;
        self.waits || self.handle.as_ref().is_some_and(gone)
    }
}

/// Never held while calling anything that may wait.
fn parts() -> MutexGuard<'static, Parts> {
    PARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn step(now: &'static str) {
    parts().step = now;
}

/// The registered threads that have not ended, except `me`.
fn running(me: ThreadId) -> Vec<&'static str> {
    parts().threads.iter().filter(|t| t.id != me && !t.ended()).map(|t| t.name).collect()
}

/// `finish` waits for this thread. Not for those that may wait for the user, like the console's.
pub fn wait_for(name: &'static str, thread: JoinHandle<()>) {
    let id = thread.thread().id();
    parts().threads.push(Thread { name, id, handle: Some(thread), waits: false });
}

/// The same for the main thread, which has no handle: it has to come to `finish`.
pub fn wait_for_main() {
    let id = std::thread::current().id();
    parts().threads.push(Thread { name: "main", id, handle: None, waits: false });
}

/// What `stop` has to stop.
pub fn serving(control: Arc<Permission>, server: Arc<Server>) {
    parts().serving = Some((control, server));
    // The window may have been closed while we were still starting.
    if requested() {
        stop();
    }
}

/// Every loop in the program ends soon after this.
pub fn request() {
    ASKED.store(true, SeqCst);
}

pub fn requested() -> bool {
    ASKED.load(SeqCst)
}

/// Takes control away from the phone, lets go of its keys and tells every thread to end. Does not
/// wait for them.
pub fn stop() {
    // Before looking at `serving`, or something that starts at this very moment could be missed.
    request();
    let serving = parts().serving.clone();
    if let Some((control, server)) = serving {
        control.on.store(false, SeqCst);
        // A key that goes down right now is let go of by the network thread, which looks at
        // `control` again after every event. So this comes before the network ends.
        (control.release)();
        server.stop();
    }
}

/// Stops everything, closes what the driver gave us, and ends the process with `code`. Any thread
/// may call this, also several at once: the first one does the work, the others wait for the end.
pub fn finish(code: i32) -> ! {
    end(code, Instant::now())
}

/// For the thread on which Windows says that the program has to go. The main thread normally notices
/// and calls `finish`. If it hangs, in the driver for example, this one does it.
pub fn signal() -> ! {
    let start = Instant::now();
    stop();
    while parts().ending.is_none() && start.elapsed() < NOTICE {
        std::thread::sleep(POLL);
    }
    end(1, start)
}

fn end(code: i32, start: Instant) -> ! {
    let me = std::thread::current().id();
    let (first, (owner, start)) = {
        let mut p = parts();
        let first = p.ending.is_none();
        let ending = *p.ending.get_or_insert((me, start));
        if ending.0 != me {
            p.threads.iter_mut().filter(|t| t.id == me).for_each(|t| t.waits = true);
        }
        (first, ending)
    };
    while owner != me {
        std::thread::park();
    }
    // Should Windows call us back in the middle of this, the same thread goes on with the same limit.
    let watched = !first || watch(code, me, start);

    step("letting go of the keys");
    stop();
    step("waiting for the threads");
    let left = || LIMIT.saturating_sub(start.elapsed());
    while !running(me).is_empty() && !left().is_zero() {
        std::thread::sleep(POLL);
    }
    let mut rest = running(me);
    step("waiting for the graphics driver");
    if !closer::finished(left()) {
        rest.push("graphics driver");
    }
    // Media Foundation waits for encoders that are still open, so only if there are none, and only
    // if somebody ends the process should it wait after all.
    if rest.is_empty() && watched {
        step("closing Media Foundation");
        encoder::shutdown();
    }

    step("writing the log");
    let took = start.elapsed().as_millis();
    if rest.is_empty() {
        diag::log!(important = true, "Ended clean with code {code} after {took} ms.");
    } else {
        diag::log!(important = true, "Ended with code {code} after {took} ms. Still running: {}.", list(&rest));
    }
    diag::flush();
    if !rest.is_empty() {
        // The network thread may be one of them, and have pressed something since.
        stop();
    }
    terminate(code)
}

fn list(names: &[&str]) -> String {
    if names.is_empty() { "nothing".into() } else { names.join(", ") }
}

/// Ends the process if `finish` itself hangs. False if there is no thread for that.
fn watch(code: i32, owner: ThreadId, start: Instant) -> bool {
    let work = move || {
        std::thread::sleep(WATCHDOG.saturating_sub(start.elapsed()));
        // In two statements, or the lock would still be held for the second.
        let doing = parts().step;
        let rest = list(&running(owner));
        diag::log!(important = true, "Ended with code {code} by the watchdog, stuck while {doing}. Still running: {rest}.");
        diag::flush();
        terminate(code);
    };
    std::thread::Builder::new().name("watchdog".into()).spawn(work).is_ok()
}

fn terminate(code: i32) -> ! {
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), code as u32);
    }
    // Only if Windows refused, which it has no reason to.
    std::process::exit(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::server::{bind_udp, Handler};
    use proto::wire::Event;
    use std::io::Write;
    use std::net::SocketAddr;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::{Barrier, OnceLock};
    use windows::Win32::System::Console::*;
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;

    /// How a child process ended.
    struct End {
        code: Option<i32>,
        took: Duration,
        /// What `note` wrote.
        notes: String,
        log: String,
    }

    impl End {
        fn count(&self, note: &str) -> usize {
            self.notes.lines().filter(|l| *l == note).count()
        }

        /// Everything stopped, in the right order and at once.
        fn assert_clean(&self, code: i32) {
            let (notes, log) = (&self.notes, &self.log);
            assert_eq!(self.code, Some(code), "{notes}{log}");
            // Again later does no harm, and happens when two threads hear of the end at once.
            assert_eq!(notes.lines().find(|l| l.starts_with("released")), Some("released, network running"), "{notes}");
            assert_eq!(self.count("network ended") + self.count("video ended"), 2, "{notes}");
            assert_eq!(log.matches("Ended").count(), 1, "{log}");
            let ms = log.split_once(&format!("Ended clean with code {code} after ")).and_then(|(_, l)| l.split_once(" ms."));
            let ms: u32 = ms.unwrap_or_else(|| panic!("{log}")).0.parse().unwrap();
            assert!(ms < 900, "took {ms} ms");
        }
    }

    fn in_child() -> bool {
        std::env::var_os("PCR_END").is_some()
    }

    /// Runs the test of this name again, in a process that it may end.
    fn child(test: &str) -> End {
        let dir = std::env::temp_dir().join(format!("pcr-end-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let notes = dir.join("notes.txt");
        let start = Instant::now();
        let mut c = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("shutdown::tests::{test}")])
            .env("PCR_END", "1")
            // Where the log goes.
            .env("LOCALAPPDATA", &dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&notes).unwrap())
            .spawn()
            .unwrap();
        let code = loop {
            if let Some(s) = c.try_wait().unwrap() {
                break s.code();
            }
            if start.elapsed() > Duration::from_secs(15) {
                let _ = c.kill();
                let _ = c.wait();
                panic!("{test}: the process did not end: {}", std::fs::read_to_string(&notes).unwrap());
            }
            std::thread::sleep(POLL);
        };
        let took = start.elapsed();
        let logs = std::fs::read_dir(dir.join("PC Remote").join("logs"));
        let log = logs.into_iter().flatten().map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect();
        let notes = std::fs::read_to_string(notes).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        End { code, took, notes, log }
    }

    /// Straight to the file: what the test framework collects is lost with the process.
    fn note(text: &str) {
        std::io::stderr().write_all(format!("{text}\n").as_bytes()).unwrap();
    }

    fn spawn(name: &'static str, f: impl FnOnce() + Send + 'static) {
        wait_for(name, std::thread::Builder::new().name(name.into()).spawn(f).unwrap());
    }

    struct Nobody;

    impl Handler for Nobody {
        fn cursor_to(&self, _: u16, _: u16) {}
        fn event(&self, _: &Event) {}
        fn connected(&self, _: SocketAddr) {}
        fn disconnected(&self) {}
    }

    static SERVER: OnceLock<Arc<Server>> = OnceLock::new();

    /// Stands for the keys being let go.
    fn release() {
        note(if SERVER.get().unwrap().stopping() { "released, network stopped" } else { "released, network running" });
    }

    /// Everything `serve` starts, without a phone, a window or a graphics chip.
    fn start(release: fn()) {
        encoder::startup().unwrap();
        let server = Server::new(bind_udp(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap(), [7; 32], Arc::new(Nobody));
        let _ = SERVER.set(server.clone());
        serving(Arc::new(Permission { on: AtomicBool::new(true), release }), server.clone());
        let net = server.clone();
        spawn("network", move || {
            net.run().unwrap();
            note("network ended");
        });
        spawn("video", move || {
            while server.next_session().is_some() {}
            note("video ended");
        });
    }

    fn sleep_forever() -> ! {
        loop {
            std::thread::park();
        }
    }

    struct Slow;

    impl Drop for Slow {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(300));
            note("driver closed");
        }
    }

    #[test]
    fn a_clean_end_is_quick() {
        if in_child() {
            diag::start();
            start(release);
            // Safety: nobody else has it.
            unsafe { closer::close(Slow) };
            finish(7)
        }
        let e = child("a_clean_end_is_quick");
        e.assert_clean(7);
        assert_eq!(e.count("driver closed"), 1, "{}", e.notes);
    }

    #[test]
    fn a_stuck_thread_cannot_stop_the_end() {
        if in_child() {
            diag::start();
            start(release);
            spawn("stuck", || sleep_forever());
            finish(9)
        }
        let e = child("a_stuck_thread_cannot_stop_the_end");
        assert_eq!(e.code, Some(9), "{}{}", e.notes, e.log);
        assert!(e.took >= LIMIT && e.took < WATCHDOG + Duration::from_millis(1500), "{:?}", e.took);
        assert!(e.log.contains("Still running: stuck.") && !e.log.contains("clean"), "{}", e.log);
        assert_eq!(e.count("network ended") + e.count("video ended"), 2, "{}", e.notes);
    }

    /// The driver does not come back, so Media Foundation must be left alone too.
    #[test]
    fn a_stuck_driver_cannot_stop_the_end() {
        struct Stuck;
        impl Drop for Stuck {
            fn drop(&mut self) {
                sleep_forever()
            }
        }
        if in_child() {
            diag::start();
            start(release);
            // Safety: nobody else has it.
            unsafe { closer::close(Stuck) };
            finish(6)
        }
        let e = child("a_stuck_driver_cannot_stop_the_end");
        assert_eq!(e.code, Some(6), "{}{}", e.notes, e.log);
        assert!(e.took >= LIMIT && e.took < WATCHDOG + Duration::from_millis(1500), "{:?}", e.took);
        assert!(e.log.contains("Still running: graphics driver.") && !e.log.contains("clean"), "{}", e.log);
    }

    #[test]
    fn the_watchdog_ends_a_stuck_end() {
        if in_child() {
            diag::start();
            start(|| sleep_forever());
            finish(8)
        }
        let e = child("the_watchdog_ends_a_stuck_end");
        assert_eq!(e.code, Some(8), "{}{}", e.notes, e.log);
        assert!(e.took >= WATCHDOG && e.took < WATCHDOG + Duration::from_millis(1500), "{:?}", e.took);
        assert!(e.log.contains("by the watchdog, stuck while letting go of the keys. Still running: network, video."), "{}", e.log);
        assert!(!e.log.contains("clean"), "{}", e.log);
    }

    #[test]
    fn several_threads_may_end_the_program() {
        if in_child() {
            diag::start();
            start(release);
            let together = Arc::new(Barrier::new(3));
            for name in ["one", "two"] {
                let b = together.clone();
                spawn(name, move || {
                    b.wait();
                    finish(5)
                });
            }
            together.wait();
            finish(5)
        }
        let e = child("several_threads_may_end_the_program");
        e.assert_clean(5);
        assert_eq!(e.count("released, network running"), 1, "only one of them does the work: {}", e.notes);
    }

    #[test]
    fn it_can_end_before_anything_started() {
        if in_child() {
            finish(4)
        }
        let e = child("it_can_end_before_anything_started");
        assert_eq!(e.code, Some(4));
        assert!(e.took < Duration::from_secs(3), "{:?}", e.took);
    }

    /// The window is closed while the host is still busy starting.
    #[test]
    fn what_starts_too_late_is_stopped_too() {
        if in_child() {
            diag::start();
            spawn("host", || {
                while !requested() {
                    std::thread::sleep(POLL);
                }
                std::thread::sleep(Duration::from_millis(200));
                start(release);
            });
            finish(0)
        }
        child("what_starts_too_late_is_stopped_too").assert_clean(0);
    }

    /// Presses Ctrl+Break in a hidden console that only this process and a waiting cmd.exe share.
    fn ctrl_break() {
        // Its input is a pipe from us, so it ends when we do.
        let mut cmd = Command::new("cmd.exe");
        let cmd = cmd.args(["/d", "/k"]).creation_flags(CREATE_NO_WINDOW.0).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        let id = cmd.spawn().map(|c| (c.id(), std::mem::forget(c))).unwrap().0;
        unsafe {
            let _ = FreeConsole();
            let tries = (0..200).find(|_| {
                std::thread::sleep(POLL);
                AttachConsole(id).is_ok()
            });
            assert!(tries.is_some(), "no console");
            let mut all = [0; 8];
            let n = GetConsoleProcessList(&mut all) as usize;
            assert!(all[..n].iter().all(|p| [id, std::process::id()].contains(p)), "somebody else's console");
            SetConsoleCtrlHandler(Some(crate::on_close), true).unwrap();
            GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, 0).unwrap();
        }
    }

    #[test]
    fn the_console_ends_it_through_the_main_thread() {
        if in_child() {
            diag::start();
            wait_for_main();
            start(release);
            ctrl_break();
            while !requested() {
                std::thread::sleep(POLL);
            }
            finish(0)
        }
        child("the_console_ends_it_through_the_main_thread").assert_clean(0);
    }

    #[test]
    fn the_console_ends_it_when_the_main_thread_hangs() {
        if in_child() {
            diag::start();
            wait_for_main();
            start(release);
            ctrl_break();
            sleep_forever()
        }
        let e = child("the_console_ends_it_when_the_main_thread_hangs");
        assert_eq!(e.code, Some(1), "{}{}", e.notes, e.log);
        assert!(e.took < WATCHDOG + Duration::from_millis(1500), "{:?}", e.took);
        assert!(e.log.contains("Still running: main.") && !e.log.contains("clean"), "{}", e.log);
    }
}
