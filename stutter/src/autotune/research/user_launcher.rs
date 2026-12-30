//! Fixed user-manager request for the Steam launch helper. Encoding this request grants no
//! authority: the caller must first authenticate the user manager, establish an idle window,
//! persist the launch transaction, and handle a lost acknowledgement without replay.
//!
//! This only starts Steam's client command. It does not own, stop, or attest a detached game tree.
use std::{
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

use super::{AttemptSlot, ResearchIntentV1};
use crate::integrations::dbus::Writer;

pub const START_SIGNATURE: &str = "ssa(sv)a(sa(sv))";

#[derive(Debug, PartialEq, Eq)]
pub struct UserLaunchRequest {
    pub unit_name: String,
    pub body: Vec<u8>,
}

/// A fixed system Steam entry point, never a command selected through campaign IPC.
pub struct VerifiedSteamExecutable(PathBuf);

impl VerifiedSteamExecutable {
    pub fn inspect() -> anyhow::Result<Self> {
        let executable = std::fs::canonicalize("/run/current-system/sw/bin/steam")?;
        let meta = std::fs::metadata(&executable)?;
        anyhow::ensure!(
            executable.starts_with("/nix/store")
                && meta.is_file()
                && meta.uid() == 0
                && meta.mode() & 0o222 == 0
                && meta.mode() & 0o111 != 0,
            "Steam entry point is not immutable root-owned executable code"
        );
        text_path(&executable)?;
        Ok(Self(executable))
    }
}

/// Only paths read from the frozen, re-attested Steam client in the active graphical session.
pub struct VerifiedSessionEnvironment {
    uid: u32,
    home: PathBuf,
    runtime: PathBuf,
    runtime_device: u64,
    runtime_inode: u64,
    verified_at: std::time::Instant,
}

impl VerifiedSessionEnvironment {
    pub fn inspect(
        intent: &ResearchIntentV1,
        steamapps: &Path,
        manifest: &Path,
    ) -> anyhow::Result<Self> {
        intent.validate()?;
        let uid = crate::syscall::geteuid();
        anyhow::ensure!(uid != 0 && uid == intent.uid, "wrong session owner");
        anyhow::ensure!(
            crate::telemetry::identity::read_boot_id()? == intent.boot_id
                && super::host::active_wayland_session(uid)? == intent.session_id,
            "graphical session changed"
        );
        let libraries = super::discover_steam_libraries(steamapps, uid)?;
        let inventory = super::inspect_proton_inventory(manifest, steamapps, &libraries, uid)?;
        anyhow::ensure!(
            inventory.steam_client.as_ref() == Some(&intent.steam_client)
                && intent
                    .tools
                    .iter()
                    .all(|tool| inventory.eligible_path(tool).is_some()),
            "Steam or Proton identity changed"
        );
        let client = intent
            .steam_client
            .process
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Steam process is unavailable"))?;
        let paths = super::session_env::read_session_paths(Path::new("/proc"), client, uid)?;
        let verified_at = std::time::Instant::now();
        anyhow::ensure!(
            crate::telemetry::identity::read_boot_id()? == intent.boot_id
                && super::host::active_wayland_session(uid)? == intent.session_id,
            "graphical session changed"
        );
        Ok(Self {
            uid,
            home: paths.home,
            runtime: paths.runtime,
            runtime_device: paths.runtime_device,
            runtime_inode: paths.runtime_inode,
            verified_at,
        })
    }

    /// The present host's own session, for read-only questions asked of the user manager (a historical settlement's unit lookup).
    /// Unlike `inspect` it needs no running, logged-in Steam client: the runtime directory is the invoking user's own, verified
    /// directly, and the manager behind it is still authenticated by its own process identity afterwards. It is never used to launch.
    pub fn inspect_present(intent: &ResearchIntentV1) -> anyhow::Result<Self> {
        let uid = crate::syscall::geteuid();
        let boot_id = crate::telemetry::identity::read_boot_id()?;
        let session_id = super::host::active_wayland_session(uid)?;
        Self::present_in(
            intent,
            (uid, &boot_id, &session_id),
            PathBuf::from(format!("/run/user/{uid}")),
        )
    }

    /// `inspect_present` over what was observed of the host. Of the intent it reads only whose it is and which boot
    /// and session: the frozen Steam client and tools have no say.
    fn present_in(
        intent: &ResearchIntentV1,
        (uid, boot_id, session_id): (u32, &str, &str),
        runtime: PathBuf,
    ) -> anyhow::Result<Self> {
        use std::os::unix::fs::MetadataExt as _;
        anyhow::ensure!(uid != 0 && uid == intent.uid, "wrong session owner");
        anyhow::ensure!(
            boot_id == intent.boot_id && session_id == intent.session_id,
            "graphical session changed"
        );
        let dir = std::fs::File::from(crate::syscall::open_dir_no_symlinks(&runtime)?);
        let meta = dir.metadata()?;
        anyhow::ensure!(
            meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
            "the user runtime directory is not private to this user"
        );
        Ok(Self {
            uid,
            home: PathBuf::new(),
            runtime,
            runtime_device: meta.dev(),
            runtime_inode: meta.ino(),
            verified_at: std::time::Instant::now(),
        })
    }

    pub(super) fn runtime_identity(&self) -> (u32, &Path, u64, u64, std::time::Instant) {
        (
            self.uid,
            &self.runtime,
            self.runtime_device,
            self.runtime_inode,
            self.verified_at,
        )
    }
}

fn normal_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
}

