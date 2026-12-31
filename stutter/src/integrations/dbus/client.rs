use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::wire::{
    Message, MessageType, Reader, Value, WireError, Writer, message_length, method_call,
    parse_message,
};

const TIMEOUT: Duration = Duration::from_secs(2);
/// Most messages skipped (signals, unrelated replies) while waiting for one reply.
const MAX_SKIPPED: usize = 64;

/// Establish a bounded Unix connection; callers still authenticate the peer appropriate to
/// their own protocol before using the returned stream.
pub(crate) fn connect_stream(path: &Path) -> Result<UnixStream, DbusError> {
    connect_stream_until(path, Instant::now() + TIMEOUT)
}

/// As `connect_stream`, never past `deadline` (nor past the usual bound).
pub(crate) fn connect_stream_until(
    path: &Path,
    deadline: Instant,
) -> Result<UnixStream, DbusError> {
    let socket = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)?;
    let address = socket2::SockAddr::unix(path)?;
    socket.connect_timeout(&address, remaining(deadline.min(Instant::now() + TIMEOUT))?)?;
    Ok(UnixStream::from(socket))
}

fn remaining(deadline: Instant) -> Result<Duration, DbusError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or(DbusError::TimedOut)
}

fn read_exact_until(
    stream: &mut UnixStream,
    mut bytes: &mut [u8],
    deadline: Instant,
) -> Result<(), DbusError> {
    while !bytes.is_empty() {
        stream.set_read_timeout(Some(remaining(deadline)?))?;
        match stream.read(bytes) {
            Ok(0) => {
                return Err(DbusError::Io(std::io::Error::from(
                    std::io::ErrorKind::UnexpectedEof,
                )));
            }
            Ok(count) => bytes = &mut bytes[count..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
        remaining(deadline)?;
    }
    Ok(())
}

fn write_all_until(
    stream: &mut UnixStream,
    mut bytes: &[u8],
    deadline: Instant,
) -> Result<(), DbusError> {
    while !bytes.is_empty() {
        stream.set_write_timeout(Some(remaining(deadline)?))?;
        match stream.write(bytes) {
            Ok(0) => {
                return Err(DbusError::Io(std::io::Error::from(
                    std::io::ErrorKind::WriteZero,
                )));
            }
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
        remaining(deadline)?;
    }
    Ok(())
}

/// Writes `frame`, asking `permit` immediately before every attempt until the socket takes its first byte: a socket
/// that is not yet writable must not carry a request out after the caller's window closed (Audit 51, A50-01). Until
/// then a refusal or a timeout has sent nothing; afterwards the request may have arrived.
fn write_permitted(
    stream: &mut UnixStream,
    frame: &[u8],
    deadline: Instant,
    permit: &mut dyn FnMut() -> bool,
) -> Result<(), DbusError> {
    stream.set_nonblocking(true)?;
    let first = loop {
        if !permit() || remaining(deadline).is_err() {
            break Err(DbusError::NotSent);
        }
        match stream.write(frame) {
            Ok(0) => break Err(DbusError::NotSent),
            Ok(count) => break Ok(count),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => break Err(error.into()),
        }
    };
    stream.set_nonblocking(false)?;
    write_all_until(stream, &frame[first?..], deadline)
}

#[derive(Debug)]
pub enum DbusError {
    /// The caller's permit refused, or the socket never took a byte: nothing was sent.
    NotSent,
    Io(std::io::Error),
    Wire(WireError),
    /// The server did not accept EXTERNAL authentication.
    AuthRejected(String),
    /// The bus answered with a D-Bus error.
    Remote(String),
    /// The reply had an unexpected shape.
    UnexpectedReply,
    TimedOut,
    NoBusAddress,
}

impl From<std::io::Error> for DbusError {
    fn from(error: std::io::Error) -> Self {
        if matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ) {
            Self::TimedOut
        } else {
            Self::Io(error)
        }
    }
}

impl From<WireError> for DbusError {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusKind {
    System,
    Session,
}

pub fn system_bus_path() -> PathBuf {
    PathBuf::from("/run/dbus/system_bus_socket")
}

/// The session bus socket from `DBUS_SESSION_BUS_ADDRESS` (`unix:path=...`). A service unit has no such variable, so
/// without one it is the user manager's socket, `/run/user/<uid>/bus`.
pub fn session_bus_path() -> Option<PathBuf> {
    session_bus_from(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().as_deref(),
        Path::new("/run/user"),
        crate::syscall::geteuid(),
    )
}

fn session_bus_from(address: Option<&str>, runtime_root: &Path, uid: u32) -> Option<PathBuf> {
    let Some(address) = address else {
        let socket = runtime_root.join(uid.to_string()).join("bus");
        return socket.exists().then_some(socket);
    };
    address
        .split(',')
        .next()?
        .strip_prefix("unix:path=")
        .map(PathBuf::from)
}

pub struct DbusClient {
    stream: UnixStream,
    next_serial: u32,
    pub unique_name: String,
    /// One absolute deadline over every later operation of this client, when its caller bounds the whole exchange.
    overall: Option<Instant>,
}

impl DbusClient {
    pub fn connect(kind: BusKind) -> Result<Self, DbusError> {
        let path = match kind {
            BusKind::System => system_bus_path(),
            BusKind::Session => session_bus_path().ok_or(DbusError::NoBusAddress)?,
        };
        Self::connect_path(&path, crate::syscall::geteuid())
    }

    /// Connects to the bus socket at `path`, authenticates as `uid`, and says hello.
    pub fn connect_path(path: &Path, uid: u32) -> Result<Self, DbusError> {
        let stream = connect_stream(path)?;
        Self::handshake(stream, uid, None)
    }

    pub fn from_stream(stream: UnixStream, uid: u32) -> Result<Self, DbusError> {
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        Self::handshake(stream, uid, None)
    }

    /// As `from_stream`, with the handshake and every later call of the client bounded by one absolute `deadline`: a slow or
    /// silent peer ends the exchange there, not after each operation's own timeout (Audit 36 section 5.2).
    pub(crate) fn from_stream_until(
        stream: UnixStream,
        uid: u32,
        deadline: Instant,
    ) -> Result<Self, DbusError> {
        let bound = remaining(deadline.min(Instant::now() + TIMEOUT))?;
        stream.set_read_timeout(Some(bound))?;
        stream.set_write_timeout(Some(bound))?;
        Self::handshake(stream, uid, Some(deadline))
    }

    /// Bound every later call of this client by `deadline`, as a client opened with `from_stream_until` is.
    #[cfg(test)]
    pub(crate) fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.overall = deadline;
    }

    /// The deadline of one operation starting now: its own bound, or the client's overall deadline if that is sooner.
    fn operation_deadline(&self) -> Instant {
        let own = Instant::now() + TIMEOUT;
        self.overall.map_or(own, |overall| overall.min(own))
    }

    fn handshake(
        mut stream: UnixStream,
        uid: u32,
        overall: Option<Instant>,
    ) -> Result<Self, DbusError> {
        let hex: String = uid
            .to_string()
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let own = Instant::now() + TIMEOUT;
        let deadline = overall.map_or(own, |overall| overall.min(own));
        write_all_until(
            &mut stream,
            format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes(),
            deadline,
        )?;
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        while !line.ends_with(b"\r\n") {
            if line.len() > 512 {
                return Err(DbusError::AuthRejected("overlong reply".into()));
            }
            read_exact_until(&mut stream, &mut byte, deadline)?;
            line.push(byte[0]);
        }
        let reply = String::from_utf8_lossy(&line).trim().to_owned();
        if !reply.starts_with("OK ") && reply != "OK" {
            return Err(DbusError::AuthRejected(reply));
        }
        write_all_until(&mut stream, b"BEGIN\r\n", deadline)?;
        let mut client = Self {
            stream,
            next_serial: 1,
            unique_name: String::new(),
            overall,
        };
        let reply = client.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        )?;
        let Some(Value::Str(name)) = reply.first() else {
            return Err(DbusError::UnexpectedReply);
        };
        client.unique_name = name.clone();
        Ok(client)
    }

    fn read_message(&mut self, deadline: Instant) -> Result<Message, DbusError> {
        let mut fixed = [0u8; 16];
        read_exact_until(&mut self.stream, &mut fixed, deadline)?;
        let total = message_length(&fixed)?;
        let mut bytes = fixed.to_vec();
        bytes.resize(total, 0);
        read_exact_until(&mut self.stream, &mut bytes[16..], deadline)?;
        Ok(parse_message(&bytes)?)
    }

    /// Calls a method and returns the body values of the reply, or the remote error.
    pub fn call(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> Result<Vec<Value>, DbusError> {
        self.call_with_sender(destination, path, interface, member, signature, body, None)
    }

    /// Require the bus-provided sender on the matching reply. This is meaningful only after
    /// authenticating the bus itself; a sender header alone does not establish trust.
    #[expect(
        clippy::too_many_arguments,
        reason = "D-Bus method and expected reply identity"
    )]
    pub(crate) fn call_with_sender(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
        expected_sender: Option<&str>,
    ) -> Result<Vec<Value>, DbusError> {
        let target = (destination, path, interface, member);
        self.call_gated(target, (signature, body), expected_sender, &mut || true)
    }

    /// As `call_with_sender`, sending only while `permit` holds.
    pub(crate) fn call_gated(
        &mut self,
        (destination, path, interface, member): (&str, &str, &str, &str),
        (signature, body): (&str, &[u8]),
        expected_sender: Option<&str>,
        permit: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<Value>, DbusError> {
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        let deadline = self.operation_deadline();
        let frame = method_call(
            serial,
            destination,
            path,
            interface,
            member,
            signature,
            body,
        );
        write_permitted(&mut self.stream, &frame, deadline, permit)?;
        for _ in 0..MAX_SKIPPED {
            if Instant::now() > deadline {
                return Err(DbusError::TimedOut);
            }
            let message = self.read_message(deadline)?;
            if message.reply_serial != Some(serial) {
                continue; // a signal or someone else's reply
            }
            if expected_sender.is_some_and(|sender| message.sender.as_deref() != Some(sender)) {
                return Err(DbusError::UnexpectedReply);
            }
            return match message.kind {
                MessageType::MethodReturn => {
                    let mut reader = Reader::new(&message.body);
                    let mut values = Vec::new();
                    let mut rest = message.signature.as_str();
                    while !rest.is_empty() {
                        let one = complete_type(rest)?;
                        values.push(reader.value(one)?);
                        rest = &rest[one.len()..];
                    }
                    Ok(values)
                }
                MessageType::Error => {
                    Err(DbusError::Remote(message.error_name.unwrap_or_default()))
                }
                _ => Err(DbusError::UnexpectedReply),
            };
        }
        Err(DbusError::TimedOut)
    }

    /// `org.freedesktop.DBus.GetNameOwner`: the unique name that owns `name`, `None` if nobody does.
    pub fn name_owner(&mut self, name: &str) -> Result<Option<String>, DbusError> {
        let mut body = Writer::default();
        body.string(name);
        match self.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetNameOwner",
            "s",
            &body.buf,
        ) {
            Ok(values) => match values.first() {
                Some(Value::Str(owner)) => Ok(Some(owner.clone())),
                _ => Err(DbusError::UnexpectedReply),
            },
            Err(DbusError::Remote(error))
                if error == "org.freedesktop.DBus.Error.NameHasNoOwner" =>
            {
                Ok(None)
            }
            Err(other) => Err(other),
        }
    }

    /// `org.freedesktop.DBus.Properties.Get`: the value inside the returned variant.
    pub fn get_property(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        property: &str,
    ) -> Result<Value, DbusError> {
        let mut body = Writer::default();
        body.string(interface);
        body.string(property);
        let values = self.call(
            destination,
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            "ss",
            &body.buf,
        )?;
        match values.into_iter().next() {
            Some(Value::Variant(inner)) => Ok(*inner),
            _ => Err(DbusError::UnexpectedReply),
        }
    }
}

