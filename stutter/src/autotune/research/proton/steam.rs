use std::{
    fs::File,
    io::Read,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
    path::{Component, Path},
};

use super::{
    super::vdf::VdfDocument,
    EXPERIMENTAL_APP_ID, MAX_LAB_MANIFEST, MAX_STEAM_MANIFEST, MAX_STEAM_MANIFEST_COUNT,
    MAX_STEAM_MANIFEST_SCAN_BYTES, ProtonBlockReason, ProtonCandidate, ProtonEligibility,
    ProtonInventory, ProtonSource, ResearchTool, SteamUpdateStatus,
    custom::custom_candidates,
    steam_client::{inspect_steam_client_identity, stable_proton_version},
    tool::{ToolSpec, inspect_tool_directory, read_trusted_file, string},
};

struct SteamAppManifest {
    app_id: u32,
    name: String,
    install_dir: String,
    build_id: u64,
    update_status: SteamUpdateStatus,
    sha256: String,
    bytes: u64,
}

fn read_steam_appmanifest(
    steamapps: &Path,
    owner_uid: u32,
    app_id: u32,
) -> anyhow::Result<Option<SteamAppManifest>> {
    let dir = crate::syscall::open_dir_no_symlinks(steamapps)?;
    anyhow::ensure!(
        File::from(dir.try_clone()?).metadata()?.uid() == owner_uid,
        "SteamApps directory owner mismatch"
    );
    let path = format!("appmanifest_{app_id}.acf");
    let file = match crate::syscall::openat_nofollow(dir.as_fd(), &path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let before = file.metadata()?;
    anyhow::ensure!(
        before.is_file()
            && before.uid() == owner_uid
            && before.nlink() == 1
            && before.len() <= MAX_STEAM_MANIFEST,
        "untrusted Steam Proton manifest"
    );
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_STEAM_MANIFEST + 1)
        .read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    anyhow::ensure!(
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.len() == after.len()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec(),
        "Steam Proton manifest changed while reading"
    );
    let document = VdfDocument::parse(&bytes)?;
    anyhow::ensure!(
        document.name == "appstate",
        "unexpected Steam Proton manifest root"
    );
    let root = document.root_object()?;
    let number = |key: &str| {
        string(root, key).and_then(|value| {
            (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| value.parse::<u64>().ok())
                .flatten()
        })
    };
    anyhow::ensure!(
        number("appid") == Some(u64::from(app_id)),
        "Steam Proton AppID mismatch"
    );
    let name = string(root, "name").unwrap_or_default().to_owned();
    let install_dir = string(root, "installdir").unwrap_or_default().to_owned();
    let build_id = number("buildid").unwrap_or_default();
    anyhow::ensure!(build_id != 0, "Steam Proton build ID is missing");
    let update = classify_update(
        build_id,
        UpdateFields {
            state_flags: number("stateflags"),
            target: number("targetbuildid"),
            download: (number("bytestodownload"), number("bytesdownloaded")),
            stage: (number("bytestostage"), number("bytesstaged")),
        },
    );
    Ok(Some(SteamAppManifest {
        app_id,
        name,
        install_dir,
        build_id,
        update_status: update,
        sha256: stutter_core::hash::sha256_hex(&bytes),
        bytes: bytes.len() as u64,
    }))
}

/// The Steam Linux Runtime the Valve tools run inside (their manifests require it). It is updated on its own,
/// so its build is part of what a tool's identity names.
const RUNTIME_APP_ID: u32 = 4_183_110;

fn runtime_build_id(steamapps: &Path, owner_uid: u32) -> anyhow::Result<Option<u64>> {
    Ok(
        read_steam_appmanifest(steamapps, owner_uid, RUNTIME_APP_ID)?
            .map(|runtime| runtime.build_id),
    )
}

fn installed_steam_app_ids(steamapps: &Path, owner_uid: u32) -> anyhow::Result<Vec<u32>> {
    let dir = crate::syscall::open_dir_no_symlinks(steamapps)?;
    let metadata = File::from(dir.try_clone()?).metadata()?;
    anyhow::ensure!(
        metadata.is_dir() && metadata.uid() == owner_uid,
        "SteamApps directory owner mismatch"
    );
    let path = format!("/proc/self/fd/{}", dir.as_raw_fd());
    let mut app_ids = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("SteamApps contains a non-UTF-8 entry"))?;
        let Some(id) = name
            .strip_prefix("appmanifest_")
            .and_then(|name| name.strip_suffix(".acf"))
        else {
            continue;
        };
        anyhow::ensure!(
            !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()),
            "invalid Steam app manifest name"
        );
        app_ids.push(id.parse::<u32>()?);
        anyhow::ensure!(
            app_ids.len() <= MAX_STEAM_MANIFEST_COUNT,
            "too many Steam app manifests"
        );
    }
    app_ids.sort_unstable();
    app_ids.dedup();
    Ok(app_ids)
}

