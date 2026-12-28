//! Accepting a worker connection: an error that passes on its own does not stop the worker.
use std::os::unix::net::UnixStream;

const ACCEPT_BACKOFF: std::time::Duration = std::time::Duration::from_millis(100);

pub(super) fn accept_with_retry(
    mut accept: impl FnMut() -> std::io::Result<UnixStream>,
) -> std::io::Result<UnixStream> {
    loop {
        match accept() {
            Ok(stream) => return Ok(stream),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            // Out of descriptors or buffers: connections close and it passes. Exiting would drop the tokens held.
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)
                ) =>
            {
                log::warn!("privileged_worker_accept_deferred error={error}");
                std::thread::sleep(ACCEPT_BACKOFF);
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transient_accept_error_does_not_stop_the_worker() {
        let (_peer, accepted) = UnixStream::pair().unwrap();
        let mut calls = 0;
        accept_with_retry(|| {
            calls += 1;
            if calls == 1 {
                Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
            } else {
                Ok(accepted.try_clone().unwrap())
            }
        })
        .unwrap();
        assert_eq!(calls, 2);
    }

    #[test]
    fn running_out_of_descriptors_does_not_stop_the_worker_but_a_broken_socket_does() {
        let (_peer, accepted) = UnixStream::pair().unwrap();
        let mut calls = 0;
        accept_with_retry(|| {
            calls += 1;
            match calls {
                1 => Err(std::io::Error::from_raw_os_error(libc::EMFILE)),
                2 => Err(std::io::Error::from_raw_os_error(libc::ENFILE)),
                _ => Ok(accepted.try_clone().unwrap()),
            }
        })
        .unwrap();
        assert_eq!(calls, 3);
        let broken = accept_with_retry(|| Err(std::io::Error::from_raw_os_error(libc::EBADF)));
        assert_eq!(broken.unwrap_err().raw_os_error(), Some(libc::EBADF));
    }
}
