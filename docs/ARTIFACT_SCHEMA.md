# stutter Artifact Schema

This document describes the on-disk run artifact contract for `stutter`.
The canonical stable machine-readable interface is:

```text
stutter report --analysis-json <run-dir>
```

Raw artifact files are documented for debugging, testing, benchmarking, and
offline automation, but consumers should prefer `report --analysis-json` unless
they specifically need raw event streams.

Advisor JSON is a separate recommendation artifact. `stutter advisor --json`
emits schema-versioned reports with inline `fix_plans`; each fix plan has
`schema_version = 1`, expected metric movement, validation recipe, safety risk,
and stop conditions. See [docs/TUNING_WORKFLOW.md](TUNING_WORKFLOW.md).

Profile plan explanation artifacts are separate audit artifacts. `stutter profile-plan --json`
emits a profile explanation report containing the selected
profile name, profile path, requested profile name, tree PID, snapshot task
count, matched and unmatched task counts, per-rule actions and match criteria,
match basis, class counts, top thread `comm`, top process `process_comm`, broad
process-comm captures, highlighted task entries, warnings, and pending action
counts. These artifacts explain what a profile would do before applying or
benchmarking it. When generated from a multi-profile file, the command should
include `--profile-name` for reproducibility.

## Canonical Artifact Registry

The canonical artifact list is `stutter/src/artifacts.rs`.

Any patch that adds, renames, or removes a run artifact must update
`ArtifactKind`, `ArtifactSpec`, session writing, session loading, validation,
report data-quality behavior, and probe registry references in the same change.

`frame_events.json` is the canonical frame event stream.
`frame_correlation.json` remains a legacy alias for compatibility with older
recordings.

## Run Directory Layout

A typical run directory contains:

```text
<run-dir>/
  metadata.json
  session.json
  interval.json
  spike_events.json
  tree_events.json
  irq_events.json
  gpu_samples.json
  frame_correlation.json
  frame_events.json
  migration_events.json
  cpu_freq_samples.json
  io_events.json
  scx_events.json
  runtime_slices.json
  focus_events.json
  foreground_events.json
  workload_progress.json
  kms_flip_events.json
  drm_fence_events.json
  wayland_presentation_events.json
  display_topology.json
  dmabuf_events.json
  gpu_engine_samples.json
```

Required:

- `session.json`

Strongly recommended:

- `metadata.json`

Optional streams:

- `interval.json`
- `spike_events.json`
- `tree_events.json`
- `irq_events.json`
- `gpu_samples.json`
- `frame_correlation.json`
- `frame_events.json`
- `migration_events.json`
- `cpu_freq_samples.json`
- `io_events.json`
- `scx_events.json`
- `runtime_slices.json`
- `focus_events.json`
- `foreground_events.json`
- `workload_progress.json`
- `kms_flip_events.json`
- `drm_fence_events.json`
- `wayland_presentation_events.json`
- `display_topology.json`
- `dmabuf_events.json`
- `gpu_engine_samples.json`

## JSON vs NDJSON

`session.json` and `metadata.json` are JSON objects.

All event streams are newline-delimited JSON, also called NDJSON. Each non-empty
line is one complete JSON object. Empty files are valid for optional streams
when the stream is intentionally empty.

Missing optional files should produce validation warnings or data-quality notes,
not immediate parse failures. Invalid optional files that are present are errors.
For example, a malformed `interval.json` makes validation fail, but a missing
`interval.json` may only lower data quality.

## Schema Versioning

The schema version is stored in:

- `session.core.schema_version`, serialized as top-level `schema_version` in
  `session.json`
- `metadata.core.schema_version`, serialized as top-level `schema_version` in
  `metadata.json`

The current supported version is `recorder::SESSION_SCHEMA_VERSION`; in the
current implementation, that resolves to `23`.

Version behavior:

- Older schema versions must warn, not hard-fail, if the JSON is still
  structurally deserializable.
- Newer schema versions are incompatible. Validation should fail.
- Metadata and session schema versions should be compatible with each other.
- An unknown enumeration value fails the load; it is never mapped to a default.

Nanosecond fields are 64-bit integers and Unix timestamps exceed 2^53, so a consumer must parse them
with an integer-aware JSON parser. JavaScript's `JSON.parse` rounds them.

`stutter report --analysis-json` includes these data-quality fields:

- `data_quality.schema_version`
- `data_quality.expected_schema_version`
- `data_quality.validation_warnings`
- `data_quality.validation_errors`

## File Contracts

### `session.json`

Purpose:

- Complete run summary and primary artifact manifest.
- Includes run metadata, config, task summaries, retained top spikes, and counts
  for external artifact streams.

Format: JSON object.

Status: Required.

Version behavior:

- Older deserializable versions warn.
- Newer versions are incompatible and fail validation.

Key fields:

- `schema_version`
- `run_name`
- `duration_ms`
- `active_expanded_tasks`
- `interval_record_count`
- `spike_events_retained_count`
- `spike_events_dropped_count`
- `spike_events_truncated`
- `event_stream_write_errors`
- `first_event_stream_write_error`
- `block_io_correlation_basis`
- `drop_counters`
- `cpu_perf_sample_count`
- `cpu_perf_open_errors`
- `cpu_perf_read_errors`
- `cpu_perf_skipped_tasks`
- `cpu_perf_last_error`
- `runtime_slice_count`
- `runtime_slice_read_errors`
- `runtime_slice_skipped_tasks`
- `runtime_slice_source`
- `focus_event_count`
- `foreground_event_count`
- `kms_flip_event_count`
- `drm_fence_event_count`
- `wayland_presentation_event_count`
- `dmabuf_event_count`
- `gpu_engine_sample_count`
- `display_path`
- `config.kms_timing`
- `config.kms_card`
- `config.kms_connector`
- `config.kms_crtc`
- `config.drm_fence_latency`
- `config.drm_fence_render_card`
- `config.drm_fence_display_card`
- `config.drm_fence_driver`
- `config.wayland_presentation`
- `config.wayland_presentation_log`
- `config.wayland_presentation_source`
- `config.dmabuf_tracking`
- `config.dmabuf_log`
- `config.gpu_engine_sampling`
- `config.display_topology`
- `config.display_path_label`
- `config.display_render_gpu`
- `config.display_scanout_gpu`
- `config.display_connector`
- `foreground_source`
- `final_foreground_pid`
- `final_foreground_app_id`
- `final_foreground_class`
- `final_foreground_status`
- `final_foreground_window_id`
- `final_foreground_workspace`
- `final_foreground_confidence`
- `final_foreground_stale_ms`
- `final_foreground_reason`

Consistency rules:

- `interval_record_count` should match the number of records in `interval.json`
  when that file is present.
- `spike_events_retained_count` should match `spike_events.json` when present.
- `gpu_sample_count` should match `gpu_samples.json` when present.
- `block_io_event_count` should match `io_events.json` when present.
- `runtime_slice_count` should match `runtime_slices.json` when present.
- `frame_event_count` should match `frame_correlation.json` or
  `frame_events.json` when present.
- `foreground_event_count` should match `foreground_events.json` when present.
- `kms_flip_event_count` should match `kms_flip_events.json` when present.
- `drm_fence_event_count` should match `drm_fence_events.json` when present.
- `wayland_presentation_event_count` should match
  `wayland_presentation_events.json` when present.
- `dmabuf_event_count` should match `dmabuf_events.json` when present.
- `gpu_engine_sample_count` should match `gpu_engine_samples.json` when present.
- `event_stream_write_errors > 0` means stream artifacts may be incomplete.
- Nonzero `drop_counters` means kernel-side event loss occurred.

### `metadata.json`

Purpose:

- Duplicate, compact run metadata and artifact counts.
- Useful for quick scanning, indexing, and validation without reading the full
  task list.

Format: JSON object.

Status: Strongly recommended.

Version behavior:

- Older deserializable versions warn.
- Newer versions are incompatible and fail validation.

Key fields:

- `schema_version`
- `run_name`
- `started_at`
- `ended_at`
- `duration_ms`
- `active_expanded_tasks`
- `focus_event_count`
- `foreground_event_count`
- artifact count fields copied from `session.json`

Consistency rules:

- Counts should match `session.json` where duplicated.
- The schema version should be compatible with the session schema.

### `interval.json`

Purpose:

- Per-interval and per-task summary records.
- Used for time-windowed correlation around spike clusters and frame spikes.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated.
- Invalid present file is an error.

Important fields:

- `elapsed_ms`
- `task`
- `active`
- `class`
- `comm`
- `process_pid`
- `process_comm`
- `samples`
- `p99_ns`
- `max_ns`
- `over_1ms`
- `over_2ms`
- `over_5ms`
- `cpu_psi_some`
- `mem_psi_some`
- `mem_psi_full`
- `io_psi_some`
- `io_psi_full`
- `major_faults`
- `minor_faults`
- `cpu_perf`
- `percentile_scope`
- `histogram`
- `stored_samples`
- `truncated_samples`

Consistency rules:

- The number of records should match `session.json` field
  `interval_record_count`.
- `percentile_scope` is `exact` while every sample was stored, and `histogram`
  once the raw sample store was full. A `histogram` p95/p99 is the upper bound
  of its bucket (the observed maximum for the open last bucket), so it can read
  higher than the exact value. Counts, maximum, tail thresholds and the
  histogram itself include every sample either way, and the controller's
  objectives are computed from those, not from the truncated raw store.
- A latency sample covers a wakeup up to the switch-in that follows it. Time a
  task spends runnable after being preempted, without a new wakeup, is not
  measured, so these values are not total run-queue wait.

### `spike_events.json`

Purpose:

- Retained scheduler spike events above the configured threshold.
- Preferred raw input for cluster analysis.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated; reports can fall back to `session.top_spikes`.
- Invalid present file is an error.

Important fields:

- `elapsed_ms`
- `task`
- `class`
- `comm`
- `process_pid`
- `latency_ns`
- `wakeup_ns`
- `switch_ns`
- `wakeup_target_cpu`
- `target_pending_wakeups`
- `observed_runnable_depth`
- `waker_tid`
- `waker_comm`
- `cause_tags`
- `primary_cause`

Notes:

- `target_pending_wakeups` and `observed_runnable_depth` are monitored-target
  diagnostic approximations. They are not literal kernel runqueue depth and
  must not be interpreted as `rq->nr_running`.

Consistency rules:

- The number of records should match `session.json` field
  `spike_events_retained_count`.
- If `spike_events_truncated` is true, consumers should treat absence of some
  spikes as expected.

### `gpu_samples.json`

Purpose:

- GPU telemetry samples from supported local sources.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated.
- Invalid present file is an error.

Important fields:

- `elapsed_ms`
- `gpu_busy_percent`
- `vram_used_bytes`
- `vram_total_bytes`
- `vram_used_percent`
- `gpu_clock_mhz`
- `mem_clock_mhz`
- `temp_millidegrees`
- `power_microwatts`

Consistency rules:

- The number of records should match `session.json` field `gpu_sample_count`.

### `io_events.json`

Purpose:

- Block-I/O correlation events.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated.
- Invalid present file is an error.

Important fields:

- `elapsed_ms`
- `tid`
- `correlation_basis`
- `dev`
- `sector`
- `nr_sector`
- `duration_ns`
- `timestamp_ns`
- `rwbs`

Consistency rules:

- `session.core.block_io_correlation_basis` describes how these events were
  correlated.
- If the correlation basis is weak or fallback, consumers should treat diagnosis
  confidence cautiously.
- The number of records should match `session.json` field
  `block_io_event_count`.

### `runtime_slices.json`

Purpose:

- Per-thread CPU runtime/wait deltas sampled from procfs.
- Adds context for whether a target was runnable-but-waiting or actually
  consuming CPU time near a spike.
- Used as supporting diagnosis evidence only.

Format: NDJSON.

Status: Optional stream. Written when `--runtime-slices` is enabled, including
through the `diagnosis` preset unless disabled with `--no-runtime-slices`.

Version behavior:

- Missing file is tolerated and should lower confidence rather than prove
  anything.
- Invalid present file is an error.

Important fields:

- `elapsed_ms`
- `task`
- `process_pid`
- `class`
- `comm`
- `process_comm`
- `source`: `proc_schedstat` or `proc_stat_fallback`
- `interval_ms`
- `runtime_delta_ns`
- `runqueue_wait_delta_ns`
- `timeslices_delta`
- `user_runtime_delta_ns`
- `system_runtime_delta_ns`
- `runtime_ratio`
- `wait_ratio`
- `avg_runtime_per_slice_ns`
- `avg_wait_per_slice_ns`
- `valid`
- `unavailable_reason`

Notes:

- `/proc/<pid>/task/<tid>/schedstat` provides runtime, runqueue wait time, and
  timeslice count in nanoseconds/counts.
- If schedstat is unavailable, `/proc/<pid>/task/<tid>/stat` is used as a
  runtime-only fallback. Fallback records do not include runqueue wait data.
- First samples establish a baseline and are not emitted as fake zero-delta
  records.

### `frame_events.json` and `frame_correlation.json`

Purpose:

- Frame timing artifacts for frame-spike diagnosis.

Format: NDJSON.

Status: Optional streams.

Version behavior:

- Missing files are tolerated.
- Invalid present files are errors.

Important fields:

- `elapsed_ms`
- `frametime_ms`

Compatibility notes:

- `frame_correlation.json` is the historical/report file.
- `frame_events.json` is accepted as a stream fallback.
- If both files are present, validation checks both.
- Consumers should use `report --analysis-json` for stable frame diagnosis
  output.

- If frame timestamps are not anchored to an observed monotonic timestamp,
  frame alignment is approximate and data quality may be downgraded.

### `foreground_events.json`

Purpose:

- Foreground-window context from compositor/X11 providers.
- Used to correlate scheduler/frame spikes with the user-visible active app.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated unless foreground collection was requested.
- Invalid present file is an error.

Important fields:

- `elapsed_ms`
- `source`
- `status`
- `pid`
- `app_id`
- `class`
- `title`
- `window_id`
- `workspace`
- `confidence`
- `stale_ms`
- `reason`

Privacy:

- `title` is `null` unless `--foreground-include-title` is set.
- Browser tab titles and terminal titles can leak private data; consumers must
  not assume titles are present.

Consistency rules:

- The number of records should match `session.json` field
  `foreground_event_count`.
- The final foreground identity fields in `session.json` are derived from the
  last recorded foreground event, including status, window/container ID,
  workspace, confidence, stale age, and provider reason.

### `kms_flip_events.json`

Purpose:

- Optional DRM/KMS pageflip, vblank, and flip-duration evidence.
- Helps correlate frame outliers with scanout/pageflip completion timing.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated and means the probe was unavailable or disabled.
- Invalid present file is an error.
- Missing KMS events are not proof that scanout timing was healthy.
- Live collection currently emits from compatible DRM, i915, or amdgpu pageflip/vblank tracepoints.

Important fields:

- `elapsed_ms`
- `timestamp_ns`
- `source`
- `card`
- `driver`
- `crtc_id`
- `connector`
- `event_kind`
- `sequence`
- `request_ns`
- `done_ns`
- `duration_ns`
- `flags`
- `confidence`

Consistency rules:

- The number of records should match `session.json` field
  `kms_flip_event_count` when present.
