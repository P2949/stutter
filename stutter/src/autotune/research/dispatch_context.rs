//! Durable, resident-authored context for the Steam-invoked dispatcher. Steam cannot carry our
//! environment, so the resident writes one private `context.json` plus one-use tickets (one per
//! permitted Steam verb). The dispatcher authenticates by directory ownership and mode, consumes
//! the verb's ticket exactly once, and only then yields a launch plan. `waitforexitandrun` and
//! `run` each have their own ticket, so a replayed or extra invocation is refused, never re-run.

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    AttemptSlot, ResearchIntentV1,
    dispatcher::{DispatchPlan, plan_dispatch},
    launch_ticket::{
        ResearchLaunchTicketV1, SteamVerb, binding, consume_launch_ticket, issue_launch_ticket,
    },
};

const CONTEXT_NAME: &str = "context.json";
const MAX_CONTEXT_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchContextV1 {
    pub schema_version: u32,
    pub intent: ResearchIntentV1,
    pub slot: AttemptSlot,
    /// Steam verb argument -> ticket ID issued for it.
    pub tickets: BTreeMap<String, String>,
    pub spec: ArmSpec,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArmSpec {
    pub tool_dir: PathBuf,
    pub study_compat_data: PathBuf,
    pub arm_env: BTreeMap<String, String>,
    pub steamapps: PathBuf,
    pub proton_manifest: PathBuf,
}

/// Resident side: issue a ticket for each permitted verb and persist the context. Refuses to
/// overwrite an existing context so an attempt can never be silently re-armed.
pub fn arm_attempt(
    dir: &std::fs::File,
    intent: &ResearchIntentV1,
    slot: &AttemptSlot,
    spec: ArmSpec,
    (now, lifetime_seconds): (u64, u64),
) -> anyhow::Result<DispatchContextV1> {
    let mut tickets = BTreeMap::new();
    for verb in [SteamVerb::WaitForExitAndRun, SteamVerb::Run] {
        let ticket = issue_launch_ticket(
            dir.try_clone()?.into(),
            intent,
            slot,
            verb,
            now,
            lifetime_seconds,
        )?;
        tickets.insert(verb.as_steam_argument().to_owned(), ticket.ticket_id);
    }
    let context = DispatchContextV1 {
        schema_version: 1,
        intent: intent.clone(),
        slot: slot.clone(),
        tickets,
        spec,
    };
    let bytes = serde_json::to_vec(&context)?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_CONTEXT_BYTES,
        "dispatch context too large"
    );
    let mut file = crate::syscall::create_new_at(dir.as_fd(), CONTEXT_NAME)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    dir.sync_all()?;
    Ok(context)
}

pub(crate) fn read_context(dir: &std::fs::File, uid: u32) -> anyhow::Result<DispatchContextV1> {
    let file = crate::syscall::openat_nofollow(dir.as_fd(), CONTEXT_NAME)?;
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file()
            && meta.uid() == uid
            && meta.nlink() == 1
            && meta.mode() & 0o077 == 0
            && meta.len() <= MAX_CONTEXT_BYTES,
        "untrusted dispatch context"
    );
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_CONTEXT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 == meta.len(),
        "dispatch context changed while reading"
    );
    let context: DispatchContextV1 = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(context.schema_version == 1, "unsupported dispatch context");
    Ok(context)
}

const LAUNCH_REQUESTED_NAME: &str = "launch-requested";

/// Clock ticks since boot, the unit of the start times in `/proc/<pid>/stat`.
fn boot_ticks_now() -> anyhow::Result<u64> {
    let uptime = std::fs::read_to_string("/proc/uptime")?;
    let seconds: f64 = uptime
        .split_whitespace()
        .next()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("unreadable uptime"))?;
    anyhow::ensure!(seconds.is_finite() && seconds >= 0.0, "invalid uptime");
    Ok((seconds * 100.0) as u64)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchRequestV1 {
    schema_version: u32,
    boot_id: String,
    requested_boot_ticks: u64,
}

/// Driver side: durable proof that Stutter itself requested this attempt's Steam launch, and when.
/// A dispatcher that finds no marker, or that started before it, belongs to an earlier request
/// and must not consume this attempt's tickets.
pub fn mark_launch_requested(dir: &std::fs::File) -> anyhow::Result<()> {
    mark_launch_requested_at(dir, boot_ticks_now()?)
}

