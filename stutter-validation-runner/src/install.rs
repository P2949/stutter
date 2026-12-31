//! One-time installation of the runner, run by `xtask validation-campaign bootstrap` through
//! `sudo -n` (or directly as root). It installs only fixed files to fixed locations, from a
//! staged authorization it re-validates, and never accepts a path or command from its caller
//! beyond the staged file and the repository the campaign belongs to.
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

use stutter_core::{hash::sha256_hex, library_search_path::require_immutable_libraries};

use crate::model::Authorization;

// Under the state root rather than /usr/local: that path exists, is writable by root and survives
// reboots on every layout, including NixOS where /usr/local is absent.
pub const RUNNER_INSTALL_PATH: &str = "/var/lib/stutter-validation/bin/stutter-validation-runner";
pub const STATE_ROOT: &str = "/var/lib/stutter-validation";
pub const UNIT_DIR: &str = "/etc/systemd/system";
/// Where units go when `UNIT_DIR` is read-only (NixOS): runtime only, gone after a reboot.
pub const TRANSIENT_UNIT_DIR: &str = "/run/systemd/system";
pub const UNITS: [&str; 2] = [
    "stutter-validation-runner.service",
    "stutter-validation-resume.service",
];
const RUNNER_UNIT: &[u8] =
    include_bytes!("../../packaging/systemd/stutter-validation-runner.service");
const RESUME_UNIT: &[u8] =
    include_bytes!("../../packaging/systemd/stutter-validation-resume.service");
/// Written by the host's declarative configuration (never by the campaign): the root-owned
/// statement that units and `STATE_ROOT` persist across reboots.
pub const PERSISTENCE_MARKER: &str = "/etc/stutter-validation/persistent-runner-v1.json";
pub const MARKER_CONTRACT_VERSION: u32 = 1;

/// How the units that survive (or do not survive) a reboot come to exist.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallMode {
    /// `/etc/systemd/system` is writable: the installer writes persistent units itself.
    WritablePersistent,
    /// The host declares the units and a persistent state root and proves it with a trusted
    /// marker; the installer leaves the unit definitions alone.
    ExternallyManagedPersistent,
    /// Runtime-only units: nothing survives a reboot, so rebooting is forbidden.
    Transient,
}

