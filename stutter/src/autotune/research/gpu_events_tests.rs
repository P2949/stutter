use super::*;

const BDF: &str = "0000:03:00.0";

#[test]
fn the_historical_amdgpu_reset_lines_are_resets() {
    for line in [
        "amdgpu 0000:03:00.0: amdgpu: ring gfx_0.0.0 timeout, signaled seq=1, emitted seq=3",
        "amdgpu 0000:03:00.0: amdgpu: ring comp_1.0.0 timeout, signaled seq=1, emitted seq=3",
        "amdgpu 0000:03:00.0: amdgpu: ring sdma0 timeout, signaled seq=1, emitted seq=3",
        "amdgpu 0000:03:00.0: amdgpu: Ring gfx_0.0.0 reset failed",
        "amdgpu 0000:03:00.0: amdgpu: GPU reset begin!. Source:  1",
        "amdgpu 0000:03:00.0: amdgpu: MODE1 reset",
        "amdgpu 0000:03:00.0: amdgpu: VRAM is lost due to GPU reset!",
        "amdgpu 0000:03:00.0: amdgpu: GPU reset(1) succeeded!",
        "[drm] device wedged, but recovered through reset amdgpu",
    ] {
        assert_eq!(classify(line, Some(BDF)), Some(LineClass::Reset), "{line}");
    }
}

#[test]
fn vm_faults_are_counted_and_ordinary_amdgpu_lines_are_not() {
    assert_eq!(
        classify(
            "amdgpu 0000:03:00.0: amdgpu: [gfxhub] page fault (src_id:0 ring:24 vmid:3)",
            Some(BDF)
        ),
        Some(LineClass::VmFault)
    );
    for quiet in [
        "amdgpu 0000:03:00.0: amdgpu: ring gfx_0.0.0 uses VM inv eng 0 on hub 0",
        "amdgpu 0000:03:00.0: amdgpu: SMU is initialized successfully!",
        "amdgpu 0000:03:00.0: amdgpu: Dumping IP State",
    ] {
        assert_eq!(classify(quiet, Some(BDF)), None, "{quiet}");
    }
}

#[test]
fn a_ring_timeout_needs_the_ring_to_be_named() {
    assert_eq!(
        classify("amdgpu: the ring timeout threshold is 10000", None),
        None
    );
    assert_eq!(
        classify("amdgpu: ring  timeout", None),
        None,
        "an empty ring name is not a ring"
    );
}

#[test]
fn pcie_errors_count_only_when_uncorrected_or_fatal_and_about_the_gpu() {
    let fatal = "pcieport 0000:00:01.0: AER: Uncorrected (Fatal) error received: 0000:03:00.0";
    let non_fatal =
        "pcieport 0000:00:01.0: AER: Uncorrected (Non-Fatal) error received: 0000:03:00.0";
    let corrected = "pcieport 0000:00:01.0: AER: Corrected error received: 0000:03:00.0";
    let other_device =
        "pcieport 0000:00:1c.0: AER: Uncorrected (Fatal) error received: 0000:05:00.0";
    assert_eq!(classify(fatal, Some(BDF)), Some(LineClass::PcieFatal));
    assert_eq!(classify(non_fatal, Some(BDF)), Some(LineClass::PcieFatal));
    assert_eq!(classify(corrected, Some(BDF)), None);
    assert_eq!(classify(other_device, Some(BDF)), None);
    // With no known GPU address only a fatal line counts; a non-fatal one is not attributed.
    assert_eq!(classify(fatal, None), Some(LineClass::PcieFatal));
    assert_eq!(classify(non_fatal, None), None);
    assert_eq!(classify(corrected, None), None);
}

#[test]
fn unrelated_and_foreign_lines_are_not_gpu_events() {
    for line in [
        "nvidia: reset",
        "i915 0000:00:02.0: GPU HANG: ecode 9:1:85dffffb",
        "usb 1-4: reset high-speed USB device number 4",
        "",
    ] {
        assert_eq!(classify(line, Some(BDF)), None, "{line}");
        assert!(!is_gpu_related(line), "{line}");
    }
    assert!(is_gpu_related("amdgpu: anything"));
    assert!(is_gpu_related(
        "pcieport 0000:00:01.0: AER: Uncorrected (Fatal) error"
    ));
}

#[test]
fn lines_of_one_event_group_together_without_merging_separate_events() {
    assert_eq!(event_groups(&[], 5), 0);
    assert_eq!(event_groups(&[100], 5), 1);
    // Five timeouts within 41 seconds, seconds apart, are one cluster per gap above the window.
    assert_eq!(event_groups(&[100, 101, 103, 140, 141], 5), 2);
    // Unsorted input and a line exactly one window away.
    assert_eq!(event_groups(&[110, 100, 105], 5), 1);
    assert_eq!(event_groups(&[100, 106], 5), 2);
}

#[test]
fn the_search_pattern_names_every_class() {
    for needle in [
        "GPU reset",
        "MODE1 reset",
        "device wedged",
        "page fault",
        "Uncorrected",
    ] {
        assert!(SEARCH_PATTERN.contains(needle), "{needle}");
    }
}