fn mark_launch_requested_at(dir: &std::fs::File, requested_boot_ticks: u64) -> anyhow::Result<()> {
    let request = LaunchRequestV1 {
        schema_version: 1,
        boot_id: crate::telemetry::identity::read_boot_id()?,
        requested_boot_ticks,
    };
    let mut file = crate::syscall::create_new_at(dir.as_fd(), LAUNCH_REQUESTED_NAME)?;
    file.write_all(&serde_json::to_vec(&request)?)?;
    file.sync_all()?;
    dir.sync_all()?;
    Ok(())
}

/// Whether Stutter durably recorded requesting this attempt's launch. Only a clean `NotFound`
/// means no request was recorded; any other failure is an error.
pub(crate) fn launch_marker_present(dir: &std::fs::File, uid: u32) -> anyhow::Result<bool> {
    match super::report_store::read_private(dir, LAUNCH_REQUESTED_NAME, uid) {
        Ok(_) => Ok(true),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// The boot-relative tick at which Stutter requested this attempt's launch, when the marker is
/// private, ours and from this boot.
fn launch_requested_ticks(dir: &std::fs::File, uid: u32) -> Option<u64> {
    let bytes = super::report_store::read_private(dir, LAUNCH_REQUESTED_NAME, uid).ok()?;
    let request: LaunchRequestV1 = serde_json::from_slice(&bytes).ok()?;
    (request.schema_version == 1
        && request.boot_id == crate::telemetry::identity::read_boot_id().ok()?)
    .then_some(request.requested_boot_ticks)
}

/// Dispatcher side. The caller must be the unprivileged intent owner; anything else is refused
/// before a ticket is touched. The origin check returns the dispatcher's own `/proc` start time.
pub fn authorize_dispatch(
    dir: &std::fs::File,
    argv: &[String],
    env: &BTreeMap<String, String>,
    euid: u32,
    now: u64,
    verify_tool: &dyn Fn(&DispatchContextV1, &super::ResearchTool) -> anyhow::Result<()>,
    verify_origin: &dyn Fn(&DispatchContextV1) -> anyhow::Result<u64>,
) -> anyhow::Result<(DispatchPlan, ResearchLaunchTicketV1)> {
    anyhow::ensure!(euid != 0, "dispatcher must not run as root");
    // An invocation Steam started before this attempt was requested belongs to an earlier
    // request and cannot consume these tickets.
    let requested = launch_requested_ticks(dir, euid)
        .ok_or_else(|| anyhow::anyhow!("no Steam launch was requested for this attempt"))?;
    let context = read_context(dir, euid)?;
    anyhow::ensure!(
        context.intent.uid == euid,
        "dispatch context belongs to another user"
    );
    // The invocation must descend from the frozen Steam client. The caller-provided environment
    // alone proves nothing, since any process of this user could forge it.
    let dispatcher_start_ticks = verify_origin(&context)?;
    anyhow::ensure!(
        dispatcher_start_ticks != 0 && dispatcher_start_ticks >= requested,
        "dispatcher started before this attempt's launch request"
    );
    let verb = argv
        .get(1)
        .and_then(|arg| SteamVerb::from_steam_argument(arg))
        .ok_or_else(|| anyhow::anyhow!("unsupported Steam compatibility verb"))?;
    let ticket_id = context
        .tickets
        .get(verb.as_steam_argument())
        .ok_or_else(|| anyhow::anyhow!("no ticket was issued for this Steam verb"))?;
    let expected = binding(&context.intent, &context.slot, verb)?;
    let expected_steam_install = context
        .spec
        .steamapps
        .parent()
        .ok_or_else(|| anyhow::anyhow!("configured SteamApps path has no client root"))?;
    anyhow::ensure!(
        env.get("STEAM_COMPAT_CLIENT_INSTALL_PATH")
            .is_some_and(|path| same_directory(Path::new(path), expected_steam_install)),
        "Steam client install path differs from the frozen client root"
    );
    // Validate the launch plan before spending the ticket so a malformed call cannot burn it.
    let plan = plan_dispatch(
        argv,
        env,
        verb,
        &context.spec.study_compat_data,
        &context.spec.tool_dir,
        &context.spec.arm_env,
    )?;
    super::dispatcher::ensure_no_prefix_settings_script(&context.spec.study_compat_data)?;
    // Re-attest the installed Proton before spending the ticket, so drift cannot burn it either.
    verify_tool(&context, &expected.tool)?;
    let owned: OwnedFd = dir.try_clone()?.into();
    let ticket = consume_launch_ticket(owned, ticket_id, &expected, now)?;
    Ok((plan, ticket))
}

/// The same directory by its path, or by device and inode: Steam may name its root through `~/.steam/steam`, a link to
/// the directory the controller froze. A path that cannot be read is never the same directory.
fn same_directory(path: &Path, frozen: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let identity = |path: &Path| std::fs::metadata(path).map(|m| (m.is_dir(), m.dev(), m.ino()));
    path == frozen || matches!((identity(path), identity(frozen)), (Ok(a), Ok(b)) if a.0 && a == b)
}

/// Whether a process with `ancestors` (nearest first) was started by this Steam instance. Steam runs
/// its client inside a container started by an outer Steam launcher, and games are spawned through
/// that container's launcher service, a sibling branch of the client. A genuine launch therefore
/// descends from the pinned client or from the nearest `steam` ancestor of the client (the outer
/// launcher that hosts it). `client_ancestors` are the client's own, taken from the same procfs.
fn descends_from_steam_instance(
    proc_root: &std::path::Path,
    client: (u32, u64),
    client_ancestors: &[(u32, u64)],
    ancestors: &[(u32, u64)],
) -> bool {
    let comm_is_steam = |pid: u32| {
        std::fs::read_to_string(proc_root.join(pid.to_string()).join("comm"))
            .is_ok_and(|comm| comm.trim() == "steam")
    };
    let outer = client_ancestors.iter().find(|(pid, _)| comm_is_steam(*pid));
    ancestors.contains(&client) || outer.is_some_and(|launcher| ancestors.contains(launcher))
}

/// The dispatcher must have been started by the frozen Steam client: this process is owned by the
/// intent's user and descends from the client's exact PID and start time, which must still be that
/// process. Anything unobservable (for example across a container boundary) is a refusal.
pub fn verify_steam_origin(
    context: &DispatchContextV1,
    proc_root: &std::path::Path,
    dispatcher_pid: u32,
) -> anyhow::Result<u64> {
    let client = context
        .intent
        .steam_client
        .process
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("the frozen Steam client has no process identity"))?;
    let live = crate::telemetry::proc_view::live_process(proc_root, dispatcher_pid)
        .ok_or_else(|| anyhow::anyhow!("dispatcher process identity unavailable"))?;
    anyhow::ensure!(
        live.uid == context.intent.uid,
        "the dispatcher belongs to another user"
    );
    let steam = crate::telemetry::proc_view::live_process(proc_root, client.steam_pid)
        .ok_or_else(|| anyhow::anyhow!("the frozen Steam client is no longer running"))?;
    anyhow::ensure!(
        steam.start_ticks == client.steam_start_ticks && steam.uid == context.intent.uid,
        "the frozen Steam client was replaced"
    );
    // Steam runs its client inside a container started by an outer Steam launcher, and games are
    // spawned through that container's launcher service, a sibling branch of the client. So a
    // genuine launch descends from the pinned client or from the same outer launcher that hosts it:
    // the nearest ancestor of the client that is itself a `steam` process.
    anyhow::ensure!(
        descends_from_steam_instance(
            proc_root,
            (client.steam_pid, client.steam_start_ticks),
            &steam.ancestors,
            &live.ancestors
        ),
        "the dispatcher was not started by the frozen Steam client (client {} / {}, client ancestors {:?}, observed ancestors {:?})",
        client.steam_pid,
        client.steam_start_ticks,
        steam.ancestors,
        live.ancestors
    );
    Ok(live.start_ticks)
}

/// A durable observation of the dispatcher immediately before `exec`. It is only an anchor for
/// later independent procfs and namespace checks, not proof that Steam or Cyberpunk ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatcherStartV1 {
    pub schema_version: u32,
    pub ticket_id: String,
    pub intent_sha256: String,
    pub attempt_sha256: String,
    pub verb: SteamVerb,
    pub uid: u32,
    pub boot_id: String,
    pub observed_unix_seconds: u64,
    pub pid: stutter_core::ids::Pid,
    pub start_ticks: u64,
    pub pid_namespace_device: u64,
    pub pid_namespace_inode: u64,
    /// Digest of the effective factor/runtime environment, excluding session-path values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_env_sha256: Option<String>,
}