impl InstallMode {
    pub fn persistent(self) -> bool {
        self != Self::Transient
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistenceMarker {
    contract_version: u32,
    state_root: String,
    services: Vec<String>,
    repository: String,
}

/// Installation destinations under a root directory (`/` for real installs).
#[derive(Clone, Debug)]
pub struct Layout {
    pub root: PathBuf,
    /// The only owner the persistence marker (and the directories above it) may have.
    pub trusted_uid: u32,
}

impl Layout {
    pub fn system() -> Self {
        Self {
            root: PathBuf::from("/"),
            trusted_uid: 0,
        }
    }
    fn under(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }
    pub fn runner(&self) -> PathBuf {
        self.under(RUNNER_INSTALL_PATH)
    }
    pub fn campaign_state(&self, campaign_id: &str) -> PathBuf {
        self.under(STATE_ROOT).join(campaign_id)
    }
    pub fn current_link(&self) -> PathBuf {
        self.under(STATE_ROOT).join("current")
    }
    /// The directory units are installed to and whether it survives a reboot. A unit directory
    /// that cannot be written (a symlink into a read-only store) falls back to the runtime one.
    pub fn unit_dir(&self) -> (PathBuf, bool) {
        let persistent = self.under(UNIT_DIR);
        if writable_directory(&persistent) {
            (persistent, true)
        } else {
            (self.under(TRANSIENT_UNIT_DIR), false)
        }
    }
    pub fn unit(&self, name: &str) -> PathBuf {
        self.unit_dir().0.join(name)
    }

    /// Chooses the install mode. The decision rests on files only root can write; nothing the
    /// campaign user supplies can claim persistence.
    pub fn install_mode(&self, repository: &Path) -> InstallMode {
        if self.externally_managed(repository).is_ok() {
            InstallMode::ExternallyManagedPersistent
        } else if self.unit_dir().1 {
            InstallMode::WritablePersistent
        } else {
            InstallMode::Transient
        }
    }

    /// Why the host's persistence contract is not trusted, or `Ok` when it is.
    pub fn externally_managed(&self, repository: &Path) -> Result<(), String> {
        let marker = self.under(PERSISTENCE_MARKER);
        // Every directory above the marker must be controlled by the trusted user alone.
        let mut directory = self.root.clone();
        let relative = marker.strip_prefix(&self.root).map_err(|e| e.to_string())?;
        for component in relative.parent().into_iter().flat_map(Path::components) {
            directory.push(component);
            let meta =
                fs::metadata(&directory).map_err(|e| format!("{}: {e}", directory.display()))?;
            if meta.uid() != self.trusted_uid || meta.mode() & 0o022 != 0 {
                return Err(format!("{} is writable by others", directory.display()));
            }
        }
        // `fs::metadata` follows the symlink a declarative host points at an immutable store file.
        let meta = fs::metadata(&marker).map_err(|e| format!("persistence marker: {e}"))?;
        if !meta.is_file() || meta.uid() != self.trusted_uid || meta.mode() & 0o022 != 0 {
            return Err("the persistence marker is not a root-owned, unwritable file".to_owned());
        }
        let parsed: PersistenceMarker = serde_json::from_slice(
            &fs::read(&marker).map_err(|e| format!("read persistence marker: {e}"))?,
        )
        .map_err(|e| format!("persistence marker is corrupt: {e}"))?;
        if parsed.contract_version != MARKER_CONTRACT_VERSION {
            return Err("unsupported persistence contract version".to_owned());
        }
        if parsed.state_root != STATE_ROOT {
            return Err("the marker names a different state root".to_owned());
        }
        if parsed.services != UNITS {
            return Err("the marker names different services".to_owned());
        }
        let canonical = fs::canonicalize(repository).map_err(|e| format!("repository: {e}"))?;
        if Path::new(&parsed.repository) != canonical {
            return Err("the marker authorizes a different repository".to_owned());
        }
        for unit in UNITS {
            if !self.under(UNIT_DIR).join(unit).is_file() {
                return Err(format!("{unit} is not defined by the host"));
            }
        }
        Ok(())
    }
}

/// Can files be created in `dir` (creating it if needed)? Probed, not guessed: a symlink into a
/// read-only filesystem looks like a directory.
fn writable_directory(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".stutter-probe-{}", std::process::id()));
    let writable = fs::File::create(&probe).is_ok();
    let _ = fs::remove_file(&probe);
    writable
}

/// Home directory of `uid` from a passwd-format file.
pub fn home_of(passwd: &str, uid: u32) -> Option<PathBuf> {
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.len() >= 6 && fields[2].parse::<u32>() == Ok(uid)).then(|| PathBuf::from(fields[5]))
    })
}

/// A path safe to put in a unit file: no whitespace, quotes, backslashes or specifiers.
fn unit_safe(path: &Path) -> bool {
    path.to_str().is_some_and(|text| {
        text.starts_with('/')
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+'))
    })
}

/// The service keeps `ProtectHome=read-only`; the suites it launches write their results under
/// the repository's `.llm-runs` and need the owner's cargo home for offline builds.
fn runner_dropin(repository: &Path, home: Option<&Path>) -> Result<String, String> {
    let mut paths = vec![repository.join(".llm-runs")];
    if let Some(cargo) = home.map(|h| h.join(".cargo")).filter(|c| c.is_dir()) {
        paths.push(cargo);
    }
    if let Some(bad) = paths.iter().find(|p| !unit_safe(p)) {
        return Err(format!(
            "{} cannot be expressed safely in a unit file",
            bad.display()
        ));
    }
    // The leading dash lets the unit start even when a path does not exist yet.
    let joined = paths
        .iter()
        .map(|p| format!("-{}", p.display()))
        .collect::<Vec<_>>()
        .join(" ");
    Ok(format!("[Service]\nReadWritePaths={joined}\n"))
}

