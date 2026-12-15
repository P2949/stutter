//! What a game process actually has loaded, read from its own memory map. The selected Proton label
//! says what Stutter asked for; this records what ran: whether Wine, VKD3D-Proton and DXVK files were
//! mapped, from which Proton build roots, and a digest of the mapped runtime file set. It is a
//! Identity evidence for comparison across arms: a matched runtime must bind to the frozen Proton
//! installation, and mutable files must have complete content digests. Container layouts that
//! cannot be bound remain unknown and cannot qualify a result.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::instrumentation_layers::{InstrumentationLayer, mapped_layers};

const MAX_ROOTS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadedRuntime {
    pub mapped_file_count: u32,
    pub wine_loaded: bool,
    pub vkd3d_loaded: bool,
    pub dxvk_loaded: bool,
    /// Proton build roots (the path up to and including `/files`) that supplied mapped files.
    pub proton_roots: Vec<String>,
    /// Digest of the sorted, de-duplicated mapped runtime files: each path with the device and inode its mapping names.
    pub runtime_paths_sha256: String,
    /// Digest of each of those paths with the SHA-256 of the file mapped there, when every one could be read through
    /// the process's own root and was still the file the mapping names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_content_sha256: Option<String>,
    /// An instrumentation layer (MangoHud, vkBasalt) was mapped into the game: an undeclared factor (Audit 36 section 8).
    /// Kept for compatibility; `instrumentation` is the observation contract.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub instrumentation_loaded: bool,
    /// What this capture established about recognised instrumentation layers (Audit 37 section 3). A record from before
    /// the contract existed reads as `Unknown`, never as a clean observation.
    #[serde(
        default,
        skip_serializing_if = "InstrumentationObservation::is_unknown"
    )]
    pub instrumentation: InstrumentationObservation,
    /// The recognised layers any look at the game found (PLAN T-04).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub instrumentation_layers: BTreeSet<InstrumentationLayer>,
}

/// What a capture established about recognised instrumentation layers (MangoHud, vkBasalt) in the game (Audit 37 section
/// 3). Detection is by the names of mapped libraries; it does not establish the absence of every third-party overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstrumentationObservation {
    /// A record from before the contract, or a capture that could not establish it.
    #[default]
    Unknown,
    /// A complete capture at first sight found no recognised layer, and no later look while the game ran found one.
    NotObservedInQualifiedCapture,
    /// A recognised layer was mapped, at first sight or later.
    Observed,
}

impl InstrumentationObservation {
    fn is_unknown(&self) -> bool {
        *self == Self::Unknown
    }
}

impl LoadedRuntime {
    /// The instrumentation observation, with the compatibility flag folded in: a capture that flagged a layer observed one.
    pub fn instrumentation_state(&self) -> InstrumentationObservation {
        if self.instrumentation_loaded || !self.instrumentation_layers.is_empty() {
            InstrumentationObservation::Observed
        } else {
            self.instrumentation
        }
    }

    /// Only a qualified capture that saw no recognised layer is a clean, uninstrumented runtime; unknown is not clean.
    pub fn instrumentation_clean(&self) -> bool {
        self.instrumentation_state() == InstrumentationObservation::NotObservedInQualifiedCapture
    }

    /// Whether the mapped layers are exactly `layer`: a declared capture's own producer and no other.
    pub fn only_layer(&self, layer: InstrumentationLayer) -> bool {
        self.instrumentation_layers.iter().eq([&layer])
    }

    /// Records the layers a later look found while the game ran (Audit 37 section 3).
    pub fn observe_late_instrumentation(
        &mut self,
        layers: impl IntoIterator<Item = InstrumentationLayer>,
    ) {
        self.instrumentation_layers.extend(layers);
        if !self.instrumentation_layers.is_empty() {
            self.instrumentation_loaded = true;
            self.instrumentation = InstrumentationObservation::Observed;
        }
    }

    /// Whether two captures show the same runtime at one evidence level. A partial content
    /// digest cannot fall back to path identity: that would make equality non-transitive across
    /// complete and incomplete captures.
    pub fn same_runtime(&self, other: &Self) -> bool {
        match (&self.runtime_content_sha256, &other.runtime_content_sha256) {
            (Some(mine), Some(theirs)) => mine == theirs,
            (None, None) => self.runtime_paths_sha256 == other.runtime_paths_sha256,
            _ => false,
        }
    }
}

