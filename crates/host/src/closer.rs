//! Closes encoders and graphics devices on a thread of their own.
//!
//! Intel's encoder waits for the graphics chip without a time limit when it is closed. If the chip
//! hangs, that must not take the video thread, or the end of the program, with it.
use std::mem::ManuallyDrop;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

static OPEN: Mutex<usize> = Mutex::new(0);
static LESS: Condvar = Condvar::new();

/// Hands something over to be dropped on another thread.
struct Moved<T>(ManuallyDrop<T>);
// Safety: only used by `close`, whose caller promises that `T` may be dropped on another thread.
unsafe impl<T> Send for Moved<T> {}

/// Drops `what` in the background.
///
/// # Safety
/// Nothing else may use `what` any more, and it must be fine to release it on another thread. That
/// holds for Direct3D devices with multithread protection and what was made from them, and for
/// hardware encoders, which are free-threaded; `closing` threads join the same COM apartment.
pub unsafe fn close<T: 'static>(what: T) {
    *OPEN.lock().unwrap() += 1;
    let moved = Moved(ManuallyDrop::new(what));
    let work = move || {
        let mut moved = moved;
        crate::encoder::com();
        let Moved(what) = &mut moved;
        ManuallyDrop::drop(what);
        *OPEN.lock().unwrap() -= 1;
        LESS.notify_all();
    };
    // Without a thread it is never closed, and counts as still closing. That is safe: nothing new is
    // opened after it, and the program ends without waiting for the driver.
    let _ = std::thread::Builder::new().name("closing".into()).spawn(work);
}

/// Waits until everything is closed. False if that takes longer than `limit`.
pub fn finished(limit: Duration) -> bool {
    let g = OPEN.lock().unwrap();
    *LESS.wait_timeout_while(g, limit, |n| *n > 0).unwrap().0 == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Receiver};
    use std::time::Instant;

    /// Takes as long to close as the test wants, like an encoder on a stuck driver.
    struct Stuck(Receiver<()>);

    impl Drop for Stuck {
        fn drop(&mut self) {
            let _ = self.0.recv();
        }
    }

    #[test]
    fn a_stuck_driver_does_not_block_the_caller() {
        let (free, rx) = channel();
        let start = Instant::now();
        unsafe { close(Stuck(rx)) };
        assert!(!finished(Duration::from_millis(100)), "it is still closing");
        assert!(start.elapsed() < Duration::from_secs(2));
        free.send(()).unwrap();
        assert!(finished(Duration::from_secs(5)));
    }
}
