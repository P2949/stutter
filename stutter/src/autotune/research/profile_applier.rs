//! Graphics-profile application inside a study-owned isolated prefix (PLAN section 6.1). The CPU
//! and GPU study profiles differ in the game's own settings, so a child study must be able to put a
//! frozen profile into the arm's `UserSettings.json`, prove by reading the file back that exactly
//! those settings changed, and restore the original bytes afterwards. The game's file stores each
//! option's `value`, and for list options also its `index`; the index of a value that was never
//! observed is not derivable, so such an edit is refused as `BlockedProfileMapping` and never
//! guessed. Nothing here touches Steam's own files or a prefix outside the study.

use std::{
    borrow::Cow,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use serde_json::Value;

const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;

/// A value to put into one option.
#[derive(Clone, Debug, PartialEq)]
pub enum Setting {
    Bool(bool),
    Int(i64),
    /// A list option: the value text and its observed `index` (`None` = never observed).
    Choice {
        value: Cow<'static, str>,
        index: Option<u32>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProfileEdit {
    pub group: &'static str,
    pub name: &'static str,
    pub to: Setting,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProfileSpec {
    pub name: &'static str,
    pub edits: Vec<ProfileEdit>,
}

/// Ray tracing off: only boolean options, all directly settable. The one profile edit set that
/// needs no list index (a lighter GPU workload at the user's own resolution).
pub fn ray_tracing_off() -> ProfileSpec {
    let off = |name| ProfileEdit {
        group: "/graphics/raytracing",
        name,
        to: Setting::Bool(false),
    };
    ProfileSpec {
        name: "ray_tracing_off",
        edits: vec![
            off("RayTracing"),
            off("RayTracedReflections"),
            off("RayTracedSunShadows"),
            off("RayTracedLocalShadows"),
            off("RayTracedPathTracing"),
        ],
    }
}

/// The provisional CPU-sensitive profile: 1080p raster, ray tracing off. Its resolution entry is a
/// list option whose index has not been observed, so applying it is `BlockedProfileMapping` until
/// that index is observed from a real file.
/// The rendered resolution a study profile asks for, read from the very edit that sets it (`None` for a profile that
/// sets none).
pub fn target_resolution(profile: super::child_study::Profile) -> Option<(u32, u32)> {
    use super::child_study::Profile;
    let spec = match profile {
        Profile::Cpu => cpu_profile(),
        Profile::Gpu => gpu_profile(),
        Profile::Long => return None,
    };
    spec.edits
        .iter()
        .find_map(|edit| match (&edit.to, edit.group, edit.name) {
            (Setting::Choice { value, .. }, "/video/display", "Resolution") => {
                let (width, height) = value.split_once('x')?;
                Some((width.parse().ok()?, height.parse().ok()?))
            }
            _ => None,
        })
}

pub fn cpu_profile() -> ProfileSpec {
    let mut spec = ray_tracing_off();
    spec.name = "cpu_1080p_raster";
    let choice = |group, name, value: &'static str| ProfileEdit {
        group,
        name,
        to: Setting::Choice {
            value: Cow::Borrowed(value),
            index: None,
        },
    };
    // PLAN CP-CPU: 1080p raster with no frame generation and no upscaler (the settings the arms
    // ship with select an upscaler, which the native result's context would then flag).
    spec.edits.extend([
        choice("/video/display", "Resolution", "1920x1080"),
        choice("/graphics/presets", "ResolutionScaling", "Off"),
        choice("/graphics/presets", "FrameGeneration", "Off"),
    ]);
    spec.edits.extend(unpaced());
    spec
}

/// VSync and the FPS cap off (PLAN CP-CPU/CP-GPU): a paced run measures the limiter, not the build.
fn unpaced() -> [ProfileEdit; 2] {
    [
        ProfileEdit {
            group: "/video/display",
            name: "VSync",
            to: Setting::Choice {
                value: Cow::Borrowed("UI-Settings-Video-QualitySetting-Off"),
                index: None,
            },
        },
        ProfileEdit {
            group: "/video/display",
            name: "MaximumFPS_OnOff",
            to: Setting::Bool(false),
        },
    ]
}

/// The provisional GPU-sensitive profile (PLAN CP-GPU): the native 3440x1440 resolution, heavy
/// raster with ray tracing off, no frame generation and no upscaler. Every list value it needs is
/// resolved against observed mappings (`profile_mappings`); one that was never observed (the
/// "no upscaler" value of `ResolutionScaling`, which the shipped settings never show selected) keeps
/// the whole profile `BlockedProfileMapping`, naming it, rather than guessing an index.
pub fn gpu_profile() -> ProfileSpec {
    let mut spec = ray_tracing_off();
    spec.name = "gpu_native_raster";
    let choice = |group, name, value: &'static str| ProfileEdit {
        group,
        name,
        to: Setting::Choice {
            value: Cow::Borrowed(value),
            index: None,
        },
    };
    spec.edits.extend([
        choice("/video/display", "Resolution", "3440x1440"),
        choice("/graphics/presets", "ResolutionScaling", "Off"),
        choice("/graphics/presets", "FrameGeneration", "Off"),
    ]);
    spec.edits.extend(unpaced());
    spec
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The settings file is not valid JSON of the expected shape.
    Malformed,
    UnknownSetting(String),
    TypeMismatch(String),
    /// A list value whose index was never observed.
    BlockedProfileMapping(String),
    /// The settings path is outside the study prefix, a symlink, foreign-owned or not a file.
    UnsafeFile,
    /// The game is running: its settings must not change under it.
    GameRunning,
    /// The file read back after writing does not equal the plan (or changed something else).
    ReadbackMismatch,
    /// The file no longer holds what was applied, or the restoration did not reproduce the bytes.
    RestoreMismatch,
    /// A snapshot of an earlier, unrestored application exists: recover it first.
    RecoveryPending,
    /// Putting the original bytes back could not be proven. The snapshot is kept; this is an
    /// integrity stop, not an ordinary failure.
    RestoreUnproven,
    Io,
}

/// One validated edit.
#[derive(Clone, Debug, PartialEq)]
struct Planned {
    group: &'static str,
    name: &'static str,
    to: Setting,
}

fn option_mut<'a>(root: &'a mut Value, group: &str, name: &str) -> Option<&'a mut Value> {
    root.get_mut("data")?
        .as_array_mut()?
        .iter_mut()
        .find(|entry| entry["group_name"] == group)?
        .get_mut("options")?
        .as_array_mut()?
        .iter_mut()
        .find(|option| option["name"] == name)
}

