use super::*;

fn context(stats: Option<super::super::frame_stats::FrameStats>) -> NativeContext {
    NativeContext {
        game_version: Some("2.3".into()),
        preset_name: Some("RT".into()),
        gpu_name: Some("gpu".into()),
        upscaling_type: Some(0),
        ray_tracing_enabled: Some(false),
        frame_generation_type: Some(0),
        render_width: None,
        render_height: None,
        dynamic_resolution: None,
        pacing: None,
        frame_count: 2000,
        frame_stats: stats,
    }
}

#[test]
fn a_context_sealed_before_tail_statistics_still_replays_and_a_sealed_one_must_match() {
    let stats = super::super::frame_stats::FrameStats::of(&vec![10.0; 2000]);
    assert!(stats.is_some());
    let replayed = context(stats);
    assert!(
        context(None).matches_replay(&replayed),
        "old results replay"
    );
    assert!(replayed.matches_replay(&replayed));
    let mut forged = replayed.clone();
    forged.frame_stats.as_mut().unwrap().p99_frame_ms = 1.0;
    assert!(
        !forged.matches_replay(&replayed),
        "a recorded tail must match the files"
    );
    let mut other = context(None);
    other.frame_count = 1999;
    assert!(!other.matches_replay(&replayed), "other fields still bind");
}