pub(super) fn inspect_valve_stable(
    steamapps: &Path,
    owner_uid: u32,
) -> anyhow::Result<ProtonCandidate> {
    let mut installed = Vec::new();
    let mut scanned_bytes = 0u64;
    for app_id in installed_steam_app_ids(steamapps, owner_uid)? {
        let Some(manifest) = read_steam_appmanifest(steamapps, owner_uid, app_id)? else {
            continue;
        };
        scanned_bytes = scanned_bytes
            .checked_add(manifest.bytes)
            .ok_or_else(|| anyhow::anyhow!("Steam manifest scan size overflow"))?;
        anyhow::ensure!(
            scanned_bytes <= MAX_STEAM_MANIFEST_SCAN_BYTES,
            "Steam manifest scan exceeds size limit"
        );
        let Some(version) = stable_proton_version(&manifest.name) else {
            continue;
        };
        anyhow::ensure!(
            Path::new(&manifest.install_dir).components().count() == 1
                && Path::new(&manifest.install_dir)
                    .components()
                    .all(|part| matches!(part, Component::Normal(_))),
            "unsafe Valve Proton Stable install directory"
        );
        let common = Path::new(steamapps).join("common");
        let common_fd = crate::syscall::open_dir_no_symlinks(&common)?;
        anyhow::ensure!(
            File::from(common_fd.try_clone()?).metadata()?.uid() == owner_uid,
            "Steam common directory owner mismatch"
        );
        let path = common.join(&manifest.install_dir);
        let provenance = serde_json::json!({
            "app_id": manifest.app_id,
            "build_id": manifest.build_id,
            "app_manifest_sha256": manifest.sha256,
            "runtime_build_id": runtime_build_id(steamapps, owner_uid)?,
        });
        let candidate = inspect_tool_directory(ToolSpec {
            source: ProtonSource::ValveStable,
            expected_id: "valve_stable",
            expected_version: version,
            compatibility_display_name: None,
            path: &path,
            owner_uid,
            immutable: false,
            provenance: &provenance,
            app_manifest_sha256: Some(&manifest.sha256),
        })?;
        installed.push((candidate, manifest.update_status));
    }
    match installed.len() {
        0 => Ok(ProtonCandidate::blocked(
            ProtonSource::ValveStable,
            ProtonBlockReason::NotInstalled,
        )),
        1 => {
            let (mut candidate, update) = installed.remove(0);
            if let Some(reason) = update_block(update) {
                candidate.eligibility = ProtonEligibility::Blocked(reason);
            }
            Ok(candidate)
        }
        _ => {
            let mut identities: Vec<_> = installed
                .into_iter()
                .filter_map(|(candidate, _)| candidate.tool)
                .collect();
            identities.sort_by(|left, right| left.identity_sha256.cmp(&right.identity_sha256));
            let identity_sha256 = stutter_core::hash::sha256_hex(&serde_json::to_vec(&identities)?);
            Ok(ProtonCandidate {
                source: ProtonSource::ValveStable,
                version: None,
                tool: Some(ResearchTool {
                    source: ProtonSource::ValveStable,
                    identity_sha256,
                }),
                eligibility: ProtonEligibility::Blocked(ProtonBlockReason::AmbiguousStableBuild),
                path: None,
            })
        }
    }
}

fn inspect_experimental(steamapps: &Path, owner_uid: u32) -> anyhow::Result<ProtonCandidate> {
    Ok(
        if let Some(manifest) = read_steam_appmanifest(steamapps, owner_uid, EXPERIMENTAL_APP_ID)? {
            anyhow::ensure!(
                manifest.name == "Proton Experimental"
                    && manifest.install_dir == "Proton - Experimental"
                    && Path::new(&manifest.install_dir).components().count() == 1
                    && Path::new(&manifest.install_dir)
                        .components()
                        .all(|item| matches!(item, Component::Normal(_))),
                "unexpected Proton Experimental manifest"
            );
            let common = Path::new(steamapps).join("common");
            let common_fd = crate::syscall::open_dir_no_symlinks(&common)?;
            anyhow::ensure!(
                File::from(common_fd.try_clone()?).metadata()?.uid() == owner_uid,
                "Steam common directory owner mismatch"
            );
            let path = common.join(&manifest.install_dir);
            let provenance = serde_json::json!({
                "app_id": EXPERIMENTAL_APP_ID,
                "build_id": manifest.build_id,
                "runtime_build_id": runtime_build_id(steamapps, owner_uid)?,
            });
            let mut candidate = inspect_tool_directory(ToolSpec {
                source: ProtonSource::ValveExperimental,
                expected_id: "proton_experimental",
                expected_version: "experimental",
                compatibility_display_name: None,
                path: &path,
                owner_uid,
                immutable: false,
                provenance: &provenance,
                app_manifest_sha256: Some(&manifest.sha256),
            })?;
            if let Some(reason) = update_block(manifest.update_status) {
                candidate.eligibility = ProtonEligibility::Blocked(reason);
            }
            candidate
        } else {
            ProtonCandidate::blocked(
                ProtonSource::ValveExperimental,
                ProtonBlockReason::NotInstalled,
            )
        },
    )
}

