//! The transport half of a route-input sink. A device that injects keys must live inside the isolated seat's own
//! session (a virtual keyboard registered on the user's machine is picked up by the running compositor and delivers
//! to whatever window is focused), so this build never opens one. What it can do, and does, is carry the encoded input
//! events to a helper that runs inside that session: it connects only to a Unix socket whose path, owner and mode are
//! right and whose kernel-recorded peer is the expected user, names the display the helper's device is bound to
//! (`BoundSink`, so `IsolatedSink` refuses it unless that is the attested seat), writes whole events with a bounded
//! timeout, and reports a failed write rather than dropping it (the route then fails instead of passing as clean). Each
//! acknowledgement names the transition it is for. It proves the peer speaks the protocol and read that transition, not
//! that anything was injected: any process can compute it. That the peer injects rests on it being the very helper
//! program `require_helper` checks. A delivery that cannot be proven ends the connection: nothing more is
//! sent over a stream whose two sides may disagree, and the helper releases what it holds when the stream ends.

use std::{
    fs::File,
    io::Write,
    os::unix::{
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
    path::Path,
    time::Duration,
};

use super::{EVENT_BYTES, EventSink, isolated_seat::BoundSink};

/// A write that takes longer than this is a failed delivery, and so is an acknowledgement that does not come in time.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// The first byte of what the helper sends back for each key transition it injected. A write is delivered only when every
/// transition in it was acknowledged: a helper that stayed silent or went away is a failed delivery.
const ACK: u8 = 0x06;

/// An acknowledgement: `ACK`, the number of the transition on this connection (counting from one), then a digest of that
/// very transition, the key and the state the helper injected. A bare sequence only said that something was injected; the
/// digest says what, so a helper that injected another key or state, or answered for a transition it did not make, does not
/// match the transition the sender sent.
pub const ACK_BYTES: usize = 13;

const DIGEST_BYTES: usize = 8;

/// The digest of the connection's `sequence`th transition: which key, pressed or released.
fn transition_digest(sequence: u32, key: super::Key, down: bool) -> [u8; DIGEST_BYTES] {
    let mut bytes = b"stutter-seat-ack-v2".to_vec();
    bytes.extend_from_slice(&sequence.to_le_bytes());
    bytes.extend_from_slice(&key.code().to_le_bytes());
    bytes.push(u8::from(down));
    let hex = stutter_core::hash::sha256_hex(&bytes);
    let mut out = [0u8; DIGEST_BYTES];
    for (at, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * at..2 * at + 2], 16).unwrap_or(0);
    }
    out
}

/// The acknowledgement of the connection's `sequence`th transition, which was `key` pressed (`down`) or released.
pub fn ack(sequence: u32, key: super::Key, down: bool) -> [u8; ACK_BYTES] {
    let mut out = [0u8; ACK_BYTES];
    out[0] = ACK;
    out[1..5].copy_from_slice(&sequence.to_le_bytes());
    out[5..].copy_from_slice(&transition_digest(sequence, key, down));
    out
}

/// The acknowledgement a helper owes for the transition in `record` (one key event and its report), for fixtures.
#[cfg(test)]
pub fn ack_of(sequence: u32, record: &[u8]) -> [u8; ACK_BYTES] {
    let (key, down) = decode(record).unwrap()[0];
    ack(sequence, key, down)
}

/// The running digest over every transition acknowledged on a connection, in order: each is chained to everything before
/// it, so a substituted, dropped, repeated or reordered transition changes the end of it.
pub fn chain(previous: &str, sequence: u32, key: super::Key, down: bool) -> String {
    let mut bytes = previous.as_bytes().to_vec();
    bytes.extend_from_slice(&sequence.to_le_bytes());
    bytes.extend_from_slice(&key.code().to_le_bytes());
    bytes.push(u8::from(down));
    stutter_core::hash::sha256_hex(&bytes)
}

struct HelperIdentity {
    pid: u32,
    start_ticks: u64,
    executable: (u64, u64),
    digest: String,
}