/// The first complete type of a reply signature (multi-value bodies).
fn complete_type(signature: &str) -> Result<&str, WireError> {
    let bytes = signature.as_bytes();
    let first = *bytes.first().ok_or(WireError::BadSignature)?;
    let length = match first {
        b'a' => 1 + complete_type(&signature[1..])?.len(),
        b'(' | b'{' => {
            let close = if first == b'(' { b')' } else { b'}' };
            let mut at = 1;
            while bytes.get(at) != Some(&close) {
                at += complete_type(signature.get(at..).ok_or(WireError::BadSignature)?)?.len();
            }
            at + 1
        }
        _ => 1,
    };
    signature.get(..length).ok_or(WireError::BadSignature)
}

#[cfg(test)]
mod deadline_tests {

    #[test]
    fn a_unit_without_a_session_address_uses_the_users_bus_socket() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(super::session_bus_from(None, root.path(), 7), None);
        std::fs::create_dir_all(root.path().join("7")).unwrap();
        let socket = root.path().join("7/bus");
        std::fs::write(&socket, "").unwrap();
        assert_eq!(super::session_bus_from(None, root.path(), 7), Some(socket));
        // An address that is set is taken as given, never replaced by the fallback.
        assert_eq!(
            super::session_bus_from(Some("tcp:host=x"), root.path(), 7),
            None
        );
    }
    use super::*;

    #[test]
    fn checked_reply_rejects_an_unexpected_sender() {
        use crate::integrations::dbus::fake::{Reply, serve};
        let (client_end, server_end) = UnixStream::pair().unwrap();
        serve(server_end, |_| {
            let mut body = Writer::default();
            body.string("value");
            Reply::BodyFrom("s".into(), body.buf, ":1.666")
        });
        let mut client = DbusClient::from_stream(client_end, 1000).unwrap();
        assert!(matches!(
            client.call_with_sender(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetNameOwner",
                "s",
                &[],
                Some("org.freedesktop.DBus")
            ),
            Err(DbusError::UnexpectedReply)
        ));
    }

    #[test]
    fn timed_unix_connection_completes_the_existing_dbus_handshake() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bus");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            crate::integrations::dbus::fake::serve(stream, |_| {
                crate::integrations::dbus::fake::Reply::Error("org.test.NotImplemented")
            });
        });
        let client = DbusClient::connect_path(&path, crate::syscall::geteuid()).unwrap();
        assert_eq!(client.unique_name, ":1.99");
        server.join().unwrap();
    }

    #[test]
    fn slow_incremental_sender_cannot_extend_total_read_deadline() {
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        let sender = std::thread::spawn(move || {
            for _ in 0..10 {
                if writer.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let start = Instant::now();
        let mut data = [0u8; 10];
        assert!(matches!(
            read_exact_until(&mut reader, &mut data, start + Duration::from_millis(65)),
            Err(DbusError::TimedOut)
        ));
        assert!(start.elapsed() < Duration::from_secs(1));
        drop(reader);
        sender.join().unwrap();
    }

    #[test]
    fn blocked_writer_cannot_extend_total_write_deadline() {
        let (mut writer, _reader) = UnixStream::pair().unwrap();
        let start = Instant::now();
        let data = vec![0u8; 4 * 1024 * 1024];
        assert!(matches!(
            write_all_until(&mut writer, &data, start + Duration::from_millis(65)),
            Err(DbusError::TimedOut)
        ));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    fn drain(reader: &mut UnixStream) -> Vec<u8> {
        reader.set_nonblocking(true).unwrap();
        let (mut all, mut chunk) = (Vec::new(), [0_u8; 65536]);
        while let Ok(count) = reader.read(&mut chunk) {
            if count == 0 {
                break;
            }
            all.extend_from_slice(&chunk[..count]);
        }
        all
    }

    #[test]
    fn a_socket_that_is_not_writable_in_time_carries_nothing_out_later() {
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        let filler = [0_u8; 65536];
        while writer.write(&filler).is_ok_and(|count| count > 0) {}
        writer.set_nonblocking(false).unwrap();
        // The window closes while the request waits for room, and only then does the peer read.
        let closes = Instant::now() + Duration::from_millis(30);
        let outcome = write_permitted(
            &mut writer,
            b"start-request",
            Instant::now() + Duration::from_secs(2),
            &mut || Instant::now() < closes,
        );
        assert!(matches!(outcome, Err(DbusError::NotSent)));
        assert!(drain(&mut reader).iter().all(|byte| *byte == 0));
    }

    #[test]
    fn a_request_is_refused_whole_or_is_uncertain_once_any_of_it_left() {
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        let deadline = || Instant::now() + Duration::from_millis(100);
        let refused = write_permitted(&mut writer, b"request", deadline(), &mut || false);
        assert!(matches!(refused, Err(DbusError::NotSent)));
        assert!(drain(&mut reader).is_empty());
        // More than the socket holds: part of it leaves and the rest never does, which is not "nothing sent".
        let large = vec![1_u8; 4 * 1024 * 1024];
        let partial = write_permitted(&mut writer, &large, deadline(), &mut || true);
        assert!(matches!(partial, Err(DbusError::TimedOut)));
        assert!(!drain(&mut reader).is_empty());
    }
}