fn type_matches(option: &Value, to: &Setting) -> bool {
    matches!(
        (option["type"].as_str(), to),
        (Some("bool"), Setting::Bool(_))
            | (Some("int"), Setting::Int(_))
            | (
                Some("string_list" | "int_list" | "name_list"),
                Setting::Choice { .. }
            )
    )
}

/// Validate every edit against the file as it is now. Pure: nothing is written.
fn plan(settings: &[u8], spec: &ProfileSpec) -> Result<(Value, Vec<Planned>), Refusal> {
    let mut root: Value = serde_json::from_slice(settings).map_err(|_| Refusal::Malformed)?;
    if !root["data"].is_array() {
        return Err(Refusal::Malformed);
    }
    let mut planned = Vec::new();
    for edit in &spec.edits {
        let label = format!("{}/{}", edit.group, edit.name);
        let option = option_mut(&mut root, edit.group, edit.name)
            .ok_or_else(|| Refusal::UnknownSetting(label.clone()))?;
        if !type_matches(option, &edit.to) {
            return Err(Refusal::TypeMismatch(label));
        }
        if matches!(edit.to, Setting::Choice { index: None, .. }) {
            return Err(Refusal::BlockedProfileMapping(label));
        }
        planned.push(Planned {
            group: edit.group,
            name: edit.name,
            to: edit.to.clone(),
        });
    }
    Ok((root, planned))
}

fn write_edit(root: &mut Value, edit: &Planned) {
    if let Some(option) = option_mut(root, edit.group, edit.name) {
        match &edit.to {
            Setting::Bool(value) => option["value"] = Value::Bool(*value),
            Setting::Int(value) => option["value"] = Value::from(*value),
            Setting::Choice { value, index } => {
                option["value"] = Value::from(value.as_ref());
                option["index"] = index.map_or(Value::Null, Value::from);
            }
        }
    }
}

/// The edited document: every planned edit applied, everything else untouched.
fn edited(settings: &[u8], spec: &ProfileSpec) -> Result<(Vec<u8>, Vec<Planned>), Refusal> {
    let (mut root, planned) = plan(settings, spec)?;
    for edit in &planned {
        write_edit(&mut root, edit);
    }
    let bytes = serde_json::to_vec_pretty(&root).map_err(|_| Refusal::Malformed)?;
    Ok((bytes, planned))
}