impl HelperIdentity {
    fn check(&self) -> Result<(), &'static str> {
        let current = std::fs::metadata(format!("/proc/{}/exe", self.pid))
            .map_err(|_| "LongInputHelperChanged")?;
        if (current.dev(), current.ino()) != self.executable
            || crate::process_tree::process_starttime_at(Path::new("/proc"), self.pid)
                != Some(self.start_ticks)
        {
            return Err("LongInputHelperChanged");
        }
        Ok(())
    }
}

/// Events carried to the helper in the isolated session.
pub struct SeatSocketSink {
    stream: UnixStream,
    display: String,
    /// Transitions sent on this connection.
    sent: u32,
    /// A delivery could not be proven: the connection is over.
    terminated: bool,
    /// The helper at the other end, once verified: its pid, start time and executable digest.
    helper: Option<HelperIdentity>,
    connected: std::time::Instant,
    acknowledged_at_ms: Vec<u64>,
    /// The chain over every transition acknowledged so far.
    transcript: String,
}

impl SeatSocketSink {
    /// Connect to the helper's socket, refusing one that is not the expected user's private socket.
    pub fn connect(path: &Path, expected_uid: u32, display: &str) -> Result<Self, &'static str> {
        if display.is_empty() {
            return Err("SinkDisplayUnnamed");
        }
        // The path itself: a socket (not a link to one) owned by the expected user, writable by no one else.
        let meta = std::fs::symlink_metadata(path).map_err(|_| "SinkSocketMissing")?;
        if !meta.file_type().is_socket() {
            return Err("SinkSocketNotASocket");
        }
        if meta.uid() != expected_uid || meta.mode() & 0o022 != 0 {
            return Err("SinkSocketNotPrivate");
        }
        let deadline = std::time::Instant::now() + WRITE_TIMEOUT;
        let stream = crate::daemon::privilege::connect_before(path, deadline)
            .map_err(|_| "SinkSocketRefused")?;
        // The kernel's record of who is at the other end must be the expected user, whatever the path says.
        let (_, peer_uid, _) =
            crate::syscall::unix_peer_credentials(&stream).map_err(|_| "SinkPeerUnknown")?;
        if peer_uid != expected_uid {
            return Err("SinkPeerNotTheExpectedUser");
        }
        stream
            .set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(|_| "SinkSocketRefused")?;
        stream
            .set_read_timeout(Some(WRITE_TIMEOUT))
            .map_err(|_| "SinkSocketRefused")?;
        Ok(Self {
            stream,
            display: display.to_owned(),
            sent: 0,
            terminated: false,
            helper: None,
            connected: std::time::Instant::now(),
            acknowledged_at_ms: Vec::new(),
            transcript: String::new(),
        })
    }
}

impl EventSink for SeatSocketSink {
    /// The verified helper must still be the process it was: a replaced one received an unknown share of the route.
    fn receipt(
        &self,
    ) -> Result<Option<crate::autotune::research::long_receipt::InputReceipt>, &'static str> {
        if self.terminated {
            return Err("SinkTransactionTerminated");
        }
        let Some(helper) = &self.helper else {
            return Ok(None);
        };
        helper.check()?;
        Ok(Some(
            crate::autotune::research::long_receipt::InputReceipt {
                helper_pid: helper.pid,
                helper_start_ticks: helper.start_ticks,
                helper_sha256: helper.digest.clone(),
                destination_sha256: None,
                display: self.display.clone(),
                acknowledged: self.sent,
                acknowledged_at_ms: self.acknowledged_at_ms.clone(),
                transcript_sha256: self.transcript.clone(),
                script: Vec::new(),
                script_sha256: String::new(),
                phase_acknowledged: Vec::new(),
            },
        ))
    }

    fn write(&mut self, events: &[u8]) -> Result<(), &'static str> {
        // Whole `struct input_event` records only: a torn event is worse than none.
        if events.is_empty() || !events.len().is_multiple_of(EVENT_BYTES) {
            return Err("SinkEventsNotWhole");
        }
        if self.terminated {
            return Err("SinkTransactionTerminated");
        }
        let delivered = self.deliver(events);
        if delivered.is_err() {
            self.terminated = true;
            // The helper sees the end of the stream and releases every key it holds.
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
        delivered
    }
}