/// Whether the Proton roots the game really mapped are the frozen tool selected for the arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeBinding {
    /// Every mapped Proton root is the arm's own installation.
    Matched,
    /// A mapped Proton root is somewhere else: the game ran another build's files.
    Mismatched,
    /// No Proton root was observed (an unknown container path layout), so nothing is proven.
    Unknown,
}

/// What a running game had mapped and whether it is the arm's own installation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeWitness {
    pub runtime: LoadedRuntime,
    pub binding: RuntimeBinding,
}

impl RuntimeWitness {
    /// A fixture game that mapped its arm's own complete runtime.
    #[cfg(test)]
    pub fn fixture_matched() -> Self {
        Self {
            runtime: LoadedRuntime {
                mapped_file_count: 3,
                wine_loaded: true,
                vkd3d_loaded: true,
                dxvk_loaded: false,
                proton_roots: vec!["/tools/arm/files".into()],
                runtime_paths_sha256: "a".repeat(64),
                runtime_content_sha256: Some("b".repeat(64)),
                instrumentation_loaded: false,
                instrumentation: InstrumentationObservation::NotObservedInQualifiedCapture,
                instrumentation_layers: BTreeSet::new(),
            },
            binding: RuntimeBinding::Matched,
        }
    }

    pub fn of(runtime: LoadedRuntime, tool_dir: Option<&std::path::Path>) -> Self {
        let binding = tool_dir.map_or(RuntimeBinding::Unknown, |dir| runtime.bind_to(dir));
        Self { runtime, binding }
    }

    /// A match over a complete Direct3D 12 translation stack, observed without a recognised instrumentation layer;
    /// anything else proves nothing (Audit 37 section 3).
    pub fn matched(&self) -> bool {
        self.binding == RuntimeBinding::Matched
            && self.runtime.wine_loaded
            && self.runtime.vkd3d_loaded
            && !self.runtime.proton_roots.is_empty()
            && self.runtime.runtime_content_sha256.is_some()
            && self.runtime.instrumentation_clean()
    }
}

impl LoadedRuntime {
    /// Compare the mapped roots to the arm's installation directory, either as the host path or as
    /// the container's view of it under `/run/host`. Anything not observed is `Unknown`, never a match.
    pub fn bind_to(&self, tool_dir: &std::path::Path) -> RuntimeBinding {
        if self.proton_roots.is_empty() {
            return RuntimeBinding::Unknown;
        }
        let host = tool_dir.to_string_lossy();
        let host = host.trim_end_matches('/');
        let inside = |root: &str| {
            let root = root.strip_prefix("/run/host").unwrap_or(root);
            root == host || root.starts_with(&format!("{host}/"))
        };
        if !self.proton_roots.iter().all(|root| inside(root)) {
            RuntimeBinding::Mismatched
        } else if self.wine_loaded && self.vkd3d_loaded {
            // Direct3D 12 needs Wine and VKD3D-Proton; a partial capture proves nothing.
            RuntimeBinding::Matched
        } else {
            RuntimeBinding::Unknown
        }
    }
}

/// A host Vulkan or GPU driver library (Mesa's): part of the compared file set, so a driver changed between attempts is
/// another runtime (PLAN 6.2). It counts toward no Proton component or root.
fn graphics_driver(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.rsplit_once('/').is_some_and(|(_, name)| {
        (name.starts_with("libvulkan_") || name.starts_with("libgallium")) && name.contains(".so")
    })
}

/// Steam's injected renderer and Vulkan layers are part of the effective graphics runtime. They
/// are not MangoHud/vkBasalt captures, but their mapped bytes must be bound by the content digest.
fn steam_overlay_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name == "gameoverlayrenderer.so"
        || name.starts_with("libvklayer_steam_overlay")
        || name.starts_with("libvklayer_steam_fossilize")
}

/// Whether a mapped path belongs to the Wine/Proton runtime, as `(wine, vkd3d, dxvk)`.
fn runtime_kind(path: &str) -> (bool, bool, bool) {
    let lower = path.to_ascii_lowercase();
    (
        lower.contains("/wine/") || lower.contains("/wine64") || lower.contains("ntdll"),
        lower.contains("vkd3d"),
        lower.contains("dxvk") || lower.contains("/dxvk/"),
    )
}