/// The file now says exactly what was planned, and nothing else differs from `original`.
fn readback_matches(original: &[u8], now: &[u8], planned: &[Planned]) -> bool {
    let (Ok(mut expected), Ok(actual)) = (
        serde_json::from_slice::<Value>(original),
        serde_json::from_slice::<Value>(now),
    ) else {
        return false;
    };
    for edit in planned {
        write_edit(&mut expected, edit);
    }
    expected == actual
}

/// The only file the applier ever opens: a regular, user-owned, single-link `UserSettings.json`
/// inside the study's own directory, reached without following a symlink.
#[derive(Clone)]
pub struct StudySettingsFile {
    path: PathBuf,
    owner_uid: u32,
}

impl StudySettingsFile {
    pub fn new(study_root: &Path, path: PathBuf, owner_uid: u32) -> Result<Self, Refusal> {
        let canonical = std::fs::canonicalize(&path).map_err(|_| Refusal::UnsafeFile)?;
        let root = std::fs::canonicalize(study_root).map_err(|_| Refusal::UnsafeFile)?;
        let meta = std::fs::symlink_metadata(&path).map_err(|_| Refusal::UnsafeFile)?;
        if canonical != path
            || !canonical.starts_with(&root)
            || !meta.is_file()
            || meta.uid() != owner_uid
            || meta.nlink() != 1
            || meta.len() > MAX_SETTINGS_BYTES
            || path.file_name().and_then(|name| name.to_str()) != Some("UserSettings.json")
        {
            return Err(Refusal::UnsafeFile);
        }
        Ok(Self { path, owner_uid })
    }

    pub fn read(&self) -> Result<Vec<u8>, Refusal> {
        use std::io::Read;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)
            .map_err(|_| Refusal::Io)?;
        let mut bytes = Vec::new();
        file.take(MAX_SETTINGS_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Refusal::Io)?;
        if bytes.len() as u64 > MAX_SETTINGS_BYTES {
            return Err(Refusal::UnsafeFile);
        }
        Ok(bytes)
    }

    /// Replace the file's bytes atomically (temporary sibling, fsync, rename).
    fn replace(&self, bytes: &[u8]) -> Result<(), Refusal> {
        use std::os::fd::AsFd;

        let parent = self.path.parent().ok_or(Refusal::UnsafeFile)?;
        let canonical = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(Refusal::UnsafeFile)?;
        let temporary = self
            .path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| format!("{stem}.stutter-tmp"))
            .ok_or(Refusal::UnsafeFile)?;
        let dir = std::fs::File::from(
            crate::syscall::open_dir_no_symlinks(parent).map_err(|_| Refusal::Io)?,
        );
        super::atomic_recovery::remove_uncommitted_replace_temp(
            &dir,
            &temporary,
            self.owner_uid,
            MAX_SETTINGS_BYTES,
        )
        .map_err(|_| Refusal::UnsafeFile)?;
        let mut file =
            crate::syscall::create_new_at(dir.as_fd(), &temporary).map_err(|_| Refusal::Io)?;
        file.write_all(bytes).map_err(|_| Refusal::Io)?;
        file.sync_all().map_err(|_| Refusal::Io)?;
        drop(file);
        crate::syscall::rename_replace_at(dir.as_fd(), &temporary, canonical)
            .map_err(|_| Refusal::Io)?;
        dir.sync_all().map_err(|_| Refusal::Io)
    }
}

#[path = "profile_applier_snapshot.rs"]
mod snapshot;

/// Proof that a profile was applied: what to restore and what the applied file must still be.
#[derive(Debug)]
pub struct AppliedProfile {
    pub profile: &'static str,
    original: Vec<u8>,
    applied_sha256: String,
    /// A setting study's two files, off then on; the file on disk is always one of them or the original.
    variants: Option<Box<[Vec<u8>; 2]>>,
}

impl AppliedProfile {
    pub fn original_sha256(&self) -> String {
        stutter_core::hash::sha256_hex(&self.original)
    }

    /// The digests a setting study's attempts must run with, off then on.
    pub fn variant_sha256(&self) -> Option<[String; 2]> {
        self.variants
            .as_ref()
            .map(|files| [&files[0], &files[1]].map(|bytes| stutter_core::hash::sha256_hex(bytes)))
    }