impl SeatSocketSink {
    fn deliver(&mut self, events: &[u8]) -> Result<(), &'static str> {
        if let Some(helper) = &self.helper {
            helper.check()?;
        }
        let transitions = decode(events)?;
        let remaining =
            super::super::long_receipt::MAX_ACK_TIMES.saturating_sub(self.acknowledged_at_ms.len());
        if transitions.len() > remaining {
            return Err("LongInputAckLimitExceeded");
        }
        self.stream
            .write_all(events)
            .and_then(|()| self.stream.flush())
            .map_err(|_| "SinkWriteFailed")?;
        // One acknowledgement per key transition (a key event and its report): the helper says it injected each.
        // One deadline covers them all, so a slow helper cannot hold the route for a timeout per transition.
        let deadline = std::time::Instant::now() + WRITE_TIMEOUT;
        for (key, down) in transitions {
            self.sent = self.sent.checked_add(1).ok_or("SinkWriteFailed")?;
            let mut answer = [0u8; ACK_BYTES];
            let remaining = deadline
                .checked_duration_since(std::time::Instant::now())
                .filter(|remaining| !remaining.is_zero())
                .ok_or("SinkDeliveryUnacknowledged")?;
            self.stream
                .set_read_timeout(Some(remaining))
                .map_err(|_| "SinkDeliveryUnacknowledged")?;
            std::io::Read::read_exact(&mut self.stream, &mut answer)
                .map_err(|_| "SinkDeliveryUnacknowledged")?;
            // The helper must answer for exactly the transition sent, under its number: another key, another state or a
            // stale number is not an acknowledgement of this one.
            if answer != ack(self.sent, key, down) {
                return Err("SinkDeliveryUnacknowledged");
            }
            self.transcript = chain(&self.transcript, self.sent, key, down);
            let elapsed = self.connected.elapsed().as_millis();
            self.acknowledged_at_ms
                .push(u64::try_from(elapsed).unwrap_or(u64::MAX));
        }
        Ok(())
    }
}

impl SeatSocketSink {
    /// The verified helper's pid.
    pub fn helper_pid(&self) -> Option<u32> {
        self.helper.as_ref().map(|helper| helper.pid)
    }

    /// The digest of the helper program the peer is running, as read when it was verified.
    pub fn helper_digest(&self) -> Option<&str> {
        self.helper.as_ref().map(|helper| helper.digest.as_str())
    }

    /// The process at the other end must be running `helper`, the very file: a private regular file of the user or root
    /// that nobody else can write, and the same inode the peer executes. The same user is not the same program.
    pub fn require_helper(&mut self, helper: &Path, expected_uid: u32) -> Result<(), &'static str> {
        let named = trusted_helper(helper, expected_uid)?;
        let (credential_pid, _, _) =
            crate::syscall::unix_peer_credentials(&self.stream).map_err(|_| "SinkPeerUnknown")?;
        // Prefer the pidfd the kernel attaches to the connection: it stays that one process, so a pid read
        // from it cannot be a recycled number. A kernel without the option keeps the credential pid.
        let pid = match crate::syscall::unix_peer_pidfd(&self.stream) {
            Ok(pidfd) => crate::syscall::pidfd_pid(&pidfd).ok_or("SinkPeerUnknown")?,
            Err(_) => credential_pid,
        };
        if pid != credential_pid {
            return Err("SinkPeerUnknown");
        }
        let exe = format!("/proc/{pid}/exe");
        let executable = File::open(&exe).map_err(|_| "SinkPeerUnknown")?;
        let running = executable.metadata().map_err(|_| "SinkPeerUnknown")?;
        if (running.dev(), running.ino()) != (named.dev(), named.ino()) {
            return Err("SinkPeerIsNotTheHelper");
        }
        let start_ticks = crate::process_tree::process_starttime_at(Path::new("/proc"), pid)
            .ok_or("SinkPeerUnknown")?;
        let digest = hash_executable(&executable)?;
        let helper = HelperIdentity {
            pid,
            start_ticks,
            executable: (running.dev(), running.ino()),
            digest,
        };
        helper.check()?;
        self.helper = Some(helper);
        Ok(())
    }
}

