//! Bounded newline-delimited JSON frames for the privileged worker socket.
use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    time::Instant,
};

use serde::{Serialize, de::DeserializeOwned};

pub(super) const MAX_FRAME_BYTES: usize = 1024 * 1024;
pub(super) use super::syscall::connect;

fn read_all_until(stream: &UnixStream, mut output: &mut [u8], deadline: Instant) -> io::Result<()> {
    while !output.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "worker frame deadline elapsed",
            ));
        }
        stream.set_read_timeout(Some(remaining))?;
        match (&*stream).read(output) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete worker frame",
                ));
            }
            Ok(read) => output = &mut output[read..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "worker frame deadline elapsed",
                ));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn read_frame<T: DeserializeOwned>(
    stream: &UnixStream,
    deadline: Instant,
) -> anyhow::Result<T> {
    let mut bytes = Vec::with_capacity(4096);
    let mut byte = [0_u8; 1];
    loop {
        read_all_until(stream, &mut byte, deadline)?;
        if byte[0] == b'\n' {
            if super::syscall::has_trailing_byte(stream)? {
                return Err(super::PrivilegedWorkerError::Protocol {
                    detail: "multiple frames on one exchange".into(),
                }
                .into());
            }
            break;
        }
        anyhow::ensure!(
            bytes.len() < MAX_FRAME_BYTES,
            "privileged worker frame exceeds size limit"
        );
        bytes.push(byte[0]);
    }
    anyhow::ensure!(!bytes.is_empty(), "empty privileged worker frame");
    Ok(serde_json::from_slice(&bytes)?)
}

fn write_all_until(stream: &UnixStream, mut bytes: &[u8], deadline: Instant) -> io::Result<()> {
    while !bytes.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "worker frame deadline elapsed",
            ));
        }
        stream.set_write_timeout(Some(remaining))?;
        match (&*stream).write(bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "short worker frame write",
                ));
            }
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "worker frame deadline elapsed",
                ));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn write_frame<T: Serialize>(
    stream: &UnixStream,
    value: &T,
    deadline: Instant,
) -> anyhow::Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    anyhow::ensure!(
        bytes.len() <= MAX_FRAME_BYTES,
        "privileged worker frame exceeds size limit"
    );
    bytes.push(b'\n');
    write_all_until(stream, &bytes, deadline)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        os::unix::net::UnixStream,
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    #[test]
    fn a_slow_sender_cannot_extend_the_worker_frame_deadline() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let sender = thread::spawn(move || {
            for byte in br#"{"ok":true}"# {
                if client.write_all(&[*byte]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let _ = client.write_all(b"\n");
        });
        let result: anyhow::Result<serde_json::Value> =
            read_frame(&server, Instant::now() + Duration::from_millis(45));
        assert!(result.unwrap_err().to_string().contains("deadline"));
        sender.join().unwrap();
    }

    #[test]
    fn oversized_frames_and_already_queued_multiple_frames_are_refused() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let sender = thread::spawn(move || {
            client.write_all(&vec![b'x'; MAX_FRAME_BYTES + 1]).unwrap();
        });
        let result: anyhow::Result<serde_json::Value> =
            read_frame(&server, Instant::now() + Duration::from_secs(2));
        assert!(result.is_err());
        sender.join().unwrap();

        let (mut client, server) = UnixStream::pair().unwrap();
        client.write_all(b"{}\n{}\n").unwrap();
        let result: anyhow::Result<serde_json::Value> =
            read_frame(&server, Instant::now() + Duration::from_secs(1));
        assert!(result.unwrap_err().to_string().contains("multiple"));
    }

    #[test]
    fn a_missing_socket_fails_within_the_connect_deadline() {
        let path =
            std::env::temp_dir().join(format!("stutter-no-worker-{}.sock", std::process::id()));
        let started = Instant::now();
        assert!(connect(&path, started + Duration::from_millis(100)).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_silent_peer_fails_at_the_read_deadline_without_hanging() {
        let (_client, server) = UnixStream::pair().unwrap();
        let started = Instant::now();
        let result: anyhow::Result<serde_json::Value> =
            read_frame(&server, started + Duration::from_millis(80));
        assert!(result.unwrap_err().to_string().contains("deadline"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_peer_that_never_reads_the_response_fails_at_the_write_deadline() {
        let (_client, server) = UnixStream::pair().unwrap();
        let payload = "x".repeat(MAX_FRAME_BYTES / 2);
        let started = Instant::now();
        // The socket buffer is far smaller than the frames, so an unread peer blocks the writer.
        let outcome = (0..64)
            .try_for_each(|_| write_frame(&server, &payload, started + Duration::from_millis(150)));
        assert!(outcome.is_err(), "an unread peer must not absorb 32 MiB");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_peer_that_disconnects_mid_frame_is_an_error_not_a_partial_frame() {
        let (mut client, server) = UnixStream::pair().unwrap();
        client.write_all(br#"{"ok":tr"#).unwrap();
        drop(client);
        let result: anyhow::Result<serde_json::Value> =
            read_frame(&server, Instant::now() + Duration::from_secs(1));
        assert!(result.is_err());
    }
}
