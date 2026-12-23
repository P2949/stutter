//! The Vulkan present layer against a stand-in loader chain (PLAN K-06, N-11).

use std::{path::Path, process::Command};

fn run(harness: &Path, mode: &str, socket: &Path) -> String {
    let output = Command::new("timeout")
        .arg("60")
        .arg(harness)
        .arg(mode)
        .arg(socket)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{mode}: {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn the_layer_looks_up_with_the_instance_emits_numbered_frames_and_never_stalls() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../packaging/vulkan-layer/stutter_present_layer_test.c");
    let dir = std::env::temp_dir().join(format!("stutter-layer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let harness = dir.join("harness");
    let compiled = Command::new("cc")
        .args(["-std=gnu11", "-Wall", "-Werror", "-pthread", "-o"])
        .arg(&harness)
        .arg(&source)
        .status()
        .unwrap();
    assert!(compiled.success(), "the layer harness did not compile");

    let lines: Vec<serde_json::Value> = run(&harness, "frames", &dir.join("frames"))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(lines[0]["first_seq"], 0);
    assert_eq!(lines[0]["clock"], "CLOCK_MONOTONIC");
    for (expected, frame) in lines[1..].iter().enumerate() {
        assert_eq!(frame["seq"], expected);
        assert!(frame["monotonic_ns"].as_u64().unwrap() > 0);
    }

    run(&harness, "stalled", &dir.join("stalled"));
    run(&harness, "backlog", &dir.join("backlog"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A layer with no `disable_environment` cannot be registered as implicit, so no application gets it without asking.
#[test]
fn the_manifest_cannot_be_loaded_implicitly() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../packaging/vulkan-layer/VK_LAYER_STUTTER_present.json");
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(manifest["layer"].get("disable_environment").is_none());
    assert!(manifest["layer"].get("enable_environment").is_none());
}
