use std::path::PathBuf;

fn hwmon_fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("hwmon")
        .join(name)
}

use super::*;

#[test]
fn hwmon_amd_gpu_fixture_is_read_correctly() {
    let root = hwmon_fixture_path("amd_gpu");
    let mut reader =
        HwmonReader::from_hwmon_root_with_identity(root.join("device/hwmon/hwmon0"), None, None);
    let sample = reader.sample(10);
    assert_eq!(sample.gpu_busy_percent, Some(97));
    assert_eq!(sample.gpu_clock_mhz, Some(2200));
    assert_eq!(sample.mem_clock_mhz, Some(1000));
    assert_eq!(sample.temp_millidegrees, Some(61000));
    assert_eq!(sample.power_microwatts, Some(120000000));
}

#[test]
fn hwmon_intel_cpu_fixture_is_read_correctly() {
    let root = hwmon_fixture_path("intel_cpu");
    // Intel usually has freq in gt0 and other things in hwmon
    let mut reader =
        HwmonReader::from_hwmon_root_with_identity(root.join("device/hwmon/hwmon1"), None, None);
    let sample = reader.sample(10);
    assert_eq!(sample.gpu_clock_mhz, Some(1200));
    assert_eq!(sample.temp_millidegrees, Some(45000));
    assert_eq!(sample.power_microwatts, Some(35000000));
}

#[test]
fn hwmon_missing_labels_fixture_returns_no_data_without_panic() {
    let root = hwmon_fixture_path("missing_labels");
    let mut reader =
        HwmonReader::from_hwmon_root_with_identity(root.join("device/hwmon/hwmon2"), None, None);
    let sample = reader.sample(10);
    assert_eq!(sample.gpu_busy_percent, None);
    assert_eq!(sample.temp_millidegrees, None);
}

#[test]
fn hwmon_malformed_numbers_fixture_ignores_bad_data() {
    let root = hwmon_fixture_path("malformed_numbers");
    let mut reader =
        HwmonReader::from_hwmon_root_with_identity(root.join("device/hwmon/hwmon3"), None, None);
    let sample = reader.sample(10);
    assert_eq!(sample.gpu_busy_percent, None);
    assert_eq!(sample.temp_millidegrees, None);
}

#[test]
fn hwmon_permission_denied_fixture_ignores_unreadable_files() {
    let tempdir = tempfile::tempdir().unwrap();
    let root = tempdir.path().join("device/hwmon/hwmon4");
    std::fs::create_dir_all(&root).unwrap();
    let file_path = root.join("gpu_busy_percent");
    std::fs::write(&file_path, "99\n").unwrap();

    let mut perms = std::fs::metadata(&file_path).unwrap().permissions();
    use std::os::unix::fs::PermissionsExt;
    perms.set_mode(0o000);
    std::fs::set_permissions(&file_path, perms).unwrap();

    if std::fs::read_to_string(&file_path).is_ok() {
        // running as root, bypasses permissions
        return;
    }

    let mut reader = HwmonReader::from_hwmon_root_with_identity(root, None, None);
    let sample = reader.sample(10);
    assert_eq!(sample.gpu_busy_percent, None);
}

#[test]
fn the_nvidia_fallback_names_one_device_and_never_another_card() {
    let tmp = tempfile::tempdir().unwrap();
    let pci = tmp.path().join("pci");
    let drm = tmp.path().join("drm");
    let add = |address: &str, vendor: &str, class: &str, card: Option<&str>| {
        let device = pci.join(address);
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("vendor"), vendor).unwrap();
        std::fs::write(device.join("class"), class).unwrap();
        if let Some(card) = card {
            std::fs::create_dir_all(drm.join(card)).unwrap();
            std::os::unix::fs::symlink(&device, drm.join(card).join("device")).unwrap();
        }
    };
    let fallback = |named| super::discover::nvidia_fallback_address(&drm, &pci, named);
    add("0000:00:02.0", "0x8086\n", "0x030000\n", Some("card0"));
    assert_eq!(fallback(None), None);
    add("0000:01:00.0", "0x10de\n", "0x030000\n", Some("card1"));
    add("0000:01:00.1", "0x10de\n", "0x040300\n", None);
    let first = Some("0000:01:00.0".to_owned());
    // The audio function is not a second GPU.
    assert_eq!(fallback(None), first);
    assert_eq!(fallback(Some("card1")), first);
    // A named card of another vendor, or one that is absent, borrows nothing.
    assert_eq!(fallback(Some("card0")), None);
    assert_eq!(fallback(Some("card9")), None);
    add("0000:02:00.0", "0x10de\n", "0x030200\n", Some("card2"));
    assert_eq!(fallback(None), None);
    assert_eq!(fallback(Some("card2")), Some("0000:02:00.0".to_owned()));
    // Another card with sensors of its own makes the unnamed choice ambiguous.
    std::fs::remove_dir_all(pci.join("0000:02:00.0")).unwrap();
    std::fs::write(drm.join("card0/temp1_input"), "1").unwrap();
    assert_eq!(fallback(None), None);
}
