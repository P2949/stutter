//! PID 1's account of the user manager, the fallback when the kernel hides the manager's executable link (Audit 34; hardened
//! in Audit 35 section 2).
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
    time::{Duration, Instant},
};

use super::{BUS_DESTINATION, BUS_PATH, SYSTEMD_DESTINATION};
use crate::integrations::dbus::{DbusClient, DbusError, Value, Writer, connect_stream_until};

/// The most the whole PID 1 fallback may take, inside the manager's own freshness bound; never extended for slow replies.
pub(super) const SYSTEM_MANAGER_BOUND: Duration = Duration::from_millis(1_500);
pub(super) const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";

/// PID 1's own account of the user manager (Audit 34; hardened in Audit 35 section 2). It is weaker than observing the
/// executable itself: `MainPID` is the process systemd attributes to `user@UID.service` and `ExecStart` is the unit's configured
/// command, and a process may exec while keeping its pid and start time. What it adds is PID 1's attribution, through a trusted
/// system bus whose every answer comes from the exact expected sender, under the same uid, cgroup, capability and same-process
/// checks the caller keeps. The caller brackets this between two observations of the same process.
pub(super) fn attest_by_system_manager(pid: u32, uid: u32, expected: &Path) -> anyhow::Result<()> {
    let started = Instant::now();
    // One absolute deadline over the connection, the handshake and every query (Audit 36 section 5.2): a slow or silent bus
    // ends the fallback there, and the final check still refuses an answer that arrived late.
    let mut client = system_bus_client(started + SYSTEM_MANAGER_BOUND)?;
    let answers = system_manager_answers(&mut client, uid)
        .map_err(|error| anyhow::anyhow!("system manager query failed: {error:?}"))?;
    anyhow::ensure!(
        started.elapsed() <= SYSTEM_MANAGER_BOUND,
        "the system manager attestation exceeded its bound"
    );
    anyhow::ensure!(
        system_manager_attests(
            Some(&Value::U32(answers.owner_pid)),
            &Value::U32(answers.main_pid),
            &answers.exec_start,
            pid,
            expected,
        ),
        "the system manager does not attest the user manager"
    );
    Ok(())
}

/// The fixed system bus only (never an environment-chosen address): a root-owned socket in a root-owned directory nobody else
/// may write, whose kernel-recorded peer is a system account (PID 1 for a socket-activated bus, or the broker's own account) and
/// never the caller itself.
pub(super) fn system_bus_client(deadline: Instant) -> anyhow::Result<DbusClient> {
    let path = crate::integrations::dbus::system_bus_path();
    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("system bus path has no directory"))?;
    let dir_meta = std::fs::symlink_metadata(dir)?;
    anyhow::ensure!(
        dir_meta.is_dir() && dir_meta.uid() == 0 && dir_meta.mode() & 0o022 == 0,
        "untrusted system bus directory"
    );
    let meta = std::fs::symlink_metadata(&path)?;
    anyhow::ensure!(
        meta.file_type().is_socket() && meta.uid() == 0,
        "untrusted system bus socket"
    );
    let stream = connect_stream_until(&path, deadline)
        .map_err(|_| anyhow::anyhow!("system bus connection failed"))?;
    let (_, peer_uid, _) = crate::syscall::unix_peer_credentials(&stream)?;
    let caller = crate::syscall::geteuid();
    anyhow::ensure!(
        system_bus_peer_trusted(peer_uid, caller),
        "untrusted system bus peer"
    );
    DbusClient::from_stream_until(stream, caller, deadline)
        .map_err(|_| anyhow::anyhow!("system bus authentication failed"))
}

/// A system account (below the first login uid) that is not the caller. This is a host trust convention, not an independent proof
/// that the peer is the expected broker (Audit 36 section 5.3): it holds on NixOS, where accounts below 1000 are declared by the
/// system configuration, and only inside the boundary already required here (the fixed root-owned socket in a directory only
/// root may write). Nothing beyond that boundary relies on it, and it grants no authority by itself.
pub(super) fn system_bus_peer_trusted(peer_uid: u32, caller: u32) -> bool {
    peer_uid < 1_000 && peer_uid != caller
}

pub(super) struct SystemManagerAnswers {
    pub(super) owner_pid: u32,
    pub(super) main_pid: u32,
    pub(super) exec_start: Value,
}