/// A graphics translation DLL by name, wherever it was loaded from. Proton and overrides put the translation layer in
/// the prefix's Windows directory, the game's folder or wherever a DLL path names, under a path that names no runtime.
/// Part of the file set that is compared across attempts; it says nothing about which Proton build was mapped.
fn graphics_override(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.rsplit_once('/').is_some_and(|(_, name)| {
        matches!(
            name,
            "d3d8.dll"
                | "d3d9.dll"
                | "d3d10core.dll"
                | "d3d11.dll"
                | "d3d12.dll"
                | "d3d12core.dll"
                | "dxgi.dll"
                | "nvapi.dll"
                | "nvapi64.dll"
                | "amdxcffx64.dll"
        )
    })
}

/// Whether a mapped file is in a prefix's Windows directory: a graphics DLL there counts toward no component.
fn in_prefix(path: &str) -> bool {
    path.to_ascii_lowercase().contains("/drive_c/windows/")
}

/// The content digest of the runtime files `maps` names, `hash` giving the SHA-256 of the file a path and inode name.
/// `None` when any of them cannot be hashed: a partial digest would compare as something it is not.
pub fn content_digest(maps: &[u8], hash: impl Fn(&str, &str) -> Option<String>) -> Option<String> {
    let mut files = std::collections::BTreeMap::new();
    for line in std::str::from_utf8(maps).ok()?.lines() {
        let Some(path) = line.splitn(6, ' ').nth(5).map(str::trim) else {
            continue;
        };
        let (wine, vkd3d, dxvk) = runtime_kind(path);
        if !path.starts_with('/')
            || !(wine
                || vkd3d
                || dxvk
                || graphics_override(path)
                || graphics_driver(path)
                || steam_overlay_file(path))
        {
            continue;
        }
        if !files.contains_key(path) {
            let inode = line.split_whitespace().nth(4)?;
            files.insert(path.to_owned(), hash(path, inode)?);
        }
    }
    let joined: String = files
        .iter()
        .map(|(path, hash)| format!("{path}\0{hash}\n"))
        .collect();
    (!files.is_empty()).then(|| stutter_core::hash::sha256_hex(joined.as_bytes()))
}

