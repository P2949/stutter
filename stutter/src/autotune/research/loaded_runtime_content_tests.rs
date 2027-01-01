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