pub(super) fn merge_valve_candidates(
    source: ProtonSource,
    candidates: Vec<ProtonCandidate>,
) -> anyhow::Result<ProtonCandidate> {
    let mut present: Vec<_> = candidates
        .into_iter()
        .filter(|candidate| {
            candidate.eligibility != ProtonEligibility::Blocked(ProtonBlockReason::NotInstalled)
        })
        .collect();
    match present.len() {
        0 => Ok(ProtonCandidate::blocked(
            source,
            ProtonBlockReason::NotInstalled,
        )),
        1 => Ok(present.remove(0)),
        _ => {
            let mut identities: Vec<_> = present
                .into_iter()
                .map(|candidate| {
                    candidate
                        .tool
                        .ok_or_else(|| anyhow::anyhow!("installed Valve Proton lacks identity"))
                })
                .collect::<anyhow::Result<_>>()?;
            identities.sort_by(|left, right| left.identity_sha256.cmp(&right.identity_sha256));
            let identity_sha256 = stutter_core::hash::sha256_hex(&serde_json::to_vec(&identities)?);
            Ok(ProtonCandidate {
                source,
                version: None,
                tool: Some(ResearchTool {
                    source,
                    identity_sha256,
                }),
                eligibility: ProtonEligibility::Blocked(ProtonBlockReason::AmbiguousInstallations),
                path: None,
            })
        }
    }
}

/// Why a Valve tool whose manifest is not settled is not eligible: a positive sign of an update is `Updating`, and a state that
/// is neither that nor settled is `UpdateStateUnknown`, never reported as an update (Audit 36 section 7.3).
fn update_block(status: SteamUpdateStatus) -> Option<ProtonBlockReason> {
    match status {
        SteamUpdateStatus::NoPendingUpdateIndicated => None,
        SteamUpdateStatus::Updating => Some(ProtonBlockReason::Updating),
        SteamUpdateStatus::Unknown => Some(ProtonBlockReason::UpdateStateUnknown),
    }
}

/// Inventory all registered libraries while binding the Steam client to its primary directory.
pub(crate) fn inspect_proton_inventory(
    manifest_path: &Path,
    steamapps: &Path,
    libraries: &[std::path::PathBuf],
    owner_uid: u32,
) -> anyhow::Result<ProtonInventory> {
    anyhow::ensure!(owner_uid != 0, "Steam user must be unprivileged");
    anyhow::ensure!(
        manifest_path.parent() == Some(Path::new("/nix/store")),
        "Nix Proton manifest must be in /nix/store"
    );
    let store = crate::syscall::open_dir_no_symlinks(Path::new("/nix/store"))?;
    let manifest_name = manifest_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("invalid Proton manifest name"))?;
    let manifest = read_trusted_file(store.as_fd(), manifest_name, 0, MAX_LAB_MANIFEST, true)?;
    let mut candidates = custom_candidates(&manifest.bytes, 0, Path::new("/nix/store"))?;
    anyhow::ensure!(
        super::super::discover_steam_libraries(steamapps, owner_uid)? == libraries,
        "Steam libraries changed during inventory"
    );
    let mut experimental = Vec::new();
    let mut stable = Vec::new();
    for library in libraries {
        experimental.push(inspect_experimental(library, owner_uid)?);
        stable.push(inspect_valve_stable(library, owner_uid)?);
    }
    candidates.push(merge_valve_candidates(
        ProtonSource::ValveExperimental,
        experimental,
    )?);
    candidates.push(merge_valve_candidates(ProtonSource::ValveStable, stable)?);
    let steam_client = inspect_steam_client_identity(steamapps, owner_uid)?;
    anyhow::ensure!(
        super::super::discover_steam_libraries(steamapps, owner_uid)? == libraries,
        "Steam libraries changed during inventory"
    );
    let inventory = ProtonInventory {
        schema_version: 1,
        candidates,
        steam_client,
    };
    inventory.validate()?;
    Ok(inventory)
}