/// Record this process only after its one-use ticket was consumed. The process namespace is
/// recorded because a container-visible PID cannot be assumed to be the host PID.
pub fn record_dispatcher_start(
    dir: &std::fs::File,
    ticket: &ResearchLaunchTicketV1,
) -> anyhow::Result<DispatcherStartV1> {
    record_dispatcher_start_with_env_digest(dir, ticket, None)
}

pub fn record_dispatcher_start_with_env_digest(
    dir: &std::fs::File,
    ticket: &ResearchLaunchTicketV1,
    effective_env_sha256: Option<&str>,
) -> anyhow::Result<DispatcherStartV1> {
    if let Some(digest) = effective_env_sha256 {
        anyhow::ensure!(
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "invalid effective environment digest"
        );
    }
    let uid = crate::syscall::geteuid();
    anyhow::ensure!(uid != 0 && uid == ticket.uid, "wrong dispatcher owner");
    let boot_id = crate::telemetry::identity::read_boot_id()?;
    anyhow::ensure!(boot_id == ticket.boot_id, "dispatcher boot changed");
    let observed_unix_seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    anyhow::ensure!(
        observed_unix_seconds >= ticket.issued_unix_seconds
            && observed_unix_seconds < ticket.expires_unix_seconds,
        "dispatcher ticket expired before exec"
    );
    let pid = std::process::id();
    anyhow::ensure!(pid > 1, "invalid dispatcher pid");
    let self_meta = std::fs::metadata("/proc/self")?;
    let pid_meta = std::fs::metadata(format!("/proc/{pid}"))?;
    anyhow::ensure!(
        self_meta.dev() == pid_meta.dev() && self_meta.ino() == pid_meta.ino(),
        "dispatcher procfs namespace mismatch"
    );
    let process = crate::telemetry::proc_view::live_process(std::path::Path::new("/proc"), pid)
        .ok_or_else(|| anyhow::anyhow!("dispatcher process identity unavailable"))?;
    anyhow::ensure!(
        process.uid == uid && process.start_ticks != 0,
        "invalid dispatcher identity"
    );
    let namespace = std::fs::metadata("/proc/self/ns/pid")?;
    let record = DispatcherStartV1 {
        schema_version: 1,
        ticket_id: ticket.ticket_id.clone(),
        intent_sha256: ticket.intent_sha256.clone(),
        attempt_sha256: ticket.attempt_sha256.clone(),
        verb: ticket.verb,
        uid,
        boot_id,
        observed_unix_seconds,
        pid: stutter_core::ids::Pid::new(pid),
        start_ticks: process.start_ticks,
        pid_namespace_device: namespace.dev(),
        pid_namespace_inode: namespace.ino(),
        effective_env_sha256: effective_env_sha256.map(str::to_owned),
    };
    let name = format!("dispatcher-{}.json", ticket.verb.as_steam_argument());
    let tmp = format!("{name}.tmp");
    let mut file = crate::syscall::create_new_at(dir.as_fd(), &tmp)?;
    file.write_all(&serde_json::to_vec(&record)?)?;
    file.sync_all()?;
    crate::syscall::rename_noreplace_at(dir.as_fd(), &tmp, &name)?;
    dir.sync_all()?;
    Ok(record)
}