/// Summarize `/proc/<pid>/maps`: the file-backed mappings that belong to the Wine/Proton runtime.
pub fn summarize(maps: &[u8]) -> anyhow::Result<LoadedRuntime> {
    let text = std::str::from_utf8(maps)?;
    let mut files = BTreeSet::new();
    let mut identities = BTreeSet::new();
    let mut roots = BTreeSet::new();
    let (mut wine, mut vkd3d, mut dxvk) = (false, false, false);
    let layers = mapped_layers(maps)?;
    for line in text.lines() {
        // address perms offset dev inode [path]; the path may contain spaces.
        let Some(path) = line.splitn(6, ' ').nth(5).map(str::trim) else {
            continue;
        };
        if !path.starts_with('/') {
            continue;
        }
        // A graphics DLL that names no runtime is compared, but is not counted as a loaded component or a Proton root.
        let (is_wine, is_vkd3d, is_dxvk) = if in_prefix(path) && graphics_override(path) {
            (false, false, false)
        } else {
            runtime_kind(path)
        };
        if !(is_vkd3d
            || is_dxvk
            || is_wine
            || graphics_override(path)
            || graphics_driver(path)
            || steam_overlay_file(path))
        {
            continue;
        }
        wine |= is_wine;
        vkd3d |= is_vkd3d;
        dxvk |= is_dxvk;
        if let Some(index) = path.find("/files/") {
            roots.insert(path[..index + "/files".len()].to_owned());
        }
        files.insert(path.to_owned());
        // The device and inode the mapping names: a file replaced under the same path is another identity.
        let mut fields = line.split_whitespace().skip(3);
        if let (Some(device), Some(inode)) = (fields.next(), fields.next()) {
            identities.insert(format!("{path}\0{device}\0{inode}"));
        }
    }
    anyhow::ensure!(
        !files.is_empty(),
        "no Wine or Proton runtime files are mapped"
    );
    // A cut-off root list could hide the very root that is not the arm's: no list is better than a partial one.
    anyhow::ensure!(roots.len() <= MAX_ROOTS, "too many Proton roots are mapped");
    let joined = identities.into_iter().collect::<Vec<_>>().join("\n");
    Ok(LoadedRuntime {
        mapped_file_count: files.len().min(u32::MAX as usize) as u32,
        wine_loaded: wine,
        vkd3d_loaded: vkd3d,
        dxvk_loaded: dxvk,
        proton_roots: roots.into_iter().collect(),
        runtime_paths_sha256: stutter_core::hash::sha256_hex(joined.as_bytes()),
        runtime_content_sha256: None,
        instrumentation_loaded: !layers.is_empty(),
        instrumentation: if !layers.is_empty() {
            InstrumentationObservation::Observed
        } else {
            InstrumentationObservation::NotObservedInQualifiedCapture
        },
        instrumentation_layers: layers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAPS: &str = "\
7f0000000000-7f0000100000 r--p 00000000 00:20 11 /nix/store/aaa-proton-ge/files/lib/wine/x86_64-unix/ntdll.so
7f0000100000-7f0000200000 r-xp 00000000 00:20 12 /nix/store/aaa-proton-ge/files/lib/wine/vkd3d-proton/d3d12.dll
7f0000200000-7f0000300000 r-xp 00000000 00:20 13 /nix/store/aaa-proton-ge/files/lib/wine/dxvk/dxgi.dll
7f0000300000-7f0000400000 r--p 00000000 00:20 14 /usr/lib/libc.so.6
7f0000400000-7f0000500000 rw-p 00000000 00:00 0 
7f0000500000-7f0000600000 r--p 00000000 00:00 0 [heap]
";

    #[test]
    fn the_wine_runtime_files_that_are_mapped_are_summarized_and_others_ignored() {
        let runtime = summarize(MAPS.as_bytes()).unwrap();
        assert_eq!(runtime.mapped_file_count, 3);
        assert!(runtime.wine_loaded && runtime.vkd3d_loaded && runtime.dxvk_loaded);
        assert_eq!(
            runtime.proton_roots,
            vec!["/nix/store/aaa-proton-ge/files".to_owned()]
        );
        assert_eq!(runtime.runtime_paths_sha256.len(), 64);
        assert!(!runtime.instrumentation_loaded);
        // A mapped instrumentation layer is recorded whatever its path (Audit 36 section 8), and is not a runtime file.
        for layer in [
            "/usr/lib/mangohud/lib/libMangoHud.so",
            "/nix/store/x-mangohud/lib/mangohud/libMangoHud_opengl.so",
            "/usr/lib/libvkbasalt.so",
        ] {
            let maps = format!("{MAPS}7f0000700000-7f0000800000 r-xp 00000000 00:20 9 {layer}\n");
            let instrumented = summarize(maps.as_bytes()).unwrap();
            assert!(instrumented.instrumentation_loaded, "{layer}");
            assert_eq!(instrumented.mapped_file_count, runtime.mapped_file_count);
        }
    }

    #[test]
    fn the_digest_follows_the_runtime_file_set_and_an_unmapped_runtime_is_an_error() {
        let same = summarize(MAPS.as_bytes()).unwrap();
        let other =
            summarize(MAPS.replace("aaa-proton-ge", "bbb-proton-cachy").as_bytes()).unwrap();
        assert_ne!(same.runtime_paths_sha256, other.runtime_paths_sha256);
        assert!(summarize(b"7f00-7f01 r--p 0 00:20 1 /usr/lib/libc.so.6\n").is_err());
    }

    #[test]
    fn the_mapped_roots_bind_to_the_arms_own_installation_only() {
        let runtime = summarize(MAPS.as_bytes()).unwrap();
        let own = std::path::Path::new("/nix/store/aaa-proton-ge");
        assert_eq!(runtime.bind_to(own), RuntimeBinding::Matched);
        assert_eq!(
            runtime.bind_to(std::path::Path::new("/nix/store/bbb-proton-cachyos")),
            RuntimeBinding::Mismatched
        );
        // A path prefix is not a directory match.
        assert_eq!(
            runtime.bind_to(std::path::Path::new("/nix/store/aaa-proton")),
            RuntimeBinding::Mismatched
        );
        // The container's view of the host path counts.
        let hosted =
            summarize(MAPS.replace("/nix/store", "/run/host/nix/store").as_bytes()).unwrap();
        assert_eq!(hosted.bind_to(own), RuntimeBinding::Matched);
        // Nothing observed proves nothing; a mixed set is a mismatch.
        let none = summarize(b"7f00-7f01 r--p 0 00:20 1 /usr/lib/wine/ntdll.so\n").unwrap();
        assert_eq!(none.bind_to(own), RuntimeBinding::Unknown);
        let mixed = format!(
            "{MAPS}7f0000600000-7f0000700000 r--p 00000000 00:20 15 /nix/store/ccc-other/files/lib/wine/x.so\n"
        );
        assert_eq!(
            summarize(mixed.as_bytes()).unwrap().bind_to(own),
            RuntimeBinding::Mismatched
        );
    }

    #[test]
    fn a_file_replaced_under_the_same_path_changes_the_runtime_digest() {
        let at = |inode: u32| {
            let maps = format!("a-b r-xp 0 08:01 {inode} /tools/t/files/lib/wine/ntdll.so\n");
            summarize(maps.as_bytes()).unwrap().runtime_paths_sha256
        };
        assert_ne!(at(100), at(101));
        assert_eq!(at(100), at(100));
    }

    #[test]
    fn more_roots_than_are_kept_are_refused_rather_than_cut_off() {
        let maps: String = (0..=MAX_ROOTS)
            .map(|n| format!("a-b r-xp 0 0:0 {n} /tools/t{n}/files/lib/wine/ntdll.so\n"))
            .collect();
        assert!(summarize(maps.as_bytes()).is_err());
    }

    #[test]
    fn a_partial_component_capture_is_unknown_even_when_every_root_matches() {
        let own = std::path::Path::new("/nix/store/aaa-proton-ge");
        let mut runtime = summarize(MAPS.as_bytes()).unwrap();
        assert_eq!(runtime.bind_to(own), RuntimeBinding::Matched);
        runtime.vkd3d_loaded = false;
        assert_eq!(runtime.bind_to(own), RuntimeBinding::Unknown);
        runtime.vkd3d_loaded = true;
        runtime.wine_loaded = false;
        assert_eq!(runtime.bind_to(own), RuntimeBinding::Unknown);
        // A foreign root is still a mismatch however partial the capture is.
        runtime.proton_roots = vec!["/nix/store/zzz-other/files".into()];
        assert_eq!(runtime.bind_to(own), RuntimeBinding::Mismatched);
    }

    /// Runtime equality holds at one evidence level only (W05 A39-09): captures with the same paths but no digest, digest
    /// X and digest Y are never all one runtime, in any comparison order, and two of the same level agree.
    #[test]
    fn runtime_equality_never_falls_back_across_evidence_levels_in_any_order() {
        let base = summarize(MAPS.as_bytes()).unwrap();
        let with = |digest: Option<&str>| {
            let mut runtime = base.clone();
            runtime.runtime_content_sha256 = digest.map(|d| d.repeat(64));
            runtime
        };
        let (none, x, y) = (with(None), with(Some("a")), with(Some("b")));
        for (left, right) in [
            (&none, &x),
            (&none, &y),
            (&x, &none),
            (&y, &none),
            (&x, &y),
            (&y, &x),
        ] {
            assert!(!left.same_runtime(right));
        }
        assert!(none.same_runtime(&with(None)));
        assert!(x.same_runtime(&with(Some("a"))));
    }
}

#[cfg(test)]
mod content_tests {
    use super::*;

    /// Mesa's driver libraries are compared as well; the Vulkan loader and other system libraries are not.
    #[test]
    fn a_changed_host_driver_is_another_runtime() {
        let with = |driver: &str| {
            format!(
                "a-b r-xp 0 08:01 11 /tools/t/files/lib/wine/ntdll.so\n\
                 c-d r-xp 0 08:01 12 /nix/store/{driver}-mesa/lib/libvulkan_radeon.so\n\
                 e-f r-xp 0 08:01 13 /usr/lib/libvulkan.so.1\n"
            )
        };
        let runtime = summarize(with("aaa").as_bytes()).unwrap();
        assert_eq!(runtime.mapped_file_count, 2);
        assert_eq!(runtime.proton_roots, vec!["/tools/t/files".to_owned()]);
        assert_ne!(
            runtime.runtime_paths_sha256,
            summarize(with("bbb").as_bytes())
                .unwrap()
                .runtime_paths_sha256
        );
    }

    /// A graphics DLL loaded from a game folder is compared too, and counts toward no component.
    #[test]
    fn a_graphics_dll_outside_the_tree_and_the_prefix_is_compared() {
        let with = |inode: u32| {
            format!(
                "a-b r-xp 0 08:01 11 /tools/t/files/lib/wine/ntdll.so\n\
                 c-d r-xp 0 08:01 {inode} /games/Cyberpunk 2077/bin/x64/DXGI.dll\n"
            )
        };
        let runtime = summarize(with(20).as_bytes()).unwrap();
        assert_eq!(runtime.mapped_file_count, 2);
        assert!(!runtime.dxvk_loaded && !runtime.vkd3d_loaded);
        assert_ne!(
            runtime.runtime_paths_sha256,
            summarize(with(21).as_bytes()).unwrap().runtime_paths_sha256
        );
    }

    /// A graphics DLL swapped in the prefix is another runtime, though its path names none.
    #[test]
    fn a_prefix_graphics_dll_is_part_of_the_compared_files() {
        let with = |inode: u32| {
            format!(
                "a-b r-xp 0 08:01 11 /tools/t/files/lib/wine/ntdll.so\n\
                 c-d r-xp 0 08:01 {inode} /s/compatdata/1/pfx/drive_c/windows/system32/d3d12core.dll\n\
                 e-f r-xp 0 08:01 13 /s/compatdata/1/pfx/drive_c/windows/system32/kernel32.dll\n"
            )
        };
        let runtime = summarize(with(20).as_bytes()).unwrap();
        assert_eq!(runtime.mapped_file_count, 2);
        assert!(!runtime.vkd3d_loaded);
        assert_eq!(runtime.proton_roots, vec!["/tools/t/files".to_owned()]);
        assert_ne!(
            runtime.runtime_paths_sha256,
            summarize(with(21).as_bytes()).unwrap().runtime_paths_sha256
        );
        let digest = |content: &str| {
            content_digest(with(20).as_bytes(), |path, _| {
                Some(if path.ends_with("d3d12core.dll") {
                    content.to_owned()
                } else {
                    "same".to_owned()
                })
            })
        };
        assert_ne!(digest("one"), digest("two"));
    }

    const MAPS: &str = "a-b r-xp 0 08:01 11 /tools/t/files/lib/wine/ntdll.so\n\
                        c-d r-xp 0 08:01 12 /tools/t/files/lib/wine/vkd3d-proton/d3d12.dll\n\
                        e-f r-xp 0 08:01 13 /usr/lib/libc.so.6\n";

    fn capture(inode_shift: u32, content: &str) -> LoadedRuntime {
        let maps = MAPS
            .replace(" 11 ", &format!(" {} ", 11 + inode_shift))
            .replace(" 12 ", &format!(" {} ", 12 + inode_shift));
        let mut runtime = summarize(maps.as_bytes()).unwrap();
        runtime.runtime_content_sha256 =
            content_digest(maps.as_bytes(), |path, _| Some(format!("{content}{path}")));
        runtime
    }

    #[test]
    fn identical_files_under_new_inodes_are_one_runtime_and_changed_content_is_not() {
        let first = capture(0, "v1");
        let recreated = capture(100, "v1");
        assert_ne!(first.runtime_paths_sha256, recreated.runtime_paths_sha256);
        assert!(first.same_runtime(&recreated));
        // Edited in place: the same inodes, other bytes.
        assert!(!first.same_runtime(&capture(0, "v2")));
        // Without content on one side only the inodes can speak.
        let mut blind = recreated.clone();
        blind.runtime_content_sha256 = None;
        assert!(!first.same_runtime(&blind));
        // A third partial capture with matching path identity cannot bridge the evidence levels.
        let mut path_only = first.clone();
        path_only.runtime_content_sha256 = None;
        assert!(path_only.same_runtime(&path_only.clone()));
        assert!(!path_only.same_runtime(&first));
        assert!(!path_only.same_runtime(&blind));
        // One file that cannot be hashed leaves no content digest at all.
        assert_eq!(
            content_digest(MAPS.as_bytes(), |path, _| {
                (!path.ends_with("d3d12.dll")).then(|| "x".to_owned())
            }),
            None
        );
    }

    #[test]
    fn a_matched_mutable_proton_runtime_requires_a_complete_content_digest() {
        let matched = RuntimeWitness::fixture_matched();
        assert!(matched.matched());
        let mut path_only = matched;
        path_only.runtime.runtime_content_sha256 = None;
        assert!(!path_only.matched());
    }

    #[test]
    fn steam_overlay_files_are_part_of_the_content_bound_runtime() {
        let overlay = "/home/u/.steam/steam/ubuntu12_64/gameoverlayrenderer.so";
        let maps = format!("{MAPS}\n7f0000700000-7f0000800000 r-xp 00000000 08:01 99 {overlay}\n");
        assert!(steam_overlay_file(overlay));
        assert_eq!(
            maps.lines().last().unwrap().splitn(6, ' ').nth(5),
            Some(overlay)
        );
        assert_eq!(summarize(maps.as_bytes()).unwrap().mapped_file_count, 3);
        let first = content_digest(maps.as_bytes(), |path, _| {
            Some(
                if path == overlay {
                    "overlay-v1"
                } else {
                    "stable"
                }
                .to_owned(),
            )
        })
        .unwrap();
        let changed = content_digest(maps.as_bytes(), |path, _| {
            Some(
                if path == overlay {
                    "overlay-v2"
                } else {
                    "stable"
                }
                .to_owned(),
            )
        })
        .unwrap();
        assert_ne!(first, changed);
        assert!(
            content_digest(maps.as_bytes(), |path, _| {
                (path != overlay).then(|| "stable".to_owned())
            })
            .is_none()
        );
    }

    /// Audit 37 section 3: the instrumentation contract distinguishes a legacy record, a clean qualified capture and an
    /// observed layer, and the cheap repeated look finds a layer by the same names.
    #[test]
    fn the_instrumentation_observation_is_explicit() {
        let clean = summarize(MAPS.as_bytes()).unwrap();
        assert_eq!(
            clean.instrumentation,
            InstrumentationObservation::NotObservedInQualifiedCapture
        );
        assert!(clean.instrumentation_clean());
        // A record from before the contract reads as unknown: not clean, and written back without the field.
        let mut legacy = serde_json::to_value(&clean).unwrap();
        legacy.as_object_mut().unwrap().remove("instrumentation");
        let legacy: LoadedRuntime = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy.instrumentation, InstrumentationObservation::Unknown);
        assert!(!legacy.instrumentation_clean());
        assert!(
            !serde_json::to_string(&legacy)
                .unwrap()
                .contains("instrumentation")
        );
        let layer = "/usr/lib/mangohud/libMangoHud.so";
        let maps = format!("{MAPS}7f0000700000-7f0000800000 r-xp 00000000 00:20 9 {layer}\n");
        let observed = summarize(maps.as_bytes()).unwrap();
        assert_eq!(
            observed.instrumentation_state(),
            InstrumentationObservation::Observed
        );
        assert!(observed.only_layer(InstrumentationLayer::MangoHud));
        assert!(mapped_layers(MAPS.as_bytes()).unwrap().is_empty());
        // A layer found after first sight marks the runtime, and a witness over it never matches.
        let mut late = clean.clone();
        late.observe_late_instrumentation([InstrumentationLayer::VkBasalt]);
        assert_eq!(
            late.instrumentation_state(),
            InstrumentationObservation::Observed
        );
        let mut witness = RuntimeWitness::fixture_matched();
        assert!(witness.matched());
        witness
            .runtime
            .observe_late_instrumentation([InstrumentationLayer::GameMode]);
        assert!(!witness.matched());
        witness.runtime = legacy;
        witness.binding = RuntimeBinding::Matched;
        assert!(!witness.matched());
    }
}
