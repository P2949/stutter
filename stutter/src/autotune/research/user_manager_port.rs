//! The authenticated systemd user-manager transport behind `launch_txn::UserManagerPort`.
//!
//! It sends the one fixed `StartTransientUnit` request and observes the unique unit through the
//! manager's documented interfaces. It deliberately cannot prove that a request will never
//! execute: an absent unit, an empty job queue or elapsed time never establishes that, so
//! `proves_never_executable` stays false and a lost acknowledgement remains ambiguous.

use super::{
    launch_txn::{LaunchPermit, SendError, UnitState, UserManagerPort},
    user_launcher::{START_SIGNATURE, UserLaunchRequest},
    user_manager::VerifiedUserManager,
};

/// Outcome of a manager call that did not return a normal reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusFault {
    /// Revalidation failed before any byte was written: nothing was sent.
    NotSent,
    /// The authenticated manager itself answered with this D-Bus error.
    Remote(String),
    /// Transport failure, timeout or an unattributable reply: the request may have been acted on.
    Uncertain,
}
use crate::integrations::dbus::{Value, Writer};

const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER_INTERFACE: &str = "org.freedesktop.systemd1.Manager";
const UNIT_INTERFACE: &str = "org.freedesktop.systemd1.Unit";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const NO_SUCH_UNIT: &str = "org.freedesktop.systemd1.NoSuchUnit";

/// Errors the manager returns before it queues anything. Anything else (notably `UnitExists`,
/// which may be our own earlier request) leaves the outcome uncertain.
const NONEXECUTING_ERRORS: [&str; 3] = [
    "org.freedesktop.DBus.Error.InvalidArgs",
    "org.freedesktop.DBus.Error.AccessDenied",
    "org.freedesktop.DBus.Error.NotSupported",
];

/// A bounded, sender-pinned call channel to the authenticated manager.
pub trait ManagerBus {
    fn call(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> Result<Vec<Value>, BusFault>;
    /// As `call`, asking `permit` after this bus has done all its own checking and immediately before writing. A
    /// refusal is `BusFault::NotSent`.
    fn call_permitted(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
        permit: &mut LaunchPermit,
    ) -> Result<Vec<Value>, BusFault>;
    /// Authenticate now if the held connection is stale, without sending anything, so a slow authentication happens
    /// before a caller's last time-sensitive check and not between that check and the send.
    fn ensure_fresh(&mut self) -> Result<(), BusFault> {
        Ok(())
    }
}

impl ManagerBus for VerifiedUserManager {
    fn call(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> Result<Vec<Value>, BusFault> {
        self.call_manager(path, interface, member, signature, body, None)
    }

    fn call_permitted(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
        permit: &mut LaunchPermit,
    ) -> Result<Vec<Value>, BusFault> {
        self.call_manager(path, interface, member, signature, body, Some(permit))
    }
}

pub struct DbusUserManagerPort<B: ManagerBus> {
    bus: B,
}

impl<B: ManagerBus> DbusUserManagerPort<B> {
    pub fn new(bus: B) -> Self {
        Self { bus }
    }