/// The manifest fields an update classification reads; an absent or malformed field is `None`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct UpdateFields {
    pub state_flags: Option<u64>,
    pub target: Option<u64>,
    pub download: (Option<u64>, Option<u64>),
    pub stage: (Option<u64>, Option<u64>),
}

/// Whether a Steam app has an update pending, from its manifest. The one predicate every manifest reader uses (Cyberpunk's
/// and the Proton tools'), so the two cannot drift apart (W05 RC-3). Steam leaves `TargetBuildID` at the installed build
/// once an update completes: only a different nonzero target is one still pending (Audit 36 section 7.3). A positive "no
/// pending update" needs the flags at exactly 4 (fully installed), a target that is zero or the installed build, and
/// equal download and stage totals; any field that is missing keeps the answer `Unknown`.
pub(crate) fn classify_update(build_id: u64, fields: UpdateFields) -> SteamUpdateStatus {
    let UpdateFields {
        state_flags,
        target,
        download,
        stage,
    } = fields;
    let pending_target = target.is_some_and(|value| value != 0 && value != build_id);
    if pending_target
        || state_flags.is_some_and(|flags| flags & 2 != 0)
        || matches!(download, (Some(total), Some(done)) if total != done)
        || matches!(stage, (Some(total), Some(done)) if total != done)
    {
        SteamUpdateStatus::Updating
    } else if state_flags == Some(4)
        && target.is_some_and(|value| value == 0 || value == build_id)
        && matches!(download, (Some(total), Some(done)) if total == done)
        && matches!(stage, (Some(total), Some(done)) if total == done)
    {
        SteamUpdateStatus::NoPendingUpdateIndicated
    } else {
        SteamUpdateStatus::Unknown
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;

    fn fields(
        flags: Option<u64>,
        target: Option<u64>,
        to_download: u64,
        downloaded: u64,
    ) -> UpdateFields {
        UpdateFields {
            state_flags: flags,
            target,
            download: (Some(to_download), Some(downloaded)),
            stage: (Some(0), Some(0)),
        }
    }

    /// W05 RC-3: the one predicate. A completed install whose target equals the installed build (or is zero) is
    /// positively no pending update; a different nonzero target, an update flag, or unequal totals is an update;
    /// anything missing stays unknown.
    #[test]
    fn the_one_update_predicate_classifies_flags_targets_and_totals() {
        use SteamUpdateStatus::{NoPendingUpdateIndicated as Clean, Unknown, Updating};
        let build = 777;
        assert_eq!(
            classify_update(build, fields(Some(4), Some(build), 5, 5)),
            Clean
        );
        assert_eq!(
            classify_update(build, fields(Some(4), Some(0), 5, 5)),
            Clean
        );
        assert_eq!(
            classify_update(build, fields(Some(4), Some(888), 5, 5)),
            Updating
        );
        assert_eq!(
            classify_update(build, fields(Some(6), Some(build), 5, 5)),
            Updating
        );
        assert_eq!(
            classify_update(build, fields(Some(4), Some(build), 5, 4)),
            Updating
        );
        let mut staged = fields(Some(4), Some(build), 5, 5);
        staged.stage = (Some(9), Some(3));
        assert_eq!(classify_update(build, staged), Updating);
        // Missing flags, missing target, other flag values and absent totals prove nothing.
        assert_eq!(
            classify_update(build, fields(None, Some(build), 5, 5)),
            Unknown
        );
        assert_eq!(classify_update(build, fields(Some(4), None, 5, 5)), Unknown);
        assert_eq!(
            classify_update(build, fields(Some(1), Some(build), 5, 5)),
            Unknown
        );
        let mut absent = fields(Some(4), Some(build), 5, 5);
        absent.download = (None, None);
        assert_eq!(classify_update(build, absent), Unknown);
    }
}

#[cfg(test)]
mod runtime_tests {
    #[test]
    fn a_runtime_update_changes_the_build_a_tool_identity_names() {
        let dir = tempfile::tempdir().unwrap();
        let uid = crate::syscall::geteuid();
        let steamapps = dir.path().canonicalize().unwrap();
        assert_eq!(super::runtime_build_id(&steamapps, uid).unwrap(), None);
        for build in [7_u64, 8] {
            std::fs::write(
                steamapps.join("appmanifest_4183110.acf"),
                format!(
                    r#""AppState" {{ "appid" "4183110" "buildid" "{build}" "StateFlags" "4" }}"#
                ),
            )
            .unwrap();
            assert_eq!(
                super::runtime_build_id(&steamapps, uid).unwrap(),
                Some(build)
            );
        }
    }
}
