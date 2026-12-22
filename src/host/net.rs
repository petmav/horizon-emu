//! Socket readiness (`poll(2)`, `WSAPoll` on Windows), a way to wake a
//! thread sleeping in it, and the host's resolver configuration.

use std::{
    io::{self, Read, Write},
    time::Duration,
};

#[cfg(unix)]
mod sys {
    use std::os::fd::{AsRawFd, RawFd};

    pub use libc::pollfd as PollFd;

    pub const READ: i16 = libc::POLLIN;
    pub const WRITE: i16 = libc::POLLOUT;
    pub const BROKEN: i16 = libc::POLLHUP | libc::POLLERR;

    /// A socket that can be waited on.
    pub trait Source {
        fn raw(&self) -> RawFd;
    }

    impl<T: AsRawFd> Source for T {
        fn raw(&self) -> RawFd {
            self.as_raw_fd()
        }
    }

    /// A connected pair of stream sockets.
    pub type Stream = std::os::unix::net::UnixStream;

    pub fn pair() -> std::io::Result<(Stream, Stream)> {
        Stream::pair()
    }

    pub fn poll(fds: &mut [PollFd], ms: i32) -> i32 {
        // SAFETY: `fds` is a valid, exclusively borrowed array of
        // `fds.len()` entries for the duration of the call.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) }
    }
}

#[cfg(windows)]
mod sys {
    use std::{
        net::{Ipv4Addr, TcpListener, TcpStream},
        os::windows::io::{AsRawSocket, RawSocket},
    };

    use windows_sys::Win32::Networking::WinSock::{
        POLLERR, POLLHUP, POLLRDNORM, POLLWRNORM, SOCKET, WSAPoll,
    };

    pub use windows_sys::Win32::Networking::WinSock::WSAPOLLFD as PollFd;

    // `WSAPoll` refuses a request with POLLPRI (part of its POLLIN on some
    // headers), POLLERR or POLLHUP in `events`: ask for the normal data
    // flags only, the others are reported unasked.
    pub const READ: i16 = POLLRDNORM;
    pub const WRITE: i16 = POLLWRNORM;
    pub const BROKEN: i16 = POLLHUP | POLLERR;

    /// A socket that can be waited on.
    pub trait Source {
        fn raw(&self) -> SOCKET;
    }

    impl<T: AsRawSocket> Source for T {
        fn raw(&self) -> SOCKET {
            let socket: RawSocket = self.as_raw_socket();
            socket as SOCKET
        }
    }

    /// Windows has no socket pair: a connection over the loopback address.
    pub type Stream = TcpStream;

    pub fn pair() -> std::io::Result<(Stream, Stream)> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let near = TcpStream::connect(listener.local_addr()?)?;
        let ours = near.local_addr()?;
        // Any local process can connect to the listener meanwhile: take
        // only the connection made above.
        let far = loop {
            let (far, from) = listener.accept()?;
            if from == ours {
                break far;
            }
        };
        // One byte is a whole message.
        near.set_nodelay(true)?;
        Ok((near, far))
    }

    pub fn poll(fds: &mut [PollFd], ms: i32) -> i32 {
        // `WSAPoll` of no sockets is an error rather than a sleep.
        if fds.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(ms.max(0) as u64));
            return 0;
        }
        // SAFETY: `fds` is a valid, exclusively borrowed array of
        // `fds.len()` entries for the duration of the call.
        unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, ms) }
    }
}

pub use sys::Source;

/// A socket to wait on and, after [`poll`], what happened to it.
#[repr(transparent)]
pub struct PollFd(sys::PollFd);

impl PollFd {
    /// Waits for `source` to be readable, writable or both. A broken or
    /// closed connection is reported whatever is asked for. The socket
    /// must stay open until the [`poll`].
    pub fn new(source: &impl Source, read: bool, write: bool) -> Self {
        let mut events = 0;
        if read {
            events |= sys::READ;
        }
        if write {
            events |= sys::WRITE;
        }
        Self(sys::PollFd {
            fd: source.raw(),
            events,
            revents: 0,
        })
    }

    /// Whether anything at all was reported.
    pub fn ready(&self) -> bool {
        self.0.revents != 0
    }

    pub fn readable(&self) -> bool {
        self.0.revents & sys::READ != 0
    }

    pub fn writable(&self) -> bool {
        self.0.revents & sys::WRITE != 0
    }

    /// Hung up or in error: a read or write will say which.
    pub fn broken(&self) -> bool {
        self.0.revents & sys::BROKEN != 0
    }
}

