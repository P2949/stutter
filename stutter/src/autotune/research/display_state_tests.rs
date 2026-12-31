use super::*;

fn output(connector: &str) -> OutputState {
    OutputState {
        connector: connector.to_owned(),
        make: "Maker".to_owned(),
        model: "Panel".to_owned(),
        enabled: true,
        width: 3440,
        height: 1440,
        refresh_millihertz: 155_000,
        adaptive_sync: Some(true),
        x: 0,
        y: 0,
        transform: 0,
        scale_thousandths: 1000,
    }
}

fn digest(outputs: Vec<OutputState>) -> String {
    DisplaySnapshot::new(outputs).unwrap().sha256().unwrap()
}

#[test]
fn every_frozen_display_property_changes_the_identity() {
    let base = digest(vec![output("DP-3")]);
    let changes: [fn(&mut OutputState); 7] = [
        |o| o.connector = "HDMI-A-1".to_owned(),
        |o| o.refresh_millihertz = 144_000,
        |o| o.width = 2560,
        |o| o.adaptive_sync = Some(false),
        |o| o.model = "Other".to_owned(),
        |o| o.scale_thousandths = 1250,
        |o| o.transform = 1,
    ];
    for change in changes {
        let mut changed = output("DP-3");
        change(&mut changed);
        assert_ne!(digest(vec![changed]), base);
    }
    assert_ne!(digest(vec![output("DP-3"), output("DP-1")]), base);
}

#[test]
fn the_order_the_compositor_lists_outputs_in_does_not_change_the_identity() {
    assert_eq!(
        digest(vec![output("DP-3"), output("DP-1")]),
        digest(vec![output("DP-1"), output("DP-3")])
    );
}

#[test]
fn an_unusable_or_incomplete_snapshot_is_refused() {
    let mut disabled = output("DP-3");
    disabled.enabled = false;
    let mut no_mode = output("DP-3");
    no_mode.refresh_millihertz = 0;
    let mut unknown_sync = output("DP-3");
    unknown_sync.adaptive_sync = None;
    for outputs in [
        Vec::new(),
        vec![disabled.clone()],
        vec![no_mode],
        vec![unknown_sync],
        vec![output("DP-3"), output("DP-3")],
        vec![output("")],
    ] {
        assert!(DisplaySnapshot::new(outputs).is_err());
    }
    // A disabled second output is part of the recorded state.
    disabled.connector = "DP-1".to_owned();
    assert!(DisplaySnapshot::new(vec![output("DP-3"), disabled]).is_ok());
}