/// What an install will do; computable (and testable) without touching the system.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallPlan {
    pub runner_source: PathBuf,
    pub runner_destination: PathBuf,
    pub units: Vec<(PathBuf, PathBuf)>,
    /// Exact compiled-in unit bytes checked against the repository during planning.
    pub unit_contents: Vec<Vec<u8>>,
    pub mode: InstallMode,
    pub authorization_destination: PathBuf,
    pub campaign_state: PathBuf,
    pub current_link: PathBuf,
    /// Units survive a reboot (so the resume service can run after one).
    pub persistent_units: bool,
    /// Drop-in for the runner service: the only writable paths under the read-only home.
    /// Absent when the host declares the service (and its writable paths) itself.
    pub dropin: Option<(PathBuf, String)>,
    pub authorization: Authorization,
}

/// Validates every input and derives the plan. `invoker_uid` is the real user who invoked
/// sudo; the authorization must name exactly that user as owner and the staged file must be
/// theirs, so one user cannot install an authorization for another.
pub fn plan_install(
    staged: &Path,
    repository: &Path,
    runner_source: &Path,
    invoker_uid: u32,
    layout: &Layout,
) -> Result<InstallPlan, String> {
    let metadata =
        fs::symlink_metadata(staged).map_err(|e| format!("stat staged authorization: {e}"))?;
    if !metadata.is_file() || metadata.uid() != invoker_uid {
        return Err(
            "the staged authorization must be a regular file owned by the invoking user".to_owned(),
        );
    }
    let authorization: Authorization = serde_json::from_slice(
        &fs::read(staged).map_err(|e| format!("read staged authorization: {e}"))?,
    )
    .map_err(|e| format!("staged authorization is corrupt: {e}"))?;
    authorization.validate_shape()?;
    if authorization.owner_uid != invoker_uid {
        return Err("the authorization owner is not the invoking user".to_owned());
    }
    let canonical = fs::canonicalize(repository).map_err(|e| format!("repository: {e}"))?;
    if Path::new(&authorization.repository) != canonical {
        return Err("the authorization names a different repository".to_owned());
    }
    let runner_bytes = fs::read(runner_source).map_err(|e| format!("read runner: {e}"))?;
    if sha256_hex(&runner_bytes) != authorization.runner_sha256 {
        return Err("the runner binary does not match the authorized digest".to_owned());
    }
    require_immutable_libraries(&runner_bytes).map_err(|reason| format!("runner: {reason}"))?;
    let mut authorization = authorization;
    let mode = layout.install_mode(&canonical);
    let persistent_units = mode.persistent();
    if !persistent_units {
        // Without a resume service that outlives a reboot, rebooting would strand the campaign.
        authorization.max_reboots = 0;
    }
    let (mut units, mut unit_contents, mut dropin) = (Vec::new(), Vec::new(), None);
    if mode != InstallMode::ExternallyManagedPersistent {
        let (unit_dir, _) = layout.unit_dir();
        let home = fs::read_to_string(layout.root.join("etc/passwd"))
            .ok()
            .and_then(|passwd| home_of(&passwd, invoker_uid));
        dropin = Some((
            unit_dir
                .join("stutter-validation-runner.service.d")
                .join("10-repository.conf"),
            runner_dropin(&canonical, home.as_deref())?,
        ));
        for unit in UNITS {
            let source = canonical.join("packaging/systemd").join(unit);
            let expected = match unit {
                "stutter-validation-runner.service" => RUNNER_UNIT,
                "stutter-validation-resume.service" => RESUME_UNIT,
                _ => return Err(format!("{unit} has no compiled validation template")),
            };
            let contents = match fs::read(&source) {
                Ok(contents) => contents,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(format!(
                        "{} is missing from the repository",
                        source.display()
                    ));
                }
                Err(error) => return Err(format!("{}: {error}", source.display())),
            };
            if contents != expected {
                return Err(format!(
                    "{} differs from the runner's compiled validation unit",
                    source.display()
                ));
            }
            units.push((source, unit_dir.join(unit)));
            unit_contents.push(expected.to_vec());
        }
    }
    Ok(InstallPlan {
        runner_source: runner_source.to_path_buf(),
        runner_destination: layout.runner(),
        units,
        unit_contents,
        mode,
        authorization_destination: layout
            .campaign_state(&authorization.campaign_id)
            .join("authorization.json"),
        campaign_state: layout.campaign_state(&authorization.campaign_id),
        current_link: layout.current_link(),
        persistent_units,
        dropin,
        authorization,
    })
}