/// PID 1's answers. Bus identity queries must be answered by the bus itself; the unit and its properties only by the exact
/// unique owner of `org.freedesktop.systemd1`. Every reply has its exact shape, and the owner and the unit's main process are
/// asked again at the end: a change between the two is a refusal.
pub(super) fn system_manager_answers(
    client: &mut DbusClient,
    uid: u32,
) -> Result<SystemManagerAnswers, DbusError> {
    let owner = system_bus_string(client, "GetNameOwner", SYSTEMD_DESTINATION)?;
    let owner_pid = system_bus_u32(client, "GetConnectionUnixProcessID", &owner)?;
    let mut unit = Writer::default();
    unit.string(&format!("user@{uid}.service"));
    let unit_path = match client
        .call_with_sender(
            &owner,
            SYSTEMD_PATH,
            "org.freedesktop.systemd1.Manager",
            "GetUnit",
            "s",
            &unit.buf,
            Some(&owner),
        )?
        .as_slice()
    {
        [Value::Path(path)] => path.clone(),
        _ => return Err(DbusError::UnexpectedReply),
    };
    let main_pid = match unit_property(client, &owner, &unit_path, "MainPID")? {
        Value::U32(pid) => pid,
        _ => return Err(DbusError::UnexpectedReply),
    };
    let exec_start = unit_property(client, &owner, &unit_path, "ExecStart")?;
    let stable = system_bus_string(client, "GetNameOwner", SYSTEMD_DESTINATION)? == owner
        && unit_property(client, &owner, &unit_path, "MainPID")? == Value::U32(main_pid);
    if !stable {
        return Err(DbusError::UnexpectedReply);
    }
    Ok(SystemManagerAnswers {
        owner_pid,
        main_pid,
        exec_start,
    })
}

pub(super) fn system_bus_query(
    client: &mut DbusClient,
    member: &str,
    name: &str,
) -> Result<Vec<Value>, DbusError> {
    let mut body = Writer::default();
    body.string(name);
    client.call_with_sender(
        BUS_DESTINATION,
        BUS_PATH,
        BUS_DESTINATION,
        member,
        "s",
        &body.buf,
        Some(BUS_DESTINATION),
    )
}

pub(super) fn system_bus_string(
    client: &mut DbusClient,
    member: &str,
    name: &str,
) -> Result<String, DbusError> {
    match system_bus_query(client, member, name)?.as_slice() {
        [Value::Str(value)] => Ok(value.clone()),
        _ => Err(DbusError::UnexpectedReply),
    }
}

pub(super) fn system_bus_u32(
    client: &mut DbusClient,
    member: &str,
    name: &str,
) -> Result<u32, DbusError> {
    match system_bus_query(client, member, name)?.as_slice() {
        [Value::U32(value)] => Ok(*value),
        _ => Err(DbusError::UnexpectedReply),
    }
}

pub(super) fn unit_property(
    client: &mut DbusClient,
    owner: &str,
    unit_path: &str,
    property: &str,
) -> Result<Value, DbusError> {
    let mut body = Writer::default();
    body.string("org.freedesktop.systemd1.Service");
    body.string(property);
    match client
        .call_with_sender(
            owner,
            unit_path,
            "org.freedesktop.DBus.Properties",
            "Get",
            "ss",
            &body.buf,
            Some(owner),
        )?
        .as_slice()
    {
        [Value::Variant(inner)] => Ok((**inner).clone()),
        _ => Err(DbusError::UnexpectedReply),
    }
}

/// The pure decision over PID 1's answers (see `attest_by_system_manager`).
pub(super) fn system_manager_attests(
    owner_pid: Option<&Value>,
    main_pid: &Value,
    exec_start: &Value,
    pid: u32,
    expected: &Path,
) -> bool {
    let Value::Array(commands) = exec_start else {
        return false;
    };
    let [Value::Struct(command)] = commands.as_slice() else {
        return false;
    };
    let (Some(Value::Str(path)), Some(Value::Array(argv))) = (command.first(), command.get(1))
    else {
        return false;
    };
    let user_flags = argv
        .iter()
        .filter(|arg| matches!(arg, Value::Str(arg) if arg == "--user"))
        .count();
    matches!(owner_pid, Some(Value::U32(1)))
        && *main_pid == Value::U32(pid)
        && pid > 1
        && std::fs::canonicalize(path).is_ok_and(|path| path == expected)
        && user_flags == 1
}
