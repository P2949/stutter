//! Root-owned runner state: reboot budget, cancellation and the resume flag. Corrupt state is
//! reported as such and stops privileged actions that could reboot; it is never "repaired".
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::model::SCHEMA_VERSION;

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunnerState {
    pub schema_version: u32,
    pub campaign_id: String,
    pub reboots_used: u32,
    pub cancelled: bool,
    /// Set when an authorized reboot is under way so the resume service continues the campaign.
    pub resume_pending: bool,
    /// Boot entry selected for the next boot, if any.
    pub pending_boot_entry: Option<String>,
    pub updated_unix_ms: u64,
}

#[derive(Debug)]
pub enum StateError {
    Corrupt(String),
    Io(std::io::Error),
}

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Corrupt(why) => write!(f, "runner state is corrupt: {why}"),
            Self::Io(error) => write!(f, "runner state i/o error: {error}"),
        }
    }
}

pub struct StateDir(pub PathBuf);

#[derive(Deserialize, Serialize)]
struct RequestIntent {
    campaign_id: String,
    request_id: String,
    digest: String,
}

pub enum RequestReservation {
    New,
    Settled(crate::model::Response),
    Refused(&'static str),
}

impl StateDir {
    pub fn state_path(&self) -> PathBuf {
        self.0.join("boot-state.json")
    }
    pub fn receipts(&self) -> PathBuf {
        self.0.join("privileged-receipts")
    }

    /// A missing state file is a fresh campaign; an unreadable or malformed one is corrupt.
    pub fn load(&self, campaign_id: &str) -> Result<RunnerState, StateError> {
        let path = self.state_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(RunnerState {
                    schema_version: SCHEMA_VERSION,
                    campaign_id: campaign_id.to_owned(),
                    ..RunnerState::default()
                });
            }
            Err(error) => return Err(StateError::Io(error)),
        };
        let state: RunnerState = serde_json::from_slice(&bytes)
            .map_err(|error| StateError::Corrupt(error.to_string()))?;
        if state.schema_version != SCHEMA_VERSION || state.campaign_id != campaign_id {
            return Err(StateError::Corrupt(
                "schema or campaign id mismatch".to_owned(),
            ));
        }
        Ok(state)
    }

    pub fn save(&self, state: &RunnerState) -> std::io::Result<()> {
        let mut state = state.clone();
        state.updated_unix_ms = unix_ms();
        atomic_write(&self.state_path(), &serde_json::to_vec_pretty(&state)?)
    }

    pub fn write_receipt(
        &self,
        request_id: &str,
        digest: &str,
        body: &serde_json::Value,
    ) -> std::io::Result<String> {
        if !crate::authorization::is_safe_identifier(request_id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "unsafe request id",
            ));
        }
        let id = format!("{request_id}.json");
        let directory = self.receipts();
        let owner = Some((crate::sys::effective_uid(), crate::sys::effective_gid()));
        crate::secure_output::prepare_absolute_directory(&directory, owner, 0o700)?;
        if body["digest"] != digest {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "settled receipt digest does not match request",
            ));
        }
        let mut file =
            crate::secure_output::create_exclusive_file(&directory, Path::new(&id), owner)?;
        file.write_all(&serde_json::to_vec_pretty(body)?)?;
        file.sync_all()?;
        fs::File::open(&directory)?.sync_all()?;
        Ok(id)
    }

    /// Reserve an authorized request before its effect. A matching settled receipt is replayed;
    /// an unresolved reservation or a different digest is refused without rerunning anything.
    pub fn reserve_request(
        &self,
        campaign_id: &str,
        request_id: &str,
        digest: &str,
    ) -> std::io::Result<RequestReservation> {
        if !crate::authorization::is_safe_identifier(request_id) {
            return Ok(RequestReservation::Refused("unsafe request id"));
        }
        let directory = self.receipts();
        let owner = Some((crate::sys::effective_uid(), crate::sys::effective_gid()));
        crate::secure_output::prepare_absolute_directory(&directory, owner, 0o700)?;
        let intent_path = directory.join(format!("{request_id}.intent.json"));
        let intent = RequestIntent {
            campaign_id: campaign_id.to_owned(),
            request_id: request_id.to_owned(),
            digest: digest.to_owned(),
        };
        match crate::secure_output::create_exclusive_file(
            &directory,
            Path::new(&format!("{request_id}.intent.json")),
            owner,
        ) {
            Ok(mut file) => {
                file.write_all(&serde_json::to_vec(&intent)?)?;
                file.sync_all()?;
                fs::File::open(&directory)?.sync_all()?;
                Ok(RequestReservation::New)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing: RequestIntent = serde_json::from_slice(&fs::read(intent_path)?)?;
                if existing.campaign_id != campaign_id
                    || existing.request_id != request_id
                    || existing.digest != digest
                {
                    return Ok(RequestReservation::Refused(
                        "request id was already reserved for different content",
                    ));
                }
                let receipt_path = directory.join(format!("{request_id}.json"));
                match fs::read(receipt_path) {
                    Ok(bytes) => {
                        let record: serde_json::Value = serde_json::from_slice(&bytes)?;
                        if record["campaign_id"] != campaign_id
                            || record["request_id"] != request_id
                            || record["digest"] != digest
                        {
                            return Ok(RequestReservation::Refused(
                                "settled receipt does not match request reservation",
                            ));
                        }
                        let response: crate::model::Response =
                            serde_json::from_value(record["response"].clone())?;
                        Ok(RequestReservation::Settled(response))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        Ok(RequestReservation::Refused(
                            "request effect is unresolved; refusing replay",
                        ))
                    }
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }
}

/// Temp file, `sync_all`, rename, parent directory sync.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    crate::secure_output::atomic_write(
        path,
        bytes,
        0o600,
        Some((crate::sys::effective_uid(), crate::sys::effective_gid())),
    )
}
