use std::os::unix::fs::PermissionsExt;

use super::*;

pub(in crate::autotune::research) struct Fake {
    _root: tempfile::TempDir,
    pub(in crate::autotune::research) roots: Roots,
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A twelve-thread CPU (six cores with SMT) and one AMD GPU, shaped like the kernel's views.
pub(in crate::autotune::research) fn fake() -> Fake {
    let root = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(root.path()).unwrap();
    let (proc, sys) = (base.join("proc"), base.join("sys"));
    write(&proc.join("sys/kernel/osrelease"), "6.18.57\n");
    write(
        &proc.join("cpuinfo"),
        "processor\t: 0\nmodel name\t: AMD Ryzen 5 7600X 6-Core Processor\nflags\t: x\n",
    );
    write(&sys.join("devices/system/cpu/online"), "0-11\n");
    write(&sys.join("devices/system/cpu/smt/active"), "1\n");
    for cpu in 0..12u32 {
        let sibling = if cpu < 6 { cpu + 6 } else { cpu - 6 };
        let (a, b) = (cpu.min(sibling), cpu.max(sibling));
        write(
            &sys.join(format!(
                "devices/system/cpu/cpu{cpu}/topology/thread_siblings_list"
            )),
            &format!("{a},{b}\n"),
        );
    }
    let card = sys.join("class/drm/card1/device");
    write(&card.join("vendor"), "0x1002\n");
    write(&card.join("device"), "0x744c\n");
    let drivers = sys.join("bus/pci/drivers/amdgpu");
    std::fs::create_dir_all(&drivers).unwrap();
    std::os::unix::fs::symlink(&drivers, card.join("driver")).unwrap();
    // A connector is not a card and is not read.
    write(&sys.join("class/drm/card1-DP-1/status"), "connected\n");
    let library = base.join("store/abc123-mesa-26.3.2/lib/libvulkan_radeon.so");
    write(&library, "driver");
    let installed = base.join("graphics/lib/libvulkan_radeon.so");
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(library, installed).unwrap();
    Fake {
        _root: root,
        roots: Roots {
            graphics: base.join("graphics"),
            proc,
            sys,
        },
    }
}

#[test]
fn the_kernel_cpu_topology_and_gpu_are_read_and_a_connector_is_not_a_gpu() {
    let f = fake();
    let hardware = capture(&f.roots).unwrap();
    assert_eq!(hardware.kernel_release, "6.18.57");
    assert_eq!(hardware.cpu_model, "AMD Ryzen 5 7600X 6-Core Processor");
    assert_eq!(hardware.online_cpus, "0-11");
    assert_eq!(hardware.smt_active, Some(true));
    // CPU0 and CPU6 are siblings of one core, not two cores (PLAN P0).
    assert_eq!(hardware.thread_siblings[0], "0,6");
    assert_eq!(hardware.thread_siblings[6], "0,6");
    assert_eq!(hardware.thread_siblings.len(), 12);
    assert_eq!(
        hardware.gpus,
        vec![Gpu {
            vendor: "0x1002".into(),
            device: "0x744c".into(),
            driver: "amdgpu".into(),
            vbios: None,
            board: None,
            firmware: Default::default(),
            userspace: Some("mesa-26.3.2".into()),
        }]
    );
}

#[test]
fn each_part_that_changes_is_named_and_the_same_hardware_matches() {
    let changed = |edit: &dyn Fn(&Fake)| {
        let f = fake();
        let before = capture(&f.roots).unwrap();
        edit(&f);
        compare(&before, &capture(&f.roots).unwrap())
    };
    assert_eq!(changed(&|_| {}), Ok(()));
    assert_eq!(
        changed(&|f| write(&f.roots.proc.join("sys/kernel/osrelease"), "6.19.0\n")),
        Err("HostKernelChanged")
    );
    // SMT switched off, a CPU taken offline, and a different CPU model are all topology changes.
    assert_eq!(
        changed(&|f| write(&f.roots.sys.join("devices/system/cpu/smt/active"), "0\n")),
        Err("HostCpuTopologyChanged")
    );
    assert_eq!(
        changed(&|f| write(&f.roots.sys.join("devices/system/cpu/online"), "0-9\n")),
        Err("HostCpuTopologyChanged")
    );
    assert_eq!(
        changed(&|f| write(
            &f.roots.proc.join("cpuinfo"),
            "model name\t: Another Processor\n"
        )),
        Err("HostCpuTopologyChanged")
    );
    // A different GPU device id, and a different bound driver.
    assert_eq!(
        changed(&|f| write(
            &f.roots.sys.join("class/drm/card1/device/device"),
            "0x7480\n"
        )),
        Err("HostGpuChanged")
    );
    assert_eq!(
        changed(&|f| {
            let device = f.roots.sys.join("class/drm/card1/device");
            std::fs::remove_file(device.join("driver")).unwrap();
            let other = f.roots.sys.join("bus/pci/drivers/radeon");
            std::fs::create_dir_all(&other).unwrap();
            std::os::unix::fs::symlink(other, device.join("driver")).unwrap();
        }),
        Err("HostGpuChanged")
    );
    // A second GPU appearing is a change too.
    assert_eq!(
        changed(&|f| {
            let card = f.roots.sys.join("class/drm/card2/device");
            write(&card.join("vendor"), "0x8086\n");
            write(&card.join("device"), "0x56a0\n");
            std::os::unix::fs::symlink(
                f.roots.sys.join("bus/pci/drivers/amdgpu"),
                card.join("driver"),
            )
            .unwrap();
        }),
        Err("HostGpuChanged")
    );
}

#[test]
fn an_unreadable_host_is_never_recorded_or_read_as_unchanged() {
    let f = fake();
    std::fs::remove_file(f.roots.proc.join("sys/kernel/osrelease")).unwrap();
    assert_eq!(capture(&f.roots).unwrap_err(), "HostHardwareUnreadable");
    let g = fake();
    std::fs::remove_dir_all(g.roots.sys.join("devices")).unwrap();
    assert_eq!(capture(&g.roots).unwrap_err(), "HostHardwareUnreadable");
}

#[test]
fn the_baseline_is_taken_once_and_later_hardware_is_compared_with_it() {
    let f = fake();
    let study = tempfile::tempdir().unwrap();
    std::fs::set_permissions(study.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(study.path()).unwrap();
    let uid = crate::syscall::geteuid();
    assert_eq!(
        status(&f.roots, &dir, uid, &"a".repeat(64)),
        Err("HostHardwareNotRecorded")
    );
    record_baseline(&f.roots, &dir, uid, &"a".repeat(64)).unwrap();
    assert_eq!(status(&f.roots, &dir, uid, &"a".repeat(64)), Ok(()));
    write(&f.roots.proc.join("sys/kernel/osrelease"), "6.19.0\n");
    assert_eq!(
        status(&f.roots, &dir, uid, &"a".repeat(64)),
        Err("HostKernelChanged")
    );
    // A restarted campaign keeps its original baseline instead of re-recording the changed host.
    record_baseline(&f.roots, &dir, uid, &"a".repeat(64)).unwrap();
    assert_eq!(
        status(&f.roots, &dir, uid, &"a".repeat(64)),
        Err("HostKernelChanged")
    );
    // A separate campaign gets its own baseline, without rewriting the first one's evidence.
    assert_eq!(
        status(&f.roots, &dir, uid, &"b".repeat(64)),
        Err("HostHardwareNotRecorded")
    );
    record_baseline(&f.roots, &dir, uid, &"b".repeat(64)).unwrap();
    assert_eq!(status(&f.roots, &dir, uid, &"b".repeat(64)), Ok(()));
    assert_eq!(
        status(&f.roots, &dir, uid, &"a".repeat(64)),
        Err("HostKernelChanged")
    );
}

/// Read-only capture of this machine, printing only the identity (no serials or paths):
/// `cargo test real_host_hardware -- --ignored --nocapture`.
#[test]
#[ignore = "reads this machine's /proc and /sys"]
fn real_host_hardware() {
    let hardware = capture(&Roots::system()).unwrap();
    println!("{hardware:#?}");
    assert_eq!(
        compare(&hardware, &capture(&Roots::system()).unwrap()),
        Ok(())
    );
}

#[test]
fn a_gpu_whose_identity_cannot_be_read_fails_the_capture() {
    for part in ["vendor", "device", "driver"] {
        let f = fake();
        let device = f.roots.sys.join("class/drm/card1/device");
        std::fs::remove_file(device.join(part)).unwrap();
        assert_eq!(capture(&f.roots), Err("HostHardwareUnreadable"), "{part}");
    }
}

#[test]
fn a_finished_campaign_is_judged_by_the_hardware_it_ended_on() {
    let f = fake();
    let study = tempfile::tempdir().unwrap();
    std::fs::set_permissions(study.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(study.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let campaign = "c".repeat(64);
    record_baseline(&f.roots, &dir, uid, &campaign).unwrap();
    record_final(&f.roots, &dir, uid, &campaign).unwrap();
    // A later kernel says nothing about the finished run.
    write(&f.roots.proc.join("sys/kernel/osrelease"), "6.19.0\n");
    record_final(&f.roots, &dir, uid, &campaign).unwrap();
    assert_eq!(status(&f.roots, &dir, uid, &campaign), Ok(()));
}

#[test]
fn a_display_controller_with_no_drm_card_is_not_an_empty_gpu_inventory() {
    // Beside a working card as well: a second GPU without one must not be left out.
    let second = fake();
    let pci = second.roots.sys.join("bus/pci/devices/0000:09:00.0");
    write(&pci.join("class"), "0x030200\n");
    write(&pci.join("vendor"), "0x10de\n");
    write(&pci.join("device"), "0x2684\n");
    assert!(capture(&second.roots).is_err());
    // The card's own controller is not a second one.
    write(&pci.join("vendor"), "0x1002\n");
    write(&pci.join("device"), "0x744c\n");
    capture(&second.roots).unwrap();
    let f = fake();
    std::fs::remove_dir_all(f.roots.sys.join("class/drm")).unwrap();
    // No GPU anywhere: an honest empty inventory.
    assert!(capture(&f.roots).unwrap().gpus.is_empty());
    write(
        &f.roots.sys.join("bus/pci/devices/0000:03:00.0/class"),
        "0x030000\n",
    );
    assert_eq!(capture(&f.roots).unwrap_err(), "HostHardwareUnreadable");
}

#[test]
fn the_board_firmware_and_mesa_build_are_recorded_and_a_change_in_them_is_a_change_of_gpu() {
    let f = fake();
    let base = f.roots.sys.parent().unwrap().to_owned();
    let older = capture(&f.roots).unwrap();
    let card = f.roots.sys.join("class/drm/card1/device");
    for (name, value) in [
        ("subsystem_vendor", "0x1025"),
        ("subsystem_device", "0x187a"),
        ("revision", "0xc0"),
        ("fw_version/smc_fw_version", "0x00685000"),
    ] {
        write(&card.join(name), value);
    }
    let link = |package: &str| {
        let library = base
            .join("store")
            .join(package)
            .join("lib/libvulkan_radeon.so");
        write(&library, "driver");
        let installed = f.roots.graphics.join("lib/libvulkan_radeon.so");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&installed);
        std::os::unix::fs::symlink(library, installed).unwrap();
    };
    link("abc123-mesa-26.3.2");

    let now = capture(&f.roots).unwrap();
    assert_eq!(now.gpus[0].board.as_deref(), Some("0x1025:0x187a:0xc0"));
    assert_eq!(now.gpus[0].userspace.as_deref(), Some("mesa-26.3.2"));
    assert_eq!(now.gpus[0].firmware["smc_fw_version"], "0x00685000");
    // A record made before these were read still compares.
    assert_eq!(compare(&older, &now), Ok(()));
    assert_eq!(compare(&now, &capture(&f.roots).unwrap()), Ok(()));

    link("def456-mesa-26.3.3");
    assert_eq!(
        compare(&now, &capture(&f.roots).unwrap()),
        Err("HostGpuChanged")
    );
    link("abc123-mesa-26.3.2");
    write(&card.join("fw_version/smc_fw_version"), "0x00685100");
    assert_eq!(
        compare(&now, &capture(&f.roots).unwrap()),
        Err("HostGpuChanged")
    );
}

#[test]
fn drift_after_a_campaign_ended_is_reported_beside_its_status_and_not_as_it() {
    let f = fake();
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study = std::fs::File::open(dir.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let campaign = "a".repeat(64);
    record_baseline(&f.roots, &study, uid, &campaign).unwrap();
    assert_eq!(drift_since_end(&f.roots, &study, uid, &campaign), None);
    record_final(&f.roots, &study, uid, &campaign).unwrap();
    assert_eq!(drift_since_end(&f.roots, &study, uid, &campaign), None);

    write(&f.roots.proc.join("sys/kernel/osrelease"), "6.19.0\n");

    assert_eq!(status(&f.roots, &study, uid, &campaign), Ok(()));
    assert_eq!(
        drift_since_end(&f.roots, &study, uid, &campaign),
        Some("HostKernelChanged")
    );
}

#[test]
fn a_userspace_driver_that_cannot_be_named_is_not_left_out_of_the_record() {
    let f = fake();
    std::fs::remove_file(f.roots.graphics.join("lib/libvulkan_radeon.so")).unwrap();
    assert_eq!(capture(&f.roots), Err("HostGraphicsUserspaceUnresolved"));
}

/// An end record that could not be taken is not "the campaign has not ended" (PLAN G0).
#[test]
fn a_failed_end_capture_is_not_replaced_by_the_host_as_it_is_later() {
    let f = fake();
    let dir = tempfile::tempdir().unwrap();
    let study = std::fs::File::open(dir.path()).unwrap();
    let uid = crate::syscall::geteuid();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    record_baseline(&f.roots, &study, uid, &"a".repeat(64)).unwrap();
    let library = f.roots.graphics.join("lib/libvulkan_radeon.so");
    let installed = std::fs::read_link(&library).unwrap();
    std::fs::remove_file(&library).unwrap();
    assert!(record_final(&f.roots, &study, uid, &"a".repeat(64)).is_err());
    std::os::unix::fs::symlink(installed, &library).unwrap();

    assert_eq!(
        status(&f.roots, &study, uid, &"a".repeat(64)),
        Err("HostHardwareNotRecorded")
    );
}