- Report analysis exposes a derived `kms_timing.scanout_window_estimate` summary
  from consecutive `done_ns` timestamps. It estimates top-of-screen visibility at
  `pageflip_done_ns` and bottom-of-screen visibility at
  `pageflip_done_ns + refresh_period_ns`; this is not photon latency and excludes
  monitor processing and pixel response.

### `drm_fence_events.json`

Purpose:

- Optional DRM/dma-fence wait, signal, and interval evidence.
- Helps identify GPU queue/fence delay near frame or KMS timing outliers.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated and means the probe was unavailable or disabled.
- Invalid present file is an error.
- Missing fence events are not proof that no GPU/display wait occurred.
- Live collection can tag generic dma-fence/drm-sched, amdgpu render-side, and
  i915 display-side providers when compatible tracepoints expose stable identity
  fields.

Important fields:

- `elapsed_ms`
- `timestamp_ns`
- `source`
- `event_kind`
- `driver`
- `card`
- `gpu_role`
- `pid`
- `tid`
- `comm`
- `context`
- `seqno`
- `timeline_hash`
- `wait_start_ns`
- `wait_done_ns`
- `signal_ns`
- `duration_ns`
- `exporter_driver`
- `importer_driver`
- `correlation_basis`
- `confidence`

Consistency rules:

- The number of records should match `session.json` field
  `drm_fence_event_count` when present.
- `importer_driver` describes the wait side of an interval. `exporter_driver`
  describes a matched signal side when the same fence key was observed. When
  both are present, reports may emit `cross_gpu_display_wait_candidate` style
  evidence, but must not treat it as exact copy latency.
- `correlation_basis=context_seqno` is the strongest supported key.
  `timeline_seqno` and `driver_time_overlap` are weaker supporting evidence.

### `wayland_presentation_events.json`

Purpose:

- Optional Wayland presentation feedback or cooperative compositor log events.
- Helps correlate commit-to-present delay, discarded frames, output identity,
  and zero-copy/direct-scanout hints with frame outliers.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated and means no cooperative presentation source was
  available or enabled.
- Invalid present file is an error.
- Missing Wayland presentation events are not proof that presentation timing was
  healthy.
- Cooperative log producers should follow `docs/WAYLAND_PRESENTATION_LOG.md`.
- The `wayland-probe` self-test command writes the same stream for stutter's own
  test surface when the binary is built with `--features wayland-probe`.

Important fields:

- `elapsed_ms`
- `source`
- `app_id`
- `surface_role`
- `commit_ns`
- `presented_ns`
- `commit_to_present_ns`
- `output_name`
- `refresh_ns`
- `sequence`
- `zero_copy`
- `discarded`
- `flags`
- `confidence`

Consistency rules:

- The number of records should match `session.json` field
  `wayland_presentation_event_count` when present.

### `display_topology.json`

Purpose:

- Optional best-effort snapshot of display/GPU topology at recording start.
- Helps reports and A/B comparisons distinguish direct render+scanout from
  PRIME/cross-GPU scanout.

Format: JSON object.

Status: Optional artifact.

Version behavior:

- Missing file is tolerated for old runs.
- Invalid present file is an error.
- Unknown topology is unavailable evidence, not proof of direct scanout.

Important fields:

- `collected_at_elapsed_ms`
- `session_type`
- `compositor`
- `drm_devices`
- `connectors`
- `guessed_path`
- `warnings`

Consistency rules:

- `session.display_path` is derived from this artifact when manual display-path
  metadata is not supplied.
- A/B comparison may downgrade confidence when selected connector EDID or mode
  evidence differs between runs.

### `dmabuf_events.json`

Purpose:

- Optional cooperative DMABUF format/modifier/import evidence.
- Helps identify cross-GPU import, linear/modifier mismatch, scanout-capability,
  zero-copy, and copy-required candidates.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated and means no cooperative DMABUF source was available
  or enabled.
- Invalid present file is an error.
- Copy-required events are candidate attribution, not exact copy latency.

Important fields:

- `elapsed_ms`
- `source`
- `app_id`
- `surface_role`
- `output_name`
- `width`
- `height`
- `format`
- `modifier`
- `modifier_name`
- `planes`
- `allocation_driver`
- `import_driver`
- `allocation_card`
- `import_card`
- `linear`
- `scanout_capable`
- `zero_copy`
- `explicit_sync`
- `copy_required`
- `reason`
- `confidence`

Consistency rules:

- The number of records should match `session.json` field
  `dmabuf_event_count` when present.
- Reports aggregate this into `dmabuf_path` and display-path diagnosis evidence.

### `gpu_engine_samples.json`

Purpose:

- Optional per-engine or engine-like GPU activity samples for multi-GPU display
  paths.
- Helps distinguish render-GPU pressure from scanout-GPU blitter/render activity
  near frame outliers.

Format: NDJSON.

Status: Optional stream.

Version behavior:

- Missing file is tolerated and means engine sampling was unavailable or
  disabled.
- Invalid present file is an error.
- Hwmon-derived samples are activity evidence, not exact per-client engine
  accounting.

Important fields:

- `elapsed_ms`
- `drm_card`
- `render_node`
- `driver`
- `engine`
- `busy_percent`
- `client_pid`
- `client_comm`
- `source`
- `confidence`

Consistency rules:

- The number of records should match `session.json` field
  `gpu_engine_sample_count` when present.
- Reports aggregate this into `gpu_engine_activity` and display-path diagnosis
  evidence.

## Data-Quality Levels

`DataQualityLevel` has three values:

- `High`: no known data-quality problems.
- `Medium`: the run is usable, but some evidence is approximate, missing,
  truncated, or degraded.
- `Low`: validation errors, incompatible schema, or recording write errors make
  the run unreliable for automation.

Likely downgrade reasons include:

- missing optional metadata or artifact files
- invalid optional artifacts
- schema warnings or errors
- spike event truncation
- event stream write errors
- nonzero eBPF drop counters
- percentile truncation or approximation
- block-I/O correlation basis limitations
- frame timestamp alignment issues
- malformed foreground-window event artifacts
- CPU perf open, read, or skipped-task status
- degraded DRM fence evidence, including missing tracepoint streams,
  signal-only events, unstable fence keys, unknown driver/role mapping, missing
  render/display card identity, or kernel event drops

## Canonical Interface: `report --analysis-json`

`stutter report --analysis-json <run-dir>` is the preferred stable machine
interface. It includes:

- `report_schema_version`: 1; raised when a key is renamed, removed or changes meaning
- `analysis_objective_contracts` (omitted when empty)
- `session`
- `cluster_analysis`
- `frame_diagnoses`
- `frame_pacing`
- `pressure_timeline`
- `artifacts_summary`
- `data_quality`
- `focus_summary`
- `foreground_summary`
- `kms_timing`
- `drm_fence_timing`
- `wayland_presentation`
- `runtime_slices`
- `diagnosis_thresholds`
- `cross_gpu_fence`
- `direct_scanout`
- `dmabuf_path`
- `gpu_engine_activity`
- `display_path_diagnosis`

The other machine-readable documents carry their own `schema_version`, each 1 and raised under the
same rule: `stutter check --json` (the regression check) and `stutter autotune status
--json`.

External automation should prefer this over parsing raw report text. Text
reports and HTML reports are user-facing and less stable. Raw artifacts are
lower-level debugging and forensics inputs.

### `pressure_timeline`

`pressure_timeline` is derived from `interval.json`. It is not a raw artifact
file. Reports populate it from the bounded interval records loaded around spike
clusters and frame-spike correlation windows. If interval data is unavailable or
no relevant windows are loaded, the summary is empty and reports still succeed.

Fields:

- `sample_count`: number of interval records considered.
- `max_cpu_some`: maximum `cpu_psi_some` value, or `null` when no interval read CPU PSI.
- `max_mem_some`: maximum `mem_psi_some` value, or `null` when no memory PSI
  fields are available.
- `max_mem_full`: maximum `mem_psi_full` value, or `null` when unavailable.
- `max_io_some`: maximum `io_psi_some` value, or `null` when unavailable.
- `max_io_full`: maximum `io_psi_full` value, or `null` when unavailable.
- `windows[]`: interval records sorted by `elapsed_ms`, with CPU, memory, and
  I/O pressure values.
- `windows[].near_spike`: true when the interval lies within the configured
  cluster window around a scheduler spike cluster.
- `peak_windows[]`: highest pressure windows across CPU, memory, and I/O PSI
  streams for display.
- `pressure_notes[]`: conservative display-only notes about high pressure or
  missing PSI coverage.
- `coverage`: interval/PSI coverage flags, including whether any loaded
  pressure window was near a spike cluster.

### `frame_pacing`

`frame_pacing` is derived from `frame_events.json` / `frame_correlation.json`,
spike clusters, foreground events, and task classes. It is not a raw artifact
and does not require a new probe.

Fields:

- `frame_count`: number of frame events loaded.
- `median_frametime_ms`: median frame time, or `null` when unavailable.
- `p95_frametime_ms`: p95 frame time, or `null` when unavailable.
- `p99_frametime_ms`: p99 frame time, or `null` when unavailable.
- `max_frametime_ms`: maximum frame time, or `null` when unavailable.
- `outlier_count`: number of frame events above the display outlier threshold.
- `outliers[]`: frame outliers linked to the nearest scheduler cluster and
  foreground context when available.
- `compositor_cluster_count`: scheduler clusters anchored on compositor or
  gamescope tasks.
- `game_cluster_count`: scheduler clusters anchored on game-related tasks.
- `notes[]`: display-only notes for missing frame events or notable cluster
  context.

### Display Timing Summaries

`kms_timing`, `drm_fence_timing`, and `wayland_presentation` are derived from
optional display-timing streams. Missing streams are tolerated and reported as
missing or low-confidence evidence, not as proof that scanout, fence waits, or
presentation timing were healthy.

Important `drm_fence_timing` fields:

- `event_count`
- `wait_interval_count`
- `median_wait_ms`
- `p95_wait_ms`
- `p99_wait_ms`
- `max_wait_ms`
- `render_gpu_wait_count`
- `display_gpu_wait_count`
- `cross_gpu_candidate_count`
- `waits_near_frame_outliers`
- `waits_near_kms_delays`
- `top_waits[]`
- `notes[]`
- `confidence`