pub(crate) fn helper_path_sha256(path: &Path) -> Result<String, &'static str> {
    let executable = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "SinkHelperUnknown")?;
    hash_executable(&executable)
}

fn hash_executable(executable: &File) -> Result<String, &'static str> {
    use std::fs::Metadata;

    fn identity(meta: &Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
        (
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        )
    }

    let before = executable.metadata().map_err(|_| "SinkHelperUnknown")?;
    if !before.is_file() {
        return Err("SinkHelperNotTrusted");
    }
    let read = || {
        let hash =
            stutter_core::hash::sha256_reader_hex(executable).map_err(|_| "SinkHelperUnknown")?;
        let after = executable.metadata().map_err(|_| "SinkHelperUnknown")?;
        if identity(&before) != identity(&after) {
            return Err("LongInputHelperChanged");
        }
        Ok(hash)
    };
    #[cfg(test)]
    {
        // Socket fixtures share the same large test executable.
        use std::{collections::BTreeMap, sync::Mutex};
        type Identity = (u64, u64, u64, i64, i64, i64, i64);
        static HASHES: Mutex<BTreeMap<Identity, String>> = Mutex::new(BTreeMap::new());
        let mut hashes = HASHES.lock().unwrap();
        let key = identity(&before);
        if let Some(hash) = hashes.get(&key) {
            return Ok(hash.clone());
        }
        let hash = read()?;
        hashes.insert(key, hash.clone());
        Ok(hash)
    }
    #[cfg(not(test))]
    read()
}

/// The helper executable's metadata, if it is a regular file of the user or root that nobody else can write.
pub fn trusted_helper(helper: &Path, expected_uid: u32) -> Result<std::fs::Metadata, &'static str> {
    let named = std::fs::symlink_metadata(helper).map_err(|_| "SinkHelperUnknown")?;
    if !named.is_file()
        || (named.uid() != expected_uid && named.uid() != 0)
        || named.mode() & 0o022 != 0
    {
        return Err("SinkHelperNotTrusted");
    }
    Ok(named)
}

impl BoundSink for SeatSocketSink {
    fn bound_display(&self) -> &str {
        &self.display
    }
}

/// The helper's side of the stream, so the transport and its receiver cannot drift apart: whole `struct input_event`
/// records only, each a key press or release of a key a route may use, each followed by its synchronization report.
/// Anything else (another event type, another key, a torn record, a value that is not a press or release) is refused,
/// so a helper that decodes with this can inject nothing a route could not have sent.
pub fn decode(bytes: &[u8]) -> Result<Vec<(super::Key, bool)>, &'static str> {
    use super::Key;
    if !bytes.len().is_multiple_of(2 * EVENT_BYTES) {
        return Err("SinkStreamTorn");
    }
    let field = |record: &[u8]| {
        (
            u16::from_le_bytes([record[16], record[17]]),
            u16::from_le_bytes([record[18], record[19]]),
            i32::from_le_bytes([record[20], record[21], record[22], record[23]]),
        )
    };
    bytes
        .chunks_exact(2 * EVENT_BYTES)
        .map(|pair| {
            let (key_event, sync) = pair.split_at(EVENT_BYTES);
            let (kind, code, value) = field(key_event);
            let key = Key::ALL.iter().copied().find(|key| key.code() == code);
            let (sync_kind, sync_code, sync_value) = field(sync);
            match (kind, key, value, (sync_kind, sync_code, sync_value)) {
                (1, Some(key), 0 | 1, (0, 0, 0)) => Ok((key, value == 1)),
                _ => Err("SinkEventRefused"),
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "seat_socket_sink_tests.rs"]
mod tests;