fn text_path(path: &Path) -> anyhow::Result<&str> {
    anyhow::ensure!(
        normal_absolute(path),
        "launch path is not absolute and normalized"
    );
    let text = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("launch path is not UTF-8"))?;
    anyhow::ensure!(
        text.len() <= 4096 && !text.bytes().any(|b| b == 0 || b.is_ascii_control()),
        "invalid launch path"
    );
    Ok(text)
}

// D-Bus array lengths exclude the padding before the first element. Struct elements are
// eight-byte aligned, including empty arrays (see the existing bounded wire reader).
pub(super) fn array(writer: &mut Writer, alignment: usize, append: impl FnOnce(&mut Writer)) {
    writer.align(4);
    let length_at = writer.buf.len();
    writer.u32(0);
    writer.align(alignment);
    let start = writer.buf.len();
    append(writer);
    let length = (writer.buf.len() - start) as u32;
    writer.buf[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
}

pub(super) fn property(
    writer: &mut Writer,
    name: &str,
    signature: &str,
    append: impl FnOnce(&mut Writer),
) {
    writer.align(8);
    writer.string(name);
    writer.signature(signature);
    append(writer);
}

/// Re-attest the fixed Steam entry point and current user session before preparing a request.
/// The returned bytes do not authorize or perform a D-Bus call.
pub fn prepare_from_host(
    intent: &ResearchIntentV1,
    slot: &AttemptSlot,
    steamapps: &Path,
    manifest: &Path,
) -> anyhow::Result<UserLaunchRequest> {
    intent.validate()?;
    let executable = VerifiedSteamExecutable::inspect()?;
    let session = VerifiedSessionEnvironment::inspect(intent, steamapps, manifest)?;
    prepare_user_launch(intent, slot, &executable, &session)
}

/// The unique transient unit name for one attempt; recovery derives the same name to bind records.
pub fn launch_unit_name(intent_digest: &str, index: u32, attempt: u8) -> anyhow::Result<String> {
    let prefix = intent_digest
        .get(..16)
        .ok_or_else(|| anyhow::anyhow!("invalid intent digest"))?;
    Ok(match attempt {
        0 => format!("stutter-research-{prefix}-{index:04}.service"),
        attempt => format!("stutter-research-{prefix}-{index:04}r{attempt}.service"),
    })
}

/// Encode the only permitted transient command, with no shell or caller-selected arguments.
/// Both source and session witnesses must be freshly re-attested before sending the request.
/// What a launch is for. A native benchmark run asks the game for its built-in benchmark; a CP-LONG attempt is ordinary
/// gameplay, driven by the authorized route, and must never ask for the benchmark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchPurpose {
    NativeBenchmark,
    LongGameplay,
}