/// Sleeps until one of `fds` is ready or `timeout` (rounded up to whole
/// milliseconds) is over; how many are ready. An interrupted or failed wait
/// is an error.
pub fn poll(fds: &mut [PollFd], timeout: Duration) -> io::Result<usize> {
    let ms = i32::try_from(timeout.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
    // SAFETY: `PollFd` is a transparent wrapper of the system's.
    let raw = unsafe { std::slice::from_raw_parts_mut(fds.as_mut_ptr().cast(), fds.len()) };
    usize::try_from(sys::poll(raw, ms)).map_err(|_| io::Error::last_os_error())
}

/// The end of [`waker`] that wakes; never blocks.
pub struct WakeSender(sys::Stream);

/// The end of [`waker`] to [`poll`] for reading.
pub struct WakeReceiver(sys::Stream);

/// A pair of sockets by which a thread is woken out of [`poll`].
pub fn waker() -> io::Result<(WakeSender, WakeReceiver)> {
    let (wake, woken) = sys::pair()?;
    wake.set_nonblocking(true)?;
    woken.set_nonblocking(true)?;
    Ok((WakeSender(wake), WakeReceiver(woken)))
}

impl WakeSender {
    /// Makes the receiver readable.
    pub fn wake(&self) {
        // A full pipe already guarantees a pending wakeup.
        let _ = (&self.0).write(&[0]);
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }
}

impl WakeReceiver {
    /// The socket, for [`PollFd::new`].
    pub fn source(&self) -> &impl Source {
        &self.0
    }

    /// Takes every wakeup made so far.
    pub fn drain(&self) {
        let mut sink = [0u8; 64];
        while matches!((&self.0).read(&mut sink), Ok(n) if n > 0) {}
    }
}

/// The host's resolvers as resolv.conf(5) `nameserver` lines: the file
/// itself, which Windows does not have, or the servers Windows names.
pub fn resolver_config() -> Option<String> {
    #[cfg(unix)]
    return std::fs::read_to_string("/etc/resolv.conf").ok();
    #[cfg(windows)]
    return windows_resolver_config();
}

/// The DNS servers of `GetNetworkParams` (IPv4 only).
#[cfg(windows)]
fn windows_resolver_config() -> Option<String> {
    use windows_sys::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS},
        NetworkManagement::IpHelper::{FIXED_INFO_W2KSP1, GetNetworkParams, IP_ADDR_STRING},
    };

    let mut size = 0;
    // SAFETY: with no buffer the call only says how large one must be.
    if unsafe { GetNetworkParams(std::ptr::null_mut(), &mut size) } != ERROR_BUFFER_OVERFLOW {
        return None;
    }
    // In `u64`s, for the structure's alignment.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    let info = buffer.as_mut_ptr().cast::<FIXED_INFO_W2KSP1>();
    // SAFETY: `buffer` holds at least `size` bytes, aligned.
    if unsafe { GetNetworkParams(info, &mut size) } != ERROR_SUCCESS {
        return None;
    }
    let mut config = String::new();
    // SAFETY: the call filled the structure; the list's further entries
    // lie in `buffer`, which lives past this loop.
    let mut entry: *const IP_ADDR_STRING = unsafe { &raw const (*info).DnsServerList };
    while !entry.is_null() {
        // SAFETY: as above.
        let server = unsafe { &*entry };
        let address: Vec<u8> = server
            .IpAddress
            .String
            .iter()
            .map(|&byte| byte as u8)
            .take_while(|&byte| byte != 0)
            .collect();
        if !address.is_empty() {
            config += &format!("nameserver {}\n", String::from_utf8_lossy(&address));
        }
        entry = server.Next;
    }
    Some(config)
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, TcpListener, TcpStream},
        time::Instant,
    };

    use super::*;

    const SHORT: Duration = Duration::from_millis(30);
    const LONG: Duration = Duration::from_secs(5);

    #[test]
    fn a_wake_from_another_thread_ends_the_wait_until_drained() {
        let (wake, woken) = waker().unwrap();
        let mut fds = [PollFd::new(woken.source(), true, false)];
        let started = Instant::now();
        assert_eq!(poll(&mut fds, SHORT).unwrap(), 0);
        assert!(started.elapsed() >= SHORT - Duration::from_millis(16));
        assert!(!fds[0].ready());

        let thread = std::thread::spawn(move || {
            std::thread::sleep(SHORT);
            // More than the pipe holds never blocks.
            for _ in 0..100_000 {
                wake.wake();
            }
            wake
        });
        assert_eq!(poll(&mut fds, LONG).unwrap(), 1);
        assert!(fds[0].readable());
        let _wake = thread.join().unwrap();
        // What is still in flight arrives.
        while poll(&mut fds, SHORT).unwrap() != 0 {
            woken.drain();
        }
    }

    #[test]
    fn readiness_of_a_listener_and_a_stream() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut fds = [PollFd::new(&listener, true, false)];
        assert_eq!(poll(&mut fds, Duration::ZERO).unwrap(), 0);
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert_eq!(poll(&mut fds, LONG).unwrap(), 1);
        assert!(fds[0].readable());
        let (server, _) = listener.accept().unwrap();

        let mut fds = [PollFd::new(&server, true, true)];
        assert_eq!(poll(&mut fds, LONG).unwrap(), 1);
        assert!(fds[0].writable() && !fds[0].readable());
        drop(client);
        let mut fds = [PollFd::new(&server, true, false)];
        assert_eq!(poll(&mut fds, LONG).unwrap(), 1);
        assert!(fds[0].readable() || fds[0].broken());
    }
}
