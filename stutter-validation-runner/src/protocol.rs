//! Length-prefixed JSON framing: a 4-byte big-endian length, then that many bytes of JSON.
//! Frames are size-bounded so a hostile peer cannot make the root service allocate freely.
use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    time::Instant,
};

use serde::{Serialize, de::DeserializeOwned};

/// Largest accepted frame (requests are tiny; 64 KiB is generous).
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let body = serde_json::to_vec(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if body.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    writer.write_all(&(body.len() as u32).to_be_bytes())?;
    writer.write_all(&body)?;
    writer.flush()
}

pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> io::Result<T> {
    let mut length = [0_u8; 4];
    reader.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {length} outside 1..={MAX_FRAME_BYTES}"),
        ));
    }
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn read_exact_deadline(
    stream: &mut UnixStream,
    mut bytes: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "frame read deadline elapsed",
            ));
        }
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(bytes) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short frame")),
            Ok(count) => bytes = &mut bytes[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "frame read deadline elapsed",
                ));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub fn read_frame_deadline<T: DeserializeOwned>(
    stream: &mut UnixStream,
    deadline: Instant,
) -> io::Result<T> {
    let mut length_bytes = [0_u8; 4];
    read_exact_deadline(stream, &mut length_bytes, deadline)?;
    let length = u32::from_be_bytes(length_bytes) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {length} outside 1..={MAX_FRAME_BYTES}"),
        ));
    }
    let mut body = vec![0_u8; length];
    read_exact_deadline(stream, &mut body, deadline)?;
    serde_json::from_slice(&body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn write_all_deadline(
    stream: &mut UnixStream,
    mut bytes: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "frame write deadline elapsed",
            ));
        }
        stream.set_write_timeout(Some(remaining))?;
        match stream.write(bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "short frame write",
                ));
            }
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "frame write deadline elapsed",
                ));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub fn write_frame_deadline<T: Serialize>(
    stream: &mut UnixStream,
    value: &T,
    deadline: Instant,
) -> io::Result<()> {
    let body = serde_json::to_vec(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if body.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    write_all_deadline(stream, &(body.len() as u32).to_be_bytes(), deadline)?;
    write_all_deadline(stream, &body, deadline)
}

#[cfg(test)]
mod deadline_tests {
    use std::{
        io::{Read, Write},
        net::Shutdown,
        os::unix::net::UnixStream,
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    #[test]
    fn a_peer_trickling_frame_cannot_extend_the_absolute_read_deadline() {
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        let sender = thread::spawn(move || {
            writer.write_all(&2_u32.to_be_bytes()).unwrap();
            writer.write_all(b"{").unwrap();
            thread::sleep(Duration::from_millis(120));
            let _ = writer.write_all(b"}");
        });
        let result: io::Result<serde_json::Value> =
            read_frame_deadline(&mut reader, Instant::now() + Duration::from_millis(60));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        sender.join().unwrap();
    }

    #[test]
    fn an_expired_write_deadline_fails_before_emitting_a_frame() {
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        let result = write_frame_deadline(
            &mut writer,
            &serde_json::json!({"bounded": true}),
            Instant::now() - Duration::from_millis(1),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        writer.shutdown(Shutdown::Write).unwrap();
        let mut byte = [0_u8; 1];
        assert_eq!(reader.read(&mut byte).unwrap(), 0);
    }

    #[test]
    fn a_peer_reading_slowly_cannot_extend_the_absolute_write_deadline() {
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        // Fill the socket so the frame has to wait for the reader.
        writer.set_nonblocking(true).unwrap();
        while writer.write(&[0_u8; 4096]).is_ok() {}
        while writer.write(&[0_u8; 1]).is_ok() {}
        writer.set_nonblocking(false).unwrap();
        let trickle = thread::spawn(move || {
            let mut byte = [0_u8; 1];
            for _ in 0..40 {
                thread::sleep(Duration::from_millis(10));
                let _ = reader.read(&mut byte);
            }
            reader
        });
        let started = Instant::now();
        let large = serde_json::json!("x".repeat(MAX_FRAME_BYTES - 8));
        let result = write_frame_deadline(&mut writer, &large, started + Duration::from_millis(80));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(350));
        drop(trickle.join().unwrap());
    }
}