DRM fence data quality downgrades to Medium when requested evidence is missing,
only signal/marker events are present, stable fence keys are absent, provider or
GPU-role mapping is incomplete, render/display cards are not both identified, or
kernel drop counters indicate loss. Missing fence events must never be reported
as proof that no GPU wait occurred.

Important `wayland_presentation` fields:

- `event_count`
- `presented_count`
- `discarded_count`
- `zero_copy_count`
- `zero_copy_ratio`
- `source_counts`
- `surface_role_counts`
- `median_commit_to_present_ms`
- `p95_commit_to_present_ms`
- `p99_commit_to_present_ms`
- `max_commit_to_present_ms`
- `delays_near_frame_outliers`
- `delays_near_kms_delays`
- `compositor_queue_candidate_count`
- `outputs_seen`
- `notes[]`

### Display Path Comparison

`stutter compare display-path --baseline <run> --test <run>` compares two
controlled runs, such as a dGPU-display baseline and a UHD630/i915 scanout test.
Runs can carry display metadata from:

```text
--display-path-label
--display-render-gpu
--display-scanout-gpu
--display-connector
```

The command reports frame-pacing, KMS, DRM-fence, Wayland-presentation, and
scheduler-control deltas. It refuses to frame one run as a high-confidence
estimate, downgrades confidence for non-comparable runs, and uses cautious
wording: this is an A/B estimate, not direct photon latency.

### Large integers

Timestamps and durations in nanoseconds are JSON integers that exceed 2^53. Read them with an integer-aware
parser: JavaScript numbers and `jq` arithmetic round them.

## Validation Command

Expected command forms:

```text
stutter validate <run-dir>
stutter validate --json <run-dir>
stutter validate --strict <run-dir>
```

`<run-dir>` may also be a direct path to `session.json`; the run directory is
then inferred from its parent.

Output modes:

- Default output is concise, grep-friendly human text.
- `--json` emits only structured JSON.

Default exit policy:

- Exits `0` for compatible `High` quality runs.
- Exits `0` for compatible `Medium` quality runs when no hard validation errors
  are present.
- Exits nonzero when validation errors are present.
- Exits nonzero when report analysis cannot be built.
- Exits nonzero when `data_quality.level == Low`.
- Exits nonzero when `data_quality.validation_errors` is non-empty.
- Exits nonzero when the schema is newer than supported.

Strict exit policy:

- Includes all default failures.
- Exits nonzero for validation warnings.
- Exits nonzero for missing optional files.
- Exits nonzero when `data_quality.level != High`.
- Exits nonzero for event stream write errors.
- Exits nonzero for truncated spike events.
- Exits nonzero for nonzero eBPF drop counters.

## Versioned Examples

Versioned examples live under:

```text
docs/examples/artifacts/v23/
```

The version number matches `recorder::SESSION_SCHEMA_VERSION`. These examples
are sanitized, minimal, and covered by tests so they remain executable artifact
contracts.


## Tune recommendation HTML

`tuning_recommendation.html` is a self-contained HTML view of
`tuning_recommendation.json`, including formal A/B uncertainty charts.

## Fixed-work completion evidence

`workload_progress.json` contains `WorkloadProgressRecord { elapsed_ms, progress }`.
The schema-version-1 marker records execution ID, workload identity, source,
phase, target root PID/start-time ticks, monotonic timestamp, elapsed nanoseconds
and unit counts. Historical runs without it remain readable and have unavailable
fixed-work evidence. An empty stream is not a zero-duration successful build.

The cooperative `workload_progress` probe describes its quality contract.
Only a successful ordered matching marker pair supplies direct completion time;
raw marker presence is not proof of successful work. See
[FIXED_WORK_COMPILE.md](FIXED_WORK_COMPILE.md) for producer trust boundaries.

## Objective contract metadata

Analysis JSON includes `analysis_objective_contracts`, generated by the report
binary's authoritative objective registry. These describe the analyzer's
contracts, not measurements or contracts captured by a historical recording.
Missing run signals remain unavailable. Decision JSON adds optional
`objective_contract`; historical decisions without it deserialize with None.
The source snapshot records the declared primary, fallback, guards and maturity;
actual observation quality is still reported separately on the primary signal.

## Research final bundle and crosswalk evidence

A research campaign's final bundle is a private directory, `bundle-<id>`, holding `manifest.json` and these files,
each with its digest in the manifest: `campaign-summary.md`, `report.json`, `crosswalk-34.json`,
`capability-matrix.json`, `proton-comparison.json`, `diagnosis-oracle.json`, `action-transactions.json`,
`excluded-and-blocked.json`, `source-integrity.json`, `restore-proof.json` and `verify-result.json`. The redacted copy
beside it, `export-<id>`, holds the same files with private values replaced, `redacted-index.json` and `sha256sums`;
when it cannot be made safely it holds only `refused.json`, which names files and kinds of finding, never content.