/// Check a dispatcher observation against its sealed ticket and live host procfs. `None` means
/// the recorded process has exited; it does not prove the game or its descendants have stopped.
/// A live match is still only an anchor, not evidence of the effective Proton or game identity.
pub fn inspect_dispatcher_start(
    dir: &std::fs::File,
    context: &DispatchContextV1,
    verb: SteamVerb,
    proc_root: &std::path::Path,
) -> anyhow::Result<Option<DispatcherStartV1>> {
    let uid = context.intent.uid;
    let meta = dir.metadata()?;
    anyhow::ensure!(
        uid != 0 && meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "untrusted dispatch directory"
    );
    let expected = binding(&context.intent, &context.slot, verb)?;
    let ticket_id = context
        .tickets
        .get(verb.as_steam_argument())
        .ok_or_else(|| anyhow::anyhow!("missing dispatch ticket"))?;
    anyhow::ensure!(
        ticket_id.len() == 64
            && ticket_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "invalid dispatch ticket identifier"
    );
    let read = |name: &str| super::report_store::read_private(dir, name, uid);
    let ticket_bytes = read(&format!("ticket-{ticket_id}.json"))?;
    let ticket: ResearchLaunchTicketV1 = serde_json::from_slice(&ticket_bytes)?;
    let used = read(&format!("used-{ticket_id}"))?;
    anyhow::ensure!(
        used == stutter_core::hash::sha256_hex(&ticket_bytes).as_bytes(),
        "ticket use marker mismatch"
    );
    anyhow::ensure!(
        ticket.schema_version == 1
            && ticket.ticket_id == *ticket_id
            && ticket.uid == expected.uid
            && ticket.steam_app_id == expected.steam_app_id
            && ticket.game_build_id == expected.game_build_id
            && ticket.tool == expected.tool
            && ticket.steam_client_identity_sha256 == expected.steam_client_identity_sha256
            && ticket.steam_process == expected.steam_process
            && ticket.boot_id == expected.boot_id
            && ticket.session_id == expected.session_id
            && ticket.verb == verb
            && ticket.intent_sha256 == expected.intent_sha256
            && ticket.attempt_sha256 == expected.attempt_sha256
            && ticket.issued_unix_seconds >= context.intent.issued_unix_seconds
            && ticket.expires_unix_seconds > ticket.issued_unix_seconds
            && ticket.expires_unix_seconds - ticket.issued_unix_seconds <= 300
            && ticket.expires_unix_seconds <= context.intent.deadline_unix_seconds,
        "dispatcher ticket differs from the frozen context"
    );
    let record: DispatcherStartV1 = serde_json::from_slice(&read(&format!(
        "dispatcher-{}.json",
        verb.as_steam_argument()
    ))?)?;
    anyhow::ensure!(
        record.schema_version == 1
            && record.ticket_id == ticket.ticket_id
            && record.intent_sha256 == ticket.intent_sha256
            && record.attempt_sha256 == ticket.attempt_sha256
            && record.verb == verb
            && record.uid == uid
            && record.boot_id == ticket.boot_id
            && record.observed_unix_seconds >= ticket.issued_unix_seconds
            && record.observed_unix_seconds < ticket.expires_unix_seconds
            && record.pid.as_u32() > 1
            && record.start_ticks != 0
            && record.effective_env_sha256.as_ref().is_none_or(|digest| {
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            }),
        "dispatcher observation mismatch"
    );
    let mut boot_bytes = Vec::new();
    std::fs::File::open(proc_root.join("sys/kernel/random/boot_id"))?
        .take(129)
        .read_to_end(&mut boot_bytes)?;
    anyhow::ensure!(
        boot_bytes.len() <= 128 && std::str::from_utf8(&boot_bytes)?.trim() == ticket.boot_id,
        "host boot differs from the frozen dispatch"
    );
    let read_process = |pid| crate::telemetry::proc_view::live_process(proc_root, pid);
    let Some(process) = read_process(record.pid.as_u32()) else {
        return match std::fs::symlink_metadata(proc_root.join(record.pid.to_string())) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            _ => Err(anyhow::anyhow!("dispatcher process is unreadable")),
        };
    };
    let observer_ns = std::fs::metadata(proc_root.join("self/ns/pid"))?;
    let process_ns = std::fs::metadata(proc_root.join(record.pid.to_string()).join("ns/pid"))?;
    anyhow::ensure!(
        observer_ns.dev() == record.pid_namespace_device
            && observer_ns.ino() == record.pid_namespace_inode
            && process_ns.dev() == record.pid_namespace_device
            && process_ns.ino() == record.pid_namespace_inode,
        "dispatcher PID namespace mismatch"
    );
    let steam = read_process(expected.steam_process.steam_pid)
        .ok_or_else(|| anyhow::anyhow!("Steam process is unavailable"))?;
    let helper = read_process(expected.steam_process.webhelper_pid)
        .ok_or_else(|| anyhow::anyhow!("Steam helper is unavailable"))?;
    anyhow::ensure!(
        steam.uid == uid
            && steam.start_ticks == expected.steam_process.steam_start_ticks
            && helper.uid == uid
            && helper.start_ticks == expected.steam_process.webhelper_start_ticks
            && helper.ancestors.contains(&(
                expected.steam_process.steam_pid,
                expected.steam_process.steam_start_ticks
            ))
            && process.uid == uid
            && process.start_ticks == record.start_ticks
            && descends_from_steam_instance(
                proc_root,
                (
                    expected.steam_process.steam_pid,
                    expected.steam_process.steam_start_ticks
                ),
                &steam.ancestors,
                &process.ancestors
            )
            && read_process(record.pid.as_u32()).as_ref() == Some(&process)
            && read_process(expected.steam_process.steam_pid).as_ref() == Some(&steam)
            && read_process(expected.steam_process.webhelper_pid).as_ref() == Some(&helper),
        "dispatcher process identity or Steam ancestry mismatch"
    );
    Ok(Some(record))
}