/// Whether the intent is a long study: its attempts are bounded by the long window it froze, inside a child study.
pub fn is_long_study(intent: &ResearchIntentV1) -> bool {
    intent.child_study_sha256.is_some()
        && intent.long_attempt_seconds == Some(intent.max_attempt_seconds)
}

/// The purpose the frozen intent gives its launches. A long study without an authorized work unit launches nothing: it is
/// never turned into a benchmark.
pub fn launch_purpose(intent: &ResearchIntentV1) -> anyhow::Result<LaunchPurpose> {
    if !is_long_study(intent) {
        return Ok(LaunchPurpose::NativeBenchmark);
    }
    anyhow::ensure!(
        intent.long_work_unit.is_some(),
        "BlockedNoComparableLongWorkUnit"
    );
    Ok(LaunchPurpose::LongGameplay)
}

pub fn prepare_user_launch(
    intent: &ResearchIntentV1,
    slot: &AttemptSlot,
    steam_executable: &VerifiedSteamExecutable,
    session: &VerifiedSessionEnvironment,
) -> anyhow::Result<UserLaunchRequest> {
    let digest = intent.digest()?;
    anyhow::ensure!(
        slot.study_sha256 == digest
            && slot.index < intent.max_attempts
            && intent.tools.iter().any(|tool| tool.source == slot.arm),
        "launch is outside the frozen schedule"
    );
    let executable = text_path(&steam_executable.0)?;
    anyhow::ensure!(
        steam_executable.0.starts_with("/nix/store"),
        "Steam executable is outside the Nix store"
    );
    anyhow::ensure!(
        session.uid == intent.uid
            && session.verified_at.elapsed() <= std::time::Duration::from_secs(3),
        "session observation is stale or belongs to another user"
    );
    let home = text_path(&session.home)?;
    let runtime_text = text_path(&session.runtime)?;
    anyhow::ensure!(
        runtime_text == format!("/run/user/{}", intent.uid),
        "wrong user runtime directory"
    );
    let name = launch_unit_name(&digest, slot.index, slot.attempt)?;
    let mut args = [executable, "-applaunch", "1091500", "--launcher-skip"]
        .map(str::to_owned)
        .to_vec();
    if launch_purpose(intent)? == LaunchPurpose::NativeBenchmark {
        args.push("-benchmark".to_owned());
    }
    let environment = [
        format!("HOME={home}"),
        format!("XDG_RUNTIME_DIR={runtime_text}"),
        format!("DBUS_SESSION_BUS_ADDRESS=unix:path={runtime_text}/bus"),
        "PATH=/run/current-system/sw/bin".to_owned(),
    ];
    let mut writer = Writer::default();
    writer.string(&name);
    writer.string("fail");
    array(&mut writer, 8, |writer| {
        property(writer, "Type", "s", |writer| writer.string("exec"));
        property(writer, "NoNewPrivileges", "b", |writer| writer.bool(true));
        // The unprivileged user manager cannot drop the bounding set (it lacks CAP_SETPCAP, so a
        // CapabilityBoundingSet property fails the unit with status 218/CAPABILITIES, observed on a
        // real session). NoNewPrivileges plus empty ambient capabilities leave a non-root exec with
        // none.
        property(writer, "AmbientCapabilities", "t", |writer| writer.u64(0));
        property(writer, "KillMode", "s", |writer| {
            writer.string("control-group")
        });
        property(writer, "RuntimeMaxUSec", "t", |writer| {
            writer.u64(u64::from(intent.max_attempt_seconds) * 1_000_000)
        });
        property(writer, "Environment", "as", |writer| {
            writer.string_array(&environment)
        });
        property(writer, "ExecStart", "a(sasb)", |writer| {
            array(writer, 8, |writer| {
                writer.align(8);
                writer.string(executable);
                writer.string_array(&args);
                writer.bool(false);
            });
        });
    });
    array(&mut writer, 8, |_| {});
    anyhow::ensure!(writer.buf.len() <= 16 * 1024, "launch request is too large");
    Ok(UserLaunchRequest {
        unit_name: name,
        body: writer.buf,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::dbus::{Value, fake_reader};

    /// The bytes the user manager receives: a benchmark run asks for the benchmark; a long gameplay attempt must not, and
    /// a long study without an authorized unit launches nothing at all.
    #[test]
    fn only_a_native_benchmark_launch_asks_for_the_benchmark() {
        let executable =
            VerifiedSteamExecutable(PathBuf::from("/nix/store/fixture-steam/bin/steam"));
        let request = |intent: &ResearchIntentV1| {
            let slot = AttemptSlot {
                study_sha256: intent.digest().unwrap(),
                context_sha256: "e".repeat(64),
                index: 0,
                arm: intent.tools[0].source,
                attempt: 0,
            };
            let session = VerifiedSessionEnvironment {
                uid: intent.uid,
                home: "/home/fixture".into(),
                runtime: format!("/run/user/{}", intent.uid).into(),
                runtime_device: 1,
                runtime_inode: 2,
                verified_at: std::time::Instant::now(),
            };
            prepare_user_launch(intent, &slot, &executable, &session)
        };
        let asks = |body: &[u8]| body.windows(10).any(|w| w == b"-benchmark");
        let mut intent = super::super::tests::intent();
        assert_eq!(
            launch_purpose(&intent).unwrap(),
            LaunchPurpose::NativeBenchmark
        );
        assert!(asks(&request(&intent).unwrap().body));

        intent.child_study_sha256 = Some("c".repeat(64));
        intent.long_attempt_seconds = Some(1800);
        intent.max_attempt_seconds = 1800;
        assert!(
            request(&intent).is_err(),
            "a long study without a unit launches nothing"
        );
        intent.long_work_unit = Some(crate::autotune::research::long_session::LongWorkUnit {
            id: "save-a-route-1".into(),
            duration_seconds: 1200,
            definition_sha256: "a".repeat(64),
            route_sha256: "b".repeat(64),
            script_sha256: "c".repeat(64),
            helper_sha256: None,
            destination_sha256: None,
            scene: None,
        });
        assert_eq!(
            launch_purpose(&intent).unwrap(),
            LaunchPurpose::LongGameplay
        );
        let body = request(&intent).unwrap().body;
        assert!(!asks(&body));
        assert!(body.windows(15).any(|w| w == b"--launcher-skip"));
    }

    #[test]
    fn request_contains_only_the_frozen_fixed_command_and_unprivileged_properties() {
        let intent = super::super::tests::intent();
        assert_eq!(START_SIGNATURE, "ssa(sv)a(sa(sv))");
        let slot = AttemptSlot {
            study_sha256: intent.digest().unwrap(),
            context_sha256: "e".repeat(64),
            index: 0,
            arm: intent.tools[0].source,
            attempt: 0,
        };
        let executable =
            VerifiedSteamExecutable(PathBuf::from("/nix/store/fixture-steam/bin/steam"));
        let session = VerifiedSessionEnvironment {
            uid: intent.uid,
            home: "/home/fixture".into(),
            runtime: format!("/run/user/{}", intent.uid).into(),
            runtime_device: 1,
            runtime_inode: 2,
            verified_at: std::time::Instant::now(),
        };
        let request = prepare_user_launch(&intent, &slot, &executable, &session).unwrap();
        let mut reader = fake_reader(&request.body);
        assert_eq!(reader.value("s").unwrap(), Value::Str(request.unit_name));
        assert_eq!(reader.value("s").unwrap(), Value::Str("fail".into()));
        let Value::Array(properties) = reader.value("a(sv)").unwrap() else {
            panic!("properties")
        };
        let property = |name: &str| {
            properties
                .iter()
                .find_map(|entry| match entry {
                    Value::Struct(fields) if fields.first() == Some(&Value::Str(name.into())) => {
                        fields.get(1)
                    }
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(
            property("NoNewPrivileges"),
            &Value::Variant(Box::new(Value::Bool(true)))
        );
        assert_eq!(
            property("AmbientCapabilities"),
            &Value::Variant(Box::new(Value::U64(0)))
        );
        let expected_args = [
            executable.0.to_str().unwrap(),
            "-applaunch",
            "1091500",
            "--launcher-skip",
            "-benchmark",
        ]
        .map(|arg| Value::Str(arg.into()))
        .to_vec();
        assert_eq!(
            property("ExecStart"),
            &Value::Variant(Box::new(Value::Array(vec![Value::Struct(vec![
                Value::Str(executable.0.to_str().unwrap().into()),
                Value::Array(expected_args),
                Value::Bool(false)
            ])])))
        );
        assert_eq!(reader.value("a(sa(sv))").unwrap(), Value::Array(vec![]));
        assert_eq!(reader.pos, request.body.len());
        assert!(
            prepare_user_launch(
                &intent,
                &slot,
                &VerifiedSteamExecutable(PathBuf::from("/tmp/steam")),
                &session
            )
            .is_err()
        );
        assert!(
            prepare_user_launch(
                &intent,
                &slot,
                &executable,
                &VerifiedSessionEnvironment {
                    uid: intent.uid,
                    home: session.home.clone(),
                    runtime: "/run/user/0".into(),
                    runtime_device: 1,
                    runtime_inode: 2,
                    verified_at: std::time::Instant::now()
                }
            )
            .is_err()
        );
        let mut other = slot.clone();
        other.study_sha256 = "f".repeat(64);
        assert!(prepare_user_launch(&intent, &other, &executable, &session).is_err());
        let stale = VerifiedSessionEnvironment {
            uid: intent.uid,
            home: session.home.clone(),
            runtime: session.runtime.clone(),
            runtime_device: 1,
            runtime_inode: 2,
            verified_at: std::time::Instant::now() - std::time::Duration::from_secs(4),
        };
        assert!(prepare_user_launch(&intent, &slot, &executable, &stale).is_err());
        let mut invalid_intent = intent;
        invalid_intent.uid = 0;
        assert!(
            prepare_from_host(
                &invalid_intent,
                &slot,
                Path::new("/unused"),
                Path::new("/unused")
            )
            .is_err()
        );
    }

    /// Steam restarting, updating or being signed out, or a tool no longer matching, must not leave a started
    /// attempt unobservable.
    #[test]
    fn a_present_session_is_observed_whatever_steam_and_the_tools_have_become() {
        use std::os::unix::fs::PermissionsExt as _;
        let mut intent = super::super::tests::intent();
        let uid = crate::syscall::geteuid();
        intent.uid = uid;
        intent.steam_client.process = None;
        intent.tools.clear();
        let dir = tempfile::tempdir().unwrap();
        let runtime = std::fs::canonicalize(dir.path()).unwrap();
        let mode = |mode| {
            std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o700);
        let observe = |boot: &str, session: &str| {
            VerifiedSessionEnvironment::present_in(&intent, (uid, boot, session), runtime.clone())
        };
        let (boot, session) = (intent.boot_id.clone(), intent.session_id.clone());
        assert!(observe(&boot, &session).is_ok());
        // Launch authentication would refuse this intent outright; it is another boot or session that stops this.
        assert!(intent.validate().is_err());
        assert!(observe("another-boot", &session).is_err());
        assert!(observe(&boot, "another-session").is_err());
        mode(0o755);
        assert!(observe(&boot, &session).is_err());
    }
}