`restore-proof.json` holds `restoration_verified`, `basis` and `controller_cooldown`: null when unknown, else
`captured_unix_seconds`, `controller_remaining_seconds`, `held_remaining_seconds`, `actions_cooling` and
`longest_action_remaining_seconds` and `outstanding_root_tokens` (tokens the privileged worker had issued and not
restored when the snapshot was sealed; null when it could not be asked within 2 s), as sealed once in the
campaign's `controller-cooldown.json` while it finalized or where it otherwise ended. `restore-proof.json` repeats `outstanding_root_tokens` beside it.

Each child row of `source-integrity.json` and of the report may carry `signals`, one row per signal of each attempt
with sealed evidence (PLAN.md 7.1): `slot`, `signal`, `provider`, `clock`, `unit`, `population`, `floor`, `dropped`,
`quality`, `source_epoch` and `reason`. A figure nothing sealed is null and its quality `Unavailable`, never zero. The
frame population counts the frames inside the attempt's own window; the scheduler, CPU, GPU and pressure rows come
from the raw resident windows; `driver_present_timing` is `Unavailable` with the reason `NotRequested`.

`report.json` (`ResearchReportV1`, schema 3) lists each attempt that did not complete as a `FailedAttemptV1`
(`slot_index`, `attempt`, `code`, `failure_code`), where `failure_code` is PLAN.md's name for the code or null when
the plan has none. A report sealed at schema 2 has no list and still reconstructs. `excluded-and-blocked.json` holds the
studies that did not qualify and `failure_codes`, the distinct codes of the sealed attempts, study reasons and gate
blockers, each with the same `failure_code`.

A sealed native context records `pacing` (`vertical_sync`, `fps_cap` with 0 for none, `cap_clips`). A study judged
without it, or with VSync on or a cap its frames reached, is not qualified: a study sealed before the field existed
does not replay as qualified.

`crosswalk-observations.json` is `{"rows": [{"id", "evidence_sha256"}]}`. Each row names
`crosswalk-evidence-<sha256>.json`: `schema` (1), `dossier`, `campaign_sha256`, `provider`, `source_quality`
(`direct` or `inventory`), `start_unix`, `end_unix` and `sources` (`child`, `sha256`). A reader recomputes every
field from the named children's sealed windows and rejects the whole record if any row differs. Verdict and
qualification wording is described in `docs/RESEARCH_CHILD_FUNNEL.md`.

Each attempt's evidence file carries an `AttemptIdentity` under `identity`: `study_digest`, `attempt_id` (study, position
and try), `block_id`, `arm_id`, `game_session_id` (boot, process and start time), `frame_source_id`, `boot_id`,
`recorded_unix_nanos` and `recorded_boottime_ns`. A replay recomputes the identifiers from the sealed slot and the
evidence and refuses a completed attempt whose evidence has none or differs. PLAN.md's `action_tx_id` is the
`transaction` of the attempt's action receipt.

## Other research campaign records

Beside the studies of a campaign, private to its owner; none is part of the redacted export unless listed above:

- `context.json` and one-use tickets: what the Steam-invoked dispatcher may launch.
- `launch-prepared-v1.json`, `launch-sent-v1.json`, `launch-outcome-v1.json`: whether a requested launch is settled.
- `gpu-attempt-active.json`: written before a GPU-exposing launch and sealed after its health check. It names the
  launch unit. An unsealed one blocks until the owner acknowledges it, and then only a later boot or the proof below
  releases it.
- `gpu-attempt-settled`: written when campaign retirement has re-proven every started launch (unit and invocation,
  process tree, worker, settings) and the active marker names one of them. It holds the digest of that exact marker.
  It is no acknowledgement and releases nothing without one.
- `worker-transactions.json`, or `worker-transactions-unavailable.json` with the reason; `worker-export-start.json` and
  `worker-export-end.json` bound the copied part of the worker's export.
- `outside-work.json`: the fixed-work compile measured beside an action study, one row per try, a refused start included;
  written, empty if need be, whenever the intent names a compiler. The report states `NotNamed` only from the intent, and
  otherwise `Missing`, `Corrupt`, `Refused`, `Incomplete`, `Within` or `Starved`. The elected measure is completed units
  per second while the action was held, watched at least 30 s on each side of every pair and never past the load's own
  end: `Starved` when the On rate is below 0.75 of the Off rate (a 25 percent throughput loss, not 25 percent more time).
  It is a report-time gate on a benefit claim; it does not veto a keep while the campaign runs.
- `diagnosis-case.json`, `oracle-truth-campaign.json`, `oracle-capture-campaign.json`: diagnosis cases.
- `diagnosis-confinement.json`: written before case D2 restricts the game: the boot, the attempt, the game scope and its
  invocation, the CPUs asked for and the masks its threads had; removed once the restriction is proved off, or its unit
  ended, so it remains only where a driver was killed or the settlement was uncertain.
- `fault-probe-*.json`, `fault-obligation-outcomes.json`, `fault-matrix-indexed.json`, `deploy-receipt-indexed.json`, `deploy-review-indexed.json` and
  `evidence-index.json`: the fault matrix and the campaign's own copy of the receipts its verdict was judged from.

### Records beside a study or campaign

Written by the campaign and read back by its verification. The names are the contract; a record that is not listed here is
a schema change that has not been documented.