fn install_bytes(bytes: &[u8], destination: &Path, mode: u32) -> std::io::Result<()> {
    crate::secure_output::atomic_write(
        destination,
        bytes,
        mode,
        (crate::sys::effective_uid() == 0).then_some((0, 0)),
    )
}

/// Applies the plan. With `activate` it also reloads systemd and enables the services; tests and
/// dry runs install files only.
pub fn execute(plan: &InstallPlan, activate: bool) -> Result<(), String> {
    let io = |what: &str, error: std::io::Error| format!("{what}: {error}");
    let runner_bytes = fs::read(&plan.runner_source).map_err(|e| io("read runner", e))?;
    if sha256_hex(&runner_bytes) != plan.authorization.runner_sha256 {
        return Err("the runner changed after authorization; refusing installation".to_owned());
    }
    if plan.units.len() != plan.unit_contents.len() {
        return Err("the planned unit list is incomplete".to_owned());
    }
    refuse_pending_resume(&plan.current_link)?;
    refuse_replacing_a_live_campaign(&plan.current_link, &plan.campaign_state)?;
    let owner = (crate::sys::effective_uid() == 0).then_some((0, 0));
    let mut destinations: Vec<&Path> = vec![&plan.runner_destination];
    destinations.extend(
        plan.units
            .iter()
            .map(|(_, destination)| destination.as_path()),
    );
    if let Some((path, _)) = &plan.dropin {
        destinations.push(path);
    }
    for destination in destinations {
        let parent = destination
            .parent()
            .ok_or_else(|| "install destination has no parent".to_owned())?;
        crate::secure_output::prepare_absolute_directory(parent, owner, 0o755)
            .map_err(|e| io("prepare install directory", e))?;
    }
    install_bytes(&runner_bytes, &plan.runner_destination, 0o755)
        .map_err(|e| io("install runner", e))?;
    for ((_, destination), contents) in plan.units.iter().zip(&plan.unit_contents) {
        install_bytes(contents, destination, 0o644).map_err(|e| io("install unit", e))?;
    }
    if let Some((path, body)) = &plan.dropin {
        install_bytes(body.as_bytes(), path, 0o644).map_err(|e| io("install unit drop-in", e))?;
    }
    crate::secure_output::prepare_absolute_directory(&plan.campaign_state, owner, 0o700)
        .map_err(|e| io("create state directory", e))?;
    let body = serde_json::to_vec_pretty(&plan.authorization).map_err(|e| e.to_string())?;
    crate::secure_output::atomic_write(
        &plan.authorization_destination,
        &body,
        0o600,
        (crate::sys::effective_uid() == 0).then_some((0, 0)),
    )
    .map_err(|e| io("write authorization", e))?;
    // `current` decides which campaign may wake after a reboot, so it is replaced in one rename:
    // there is no instant at which it is missing.
    replace_link(&plan.campaign_state, &plan.current_link).map_err(|e| io("link current", e))?;
    if activate {
        // A host that declares the units owns their definitions: nothing to reload or enable.
        let mut steps = Vec::new();
        if plan.mode != InstallMode::ExternallyManagedPersistent {
            steps.push(vec!["daemon-reload"]);
            if plan.persistent_units {
                steps.push(vec!["enable", "stutter-validation-runner.service"]);
            }
        }
        // A reinstall (new pinned binaries for the release candidate) must replace the
        // authorization the running service already loaded.
        steps.push(vec!["restart", "stutter-validation-runner.service"]);
        if plan.mode == InstallMode::WritablePersistent {
            steps.push(vec!["enable", "stutter-validation-resume.service"]);
        }
        for arguments in steps {
            let status = Command::new("systemctl")
                .args(&arguments)
                .status()
                .map_err(|e| io("systemctl", e))?;
            if !status.success() {
                return Err(format!("systemctl {} failed", arguments.join(" ")));
            }
        }
    }
    Ok(())
}