/// Resident side: arm a fresh numbered attempt directory under the dispatch root. The numbered
/// name makes re-arming impossible (an existing directory is an error), and the dispatcher always
/// uses the highest number, so older consumed attempts can never be selected again.
pub fn arm_attempt_in_root(
    root: &std::fs::File,
    intent: &ResearchIntentV1,
    slot: &AttemptSlot,
    spec: ArmSpec,
    window: (u64, u64),
) -> anyhow::Result<DispatchContextV1> {
    let name = slot.dir_name();
    crate::syscall::mkdir_private_at(root.as_fd(), &name)?;
    let dir = std::fs::File::from(crate::syscall::openat_dir_nofollow(root.as_fd(), &name)?);
    root.sync_all()?;
    arm_attempt(&dir, intent, slot, spec, window)
}

/// A dispatch directory's order: its slot, then its try (`0007` is the first try, `0007r1` the second).
fn attempt_order(name: &str) -> Option<(u32, u8)> {
    let (slot, attempt) = match name.split_once('r') {
        Some((slot, attempt)) => (
            slot,
            attempt.parse::<u8>().ok().filter(|n| (1..=9).contains(n))?,
        ),
        None => (name, 0),
    };
    (slot.len() == 4 && slot.bytes().all(|b| b.is_ascii_digit()))
        .then_some((slot.parse().ok()?, attempt))
}