- Time and budget: `attempt-times.json` (each attempt's UTC and monotonic time, whatever its outcome), `budget.json` (what a
  child study used, so that the campaign's limits are cumulative).
- Identity: `campaign-binary.json` (the binary that started the campaign), `launch-requested` (that Stutter itself asked
  Steam for this attempt), `research.sock` (the campaign's control socket, not a record).
- Resident observation: `resident-windows.json` (raw windows, chunked), `resident-observation.json`,
  `resident-guard-events.json` (the raw events behind each guard fact), `observation-switch.json` (monitor off and on, or one of its
  probes off and on, for the overhead studies: rows of `slot`, `treatment`, `launch`, `seal`, `duration_ms`; a probe
  study's `launch`/`seal` also carry `arm` (`probe`: `gpu_sampling`, `drm_fence`, `kms_timing` or `cpu_perf`, and `on`) and
  `probe_events`).
- Action studies: `action-latency.json` (paired runnable-latency populations), `controller-journal.json` and
  `controller-journal-evicted.json` (the controller's own transaction records), `mutation-ledger.json`,
  `action-receipts.json`, `action-abstention.json`, `planner-observation.json`, `unsealed-action-provenance.json`.
- Frozen study records: `intent.json`, `design.json`, `source-and-host.json`, `scheduler-plan.json`,
  `eligibility-matrix.json` and `manifest.json` (the digests of the other five, checked by research verification).
- Pressure control: `pressure-control.json`, `pressure-control-evidence.json`, and the read-only owner review
  `platform-machine-check-baseline.json`.
- Feature, initialization and settings studies: `feature-observation.json`, `feature-proof.json`,
  `init-observation.json`, `applied-settings.json`.
- Diagnosis: `diagnosis-io.bin` (the case's own bounded load file).
- Fault probes and obligations: `fault-probe-wrong-target.json`, `fault-probe-other-intact.json`,
  `fault-probe-ticket-replay.json`, `fault-probe-worker-denial.json`, `fault-probe-launch-cancellation.json`,
  `fault-probe-owned-idle-cancellation.json`, `fault-probe-focus-interruption.json`,
  `fault-probe-unresolved-ownership.json`, `fault-obligations.json`.
- GPU safety: `gpu-qualification.json`, `gpu-stability-blocked.json` and `gpu-stability-acks`. Stutter only reads the
  acknowledgements; they are the owner's.
- Historical settlement: `historical-settlement-v3.json`.

The launch tickets, their claims, the dispatch context, `launch-requested`, the journal's start marker and the settings
snapshot are written under a private temporary name (`.…tmp`) and renamed without replacing, so each is whole or absent.
A temporary left by a crash is never read as the record.

## What a runnable latency covers

A latency sample is the time from a task's wakeup (`sched_wakeup` or `sched_wakeup_new`) to its
next switch-in. It is not all the time the task spent runnable: a task that is preempted and waits
to run again without a new wakeup adds no sample for that wait. A low value therefore does not show
that a task was never kept off a CPU.

`p95` and `p99` are exact while every sample is stored (`percentile_scope` is `exact`). Once
samples are truncated they are histogram bucket upper bounds (`percentile_scope` is `histogram`),
or the observed maximum when the percentile falls in the unbounded last bucket. Counts, the
maximum, the `over_*` thresholds and the histogram itself include every received sample (samples lost
before userspace are reported by the drop counters), so scoring on them
is not affected by truncation.

## Research intent: installed content

`game_content_sha256` in a research intent freezes the mod and DLC state: a SHA-256 over every file of the game
installation (relative path, size, modification time; runtime-written caches and logs excluded) and each installed depot
with its manifest. `stutter research inventory` prints it as the installation's `content_sha256`. Admission, host
construction and every launch compare it and refuse with `BlockedGameUpdate` when it differs; a symbolic link inside the
installation is refused.

`display_sha256` in a research intent freezes the display: a SHA-256 over every output the compositor manages
(connector, make, model, enabled state, mode, refresh, adaptive sync, position, transform, scale; no serial number),
read through `zwlr_output_manager_v1` version 4. `stutter research inventory` prints it with the outputs as `display`
and `display_sha256`; both are null when the display cannot be read. Admission and every launch compare a frozen value
and refuse with `BlockedDisplayChanged` when the display differs or cannot be read.

Every native completion carries the `display_sha256` the attempt ran on, whether or not the intent froze one. A
display that differs between launch and result fails the attempt with `DisplayChanged`, and completions on different
displays are a drifted comparison context. Long sessions carry the same field in their session record and are
consistent only with one recorded display. The digest is of the desktop compositor's outputs: a private compositor
that an isolated session's own file starts is not read.

An attempt's thermal context also carries, at launch and at the result, `tuning_owners` (a digest of the sched_ext
state, which known tuning daemons ran, and the GPU's power cap, forced performance level and power profile) and
`cpu_busy_ticks`/`cpu_total_ticks` (the whole host's CPU time from `/proc/stat`). The result reading also carries
`game_cpu_ticks`, the game process's own CPU time as last read while it lived, so the host's busy time over the attempt
less it is the load beside the game process (which includes its Wine helpers and the time around the run). A change of
tuning owners between attempts is a drifted context, an owner state known for only some is unproven, and a
confirmation is held to its pilot's owners. CPU time is recorded and is not judged.