/// Freezes the boot candidates into the authorization at install time, as root, from what the
/// bootloader reports. Whatever boot fields the (user-staged) file carried are overwritten, so
/// the campaign user cannot choose which entries may be booted.
pub fn apply_boot_discovery(
    authorization: &mut Authorization,
    adapter: &dyn crate::boot::BootAdapter,
) -> Result<(), String> {
    let entries = adapter.discover_entries()?;
    let candidates = crate::boot::distinct_candidates(&entries);
    let original = adapter.default_entry()?.or(adapter.current_entry()?);
    let mut allowed = candidates
        .iter()
        .map(|entry| entry.id.clone())
        .collect::<Vec<_>>();
    // Returning to the original entry must always be possible, even if it duplicates a kernel.
    if let Some(original) = &original
        && !allowed.contains(original)
    {
        allowed.push(original.clone());
    }
    let cap = authorization.max_reboots;
    let budget = u32::try_from(candidates.len())
        .unwrap_or(u32::MAX)
        .saturating_add(authorization.reboot_slack);
    authorization.max_reboots = budget.min(cap);
    authorization.original_boot_entry = original;
    authorization.allowed_boot_entries = allowed;
    authorization.validate_shape()
}

/// A campaign that is about to resume after a reboot is not replaced underneath itself.
fn refuse_pending_resume(current_link: &Path) -> Result<(), String> {
    let path = current_link.join("boot-state.json");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let state: crate::state::RunnerState =
        serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    if state.resume_pending || state.pending_boot_entry.is_some() {
        return Err(format!(
            "campaign {} has a pending reboot or resume; finish or cancel it first",
            state.campaign_id
        ));
    }
    Ok(())
}

/// Another campaign that has made a privileged request and was not cancelled may still be executing: the runner cannot
/// tell, so the operator says so by cancelling it. Reinstalling the current campaign is not a replacement.
fn refuse_replacing_a_live_campaign(current_link: &Path, incoming: &Path) -> Result<(), String> {
    let told = |e: std::io::Error| format!("{}: {e}", current_link.display());
    let current = match fs::read_link(current_link) {
        Ok(current) => current,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(told(error)),
    };
    if current == incoming {
        return Ok(());
    }
    let acted = match fs::read_dir(current_link.join("privileged-receipts")) {
        Ok(entries) => entries.count() > 0,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(told(error)),
    };
    if !acted {
        return Ok(());
    }
    let cancelled = match fs::read(current_link.join("boot-state.json")) {
        Ok(bytes) => {
            serde_json::from_slice::<crate::state::RunnerState>(&bytes)
                .map_err(|e| format!("{}: {e}", current_link.display()))?
                .cancelled
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(told(error)),
    };
    if cancelled {
        return Ok(());
    }
    Err(format!(
        "the current campaign at {} has made privileged requests and is not cancelled; cancel it first",
        current.display()
    ))
}

/// Points `link` at `target` atomically and durably.
fn replace_link(target: &Path, link: &Path) -> std::io::Result<()> {
    crate::secure_output::atomic_symlink(target, link)
}