/// Dispatcher side: the newest attempt directory under the dispatch root.
pub fn latest_attempt_dir(root: &std::fs::File) -> anyhow::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    let mut newest: Option<String> = None;
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", root.as_raw_fd()))? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF8 dispatch entry"))?;
        anyhow::ensure!(
            attempt_order(&name).is_some(),
            "unexpected dispatch root entry"
        );
        if newest
            .as_ref()
            .is_none_or(|best| attempt_order(&name) > attempt_order(best))
        {
            newest = Some(name);
        }
    }
    let name = newest.ok_or_else(|| anyhow::anyhow!("no armed attempt"))?;
    Ok(std::fs::File::from(crate::syscall::openat_dir_nofollow(
        root.as_fd(),
        &name,
    )?))
}

/// Real verifier: rediscover the installed Proton from Steam and require the exact frozen identity at
/// exactly the directory the context will exec. Any drift refuses the launch.
pub fn verify_installed_tool(
    context: &DispatchContextV1,
    tool: &super::ResearchTool,
    uid: u32,
) -> anyhow::Result<()> {
    let libraries = super::discover_steam_libraries(&context.spec.steamapps, uid)?;
    let inventory = super::inspect_proton_inventory(
        &context.spec.proton_manifest,
        &context.spec.steamapps,
        &libraries,
        uid,
    )?;
    verify_frozen_steam_client(context, inventory.steam_client.as_ref())?;
    anyhow::ensure!(
        inventory.eligible_path(tool) == Some(context.spec.tool_dir.as_path()),
        "installed Proton differs from the frozen tool identity or location"
    );
    Ok(())
}

fn verify_frozen_steam_client(
    context: &DispatchContextV1,
    observed: Option<&super::SteamClientIdentity>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        observed == Some(&context.intent.steam_client)
            && observed
                .and_then(|client| client.process.as_ref())
                .is_some(),
        "running Steam client differs from the frozen identity"
    );
    Ok(())
}

/// The attempt directory of `slot`, relative to the study root: the flat campaign's own `dispatch`,
/// or a child study's `studies/<study>/dispatch` below the campaign directory that owns it. The
/// campaign directory is only needed (and only trusted) for a child; a flat intent names its own.
pub fn attempt_path(
    intent: &super::ResearchIntentV1,
    digest: &str,
    campaign_dir: Option<&str>,
    attempt: &AttemptSlot,
) -> anyhow::Result<Vec<String>> {
    let attempt = attempt.dir_name();
    Ok(match &intent.child_study_sha256 {
        None => vec![digest[..16].to_owned(), "dispatch".into(), attempt],
        Some(child) => vec![
            campaign_dir
                .ok_or_else(|| anyhow::anyhow!("a child study needs its campaign directory"))?
                .to_owned(),
            "studies".into(),
            child[..16].to_owned(),
            "dispatch".into(),
            attempt,
        ],
    })
}

#[cfg(test)]
#[path = "dispatch_context_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "dispatch_context_root_tests.rs"]
mod client_root_tests;

#[cfg(test)]
#[path = "dispatch_origin_tests.rs"]
mod origin_tests;

#[cfg(test)]
#[path = "dispatch_root_tests.rs"]
mod linked_root_tests;
