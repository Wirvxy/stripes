//! Receiving. On Android one system call brings in up to 32 packets, which matters on fast links.
use std::net::UdpSocket;

const BATCH: usize = 32;
const SIZE: usize = 1500;

pub struct Inbox {
    buffers: Vec<[u8; SIZE]>,
    lengths: [usize; BATCH],
}

impl Default for Inbox {
    fn default() -> Self {
        Self { buffers: vec![[0; SIZE]; BATCH], lengths: [0; BATCH] }
    }
}

impl Inbox {
    /// Waits for up to `wait_ms` for a packet, then takes all that are there. Returns how many.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    pub fn receive(&mut self, socket: &UdpSocket, wait_ms: u32) -> usize {
        use std::os::fd::AsRawFd;
        let mut wanted = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd that outlives the call.
        let ready = unsafe { libc::poll(&mut wanted, 1, wait_ms as i32) };
        if ready <= 0 {
            if ready < 0 {
                pause_if_broken();
            }
            return 0;
        }
        // SAFETY: all-zero is a valid value for both C structures.
        let mut parts: [libc::iovec; BATCH] = unsafe { std::mem::zeroed() };
        let mut messages: [libc::mmsghdr; BATCH] = unsafe { std::mem::zeroed() };
        for i in 0..BATCH {
            parts[i] = libc::iovec { iov_base: self.buffers[i].as_mut_ptr().cast(), iov_len: SIZE };
            messages[i].msg_hdr.msg_iov = &mut parts[i];
            messages[i].msg_hdr.msg_iovlen = 1;
        }
        // SAFETY: every header points at its own buffer of SIZE bytes, all of which outlive the call.
        let n = unsafe {
            libc::recvmmsg(socket.as_raw_fd(), messages.as_mut_ptr(), BATCH as _, libc::MSG_DONTWAIT as _, std::ptr::null_mut())
        };
        if n <= 0 {
            pause_if_broken();
            return 0;
        }
        for (l, m) in self.lengths.iter_mut().zip(&messages[..n as usize]) {
            *l = m.msg_len as usize;
        }
        n as usize
    }

    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    pub fn receive(&mut self, socket: &UdpSocket, wait_ms: u32) -> usize {
        if wait_ms == 0 {
            let _ = socket.set_nonblocking(true);
        } else {
            let _ = socket.set_read_timeout(Some(std::time::Duration::from_millis(wait_ms as u64)));
        }
        let mut n = 0;
        while n < BATCH {
            match socket.recv(&mut self.buffers[n]) {
                Ok(len) => self.lengths[n] = len,
                Err(e) => {
                    pause_after(&e);
                    break;
                }
            }
            n += 1;
            if n == 1 && wait_ms != 0 {
                let _ = socket.set_nonblocking(true);
            }
        }
        let _ = socket.set_nonblocking(false);
        n
    }

    pub fn packet(&mut self, i: usize) -> &mut [u8] {
        &mut self.buffers[i][..self.lengths[i]]
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn pause_if_broken() {
    pause_after(&std::io::Error::last_os_error());
}

/// A broken socket fails at once, every time: when the network has gone away, do not spin until it is
/// back. "Nothing there after all" is no failure, and must not hold up the next packet.
fn pause_after(e: &std::io::Error) {
    use std::io::ErrorKind::{Interrupted, TimedOut, WouldBlock};
    if !matches!(e.kind(), Interrupted | TimedOut | WouldBlock) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// From now on sending never waits. When the Wi-Fi is stuck and the queue is full the packet is lost
/// instead, which the protocol repairs; otherwise the interface would freeze until it goes on.
/// `receive` has its own way of waiting.
pub fn never_wait_to_send(socket: &UdpSocket) {
    // Elsewhere `receive` needs a socket that waits.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    let _ = socket.set_nonblocking(true);
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = socket;
}

/// Asks Wi-Fi to let these packets go first.
pub fn prioritise(socket: &UdpSocket) {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let class: libc::c_int = 0xB8;
        // SAFETY: a valid socket, and an int that outlives the call. Failing only costs priority.
        unsafe {
            libc::setsockopt(socket.as_raw_fd(), libc::IPPROTO_IP, libc::IP_TOS, (&raw const class).cast(), 4);
        }
    }
    #[cfg(not(unix))]
    let _ = socket;
}
