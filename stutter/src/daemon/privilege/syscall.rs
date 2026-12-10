//! Small syscall wrapper for bounded privileged worker socket transport.
use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::Path,
    time::Instant,
};

pub(super) fn connect(path: &Path, deadline: Instant) -> anyhow::Result<UnixStream> {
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
    // SAFETY: address and length describe the initialized NUL-terminated Unix path.
    let result = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            address_len,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        if !matches!(
            error.raw_os_error(),
            Some(libc::EINPROGRESS) | Some(libc::EALREADY) | Some(libc::EAGAIN)
        ) {
            return Err(error.into());
        }
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "worker connect deadline elapsed",
                )
                .into());
            }
            let timeout_ms = remaining
                .as_millis()
                .saturating_add(1)
                .min(i32::MAX as u128) as i32;
            let mut descriptor = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: descriptor points to one initialized pollfd for the call.
            let ready = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            if ready == 0 {
                continue;
            }
            let mut socket_error: libc::c_int = 0;
            let mut length = std::mem::size_of_val(&socket_error) as libc::socklen_t;
            // SAFETY: output pointers are writable values with the supplied size.
            let result = unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    (&mut socket_error as *mut libc::c_int).cast(),
                    &mut length,
                )
            };
            if result < 0 {
                return Err(io::Error::last_os_error().into());
            }
            if socket_error != 0 {
                return Err(io::Error::from_raw_os_error(socket_error).into());
            }
            break;
        }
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