    fn property(&mut self, unit_path: &str, name: &str) -> anyhow::Result<Value> {
        let mut body = Writer::default();
        body.string(UNIT_INTERFACE);
        body.string(name);
        let values = self
            .bus
            .call(unit_path, PROPERTIES, "Get", "ss", &body.buf)
            .map_err(|fault| anyhow::anyhow!("unit property query failed: {fault:?}"))?;
        match values.into_iter().next() {
            Some(Value::Variant(inner)) => Ok(*inner),
            _ => anyhow::bail!("unexpected unit property reply"),
        }
    }
}

fn valid_unit_name(name: &str) -> bool {
    name.len() <= 255
        && name.ends_with(".service")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

impl<B: ManagerBus> UserManagerPort for DbusUserManagerPort<B> {
    fn prepare_send(&mut self) -> Result<(), SendError> {
        // Only an authentication can fail here and nothing has been written to the manager.
        self.bus.ensure_fresh().map_err(|_| SendError::Rejected)
    }

    fn send_start(
        &mut self,
        request: &UserLaunchRequest,
        permit: &mut LaunchPermit,
    ) -> Result<(), SendError> {
        match self.bus.call_permitted(
            MANAGER_PATH,
            MANAGER_INTERFACE,
            "StartTransientUnit",
            START_SIGNATURE,
            &request.body,
            permit,
        ) {
            Ok(values) => match values.as_slice() {
                [Value::Path(_)] => Ok(()),
                // The manager replied but not with a job: treat the effect as unknown.
                _ => Err(SendError::AckLost),
            },
            // Revalidation failed before any byte was written.
            Err(BusFault::NotSent) => Err(SendError::Rejected),
            Err(BusFault::Remote(error)) if NONEXECUTING_ERRORS.contains(&error.as_str()) => {
                Err(SendError::Rejected)
            }
            Err(BusFault::Remote(_) | BusFault::Uncertain) => Err(SendError::AckLost),
        }
    }

    fn unit_state(&mut self, unit_name: &str) -> anyhow::Result<UnitState> {
        anyhow::ensure!(valid_unit_name(unit_name), "invalid launch unit name");
        let mut body = Writer::default();
        body.string(unit_name);
        let values = match self
            .bus
            .call(MANAGER_PATH, MANAGER_INTERFACE, "GetUnit", "s", &body.buf)
        {
            Ok(values) => values,
            Err(BusFault::Remote(error)) if error == NO_SUCH_UNIT => {
                return Ok(UnitState::Absent);
            }
            Err(fault) => anyhow::bail!("unit lookup failed: {fault:?}"),
        };
        let [Value::Path(unit_path)] = values.as_slice() else {
            anyhow::bail!("unexpected unit lookup reply");
        };
        let Value::Str(state) = self.property(unit_path, "ActiveState")? else {
            anyhow::bail!("unexpected active state type");
        };
        match state.as_str() {
            "active" | "activating" | "reloading" | "deactivating" | "refreshing" => {
                Ok(UnitState::Active)
            }
            "inactive" | "failed" => {
                // A unit with a queued job (a first start or a restart) is not finished.
                let Value::Struct(job) = self.property(unit_path, "Job")? else {
                    anyhow::bail!("unexpected unit job type");
                };
                match job.first() {
                    Some(Value::U32(0)) => Ok(UnitState::Finished),
                    Some(Value::U32(_)) => Ok(UnitState::Active),
                    _ => anyhow::bail!("unexpected unit job shape"),
                }
            }
            other => anyhow::bail!("unknown unit state {other}"),
        }
    }

    fn unit_invocation(&mut self, unit_name: &str) -> anyhow::Result<Option<String>> {
        anyhow::ensure!(valid_unit_name(unit_name), "invalid launch unit name");
        let mut body = Writer::default();
        body.string(unit_name);
        let values = match self
            .bus
            .call(MANAGER_PATH, MANAGER_INTERFACE, "GetUnit", "s", &body.buf)
        {
            Ok(values) => values,
            Err(BusFault::Remote(error)) if error == NO_SUCH_UNIT => return Ok(None),
            Err(fault) => anyhow::bail!("unit lookup failed: {fault:?}"),
        };
        let [Value::Path(unit_path)] = values.as_slice() else {
            anyhow::bail!("unexpected unit lookup reply");
        };
        let Value::Array(bytes) = self.property(unit_path, "InvocationID")? else {
            anyhow::bail!("unexpected invocation id type");
        };
        let raw = bytes
            .iter()
            .map(|byte| match byte {
                Value::Byte(value) => Ok(*value),
                _ => Err(anyhow::anyhow!("unexpected invocation id element")),
            })
            .collect::<anyhow::Result<Vec<u8>>>()?;
        anyhow::ensure!(raw.len() == 16, "unexpected invocation id length");
        // An all-zero id means the unit has never been started.
        Ok(raw
            .iter()
            .any(|byte| *byte != 0)
            .then(|| raw.iter().map(|byte| format!("{byte:02x}")).collect()))
    }

    /// Never true here. The manager exposes no durable record that a request was fenced, and a
    /// missing unit, an empty queue or a completed (collected) unit do not show non-execution.
    fn proves_never_executable(&mut self, _unit_name: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
}

/// A manager whose attestation can expire. The production `VerifiedUserManager` is only trusted
/// for a few seconds after it was independently authenticated.
pub trait Freshness {
    fn is_fresh(&self) -> bool;
}

impl Freshness for VerifiedUserManager {
    fn is_fresh(&self) -> bool {
        VerifiedUserManager::is_fresh(self)
    }
}

/// Re-authenticates the manager from scratch whenever the previous attestation has expired, so a
/// long benchmark can keep querying without ever relaxing the freshness rule. If a fresh
/// authentication cannot be obtained, nothing is sent: the call fails as `NotSent`.
pub struct ReauthenticatingBus<M, F> {
    current: Option<M>,
    authenticate: F,
}

impl<M, F> ReauthenticatingBus<M, F>
where
    M: ManagerBus + Freshness,
    F: FnMut() -> anyhow::Result<M>,
{
    pub fn new(authenticate: F) -> Self {
        Self {
            current: None,
            authenticate,
        }
    }
}

impl<M, F> ManagerBus for ReauthenticatingBus<M, F>
where
    M: ManagerBus + Freshness,
    F: FnMut() -> anyhow::Result<M>,
{
    fn ensure_fresh(&mut self) -> Result<(), BusFault> {
        if !self.current.as_ref().is_some_and(Freshness::is_fresh) {
            // Drop the stale manager before authenticating a new one; never reuse it.
            self.current = None;
            self.current = Some((self.authenticate)().map_err(|error| {
                log::warn!("user-manager authentication failed: {error:#}");
                BusFault::NotSent
            })?);
        }
        Ok(())
    }

    fn call(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> Result<Vec<Value>, BusFault> {
        self.ensure_fresh()?;
        let manager = self.current.as_mut().ok_or(BusFault::NotSent)?;
        manager.call(path, interface, member, signature, body)
    }

    fn call_permitted(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
        permit: &mut LaunchPermit,
    ) -> Result<Vec<Value>, BusFault> {
        // A reconnect happens before the permit is asked.
        self.ensure_fresh()?;
        let manager = self.current.as_mut().ok_or(BusFault::NotSent)?;
        manager.call_permitted(path, interface, member, signature, body, permit)
    }
}

#[cfg(test)]
#[path = "user_manager_port_tests.rs"]
mod tests;
