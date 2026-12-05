use super::*;

fn frame(at: u64, ms: f64) -> GuardEvent {
    GuardEvent::Frame {
        at,
        event: FrameEvent {
            elapsed_ms: at * 1000,
            frametime_ms: ms,
        },
    }
}

#[test]
fn guard_facts_are_cut_to_the_stretch_not_the_whole_attempt() {
    // A slow tail early, a clean stretch later: only the clean stretch counts for a window over it.
    let mut events: Vec<GuardEvent> = (100..110).map(|at| frame(at, 40.0)).collect();
    events.extend((200..210).map(|at| frame(at, 8.0)));
    let whole = guards_over(&events, 1, 0, 1_000);
    let clean = guards_over(&events, 1, 200, 210);
    let (whole, clean) = (whole, clean);
    // Frame facts need the other signals too; when the builder reports none of them observed, nothing is cut at all.
    assert_eq!(whole.is_some(), clean.is_some());
    if let (Some(whole), Some(clean)) = (whole, clean) {
        assert!(clean.frame_p99_ms < whole.frame_p99_ms);
        assert_eq!(clean.frame_samples, 10);
        assert_eq!(whole.frame_samples, 20);
    }
}

#[test]
fn a_truncated_or_absent_entry_yields_no_events_for_the_replay() {
    let process = AttemptProcess {
        slot: 0,
        pid: stutter_core::ids::Pid::from(5),
        start_ticks: 9,
        uid: 0,
        started_unix: 0,
        completed_unix: 1,
    };
    let doc = vec![serde_json::json!({
        "attempt": 0, "pid": 5, "start_ticks": 9, "truncated": true, "events": []
    })];
    assert!(events_of(&doc, &process).is_none());
    assert!(events_of(&[], &process).is_none());
}

fn interval(at: u64, over_5ms: u64, lost: u64) -> GuardEvent {
    GuardEvent::Interval {
        at,
        source_ms: at.saturating_sub(1) * 1_000,
        records: 3,
        over_5ms,
        lost,
        scheduler_timing: Some(super::super::super::action_epochs::fixture_timing(
            at.saturating_sub(1) * 1_000,
        )),
    }
}

#[test]
fn the_foreground_count_is_what_the_intervals_inside_the_stretch_summed_and_never_a_silent_zero() {
    let events: Vec<GuardEvent> = (100..=110).map(|at| interval(at, at - 100, 0)).collect();
    // At one-second receipt precision, only the interval safely away from both boundaries is counted.
    assert_eq!(foreground_over(&events, 102, 105, &[]), Some(4));
    // No interval event in the stretch, or only one that straddles it: unknown.
    assert_eq!(foreground_over(&events, 200, 210, &[]), None);
    assert_eq!(foreground_over(&events, 103, 103, &[]), None);
    assert_eq!(foreground_over(&[], 0, 1_000, &[]), None);
    // A lossy interval, or one that carried no record, voids the stretch.
    let mut lossy = events.clone();
    lossy[4] = interval(104, 4, 1);
    assert_eq!(foreground_over(&lossy, 102, 105, &[]), None);
    let mut reordered = events.clone();
    reordered.swap(4, 5);
    assert_eq!(
        foreground_over(&reordered, 102, 105, &[]),
        None,
        "reordered source intervals cannot leave a partial guard population"
    );
    let mut empty = events;
    empty[4] = GuardEvent::Interval {
        at: 104,
        source_ms: 103_000,
        records: 0,
        over_5ms: 0,
        lost: 0,
        scheduler_timing: None,
    };
    assert_eq!(foreground_over(&empty, 102, 105, &[]), None);
}

#[test]
fn facts_replayed_from_the_archive_carry_the_foreground_count() {
    let mut events: Vec<GuardEvent> = (100..110).map(|at| frame(at, 8.0)).collect();
    // Without any interval event there are no facts at all, whatever else was observed.
    assert!(guards_over(&events, 1, 100, 110).is_none());
    events.push(GuardEvent::Gpu {
        at: 101,
        sample: GpuSample {
            elapsed_ms: 101_000,
            render_node: Some("renderD128".into()),
            temp_millidegrees: Some(50_000),
            ..Default::default()
        },
    });
    events.push(GuardEvent::CpuFreq {
        at: 101,
        event: CpuFreqRecord {
            elapsed_ms: 101_000,
            freq_khz: 4_000_000,
            ..Default::default()
        },
    });
    events.extend((100..=110).map(|at| interval(at, 7, 0)));
    let facts = guards_over(&events, 1, 100, 110).expect("every guard signal was observed");
    // The intervals stamped within a second of either edge may belong to the other side: 102 to 109 are counted, eight of
    // seven.
    assert_eq!(facts.foreground_over_5ms, 56);
    let mut reordered_frame = events.clone();
    if let GuardEvent::Frame { event, .. } = &mut reordered_frame[9] {
        event.elapsed_ms = 90_000;
    }
    assert!(guards_over(&reordered_frame, 1, 100, 110).is_none());
    let mut reordered_gpu = events.clone();
    reordered_gpu.push(GuardEvent::Gpu {
        at: 102,
        sample: GpuSample {
            elapsed_ms: 100_000,
            render_node: Some("renderD128".into()),
            temp_millidegrees: Some(50_000),
            ..Default::default()
        },
    });
    assert!(guards_over(&reordered_gpu, 1, 100, 110).is_none());
    let mut reordered_cpu = events.clone();
    reordered_cpu.push(GuardEvent::CpuFreq {
        at: 102,
        event: CpuFreqRecord {
            elapsed_ms: 100_000,
            freq_khz: 4_000_000,
            ..Default::default()
        },
    });
    assert!(guards_over(&reordered_cpu, 1, 100, 110).is_none());
    let mut shifted = super::super::super::action_epochs::fixture_timing(105_000).capture;
    shifted.realtime_ns += 1_000_000_000;
    assert!(guards_over_with_gate_boundaries(&events, 1, 100, 110, &[shifted]).is_none());
    let delayed: Vec<_> = events
        .iter()
        .cloned()
        .map(|mut event| {
            match &mut event {
                GuardEvent::Frame { at, .. }
                | GuardEvent::Gpu { at, .. }
                | GuardEvent::CpuFreq { at, .. }
                | GuardEvent::Interval { at, .. } => *at = 900_000,
                _ => {}
            }
            event
        })
        .collect();
    assert_eq!(guards_over(&delayed, 1, 100, 110), Some(facts));
    // A stretch with no interior has no guard facts.
    assert!(guards_over(&events, 1, 100, 102).is_none());
    assert!(guards_over(&events, 1, 0, 0).is_none());
}
