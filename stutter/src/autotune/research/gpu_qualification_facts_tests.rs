use super::*;

const BOOT: &str = "255a1b3b-5f48-4bcb-b296-8a1ba23e2583";

/// One sample a second, each `busy_percent` of the second spent on the GPU.
fn capture(seconds: u64, busy_percent: u64) -> Capture {
    Capture {
        schema: CAPTURE_SCHEMA,
        run_id: "r0".into(),
        boot_id: BOOT.into(),
        pid: Pid::from(7),
        start_ticks: 1,
        pci_slot: "slot".into(),
        game_app_id: 1,
        game_build: "b".into(),
        tool: "t".into(),
        config_pre: "fp".into(),
        config_post: "fp".into(),
        anchor_unix: 1_000,
        anchor_boot_ms: 50_000,
        samples: (0..=seconds)
            .map(|i| Sample {
                boot_ms: 50_000 + i * 1000,
                gfx_ns: Some(i * busy_percent * 10_000_000),
                power_uw: None,
                junction_millic: None,
            })
            .collect(),
    }
}

#[test]
fn only_an_unbroken_fully_read_loaded_stretch_counts() {
    assert_eq!(capture(600, 90).loaded_seconds(), 600);
    assert_eq!(capture(600, LOADED_GFX_PERCENT).loaded_seconds(), 600);
    assert_eq!(capture(600, LOADED_GFX_PERCENT - 1).loaded_seconds(), 0);
    assert_eq!(capture(600, 90).window(), Some((1_000, 1_600)));

    // An unread counter, a counter that restarted, and a gap each end the stretch: the longest side counts.
    let mut unread = capture(600, 90);
    unread.samples[200].gfx_ns = None;
    assert_eq!(unread.loaded_seconds(), 399);
    let mut restarted = capture(600, 90);
    restarted.samples[200].gfx_ns = Some(0);
    assert_eq!(restarted.loaded_seconds(), 399);
    let mut gap = capture(600, 90);
    gap.samples.drain(100..106);
    assert_eq!(gap.loaded_seconds(), 600 - 106);
}