    fn wrote(&self, sha256: &str) -> bool {
        sha256 == self.applied_sha256
            || self
                .variant_sha256()
                .is_some_and(|both| both.iter().any(|known| known == sha256))
    }
}

/// Put a setting study's off or on file in place, only over one of the two this application prepared, and prove it by
/// reading it back. Never while the game runs.
pub fn select_guarded(
    file: &StudySettingsFile,
    applied: &AppliedProfile,
    on: bool,
    game_running: &dyn Fn() -> bool,
) -> Result<(), Refusal> {
    let files = applied.variants.as_ref().ok_or(Refusal::Malformed)?;
    let wanted = &files[usize::from(on)];
    if game_running() {
        return Err(Refusal::GameRunning);
    }
    let current = file.read()?;
    if current != files[0] && current != files[1] {
        return Err(Refusal::RestoreMismatch);
    }
    if current != *wanted {
        if game_running() {
            return Err(Refusal::GameRunning);
        }
        file.replace(wanted)?;
    }
    if file.read()? != *wanted {
        return Err(Refusal::ReadbackMismatch);
    }
    if game_running() {
        return Err(Refusal::GameRunning);
    }
    Ok(())
}

/// Apply `spec` while the game is not running and verify by reading the file back. A failure is
/// rolled back only while safe; otherwise the durable snapshot remains for independent recovery.
#[cfg(test)]
pub fn apply(
    file: &StudySettingsFile,
    spec: &ProfileSpec,
    game_running: bool,
) -> Result<AppliedProfile, Refusal> {
    apply_guarded(file, spec, &|| game_running)
}

#[cfg(test)]
pub fn apply_guarded(
    file: &StudySettingsFile,
    spec: &ProfileSpec,
    game_running: &dyn Fn() -> bool,
) -> Result<AppliedProfile, Refusal> {
    apply_variants_guarded(file, spec, None, game_running)
}

/// As `apply_guarded`; with `on`, the setting study's second file is prepared and its digest recorded before any edit.
/// The file left in place is the off one.
pub fn apply_variants_guarded(
    file: &StudySettingsFile,
    spec: &ProfileSpec,
    on: Option<&ProfileSpec>,
    game_running: &dyn Fn() -> bool,
) -> Result<AppliedProfile, Refusal> {
    if game_running() {
        return Err(Refusal::GameRunning);
    }
    if pending_edit(&file.path) {
        return Err(Refusal::RecoveryPending);
    }
    let original = file.read()?;
    let (bytes, planned) = edited(&original, spec)?;
    // Both sides are planned before anything is written: an unobserved value blocks with nothing changed.
    let on = on.map(|spec| edited(&original, spec)).transpose()?;
    let on = on.map(|(bytes, _)| bytes);
    if on.as_ref() == Some(&bytes) {
        return Err(Refusal::ReadbackMismatch);
    }
    // The original is durable before the first edit: a crash from here on is recoverable.
    file.write_snapshot(&original).map_err(|error| {
        if pending_edit(&file.path) && error != Refusal::RecoveryPending {
            Refusal::RestoreUnproven
        } else {
            error
        }
    })?;
    let written: Vec<&[u8]> = std::iter::once(bytes.as_slice())
        .chain(on.as_deref())
        .collect();
    file.write_marker(&written)
        .map_err(|_| Refusal::RestoreUnproven)?;
    if game_running() {
        return Err(Refusal::RestoreUnproven);
    }
    let replaced = file.replace(&bytes);
    if game_running() {
        return Err(Refusal::RestoreUnproven);
    }
    let verified = replaced.and_then(|()| {
        file.read()
            .map(|now| readback_matches(&original, &now, &planned) && now == bytes)
    });
    if !matches!(verified, Ok(true)) {
        // Only a proven rollback ends the matter; otherwise the snapshot stays for recovery and the
        // caller is told the settings may still be edited.
        let proven = !game_running()
            && file.replace(&original).is_ok()
            && !game_running()
            && file.read().is_ok_and(|now| now == original)
            && !game_running()
            && file.remove_snapshot().is_ok();
        return Err(if proven {
            Refusal::ReadbackMismatch
        } else {
            Refusal::RestoreUnproven
        });
    }
    if game_running() {
        return Err(Refusal::RestoreUnproven);
    }
    Ok(AppliedProfile {
        profile: spec.name,
        applied_sha256: stutter_core::hash::sha256_hex(&bytes),
        variants: on.map(|on| Box::new([bytes, on])),
        original,
    })
}

