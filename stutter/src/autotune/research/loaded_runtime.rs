//! What a game process actually has loaded, read from its own memory map. The selected Proton label
//! says what Stutter asked for; this records what ran: whether Wine, VKD3D-Proton and DXVK files were
//! mapped, from which Proton build roots, and a digest of the mapped runtime file set. It is a
//! receipt for comparison across arms, not an identity proof: container path layouts are not yet
//! observed, so nothing is rejected on it.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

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
            },
            binding: RuntimeBinding::Matched,
        }
    }

    pub fn of(runtime: LoadedRuntime, tool_dir: Option<&std::path::Path>) -> Self {
        let binding = tool_dir.map_or(RuntimeBinding::Unknown, |dir| runtime.bind_to(dir));
        Self { runtime, binding }
    }

    /// A match over a complete Direct3D 12 translation stack; anything else proves nothing.
    pub fn matched(&self) -> bool {
        self.binding == RuntimeBinding::Matched
            && self.runtime.wine_loaded
            && self.runtime.vkd3d_loaded
            && !self.runtime.proton_roots.is_empty()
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

/// Summarize `/proc/<pid>/maps`: the file-backed mappings that belong to the Wine/Proton runtime.
pub fn summarize(maps: &[u8]) -> anyhow::Result<LoadedRuntime> {
    let text = std::str::from_utf8(maps)?;
    let mut files = BTreeSet::new();
    let mut identities = BTreeSet::new();
    let mut roots = BTreeSet::new();
    let (mut wine, mut vkd3d, mut dxvk) = (false, false, false);
    for line in text.lines() {
        // address perms offset dev inode [path]; the path may contain spaces.
        let Some(path) = line.splitn(6, ' ').nth(5).map(str::trim) else {
            continue;
        };
        if !path.starts_with('/') {
            continue;
        }
        let lower = path.to_ascii_lowercase();
        let is_vkd3d = lower.contains("vkd3d");
        let is_dxvk = lower.contains("dxvk") || lower.contains("/dxvk/");
        let is_wine =
            lower.contains("/wine/") || lower.contains("/wine64") || lower.contains("ntdll");
        if !(is_vkd3d || is_dxvk || is_wine) {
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
}
