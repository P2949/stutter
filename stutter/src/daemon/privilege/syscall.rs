//! Small syscall wrapper for bounded privileged worker socket transport.
use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::Path,
    time::{Duration, Instant},
};

const BACKLOG_RETRY: Duration = Duration::from_millis(2);

/// Connects to a Unix stream socket, giving up at `deadline` even when the listener's backlog is full.
pub(crate) fn connect(path: &Path, deadline: Instant) -> anyhow::Result<UnixStream> {
    let path_bytes = path.as_os_str().as_bytes();
    // SAFETY: zero is a valid initial sockaddr_un representation.
    let path_capacity = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
        .sun_path
        .len();
    anyhow::ensure!(
        !path_bytes.is_empty() && path_bytes.len() < path_capacity,
        "invalid worker socket path length"
    );
    anyhow::ensure!(!path_bytes.contains(&0), "socket path contains NUL");
    // SAFETY: zero is valid and all fields used below are initialized.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (destination, source) in address.sun_path.iter_mut().zip(path_bytes.iter().copied()) {
        *destination = source as libc::c_char;
    }
    // SAFETY: socket takes no pointers and returns a fresh descriptor.
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: raw is a new descriptor owned from this point.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let address_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1)
        as libc::socklen_t;
    // A Unix stream connect has nothing "in progress": `EAGAIN` means the listener's backlog is full and the socket is
    // still unconnected (polling it would report it writable), so the connect itself is asked again until the deadline.
    loop {
        // SAFETY: address and length describe the initialized NUL-terminated Unix path.
        let result = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                address_len,
            )
        };
        if result == 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if !matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
        ) {
            return Err(error.into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(
                io::Error::new(io::ErrorKind::TimedOut, "worker connect deadline elapsed").into(),
            );
        }
        std::thread::sleep(remaining.min(BACKLOG_RETRY));
    }
    // SAFETY: fcntl uses a live descriptor and integer commands without pointers.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: as above; only the nonblocking status bit is cleared.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: ownership transfers exactly once from OwnedFd.
    Ok(unsafe { UnixStream::from_raw_fd(fd.into_raw_fd()) })
}

pub(super) fn has_trailing_byte(stream: &UnixStream) -> io::Result<bool> {
    let mut byte = 0_u8;
    // SAFETY: the live descriptor and one-byte output buffer are valid; MSG_PEEK does not consume.
    let count = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&mut byte as *mut u8).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    if count > 0 {
        return Ok(true);
    }
    if count == 0 {
        return Ok(false);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EAGAIN) || error.raw_os_error() == Some(libc::EWOULDBLOCK)
    {
        Ok(false)
    } else {
        Err(error)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{os::unix::net::UnixListener, path::PathBuf};

    use super::*;

    /// A listener that accepts nothing and whose backlog one connection already fills.
    pub(crate) fn full_listener(
        name: &str,
    ) -> (tempfile::TempDir, PathBuf, UnixListener, UnixStream) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        let listener = UnixListener::bind(&path).unwrap();
        // SAFETY: listen on a live listening descriptor only changes its backlog.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let queued = UnixStream::connect(&path).unwrap();
        (dir, path, listener, queued)
    }

    #[test]
    fn a_full_backlog_times_out_at_the_deadline_and_never_yields_an_unconnected_stream() {
        let (_dir, path, listener, _queued) = full_listener("full.sock");
        let started = Instant::now();
        let error = connect(&path, started + Duration::from_millis(60)).unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(started.elapsed() >= Duration::from_millis(60));
        // Once there is room the same call connects, to this listener.
        let _first = listener.accept().unwrap();
        let stream = connect(&path, Instant::now() + Duration::from_secs(1)).unwrap();
        assert!(stream.peer_addr().is_ok());
    }
}