/// Put the original bytes back and prove it. A file that is no longer what was applied (the game
/// or something else rewrote it) is reported, never silently overwritten blind.
#[cfg(test)]
pub fn restore(file: &StudySettingsFile, applied: &AppliedProfile) -> Result<(), Refusal> {
    restore_guarded(file, applied, &|| false)
}

pub fn restore_guarded(
    file: &StudySettingsFile,
    applied: &AppliedProfile,
    game_running: &dyn Fn() -> bool,
) -> Result<(), Refusal> {
    if game_running() {
        return Err(Refusal::GameRunning);
    }
    let current = file.read()?;
    let sha = stutter_core::hash::sha256_hex(&current);
    if !applied.wrote(&sha) && sha != applied.original_sha256() {
        return Err(Refusal::RestoreMismatch);
    }
    if sha != applied.original_sha256() {
        if game_running() {
            return Err(Refusal::GameRunning);
        }
        file.replace(&applied.original)?;
    }
    if game_running() {
        return Err(Refusal::GameRunning);
    }
    if file.read()? == applied.original {
        if game_running() {
            return Err(Refusal::GameRunning);
        }
        file.remove_snapshot()
    } else {
        Err(Refusal::RestoreMismatch)
    }
}

/// What `recover` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// No snapshot: nothing was applied (or it was restored and proven).
    Nothing,
    /// A snapshot existed and the settings were already the original bytes.
    AlreadyOriginal,
    /// A snapshot existed; the settings were not the original and have been put back.
    Restored,
}

/// Whether a durable snapshot of an unrestored edit exists beside this settings path, whether or not
/// the settings file itself can be opened any longer.
pub fn pending_snapshot(settings: &Path) -> bool {
    let mut name = settings
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".stutter-original");
    std::fs::symlink_metadata(settings.with_file_name(name)).is_ok()
}

/// Whether an unrestored edit leaves any trace beside this settings path: the original's snapshot or
/// the applied-bytes marker. Used to check that nothing is still edited.
pub fn pending_edit(settings: &Path) -> bool {
    let beside = |suffix: &str| {
        let mut name = settings
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(suffix);
        settings.with_file_name(name)
    };
    // Only a clean "not found" proves there is no trace. Any other answer (a directory that cannot be
    // searched, an I/O error) leaves it unknown, and unknown is pending: nothing is claimed restored
    // on a question that could not be asked.
    [".stutter-original", ".stutter-applied"]
        .iter()
        .any(|suffix| match std::fs::symlink_metadata(beside(suffix)) {
            Ok(_) => true,
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        })
}

/// After a crash or restart: if a durable snapshot exists the settings may still be edited, so put
/// the original bytes back, prove it, and only then remove the snapshot. Run before any study.
#[cfg(test)]
pub fn recover(file: &StudySettingsFile) -> Result<Recovery, Refusal> {
    recover_guarded(file, &|| false)
}

pub fn recover_guarded(
    file: &StudySettingsFile,
    game_running: &dyn Fn() -> bool,
) -> Result<Recovery, Refusal> {
    let Some(original) = file.read_snapshot()? else {
        if pending_edit(&file.path) {
            return Err(Refusal::RestoreUnproven);
        }
        return Ok(Recovery::Nothing);
    };
    if game_running() {
        return Err(Refusal::GameRunning);
    }
    let current = file.read()?;
    let was_original = current == original;
    if !was_original {
        // Only bytes this application wrote may be put back; anything else was written by another
        // party since, and overwriting it from a stale snapshot would destroy its changes.
        let ours = file
            .read_marker()
            .is_some_and(|hashes| hashes.contains(&stutter_core::hash::sha256_hex(&current)));
        if !ours {
            return Err(Refusal::RestoreMismatch);
        }
        if game_running() {
            return Err(Refusal::GameRunning);
        }
        file.replace(&original)?;
    }
    if game_running() {
        return Err(Refusal::GameRunning);
    }
    if file.read()? != original {
        return Err(Refusal::RestoreMismatch);
    }
    if game_running() {
        return Err(Refusal::GameRunning);
    }
    file.remove_snapshot()?;
    Ok(if was_original {
        Recovery::AlreadyOriginal
    } else {
        Recovery::Restored
    })
}

#[cfg(test)]
#[path = "profile_applier_tests.rs"]
mod tests;
