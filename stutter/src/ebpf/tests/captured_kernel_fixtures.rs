//! What the loader derives from tracefs formats captured on a running 6.18.69 kernel.

use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::{
    drm_fence_tracepoints::discover_drm_fence_tracepoints,
    drm_tracepoints::discover_kms_tracepoints,
    ebpf::{
        tracepoint_format::stat_wait_offsets_at,
        tracepoints::{
            block_io::validate_block_io_tracepoint_offsets,
            drm_fence::drm_fence_tracepoint_offsets, kms::kms_provider_tracepoint_offsets,
        },
    },
    sched_state::classify_switch_prev_state,
};

fn captured() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tracepoints/linux_6_18_69_captured")
}

#[test]
fn stat_wait_reads_past_the_dynamic_task_name() {
    let offsets = stat_wait_offsets_at(&captured().join("sched/sched_stat_wait/format")).unwrap();

    assert_eq!((offsets.pid_offset, offsets.delay_offset), (12, 16));
}

#[test]
fn a_submitter_record_puts_the_sector_where_the_request_tracepoints_do() {
    let format = fs::read_to_string(captured().join("block/block_getrq/format")).unwrap();

    assert!(format.contains("sector_t sector;\toffset:16;\tsize:8;"));
}

#[test]
fn block_requests_have_no_pointer_so_device_and_sector_correlate_them() {
    let offsets = validate_block_io_tracepoint_offsets(&captured());

    assert!(offsets.block_rq && offsets.block_rq_has_rwbs);
    assert_eq!(offsets.block_rq_key_offset, None);
    assert_eq!(offsets.block_rq_issue_nr_sector_offset, Some(24));
    assert_eq!(offsets.block_rq_complete_nr_sector_offset, Some(24));
    assert_eq!(offsets.block_rq_issue_rwbs_offset, Some(34));
    assert_eq!(offsets.block_rq_complete_rwbs_offset, Some(34));
}

#[test]
fn fence_probe_takes_the_wait_pair_and_signaled_with_32_bit_identifiers() {
    let discovery = discover_drm_fence_tracepoints(&captured());

    assert_eq!(
        discovery.selected_wait_start().unwrap().name,
        "dma_fence_wait_start"
    );
    assert_eq!(
        discovery.selected_wait_done().unwrap().name,
        "dma_fence_wait_end"
    );
    // `dma_fence_enable_signal` only asks for a signal.
    assert_eq!(
        discovery.selected_signal().unwrap().name,
        "dma_fence_signaled"
    );

    let offsets = drm_fence_tracepoint_offsets(&discovery).unwrap();
    assert!(offsets.has_wait_interval && offsets.has_signal);
    for (context, seqno, size, timeline) in [
        (
            offsets.wait_start_context_offset,
            offsets.wait_start_seqno_offset,
            offsets.wait_start_id_size,
            offsets.wait_start_timeline_offset,
        ),
        (
            offsets.wait_done_context_offset,
            offsets.wait_done_seqno_offset,
            offsets.wait_done_id_size,
            offsets.wait_done_timeline_offset,
        ),
        (
            offsets.signal_context_offset,
            offsets.signal_seqno_offset,
            offsets.signal_id_size,
            offsets.signal_timeline_offset,
        ),
    ] {
        // The timeline is a dynamic string here, so it is not read as a number.
        assert_eq!((context, seqno, size, timeline), (16, 20, 4, 0));
    }
}

#[test]
fn scheduler_events_are_found_under_the_name_this_kernel_uses() {
    let temp = tempfile::tempdir().unwrap();
    let done = "gpu_scheduler/drm_sched_job_done";
    fs::create_dir_all(temp.path().join(done)).unwrap();
    fs::copy(
        captured().join(done).join("format"),
        temp.path().join(done).join("format"),
    )
    .unwrap();

    let discovery = discover_drm_fence_tracepoints(temp.path());

    assert_eq!(
        discovery.category("gpu_scheduler").unwrap().status,
        "available"
    );
    assert_eq!(discovery.supported_profile, "drm_sched partial");
    let offsets = drm_fence_tracepoint_offsets(&discovery).unwrap();
    assert!(offsets.has_signal && !offsets.has_wait_interval);
    assert_eq!(
        (
            offsets.signal_context_offset,
            offsets.signal_seqno_offset,
            offsets.signal_id_size
        ),
        (8, 16, 8)
    );
}

#[test]
fn vblank_identity_is_read_from_the_captured_crtc_and_sequence() {
    let kms = discover_kms_tracepoints(&captured());
    let offsets = kms_provider_tracepoint_offsets(&kms).unwrap();

    assert_eq!(offsets.vblank_crtc_offset, 8);
    assert_eq!(
        (offsets.vblank_sequence_offset, offsets.vblank_sequence_size),
        (12, 4)
    );
}

#[test]
fn switch_states_decode_as_the_kernels_own_print_table_names_them() {
    let format = fs::read_to_string(captured().join("sched/sched_switch/format")).unwrap();
    let table: Vec<(i64, &str)> = format
        .split("{ 0x")
        .skip(1)
        .map(|entry| {
            let (bit, rest) = entry.split_once(", \"").unwrap();
            let letter = rest.split_once('"').unwrap().0;
            (i64::from_str_radix(bit, 16).unwrap(), letter)
        })
        .collect();

    assert_eq!(table.len(), 8, "{table:?}");
    for &(bit, letter) in &table {
        let expected = match letter {
            "S" => "interruptible_sleep",
            "D" => "uninterruptible_sleep",
            "T" => "stopped",
            "t" => "traced",
            "X" => "exit_dead",
            "Z" => "exit_zombie",
            "P" => "parked",
            "I" => "idle",
            other => panic!("the kernel reports a state the decoder has no name for: {other}"),
        };
        assert_eq!(classify_switch_prev_state(bit), expected, "{letter}");
    }
    // The kernel prints `+` for the first bit above those it names: the task was preempted.
    let preempted = table.iter().map(|&(bit, _)| bit).max().unwrap() << 1;
    assert_eq!(classify_switch_prev_state(preempted), "preempted");
    assert_eq!(classify_switch_prev_state(0), "running");
}
