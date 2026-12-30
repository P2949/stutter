# PLAN.md coverage of the research campaign (table from the eighteenth-audit round; later sections amend it)

What is built and tested without the game, per PLAN.md package, and the exact reason anything is not. "Physical" means it
needs the real Cyberpunk process, the real isolated session or the real root worker, none of which may be started while the
GPU incident halt is in force (`stutter research status` reports `UnsafeToResume`). Nothing here is evidence that a Cyberpunk
result exists. Module paths are under `stutter/src/autotune/research/`.

Current-state corrections (2026-12-23). The sections below are dated records; where they differ from this, this holds:

* The controller-can-not-read-the-audit limit below is superseded: receipts are checked against the worker's own export,
  `worker-transactions.json` (P0.2 and P0.3 below). `worker-audit.json` is no longer written.
* "A running controller ... the deployed controller predates them" no longer holds for the build; what is still missing is
  a physical run.
* A test or fixture result is not a physical result. No crosswalk row, the twelve planned `Observed` rows included, stands
  for a physical test.

| Package | Built and tested offline | Physical or human remainder |
| --- | --- | --- |
| P0 host qualification | `host_hardware`, `host_baseline`, `protected_state` (baseline, preterminal seal), `entitlement`, `game_facts`, G0 inventory | attestation of the live host at campaign start |
| P1 contract, lease, IPC | `lease`, `lease_inspect`, `journal`, `control_socket`, `protocol`, `deploy_receipt` (strict newest-record reads), runtime `research_control*` | the deployed build (511aade7, read 2026-12-23) has the research command; no physical campaign has run on it |
| P2 native benchmark, CP-LONG | `cyberpunk`, `native_context` (resolution, dynamic scaling, software renderer), `native_probe`, `long_session`, `long_receipt`, `route_driver`, `scripted_input`, `isolated_seat`, `seat_socket_sink`, `seat_helper`, `uinput_injector` | the isolated session itself, the virtual keyboard registered in it, and its scene/save identity |
| P3 six Proton builds, Steam | `steam_host`, `steam_port`, `steam_port_launch`, `steam_inventory`, `dispatcher`, `profile_hook`, `profile_applier` (production CPU/GPU profiles), non-blocking `abort_step` | installed-tool qualification and real runs |
| P4 resident observations | `resident_observer` (fed by the runtime's interval, GPU, frame, CPU-frequency and decision events), `telemetry_observer`, `resident_observation`, `evidence_producers` | a running controller feeding them (the live service is older) |
| P5 scheduler, statistics | `scheduler`, `child_study`, `child_runner`, `pilot_rule`, `analysis`, `metric_plan`, `campaign_budget`, time admission (`time_feasibility`) | calibration of provisional thresholds on real data |
| P6 diagnosis oracle | `oracle`, `oracle_cases` (commitment and capture bound by digest) | real causal captures, a CPU-contention positive and a GPU negative |
| P7 supported action | `action_gate`, `action_child`, `action_latency` (production objective decides), `controller_provenance`, `worker_provenance`, `planner_observation`, `evidence_archive` | a real apply and restore; the worker's audit file is root-private (below) |
| P8 features | `features`, `functional_probe`, `feature_proof` (WineWayland, NtSync, Fsr4, Gamescope, AudioBackend, Vkd3dLowLatency); AntiLag2 and Hdr unswitchable; InputBackend and FrameGeneration have no witness | whether the game maps the named modules at run time |
| P9 reporting | `report`, `final_bundle`, `crosswalk`, `crosswalk_evidence`, `crosswalk_producer`, `effective_graphics`, `verdict`, `gate_verdict`, `child_verify` | none beyond a real campaign |
| P10 NixOS | pinned and validated on the research branch every milestone | deploy/switch and `research.childFunnel` are the operator's |
| P11 campaign | the production-composed synthetic campaign (screen, pilot, confirm, holdout, init, action qualified/worse/abstained/tampered, feature qualified/tampered) through `verify_children` | the real unattended Cyberpunk campaign |

Audit-18 findings: 1 (G5 uses the production objective), 2 (canonical histogram, resolution honesty), 3 (producers, qualified
action and feature through `verify_children`, worker and controller joins), 4 (seal required for Completed), 5 (crosswalk
evidence reopened and produced), 6 (resolution proof, software renderer), 7 (feature backends), 8 (time admission),
9 (shared clock), 10 (non-blocking abort), 11 (production profiles), 12 (controller journal, worker audit, planner
observation) are implemented and tested. The remainders are the physical items above.

Two facts that decide what can still be done without the operator:

* The root worker's audit log is under its own home, `/var/lib/stutter/worker-<user>/.local/state/stutter/audit/actions.jsonl`
  (mode 0700, root). The controller user cannot read it, so a real action will not qualify until the operator makes that
  file (or a root-owned copy) controller-readable. No worker IPC was widened.
* `/dev/uinput` is accessible to this user, and a uinput device is kernel-wide: creating one here would register a
  keyboard on the live seat. `uinput_injector` therefore writes nothing unless the device's own udev record puts it on an
  isolated seat other than `seat0`; its one kernel-touching function is never called by this build.

## Production wiring check (2026-11-23)

`runtime/research_funnel_production_tests.rs` calls the resident session's real `build` (not a test builder) with a
fake game host and proves the controller-side wiring a live run depends on: the shared resident observer and
telemetry exist, and the controller-journal tap installed by `build` delivers a durably written journal record to the
archive each action study is sealed with. What stays physical: a running controller process built from this commit
producing these records during a real game (the deployed controller predates them).

### Event-driven window production and ioctl cross-check (2026-11-23)

- `real_monitor_events_through_on_event_build_the_attempts_resident_window` (runtime/tests/planning.rs) drives
  `MonitorEvent::Interval`, `GpuSample`, `Frame` and `CpuFreqSample` through `AutotuneRuntime::on_event` into an armed
  resident observer and checks the resulting window (150 game events, 3 CPU/GPU/frequency samples, nothing invalid).
- The five uinput request numbers and `sizeof(struct uinput_setup)` (92) in `syscall.rs` were compared with a C program
  compiled against the kernel's own `linux/uinput.h` (6.18.7 headers): all equal (0x5501, 0x5502, 0x405c5503,
  0x40045564, 0x40045565, 92). No device was opened. What is still unexercised is only the live call sequence.

### Scene/save identity (2026-11-23)

`research/save_identity.rs` (child of `route_driver`): `save_identity_sha256(dir)` hashes a game save directory (file names, sizes and contents in
name order; refuses symlinks, nested directories, an empty or oversized save) and `session_definition_sha256` binds the
route, its script and that save into one definition digest, so two long runs are comparable only from the same save.
Offline-tested on temporary directories. The operator still has to choose the save and the in-game conditions and
authorize the resulting `LongWorkUnit`; the module is staged (dead in the production build) until then.

## Eighteenth audit, finding by finding (2026-11-23)

Each row names a test that was run by its exact name and passed. `dattempts` is `autotune::research::driver_attempts::tests`.

| # | Finding | Test |
|---|---|---|
| 1 | G5 uses the production objective | `objective::runnable_replay_tests` (`replay_pair` over the production comparison) and `action_latency` tests |
| 2 | Canonical histogram, bucket-resolution uncertainty | `action_latency` and `resident_observer` tests; `replay_pair` returns Inconclusive when the bucket resolution cannot show the improvement |
| 3 | Offline plumbing before another live run | `runtime::tests::planning::real_monitor_events_through_on_event_build_the_attempts_resident_window`; the production-funnel wiring test |
| 4 | Seal required and validated | `protected_state_tests::a_seal_that_is_corrupt_or_unwritable_never_stands_in_for_the_unchanged_state`, `finalization_neither_discards_the_seal_result_nor_completes_without_a_valid_seal` |
| 5 | Crosswalk evidence reopens | `crosswalk_evidence::an_observation_stands_only_when_its_evidence_reopens_and_matches_the_campaign_and_dossier`, `a_malformed_or_repeated_record_is_an_integrity_failure_not_zero_observations` |
| 6 | Effective resolution | `native_context_resolution_tests::the_rendered_resolution_and_dynamic_scaling_are_read_and_judged_against_the_profile` |
| 7 | A feature can qualify on backend proof | `dattempts::feature::a_feature_study_qualifies_only_on_the_kernels_witness_of_its_backend`, `feature_proof::the_backend_must_be_present_on_every_on_attempt_and_absent_on_every_off_attempt`, `dattempts::baseline_action::qualified::a_feature_whose_backend_the_kernel_showed_on_every_treated_attempt_qualifies_through_the_whole_campaign` |
| 8 | Time admission | The wall-clock deadline now bounds `remaining` as well (`the_time_left_to_the_deadline_bounds_the_admission_when_it_is_less_than_the_active_budget`). The three outcomes are `TimeFeasibility::{Impossible, Uncertain, Guaranteed}` (`child_study.rs`), exercised in `driver_attempts_frozen_tests.rs`; `dattempts::frozen::the_admission_facts_are_the_active_seconds_left_and_the_least_one_attempt_can_take`  Behaviour asserted by `driver_attempts::tests::frozen::unreadable_spend_is_not_zero_and_a_study_is_refused_only_when_it_is_certain_not_to_fit`: refused only when the least attempts cannot fit, Guaranteed when the slowest fit, Uncertain between, and unreadable spend halts |
| 9 | No post-hoc budget repair | `dattempts::baseline_action::an_action_the_controller_never_applied_is_a_justified_abstention_through_the_whole_campaign` (shared clock) and `a_budget_record_that_understates_the_witnessed_sessions_is_refused_at_verification` (negative) |
| 10 | Incremental stop | `driver_refusal_tests::a_refused_launch_is_sealed_only_once_its_stop_settles_across_ticks` and `long_host_tests::a_session_that_completes_is_finished_only_after_its_stop_settles_across_polls`. The launch-time stop in `LongAttemptHost::launch` is now stepwise too (it reports the refusal at once and the driver's failure path stops the game through `abort_step`; `driver.rs` is the only caller of `launch`). Still blocking by design: the stops in `driver_attempts.rs` (lines 542 and 553). Traced: they are the branches with no running attempt driver and run from the controller's drive tick (`research_control_drive.rs`); a launched game tree always has a driver and is stopped stepwise through `tick_cancelled_to_settlement`, and `ProductionSteamPort::stop` only keeps looping while its witness says something is unsettled, so with nothing launched it returns after one pass (`steam_port_tests::a_port_that_launched_nothing_stops_at_once_even_with_a_long_settle_window`) |
| 11 | Production graphics profiles | `profile_production_tests::the_production_profiles_set_each_arms_resolution_and_turn_the_upscaler_and_frame_generation_off` |
| 12 | Independent controller and worker provenance | `evidence_archive::the_tap_keeps_the_last_record_the_journal_durably_wrote_for_each_transaction_and_nothing_else`, `the_worker_audit_is_read_line_by_line_and_only_its_own_events_for_the_action_inside_the_study_are_kept`, `dattempts::long::qualified::a_justified_abstention_stands_on_the_planner_observation_the_runtime_derived_from_its_decisions` |

Flake explained and fixed: `a_real_apply_and_restore_on_a_stand_in_process_is_proven_against_procfs` failed 12 of 150 runs under 12 busy loops with "prepared affinity transaction has no effective changes": the runtime's /proc scan has a 50 ms budget (`DEFAULT_MAX_PROC_SCAN_MS`) and on a loaded host it ends before reaching the stand-in, so the apply correctly refuses. The test now retries a refused round (nothing was changed on it); 0 of 150 failed under the same load afterwards. Production behaviour is unchanged.

## Nineteenth audit, status item by item (2026-11-24)

Done, each with a test that exercises the real consumer rather than the verifier alone:

| Item | What changed | Test |
|---|---|---|
| Section 2: budget reservation | Priority-aware: an optional (action or feature) study is admitted only while its worst case fits beside the least time the undecided mandatory studies need and a 600 s terminal reserve, re-judged every tick; mandatory studies are refused only when impossible; the wall-clock deadline bounds the time left. Never exceeds the authorization. | (superseded by the twentieth audit: one action study is now required) `the_one_action_study_the_gate_needs_is_reserved_and_runs_through_the_whole_campaign`, `the_mandatory_floor_counts_one_required_action_and_shrinks_as_studies_are_decided` |
| P0.1 CP-LONG result in the bundle | The verification carries the runnable-latency result reconstructed from the sealed paired record; the bundle reports it as `MeasuredRunnableLatency` (keep, revert or no effect), never from the placeholder FPS | `a_long_action_studys_measured_runnable_latency_result_reaches_the_bundle`; the whole-campaign tests assert a Keep result for the improving action and Revert for the worse tail |
| P0.2 worker evidence readable | The worker writes an append-only, hash-chained export of its transaction lifecycle into its runtime directory (written only by the worker, readable by the controller's user since the section 5 change below, preserved across a restart by `RuntimeDirectoryPreserve=restart`); its private home and full audit stay private, with no widened mutation IPC | `research_export` tests (chain, tamper, restart, torn tail, dropped writes) |
| P0.3 transaction identity | Receipts are verified against the export by exact transaction and process: one prepared-applied-restored transaction on the receipt's own pid and start ticks, a gapless intact chain, nothing dropped or restarted, no unaccounted apply; the controller journal's token digest must be the transaction the worker applied on that process in the receipt's window, one per receipt (`bind_controller_tokens`) | `worker_provenance` tests (another process in the same interval, a foreign apply, unrestored, out of order, altered, dropped, lossy); the export archive reads the file whole and refuses a line that is not a record |
| P0.5 owners | Owners are reported identified only while no interval record of the window lacked a process identity (not from a scheduler interval) | `an_interval_with_no_process_identity_is_counted_as_an_unattributed_owner` |
| P0.7 abstention | Only planner passes that really ran count as evaluations; a skipped pass (observe mode, idle focus) does not; a pass that denied every proposal is counted apart and the planner observation refuses it (`PlannerDeniedTheAction`) | `skipped_and_denied_planner_passes_are_not_evaluations_that_found_no_action_indicated`, `an_attempt_in_which_the_planner_denied_the_action_is_not_a_justified_abstention` |
| P1.2 crosswalk directory | The report read the observation record from the study directory above the campaign directory the producer wrote it in; it now reads the campaign directory | `the_report_reads_the_observation_record_from_the_campaign_directory_the_producer_wrote_it_in` |
| P1.4 resolution | A CPU or GPU profile conforms only with the resolution shown (the real game reports `renderWidth`, `renderHeight` and `DRSEnabled`); an upscaler study is judged on its other fields | `a_profile_study_whose_results_do_not_report_the_resolution_is_not_qualified`, the updated `native_context` tests |

Not done, with the reason, so the next pass starts from the right place:

- P0.4 is done for the latency measurement: the resident observer keeps one epoch per interval event (stamped, canonical layout, bounded; a window that outgrows the bound says so and yields no pair), `resident-windows.json` carries them, the sealed On window is cut over the stretch the receipt says the action was held (shown held until its restoration was accepted) and the Off window over the same offsets from its own attempt start. Sealing and the replay use the same cut (`action_epochs`), and the replay refuses a record whose windows are not exactly what its epochs and receipts give (`record_matches_epochs`). Tests: `action_epochs` tests, `each_interval_event_of_the_target_is_kept_as_an_epoch_and_a_window_that_outgrows_the_bound_says_so`, and two new tamper cases in `a_qualified_action_campaign_is_refused_when_its_measurement_or_receipts_are_altered` (raw epochs emptied; a sealed histogram altered). The guard facts (frame tail, thermal, power) are now cut to the same stretch: the observer keeps each raw frame, GPU and CPU-frequency event with the second it saw it (`resident_observer::guard_events`, bounded, `resident-guard-events.json`), sealing derives them through the production objective-signal builder over only the events in the window, and the replay refuses a record whose guard values differ from the archived events (`ActionGuardsNotFromTheEvents`; tampers 7 and 8 in the qualified-campaign tamper test).
- P0.6 is done for all three sealed summaries: the action latency record is rebuilt from the raw epochs, and the planner observation (`planner_observation::matches_windows`) and the resident observation (`resident_observation::matches_windows`) must equal what their attempts' own raw windows counted (samples, lost events, evaluations, candidates, denials, runnable events, owners, cgroup, interval), the window being found by attempt, pid and start ticks so another attempt of the same process cannot stand in (`a_planner_observation_that_is_not_what_its_raw_windows_counted_is_refused`, and the altered-window case in `the_resident_observation_is_read_from_each_measuring_childs_own_sealed_record`). The observer now also records, per window, the render devices its GPU samples named (the renderer binding stands only if every sample named one and the same device, and the replay refuses a window that cannot show it, `ResidentObservationGpuNotIdentified`), a pressure sample only for an interval whose pressure files were really read (`IntervalRecord::psi_read`), and the target changed when the PID is live under another start time (`unread_pressure_and_an_unnamed_or_second_gpu_are_not_counted_as_evidence`; the start-time check has no deterministic test of its own). Still not shown by a raw window: the renderer binding itself (the attempt's telemetry receipt gives it).
- P0.5 renderer identity is done without the optional frame provider: the observation's renderer binding is the attempt's telemetry receipt or, failing that, its own native result whose loaded runtime is the arm's own installation (`RuntimeBinding::Matched`); a mismatched or unknown runtime, or a session with no native result, does not authenticate it (`the_renderer_is_authenticated_natively_only_by_a_matched_runtime_of_the_attempts_own_result`). The GPU samples are checked separately against the floor; The device each GPU sample named is now recorded; that it is the device the game renders on is not independently proven.
- P0.8 is composed (fail-closed, deterministic tests, no device and no live input): with `STUTTER_RESEARCH_LONG_SESSION` naming the operator's session file, `production_host` builds the isolated-session route driver (`long_session_input`); without it the build keeps `UnavailableInput`, and a file that is named but invalid fails the host build rather than falling back. The file (a regular file owned by the controller user, writable by no one else, at most 1 MiB; route, key script, save directory, helper socket, the live session's identifiers) is validated with typed reasons; the save the session starts from is part of the definition a unit must carry, hashed anew at every start (`BlockedSaveUnreadable`, `BlockedRouteDoesNotMatchTheUnit`); when the game process is attested the input reads that very pid's environment (start time checked before and after), attests a display, session and logind seat of its own, and only then connects the helper's private socket naming that display, through `IsolatedSink`, before the route's first phase (`RouteInput::bind`). Tests drive the whole composition with a real stand-in process, a real helper socket and a stepped clock: the route is played, every key ends released, and a game on the live display, session or seat, a missing helper or a changed process gets nothing and fails the session before a key. The authorization tooling now exists: `stutter research session-definition --session-file <path>` (read-only, local, sends nothing to the game) prints the definition digest, duration and phases a long work unit must carry for that file, with the save as it is now, and refuses with a typed reason when the file or the save is not usable (`the_authorization_the_operator_reads_is_exactly_the_definition_and_duration_a_unit_must_carry`). Still open: a loaded-scene check (that the game really loaded the save), helper acknowledgement and the helper that creates the device inside the isolated session, which stay physical.
- P0.8 earlier note: `RouteDriver::new(UnavailableInput, ...)` was what `production_host.rs` built. The composition needs kernel/logind seat membership, device identity bound to the created uinput device, an authenticated and acknowledged helper channel, focus and cancellation checks; the physical qualification stays blocked by the incident halt.
- P1.1 safety note: nothing in the isolated-input path is connected to production input. Hardened offline: the attested seat now carries the logind seat of the game's own session (`XDG_SEAT` of its environment; absent is `GameSeatUnknown`, `seat0` is `GameOnTheLiveSeat`), and `DeviceInjector::new` takes that seat and no caller-supplied name (the argument that was `_seat` is used), so a device is accepted only when udev attaches it to the game session's own seat (`a_game_on_the_live_seat_or_on_none_is_never_attested`, `a_device_with_no_seat_or_on_another_seat_is_never_written_to`). The udev record is now bound to the exact created device: `UI_GET_SYSNAME` (checked against the kernel header: `_IOC(_IOC_READ, 'U', 44, len)`) names the `inputN` the kernel gave it, and `DeviceInjector::new` takes the record only if its `DEVPATH` has that component (the input device or its `eventN` child), refusing another device's record with a right seat (`RecordNotTheCreatedDevices`). Delivery is now acknowledged: the helper answers each key transition it injected with an `ACK` byte after injecting it, and the socket sink waits (bounded, 2 s) for one per transition, failing the write as `SinkDeliveryUnacknowledged` if the helper read the bytes but did not inject them, or went away (`the_helper_acknowledges_exactly_the_transitions_it_injected`, the silent-helper case in the sink test, and the whole composition test with an acknowledging helper). The seat is now also confirmed by logind itself: `attest_confirmed` reads the session record (`/run/systemd/sessions/<id>`) and requires its `SEAT` and `UID` to equal the environment's seat and the controller user, with the session id restricted to alphanumerics (`logind_must_confirm_the_seat_and_user_of_the_games_session`, `a_seat_the_environment_claims_but_logind_does_not_show_fails_the_session_before_a_key`). The focus check now exists: with a `focus_probe` (an absolute `swaymsg` and the isolated session's own `SWAYSOCK`) in the session file, every phase begins by asking that compositor for its tree (only that socket in the environment, 2 s and 4 MiB bounds) and parsing it with the foreground module's Sway parser; no key is sent unless the focused window is the attested game's own process (`only_the_attested_games_own_window_having_focus_passes`, `no_key_is_sent_while_something_other_than_the_game_has_focus_in_the_isolated_session`). The probe also supports a Hyprland session (`hyprctl -j activewindow` with the session's own instance signature and runtime directory, its pid taken from the foreground module's Hyprland parser); a probe must name exactly one compositor completely (`a_focus_probe_that_names_no_complete_compositor_or_two_is_an_invalid_session_file`). Not done: other compositors (GNOME, KDE), and a session file without a probe leaves focus unchecked.
- P1.3 is partly done: a mapped file is now hashed through the process's own root and only when it has the very inode the maps line names (the device is not compared: on btrfs maps and stat disagree on it), and an attempt treated Off proves the backend absent only from a scan that read the process whole (`complete`; a scan cut at the bound, or a record from before the field, is `FeatureProofScanIncomplete`) (`an_off_attempt_whose_scan_was_not_complete_does_not_show_the_backend_absent`, `a_real_scan_is_complete_and_a_mapped_file_is_hashed_only_by_its_own_inode`). The bundle now says what the witness shows and no more: a qualified feature child (which passed `feature_proof_valid`) carries `feature_evidence: BackendWitnessedInUseNotAMeasuredEffect`; no row says "functionally proven", and a test pins that only a qualified, problem-free feature child carries the note. A qualified feature row also carries `feature_effect`: that study's own off/on comparison (numeric verdict, pairs, mean effect and interval), or its refusal status with no number (`a_qualified_feature_child_states_its_own_measured_effect_or_why_it_has_none`). Not done: any measurement of a factor beyond that study's own native comparison.
- P1.5 is partly done. The owned-pressure control's receipt is no longer a set of claims: `pressure_control::status` now reads the control's raw record (`pressure-control-evidence.json`: the load's lifecycle, the runnable-latency population counted before the load and the one under it in the canonical histogram, the gate's receipt of the action and the worker's own export of that transaction) and derives every field of the receipt from it (`pressure_evidence::reconstruct`): the load was started and joined; the populations are valid, one before the load and one inside it; the percentiles are the production objective's own; the action was held inside the loaded window and the worker shows it prepared, applied and restored on that very process; the kernel state after is the state before. A receipt written beside the record must equal the derivation (`PressureControlNotFromEvidence`). The campaign-owned load itself exists (`owned_load`: at most four workers and always a CPU left free, at most 300 s, stopped by the campaign or by its own deadline, and joined, with a record of the process it ran in), tested but not scheduled. Tests: `pressure_evidence_tests`, `owned_load_tests`. The control's orchestration is `pressure_session` (see the twentieth-audit section). Not done: scheduling it into a campaign. Also partly done is the fault-matrix producer: the benign faults are injected on the real machine by an operator, and the three destructive classes are proven by named fixtures, now pinned by `FIXTURE_TESTS` (a worker killed with tokens outstanding, a settings crash recovered, a GPU reset halting the campaign) with a test that each named fixture exists exactly once (`every_destructive_class_names_a_fixture_test_that_exists`), so the mapping cannot name a renamed or removed test. The producer now exists (`fault_fixtures::produce`): it runs each fixture through a runner, stores the raw record as the case's evidence beside the study, and returns cases the matrix verifier accepts; a failing or missing fixture is a failed case. The command exists: `stutter research fault-fixtures --study-root DIR --test-log FILE --binary-sha256 HEX` reads a `cargo test` log, passes a fixture only when its own line ends `ok` (a failed or unnamed one is a failed case), stores the evidence and prints the cases. The command never writes a matrix receipt: the resident campaign assembles its own from its probe records (`fault_fixtures::assemble`; a failing fixture or a missing physical case writes nothing), and G6 reads that back. Not done: the operator's real physical injections.
- Crosswalk: the evidence for the three dossiers the runtime observes (5.13, 5.17, 5.22) names the raw window file of every child it read (child and sha256); the report reopens each and checks the digest, and a child whose window file is present but unreadable is a producer error rather than a silent skip (`an_unreadable_child_window_file_is_an_error_and_the_evidence_names_the_files_it_read`, and the altered-windows case in `an_observation_stands_only_when_its_evidence_reopens_and_matches_the_campaign_and_dossier`). Every one of the 34 rows now carries a typed `observed_reason`: a row the plan blocks or excludes says so (never a missing signal), a row the plan wants observed says whether a resident producer exists for it (`NoResidentProducerFeedsThisDossier` for none of the twelve rows the plan closes as Observed (all twelve now have a resident producer, pinned by `every_dossier_the_plan_wants_observed_has_a_resident_producer`; the rows the plan blocks, excludes or tests are not owed one, though several also have one), `ProducedSignalAbsentOrBelowItsFloor` for the nineteen that have one (5.1 GameMode and 5.7 `scx_loader` owner state through each tool's own D-Bus interface; 5.2 ananicy, 5.3 System76 Scheduler, 5.4 TuneD and 5.5 bpftune from the controller's own process probe `integrations::probe`, counted when `/proc` was readable so running or not running is a definite answer, read every 10 s by a sampler thread so a slow bus never stalls the runtime, counted only when the bus gave a definite answer; extra.boot kernel command line, 5.6 sched_ext state, 5.8 DAMON admin, 5.9 topology, 5.16 power policy, 5.18 IRQ affinity, 5.19 one NUMA node, 5.20 memory guardrail, 5.24 no RDT flags and 5.26 IO pressure from the kernel's own files via `host_probe`; 5.13 GPU, 5.17 CPU frequency, 5.22 PSI from the runtime's events)), and the bundle counts rows by disposition and reason (`every_row_without_evidence_has_a_typed_reason_and_a_block_is_never_a_missing_signal`). Still not done: producers for the remaining dossiers whose signal the resident runtime does not yet feed (the count first written here, 28, was wrong).
- P1.7 is done: the result carries `no_effect` (a valid measurement of nothing) and `unresolved` (a change the histogram resolution cannot decide) apart from `improved` and `regressed`, in the bundle as well (`a_valid_null_a_change_the_resolution_cannot_decide_and_a_regression_are_reported_apart`).

## Twentieth audit, status item by item (2026-11-29)

- P0.1 (resident evidence could not be persisted) is done. `resident-windows.json` was written through the 64 KiB record
  bound, so any realistic study failed to persist. Windows and guard events are now stored one bounded chunk per attempt
  (`resident-windows.NNN.json`) with a digest manifest published last (`resident_observer::archive`); a retry completes an
  interrupted write, a conflicting file is never replaced, every reader refuses a missing, truncated or altered chunk, and
  the bytes are checked against the campaign's evidence budget before writing (`campaign_budget::ensure_room`). Tests:
  eight attempts of 1,200 epochs round-trip; interrupted and conflicting writes; truncated, altered and missing chunks; the
  largest frame-event attempt; budget refusal. Not done: a production-composed run of a six-arm campaign at that volume.
- P0.2 (CP-LONG launched with `-benchmark`) is done: the frozen intent gives each launch a purpose
  (`user_launcher::launch_purpose`, shared with the long-session host); only a native benchmark asks for the benchmark and
  a long study without an authorized unit launches nothing (`only_a_native_benchmark_launch_asks_for_the_benchmark`, on
  the bytes the user manager receives). Not shown: that the game reaches the intended scene.
- P0.4 (optional focus, checked only at phase start) is done on the controller side: a session without a focus probe
  sends nothing (`LongInputNoFocusProof`), focus is checked before every delivery, and losing it releases held keys and
  fails the session. Not done: the helper does not enforce focus at injection time, so a change between check and
  injection is still possible.
- P0.7 (undecided pairs reported as no effect) is done: a pair is `no_effect` only when the production comparison measured
  a change inside both thresholds; unresolved, otherwise inconclusive and invalid pairs are counted apart, and the study
  is `Null` ("no_effect" in the bundle) only when every pair was valid and none regressed, otherwise `Inconclusive`.
  Production thresholds are unchanged. The result the bundle carries per action child now also lists each pair's outcome
  with both populations' event count, P95, P99 and maximum as the production objective reads the histogram (bucket
  resolution, stated as such). Not done: no pooled or interval estimate across pairs.
- P1.1, partly: the sample floor applies to each pressure population separately, the runner rejects a control that does
  not attest, the record names its campaign and is read from that campaign's directory. Not done: the production
  `PressureStage`, separate bounded workload processes in delegated cgroups, population identity and loss, and scheduling.
- P1.7 (the supported-action gate treated as optional) is done: until an action study qualifies, the cheapest undecided one
  is counted in the reserved time and is never refused by the reserve; other action studies and feature studies stay
  optional. Ceilings are unchanged. Not done: reserving by actual frozen selected-arm counts, and setup and settlement
  overhead in the bounds.
- P0.5, partly: a closing phase is ticked to its end before the next begins, the driver fails if its clock goes back, and
  the session file's driver runs on a monotonic clock stated in unix seconds. Not done: observed (rather than scheduled)
  phase boundaries, millisecond step timing, proof of the loaded save and scene, and per-input delivery in the receipt.
- P0.6 (long sessions counted as runtime-matched) is done: what the game has mapped is read when the route completes,
  before the game is stopped, and sealed in the session record; another build's files fail the attempt
  (`RuntimeIdentityMismatch`), and a child is runtime-qualified only when every long attempt shows a complete matched
  runtime, exactly as a native one must. Not done: an Off/On comparison of the two mapped file sets (backend drift), and
  confirmation of the container path layout on a real run.
- P1.2, partly: the worker export is bounded (rotated at 8 MiB, one previous file, the hash chain running through both and
  across a restart); the reader joins them and refuses a study whose start has rotated away
  (`WorkerTransactionHistoryRotatedAway`). A claimed transaction must be exactly prepared, applied, restored, each successful, with one
  boot, action, operation and process, searched over every record. Not done: explicit campaign start and end cursors, and the
  controller journal archive still keeps only each transaction's final record.
- P1.8, partly: crosswalk evidence from host files is recorded as `inventory` (an interface existed and was read), not
  `direct`; event streams and answered owner state stay `direct`. Not done: per-dossier closure notes for what each
  inventory reading does not show.
- P0.8, partly: the action comparison and its guard facts are cut to the controller's own scored window (after washout,
  until its decision), carried from the live experiment through the gate into the receipt, within the time the action was
  held; a receipt without that window yields no comparison. An interval population counts only when it lies wholly inside the stretch (the previous stamp inside, its own not past the
  end), so straddling ones are left out. The over-5-ms foreground guard, which comes from interval records
  that the archive did not hold (so a replay read zero), is now archived per interval event with its loss count; a
  stretch without one, or with a lossy one, yields no guard facts. Not done: the baseline window the controller used, source start times (the
  previous stamp stands in, in whole seconds), and preserving the live comparison itself.
- P1.3, partly: the renderer binding now needs the one GPU every sample named to be exactly the render device the game
  process itself held open (read from its descriptor links); the replay refuses a window that does not show it. Not done:
  renderer authentication for long sessions without the telemetry receipt, owner-policy values bound per attempt, and
  confirmation on a real run that the game process (not a helper) holds the render node.
- P1.1, further: the campaign's load is now separate worker processes (`stutter research load-worker`), each recorded by
  pid, start time, allowed CPUs and cgroup, killed and reaped on stop or drop, ending at its deadline or when the campaign
  is no longer its parent; a record without identified workers does not count as owned. Not done: placing them in a
  delegated cgroup of their own with controlled CPU competition, and the production measurement and scheduling.
- P1.1, further still: the blocking runner, which a tick-driven controller could not have called, is replaced by a
  session advanced one tick at a time (`pressure_session`): baseline, then the owned load, then stop and join, halting
  at any tick. Its record is built from the resident observer's per-interval epochs of the game and the controller's
  own action receipt, and is refused unless it attests. Not done at that commit: no study scheduled a session.

## Twenty-first audit, section 1 (verification defects)

- Foreground guard: the over-5-ms count is archived per interval event and replayed from it; missing or lossy is no
  facts, never zero (`guard_events`; `action_latency` refuses an improved game tail beside a worse foreground).
- Worker provenance: every record of a claimed transaction must be of the campaign's boot, stamped inside the receipt's
  window and in time order; an apply of any action family during an attempt that no receipt claims is refused.
- Pressure control: content, campaign time (measured and captured inside the intent's authorization) and present age are
  judged in that order, so only a sound control can ever read as merely stale.
- Acceptance model: one qualified (or justifiably abstaining, with its control) action study is the supported-action
  path; another action study is spare only when deferred, without an eligible build, or abstaining. A deferred feature is
  spare only beside a qualified one and is named (`FeatureDeferredBudget`). Failed or unqualified studies still block.
- Section 3, first item: a long attempt asks its driver whether the unit can be played at all (backend present,
  definition and save match, route length) before Steam is dispatched; a refusal launches nothing.
- Section 5, journal history: the controller journal archive keeps every state of each transaction in order (whole
  transactions are evicted when full), the replay requires one action, process and token throughout, no fault and
  nothing after the verified end, and the two archived accounts are written and read under a 1 MiB bound (the 64 KiB
  record bound would not have held a study's worth).
- Section 3, delivery acknowledgements: each acknowledgement names its transition's number on the connection; any
  delivery that cannot be proven terminates the connection (nothing more is sent) and the helper releases its held keys
  at the end of the stream; the helper also asks for the focus immediately before every press and refuses it without.
- Section 5, export bound: a rotation that fails drops the record (counted on the next one written, which a reader
  refuses as lossy) rather than letting the file pass its bound; restoration is never affected. Not done: campaign start
  and end cursors, and a controller-only read permission.
- Section 4, live outcome: each action receipt now carries how the controller itself said the experiment ended (`kept`,
  `reverted`, `faulted`) and its reason, null when it never said; the bundle exports them beside the independent Off/On
  comparison. The receipt also carries the objective evidence the decision rested on (its baseline and candidate signals).
  Not done: the washout boundary beside them, and the replay does not
  yet require a reported end.

## Exact-head offline checks (2026-11-29, `0b563970`)

In the dev shell, each exit 0: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`;
`cargo test -p stutter --lib` (4,571 passed, 31 ignored); `cargo test -p xtask` (621 passed); `xtask release-check`;
`scripts/check-autotune-safety.sh` (16 filters). `xtask ci` passed on the push of the same commit. NixosConf `affected`
passed for `600270a` (pins `ee830247`); `fast` and `full` were not run separately. These are offline checks: no physical
gate (G0-G9) is accepted, and the production-composed synthetic campaign of the audit's section 7 does not exist yet.

## Twenty-first audit, section 2: the pressure control in the funnel

- An intent that authorizes at least 60 s of owned pressure plans one `PressureControl(action)` study per action, a
  two-attempt Off/On treatment study. It runs only when that action study abstained and none qualified (otherwise it is
  decided `PressureControlNotNeeded`, which acceptance treats as resolved), and then it is reserved like required work.
- In the loaded attempt the executor ticks the session (`driver_attempts_pressure`): 60 s baseline, then the owned load
  for up to 240 s (never past the intent's ceiling); the gate permits the action only while the load runs; the attempt
  ending or a health stop kills the load. Sealing builds the control record from that attempt's epochs, receipt and
  worker export, writes it into the campaign directory, and verification replays it for a qualified control.
- Tests: the abstaining campaign runs the control and reports it unproven when the controller never acts; the executor
  loads only in the loaded attempt, and a finished session seals a record both verdict readers accept.
- Not done: a whole-funnel synthetic campaign in which the control qualifies; placement of the workers in a delegated
  cgroup with CPU competition derived from topology and the game's cpuset; an action the controller keeps is not
  restored inside the loaded stretch, so such a control reports unproven; diagnosis capture and benign faults.
- Section 3, helper identity: the session file names the helper executable, and the process behind the socket (by the
  kernel's peer record) must be running that very file, private to the user or root. Not done: binding the helper to the
  isolated session and campaign, and re-checking it during the route.
- Section 5, features: a factor with no modelled backend witness is decided `BlockedNoFunctionalWitness` instead of
  being given its eight attempts; G7 still treats it as unresolved.

## Exact-head offline checks (2026-11-29, `4f3132fd`)

Each exit 0 in the dev shell: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`;
`cargo test -p stutter --lib` (4,576 passed, 31 ignored); `cargo test -p xtask` (621 passed); `xtask release-check`;
`scripts/check-autotune-safety.sh`; `xtask ci` on the push. The NixOS integration branch pins this commit (release binary
`7b4d91e4…`). A light game was running during these checks, at the owner's request. Offline only: no physical gate is
accepted.
- Section 2, worker placement: each load worker is pinned to one CPU the game is allowed on, one per physical core
  first, never leaving the machine without a free CPU; where it could run and the CPU time it consumed are read before it
  is stopped, and a control counts as owned competition only when every worker was still on its CPU and consumed time.
  Not done: a delegated cgroup of their own (needs the service unit), and shaping competition when the game is allowed
  on many more CPUs than the workers take (the scheduler can move game threads away).
- Section 5, runtime identity: the mapped-runtime digest covers each file's device and inode as its mapping names them,
  not only its path. Not done: content hashes of every mapped file, mount-namespace binding, and an Off/On comparison.
- Section 4, source intervals: each epoch keeps the source's own monotonic milliseconds; a repeated or restarted source
  interval gives no population. Not done: cutting the stretch by source time (it is still cut by arrival second).
- Section 6, reserve: the time held back for a pilot is sized by the smallest viable arm count its decided screens kept
  (two while none is decided) and every attempt's worst case includes settlement. Impossibility is still judged on one
  arm, since an arm can fail during the pilot. Not done: setup time before a launch, and NixOS service changes.
- Section 3, input completeness: a phase closes only when every step its script scheduled was sent
  (`LongInputIncomplete`), and a session file with a step at or past its phase's end is invalid (such a step used to be
  dropped while the phase was credited). Not done: per-input timing in the receipt.
- Section 7, synthetic campaigns (`baseline_campaign_six_tests`): six builds through screens, pilots, confirmations,
  holdouts and the matched CachyOS comparison all qualify and verify; an attempt budget too small for the pilots defers
  and blocks the rest without running them short; a mid-study cancellation settles and decides nothing it prevented.
  Keep, revert, null and abstention are in the action, qualified and pressure campaign tests; a restart mid-study failing closed is in
  `study_executor_tests`. Not done: one campaign that combines six builds with the long action, pressure control, oracle
  and fault cases at realistic raw volume.
- Section 5, worker run: the archived worker export now covers every record stamped during the study's attempts, whatever
  its action. It used to span only the studied action's own records, so another family's apply before or after them was
  never judged.
- Section 7, combined: six builds through every comparison stage and an applied long action qualify and verify in one
  campaign (`six_builds_and_an_applied_long_action_qualify_in_one_campaign`).
- Section 2 and 7, the control through the whole funnel (`baseline_campaign_pressure_tests`): the action study abstains,
  the control runs with the resident observer fed per interval, qualifies and verifies. This found a product defect:
  independent verification had no replay for the new study kind, so every qualified control would have been refused as
  `PressureControlUnproven`.
- Section 5, export permissions: the worker's export was world-readable inside a directory anyone can traverse (`0711`).
  It is now `0600` with an ACL granting read to the controller's user only; a grant that fails leaves it unreadable (the
  study reports that), never public. Not confirmed on the host: no worker with this code has run.
- Section 5, adapter identity: each look records the PCI device and driver behind the game's render node, and replay
  requires exactly one for the window's one node. Not done: confirmation on a real run.
- Restoration verification now includes pressure controls: one that ran and did not qualify must show no receipts, or
  restoration stays unproven (it used to look only at action studies).
- Section 5, runtime across attempts: attempts of one build must have mapped the same runtime digest (paths with device
  and inode), or the study's context is inconsistent; feature studies are exempt. Unconfirmed on a real run: if Proton
  rewrites a prefix DLL between launches, this refuses the study.

## Twenty-second audit, section 1

- A pressure session stops on every abort path; once one control qualifies no other is owed.
- The control record lives in its own study directory (several controls no longer share one file); the verdict accepts
  any study's record that attests. Replay is bound to the child: its populations are cut again from the child's archived
  epochs, and its receipt, worker run and game process must be the child's own (`pressure_binding`). Not done: binary
  identity from independent campaign source evidence.
- Restoration is derived per gated study from its durable lifecycle: the gate records what it applied in every study it
  was armed for (`mutation-ledger.json`); a study is never started, shown to have mutated nothing, applied and restored
  (receipts replay and match the ledger), or unknown, and unknown is unrestored. Deferred or blocked studies that never
  ran no longer block, and a missing receipt no longer reads as no apply. Not done: independent zero-token readback in
  the ledger itself.
- Audit 22 sections 3 and 4, small items: an action study keeps only when no pair is invalid; a long session refuses
  before Steam dispatch without a focus probe or a trusted helper executable; a mapped file is hashed through the one
  descriptor whose inode was checked.
- Journal transitions: each tested transaction must show `applying` first and `measuring` before its verified end
  (`ControllerJournalHistoryIncomplete`). Not done: explicit eviction or loss markers in the archive.
- EM retention (checked 2026-11-30, expiry 2026-12-27): the imported archive is in the store with a registered GC root
  and matches its pinned SHA-256, and a second copy under `ProtonExperiments/sources` matches its SHA-512. Same disk:
  not an independent backup.
- Action effect: the latency result carries the mean paired P99 change with its 95% interval (all pairs or none),
  descriptive beside the production decision.
- Long-session renderer: without the optional frame source, a long attempt is authenticated by its own matched, complete
  mapped runtime beside the window's one held-open render node and adapter. Unconfirmed on a real run.
- Controller outcome required: a qualifying action receipt must carry the controller's own `kept` or `reverted` end and
  its objective evidence; a faulted, unreported or evidence-less end does not qualify. Unconfirmed on a real run that
  every runtime end path reports.
- Pressure binary identity: the funnel records the binary the campaign started with (`campaign-binary.json`, first record
  stands), and replay holds the control to it rather than to the hash the record names for itself.
- Kept release: releasing a kept action now writes its verified restore (`Reverted`) to the controller journal before
  clearing it; it used to write nothing, so a kept experiment's history never ended. Still open: a kept action is
  released only when the game exits, after the attempt's end, so research qualification of a Keep also needs the
  explicit in-attempt settlement the audit asks for.
- Explicit settlement: 45 s before a pressure control's load or a long action route ends, the campaign asks the runtime to
  release kept actions through its normal path; the receipt keeps the `kept` verdict and the restore falls inside the
  attempt. Not shown by a test: the runtime releasing a real kept action on request (the request is consumed and the
  release path is tested separately); no real run.

## Twenty-third audit, section 1 (in part)

- The mutation ledger records the worker's tokens read at disarm; settlement needs zero tokens and an applied count equal
  to the receipts; a study whose ledger cannot be written cannot qualify.
- The campaign-binary record must give the intent's frozen source identity, and a later record may not differ.
- The control's restoration is judged by the common receipt rules.
- The G5 control status reads only planned, qualified and verified control studies, for this campaign and boot.
- The record is bound to one attempt: its observed window is that attempt's, and baseline and load lie inside it.
- A runtime test applies a real affinity change to a process the test owns, keeps it through the normal comparison and
  drives the settlement request: the kernel state is read back and the gate proves the restoration. It also covers a
  request during an open comparison, a restore that fails and is retried, a stop and a revert. It does not cover the
  worker process: the stand-in runtime mutates directly.
- The game is not stopped while an action is held on it. The Steam host's stop step, used both for aborts and after an
  attempt's outcome is known, asks the runtime to give everything back (an open comparison included), blocks further
  applies to that game and reports the stop pending until the gate is idle. A restore that keeps failing therefore leaves
  the game running and the settlement unproven.
- The session loop keeps the gate and observers installed while management work runs on another thread (they were removed,
  so nothing could be released or observed during a cancel), and shutdown gives actions back before stopping the driver.
  The session loop itself has no test.
- A game an action was seen applied to whose attempt left no completed evidence has its controller journal records and
  worker transactions archived in `unsealed-action-provenance.json`, apart from the accounts replay joins to receipts. A
  study ended by shutdown without an outcome still archives nothing.
- The control's load is read about once a second from start to stop, with the wall and a monotonic clock; the loaded
  stretch ends on the monotonic deadline. The record is refused unless the readings cover the stretch without a hole of
  over 30 s, the clocks agree, and every reading shows each worker confined to its CPU with its CPU time growing. The
  readings are the campaign's own: no separate observer measures the load.

## Twenty-third audit, section 2 (in part): producing the diagnosis cases

- A live diagnosis now carries the causes it may be said to report (those whose attribution chain exists), and the
  resident observer keeps each one with the attempt's raw events.
- `diagnosis_case` defines the cases the campaign can produce: D0, D1, D5 and an owned I/O competition (P6's
  non-destructive I/O item). Each has a fixed truth, a condition judged from the load's own record and the raw events,
  and a diagnosis row derived from what the controller reported. D3 (fixed-work compile) is not produced: there is no
  owned compile workload. D2 is judged but not planned: the game may use every CPU and nothing sanctioned confines it,
  so its truth could never be answered. Opted-in cases count in the mandatory time reservation.
- The oracle gate needs two distinct non-GPU causes; D1 gives runnable delay and the I/O case gives I/O pressure.
  Whether the live controller attributes that pressure is a physical question.
- Funnel studies run the cases where the intent sets `diagnosis_cases` and authorizes owned pressure: optional, one
  off/on block each, the condition applied in the treated attempt only (the GPU case on the GPU profile). The truth file is written once into the campaign directory before the first case; each
  study records its case from its archived window and events; the capture is written once every planned case has a
  record, and verification re-derives a qualified case's row. A case whose condition did not hold gives no row, so
  the oracle refuses the set. The report now reads the oracle files from the campaign directory.
- A synthetic campaign runs all five to terminal, unqualified without an observer. Not exercised: a campaign whose
  cases are observed and scored, and any physical run.
- Finalization copies the newest fault-matrix receipt, its raw records and the newest deploy receipt into the
  campaign directory and lists their digests once. Afterwards G6 and the deployment gate are read only from those
  copies, as of the indexed moment and boot; an altered, added or missing copy attests nothing. A receipt produced
  after finalization does not count for that campaign. The raw records are copied only up to 256 KiB each.
- Owned loads (the control, the cases' contenders and writer) run in a new child cgroup of the campaign's own, killed
  and removed with the load; without delegation they do not start, a worker the kernel does not show inside is
  refused, and a record outside such a cgroup is not owned load. The bounded controller unit now sets `Delegate=yes`.
  Delegation has not been exercised under the real unit.
- Not done in section 2: campaign-injected benign fault classes (the matrix still takes operator-produced physical
  cases).

## Twenty-third audit, section 4 (in part)

- The recorded objective comparison now keeps what it read (both window scores, data quality, target presence), and an
  action receipt qualifies only with a runnable-latency comparison the production objective reaches again from those
  inputs: `kept` only on an improvement, `reverted` only otherwise. Any JSON object used to be accepted.
- Not done in section 4 at that point: source start/end/generation/loss cuts; separating descriptive from inferential
  claims when pairs are inconclusive; content-identity runtime comparison across attempts; the full journal state graph
  with eviction markers; export rotation cursors; owner-policy values. Source cuts, content identity and owner values
  were added later (sections below), as were the inconclusive-pair rule (next item), forward-only journal states and
  opening the export's files as a pair. Generation numbers and eviction markers were added later (last
  section).
- A latency Keep now needs every planned pair decided: with any unresolved or inconclusive pair the study is
  Inconclusive, and the counts and paired effect remain as description.

## Twenty-third audit, section 3 (in part)

- One 2 s deadline now covers all acknowledgements of an input write (it was per transition). Writes are still waited
  for on the route tick, which runs off the monitor loop. Not done in section 3 here: a campaign-run session (since
  added, see below); monotonic phase timestamps and delivery
  receipts; the loaded save or scene.

## Twenty-third audit, section 6 (in part)

- The NixOS integration branch (local) merges the live configuration's Zen and MO2-LINT commits and pins `91b3706f`
  with its release binary; `validate full` passed and a dry activation restarts only the two Stutter units. Not
  switched; `childFunnel` is not enabled in the host configuration. `release-check` and the
  autotune safety matrix passed at `91b3706f`.
- Not done in section 6: one composed campaign driven through `AutotuneRuntime::on_event` (a single-event path test
  exists for the settlement request and diagnosis capture).
- An archived transaction's states must only move forward (planned to reverted); stamps and identity alone used to
  accept a history that went back. Eviction from the in-memory archive drops whole transactions, and a receipt without
  its records does not qualify.

## Twenty-third audit, section 2: benign fault probes

- During an action study the campaign starts an idle process of its own, asks a copy of the armed scope for the action
  on it (refused as the wrong target; nothing is granted) and, when an action was applied to the game, checks that the
  process is the same, with the affinity and cgroup it had. Each is written beside the study as a raw
  `physical` record for `wrong_target_refused` and `other_process_intact_after_action`; an operator still assembles the
  receipt. The other three benign classes (ticket replay, bounded launch cancellation, unresolved launch) need a real
  launch and are not injected.

## Twenty-third audit, section 4: source cuts

- The telemetry receipt treats a frame source that went away after being seen, or whose cumulative loss counters went
  back, as a source change: not bound over the attempt, one more source epoch, and the worst losses seen are kept. It
  reads no generation number; a replacement whose counters never differ is still not detectable.

## Twenty-third audit, section 4: runtime identity across attempts

- A capture also records the content of each mapped runtime file, read through the process's own root (its mount
  namespace) when it is still the mapped inode. Attempts compare by content when both have it, and by device and inode
  otherwise. Not done: files a prefix override loads from outside the Proton tree are not part of the runtime set.

## Twenty-third audit, section 5: incremental evidence

- Each ended attempt's resident window and raw events are written as their archive chunks while the study still runs
  (when the next tick sees it ended); the manifest is published only with the whole study, which writes the same bytes
  again. After a daemon crash the chunks remain on disk, but no reader uses them and the windows still count as lost.
- Once an ended attempt's chunks are on disk, its raw events are released from memory; sealing reads them back from
  those chunks and keeps the same bytes, and a chunk that cannot be read back leaves the study unwritten. Epochs and
  in-attempt batches were added later (last section).

## Twenty-third audit, section 4: owner-policy values

- Each attempt keeps the distinct values GameMode, scx_loader and the power-profile service reported. No latency pair
  is sealed when a value changed within an attempt or the two attempts of a pair differ. Checked at sealing only; LACT
  and the process-probed daemons have no value, only presence.

## Twenty-third audit, section 5: the PLAN 3.2 matrix

- The bundle's capability file lists every section 3.2 case with what this build can do for it (a study with a backend
  witness, blocked for want of one, or no study at all), this campaign's feature-study outcomes, and the cells the plan
  covers by catalog only. Not done: new functional witnesses (input, frame generation, Anti-Lag 2 and HDR stay
  blocked), per-build rows, and studies for the cases with none.

## Twenty-third audit, section 6: a composed study

- A long action study's treated attempts are now also run with the production runtime applying and reverting a real
  affinity change on processes the test owns: the study's replay accepts the runtime's own journal, objective
  comparison and the gate's kernel receipts. Stood in: the attempt clock (permits and journal stamps are settable only in
  test builds), the session route, and the worker's export, which the test writes from the journaled token because this
  runtime mutates directly. The decision is called directly rather than reached from `on_event` telemetry.

## Twenty-third audit, section 3: input delivery receipt

- A long session whose input is a bound helper records the helper's pid, start time and executable digest, the display,
  the number of acknowledged transitions and each one's monotonic millisecond; a helper that is no longer that process at the end fails the session. The
  receipt is not required of sessions without a helper, and phases still carry whole seconds.

## Twenty-third audit, section 6: the controller path from events

- A runtime test drives a gated action from monitor events alone (focus, task snapshot, live diagnosis, intervals):
  the planner proposes, the gate permits, the runtime applies a real affinity change and, after the window passes with
  a worse tail, reverts it itself; the gate proves the restoration and the recorded comparison replays. The funnel is
  not composed into the same test (see the composed study above).

## Twenty-third audit, section 1: the load seen by the observer

- The resident's own sampler thread reads each worker of the control's load (CPU time, allowed CPUs) into the attempt's
  raw events, apart from the session that runs the load. The control binds only if every worker was read at least twice
  inside the loaded stretch, on its CPU, with CPU time growing. The sampler is a thread of the same daemon, not a
  separate process.

## Twenty-third audit, section 3: a campaign-run session

- The private session file may name the isolated session's processes (compositor, helper, at most four). The campaign
  starts them before the game is launched, waits for each one's ready path, refuses an input helper that is not one of
  them, and stops them (each with its process group) only after the game is proven gone. Which compositor, input device and launch route to use stays
  the operator's. Not done: the campaign does not change how Steam launches the game, so the game must still be
  configured to start in that session; an input device is whatever the helper creates; no physical run.

## Twenty-third audit, section 3: observed phase times

- The session clock was already monotonic (stated in unix seconds), but each phase recorded its planned boundaries.
  Each now also records when the input was told to begin it and when it was closed, in monotonic milliseconds since the
  route started, and a record whose phases did not last their planned length to within one poll gap is refused. Acknowledgements
  were tied to phases by count later (last section); their times still count from the helper's connection.

## Twenty-third audit: the remaining offline items

- An ended attempt's epochs leave memory with its raw events once its chunks are on disk, and are read back to seal.
  A chunk already there must hold the very bytes about to be written: one left by another window (a crashed daemon's)
  was previously read back as this study's.
- A running attempt's raw events are also written in batches of 10,000 as they accumulate, and removed once the
  attempt's own chunk holds them. No reader uses them; after a crash they are what remains. They stay in memory, since
  the attempt's guard facts are made from them, and nothing smaller than a batch is written early.
- A frame source whose owner numbers its instances (the managed MangoHud source: a new log is a new number) now shows
  that number in the telemetry receipt, and a change is a source change even when no counter moved. Sources without a
  number are still judged by identity and counters only.
- The controller-journal archive remembers whose transactions it dropped to make room. A study whose history is short
  keeps what is left in `controller-journal-evicted.json` and publishes no controller journal, so it does not qualify.
- A bound helper's input receipt says how many acknowledgements there were at each phase's close, which places each
  acknowledged transition in a phase.

## Twenty-third audit: older open notes revisited

- Runtime across attempts: a feature study was exempt from the one-runtime rule altogether. Each of its two treatments
  must now map one runtime of its own. What the two differ in is still judged only by the factor's witness.
- The graphics DLLs a prefix holds in its Windows directory (where Proton and overrides put the translation layer) are
  now in the compared file set. They count toward no loaded component and no Proton root. Files loaded from anywhere
  else outside the Proton tree are still not in the set, and the layout is unconfirmed on a real run.
- A study's mutation ledger counts as no mutation or settled only if the worker's token count, which it already
  recorded, was read and was zero.
- Two earlier notes are out of date: the replay requires the controller's reported end with its replayable evidence, and
  the exported receipts carry the washout boundary (`measure_from_unix`). The controller journal's eviction markers
  exist.
- A dossier standing on an inventory reading now says what that reading does not show (`does_not_show`).
- The pilot reserve already uses the arm count its screens kept. Setup time before a launch is not reserved: it has not
  been measured, and a guessed constant would only move the bound.
- A pooled estimate across pairs is not added: the plan asks for none.
- Still open: campaign start and end cursors for the worker export (rotation and a broken chain are already refused, so
  they would only make a truncated tail visible), and cutting a telemetry stretch by source time instead of arrival
  second (it needs a clock correspondence between the source and the controller that no source gives yet).

## Twenty-third audit: composition and the last buildable notes

- The composed action study now also runs with the production runtime reached only through monitor events: it proposes,
  the study's gate permits, it applies a real affinity change and, after its window, restores it. Still stood in: the
  permit and journal stamps, the session route and the worker's export.
- The six-arm funnel runs with the resident observer fed 1,200 one-second intervals for every game it observed: every
  study qualifies inside its budget and every window is archived whole. It feeds no frame or GPU events, and it does not
  combine the action study, pressure control, oracle and fault cases into that same campaign.
- An action study records where the worker's export stood before its first attempt. Its copy is everything written
  since, and the replay requires it to chain from that start cursor and finish at the end cursor. Older studies without
  a start cursor are replayed as before.
- Focus can now be checked in an isolated X11 session of any desktop (`xprop`, its own display, never the live one). It
  relies on the window's stated `_NET_WM_PID`, which the client writes: since 2026-12-11 it can only disqualify focus, and X11
  focus is never accepted until server-side ownership (XRes) is implemented. GNOME and KDE Wayland sessions have no query this project can use and
  remain unsupported.
- Graphics translation DLLs are compared wherever they were loaded from, including a game's own folder.

## Standing of every earlier "Not done" note

Each note above is as it was when written. This is where they stand after the last section.

Built later: producers for the dossiers the plan wants observed; the production pressure stage and its scheduling,
delegated cgroup and release of kept actions; observed phase times and per-phase input acknowledgements; per-treatment
runtime consistency and content digests; export cursors and the controller-only read permission; journal eviction
markers and forward-only states; inventory closure notes; the zero-token requirement; source cuts and generation
numbers; the helper's binding to a campaign-run session and its recheck at each phase; renderer authentication of long
sessions; the campaign binary's identity from its own record; the washout boundary and the required controller end;
the six-arm volume run and the event-driven composed study.

Open because only a real machine or run can supply it: confirmation of every host layout (container paths, the render
node, delegation under the real unit, the export's permissions), the operator's physical fault injections, proof of the
loaded save and scene, functional witnesses for input, frame generation, Anti-Lag 2 and HDR, setup time before a launch,
and the operator's session file and Steam launch configuration.

Open because no source gives what it needs: source start times and cutting by source time (events carry no start and
share no clock with the controller); focus in GNOME and KDE Wayland sessions (the plan names neither, the research host
runs Hyprland and no query interface of either is installed there to build against).

Focus at the moment of injection: an earlier version of this list was wrong. The helper's logic (`seat_helper`) already
asks before every press and releases what it holds when refused, and a compositor or X probe is now that check
(`Probe::guard`). Nothing runs this helper: creating its virtual keyboard and listening for a route would connect the
isolated input path to a real input device, which the P1.1 safety note keeps unconnected. That is the operator's
decision; until then the session file names the operator's own helper, and the campaign cannot show what it checks.

Built after this list was first written: the six-arm volume run now carries GPU samples and 9,000 frame events for
every game it observes, beside its 1,200 intervals; one synthetic campaign now holds every stage at once (six builds,
every comparison stage, the matched comparison, a feature, an abstained long action, its qualifying control and the
diagnosis cases, whose conditions it cannot show; physical faults stay the operator's); and a feature row now lists
which mapped files told its two treatments apart (`mapped_difference`), described and never judged.

Not work the plan asks for, so not built: a pooled estimate across pairs (the plan names pooled frames among what does
not prove its comparison gate); and confining the game's own CPU set (its separated-CPU diagnosis case places the
campaign's load elsewhere, and changing the game's placement would change what is measured). A rule that rejects a
feature study for differences outside its factor waits for real runs to show what legitimately differs.

## Source-level check for unfinished production code

There are no `todo!`, `unimplemented!`, TODO or FIXME markers in the research, runtime, session, telemetry or daemon
code. With every dead-code allowance removed, a non-test build listed about ninety items no production path calls.

**One was a real gap and is now built.** PLAN 7.2 wants the final report to answer seven questions separately and its
completion gate wants it to state what was not measured. `campaign-summary.md` listed only gate flags; the renderer that
had a "Not measured" section was never called. The summary now answers (a) to (g) from the verified response and says
what was not measured. Where the bundle does not carry a fact (remaining cooldown, files outside the research prefixes), the
summary says so.

**Two more from reading PLAN 5's report gate against the code, also built now.** The summary opens with one conclusion
per scenario, taken only from a holdout that reproduced its confirmation (otherwise inconclusive), names the competing
owners whose state was read, and lists each study's planner evaluations, candidates and denials. And each bundle now
has a private redacted copy beside it (`export-<digest>`): paths, account and host names, boot and session identities,
command lines, Steam account numbers, addresses and secret-named values replaced, its own digests, a rescan, and only a
refusal written if anything is left. It is a directory, not the `tar.zst` of the plan's suggested layout.

**PLAN P5's secondary figures** (failed attempts, mean and 1%-low FPS, the game's and Stutter's own 99th-percentile frame
time, thermal and power flags and peak temperatures) are now listed per build from each study's sealed records, beside
the primary metric and deciding nothing.

**Not built, needs a decision: D3, the fixed-work compile case.** Running an owned compile is buildable; the plan states
neither the ground truth the oracle would freeze for it (one compile may or may not delay the game on a given machine)
nor what counts as starving the compile. Choosing either here would set a qualification threshold by guess. D2 is not
planned for the reason recorded in `diagnosis_case`: nothing sanctions confining the game.

The rest are earlier designs with a live replacement, or fixtures: the funnel helpers in `child_study` and `child_runner::rule_for` (funnel driver, ledger and rule
registry); `prefix_init`'s journal (the funnel's initialization study); `join` (the telemetry observer);
`features::classify_feature` (feature proof and functional probe); `summary` (the answers above);
`oracle_cases::from_controller` (diagnosis campaign rows); `native_context::conformance` (`init_receipt`);
`crosswalk::build_rows` (`build_rows_observed`); `pending_snapshot` (`pending_edit` in the hook's recovery);
`record_outcome` and `with_mappings` (their `_with_invocation` and loader forms); `scheduler::paired` (the report's
own pairing); `evidence_producers` (test fixtures); and small accessors. `ExitedWithoutResult` from the observation
source is unused because a missing fresh result gives the same state.

Unwired on purpose: the seat helper, its virtual keyboard and the probe-to-guard adapter (P1.1 safety note).

## PLAN.md audit, sections 6, 7 and 8.1

Section 8.1's offline test matrix was matched case by case against the tests; groups 1-3, 5 and 7 are covered. Found and
built:

- Suspend gap (8.1, group 4): nothing failed an attempt the machine slept through. It now fails as interrupted.
- Driver drift (6.2): Mesa's driver libraries and the card's VBIOS were not attested. Both are now compared.
- Report-time ranking and multiobjective view (6.2): added, per study, naming no global best.

**Offline work this audit found and did not build.** These are not blocked by hardware or by a missing decision, and the
plan names them:

- Section 3.2 advanced cases with no study (`NoStudyInThisBuild` in the matrix): native FSR, native frame generation,
  EM Wayland UI settings, GE pad, GE fullscreen FSR, AGS, OptiScaler, VRR/cap and observation overhead
  (`CP-OBS-OVERHEAD`, which 6.3 also asks for to reject a probe over budget). Several apply only if an interface is
  present on the host.
- Section 7.1's exact failure-code names: most are expressed under other names; there is no mapping table.
- Section 7.1: journal records carry no UTC and monotonic timestamps of their own (completed evidence does).
- Section 6.1 and P8's `VK_EXT_present_timing` prototype (optional in P8; its 8.1 group 8 tests follow it).

Not audited line by line: sections 1, 3.1, 4, 5, 8.3 and 10, beyond what earlier passes checked.

## PLAN.md audit, sections 1, 3.1, 4, 8.3 and 10

**Open, important: an interruption ends the campaign.** Section 1 asks that user activity or a second game mid-attempt
pause the campaign, restore, and retry a bounded number of times at a new quiet window (6.3: at most two, for
predeclared environmental errors). Today `DesktopInterrupted` is an `Environment` terminal failure: the study fails and
the campaign stops. The new suspend failure behaves the same. Nothing is unsafe, but a long unattended campaign is
unlikely to finish. Not changed here because it alters campaign semantics that the offline replay shares: attempt slots
cannot be rerun, so a retry needs either a new study identity per retry or (smaller) letting the campaign go on to its
independent studies after at most two such interruptions, the interrupted study staying failed. Either needs the
operator's choice.

**Open: oracle grading fields (4).** A diagnosis row records the reported causes, abstention and whether an action was
proposed; the truth file records the injected cause. The other fields the plan requires per case (contradictory or
unknown evidence, allowed suggestions, forbidden operations, expected abstention, the policy gate, the action's diff and
restore, other-work guardrails, a holdout id) are not recorded, so "zero forbidden applied operations" is not graded per
case.

Also open from these sections: typed blockers carry no exact unblock condition (10); a campaign that waits out its
deadline on an occupied desktop ends as expired, not `BlockedOccupiedSession` (1).

Checked and satisfied: the study directory survives the ephemeral root (8.3); the six arms and the matched CachyOS study
(3.1); dry activation changes only the research units (8.3).

Section 5's 34 dossiers were closed by earlier passes and not re-audited.

## Built after those audits

- Each study that did not qualify now states what would unblock it and the plan's failure name where it has one; a test
  requires a condition for every `Blocked` code in the sources.
- Each scored diagnosis case is graded on its expected cause, expected abstention, forbidden actions, whether one was
  proposed and the causes the oracle has no name for. Policy-gate counts and guard values stay in the study's resident
  windows, and the holdout id is the case's own.
- Every sealed attempt with a directory records UTC start and seal times with its monotonic duration, whatever its
  outcome.

A campaign still waiting for a safe window at its deadline is now reported `BlockedOccupiedSession`.

**Interruptions (1, 6.3), built.** Desktop use and suspend are now a non-terminal `Interrupted` failure: the attempt stays
a failure and is never data, the study goes on at the next safe window, and the third interruption in a study is
recorded as the terminal environmental failure. The journal refuses more than two on replay. A study that lost an
attempt can still end unqualified (its block is incomplete); the bound is per study.

**Retry with a new attempt identity (Audit 24 5), built.** An interrupted try is sealed unchanged as `NNNN.tryK.json`
(with its own `NNNN.started` or `NNNN.rK.started` marker) and the same slot runs again as try K+1: its own dispatch
directory `NNNNrK`, its own launch unit name, and a slot digest that includes the try number. The slot's result seal
`NNNN.json` stays free for the last try, so the journal is still one result per slot and the first try's seal is never
replaced. Tries are counted toward the two-interruption bound (the third interruption is the terminal result), not toward
the sealed-attempt cap, but their time is charged. Recovery adopts an unsealed later try as that try.

Still open: the section 3.2 cases without a study, and the optional present-timing probe.

## Section 3.2 cases without a study

The matrix now gives each one its reason instead of only `NoStudyInThisBuild`. Four would be buildable offline and are
**not built**: native FSR and native frame generation (the game's own setting switched between attempts of one study),
observation overhead (Stutter's observation off between runs, which 6.3 also wants for rejecting a probe over budget),
and a native-AGS study with a witness that the game's own AGS library replaced the tool's. The rest need hardware, a
physical observation, or (OptiScaler) a download into the prefix at launch that cannot be frozen.

**Native upscaler and native frame generation (3.2), built later.** Feature studies `native_upscaler` and
`native_frame_generation` switch the game's own setting between attempts (see `RESEARCH_CHILD_FUNNEL.md`). Offline only:
no value of either setting has been tried on the real game. Choosing a quality mode (the plan's separate Quality and
Balanced children) is not built; one study switches one option.

**Observation overhead (3.2), built later.** Feature study `stutter_observation` (see `RESEARCH_CHILD_FUNNEL.md`): basic
monitoring off and on, with a per-attempt record. Not built: CPU observer cost, per-probe runs for the optional probes,
and rejecting a probe over its budget (6.3). The real monitor restart is untested.

**D3 and the upscaler's quality modes, built later.** D3 (see `RESEARCH_CHILD_FUNNEL.md`) is a diagnosis case, so the
earlier open question about a starvation threshold does not arise: nothing is applied to the game during it. An action
study run against a background compile, which would need such a threshold, is not built. Quality modes are an optional
second setting of the native upscaler study. The monitoring study also records the controller's CPU time.

Left out, with the reason:

- The input helper stays unconnected to any real device (P1.1 safety note). Connecting it is not offline work: it
  registers a virtual keyboard.
- The present-timing probe is optional in the plan, and admission needs real swapchain capability negotiation and a
  measured observer effect on the GPU.
- Native AGS (EM) is `NotApplicable` or `NotActivated` unless the game's use of a compatible AGS is confirmed, which
  needs the running game.
- D2 needs the game confined to a CPU set, which nothing sanctions.

**What the overhead study does not compare, and why.** `CP-OBS-OVERHEAD` also names admitted optional GPU, DRM, PMU and
Wayland probes. `PROBE_ADMISSION.md` admits none of those: the DRM/KMS, fence and Wayland probes are candidates there,
and the PMU is a sensor the escalator starts under the registry's own concurrency, duration and cooling limits. The study
compares the monitor the service actually runs with no monitor; adding a probe arm needs the probe's admission first.

Section 6's budget rule is applied to the userspace sensors since 2026-12-30: each is admitted with 0.2% of one CPU
(cheap) or 1% (diagnostic), measured as its own thread CPU time, and one over it after at least five samples and 30
seconds of running is stopped, refused for the rest of the session and reported unavailable. The sensors a safety guard
reads are not dropped. The figures are declared, not calibrated on this host, and what the kernel-side probes cost is
still not measured, so no budget applies to them.

**Earlier list entries now settled.** The section 3.2 and open-item lists above are as written at their time. Since then:
interruptions, oracle grading fields, failure names, attempt times, native FSR and frame generation, observation
overhead and D3 were built.

## Audit 24 (2026-12-01), as far as it has gone

The audit found that module presence was not integration. Done since:

- Monitoring study: bounded non-blocking stop and restart that ends the session on failure; zero worker tokens before a
  stop; exact record; only proven off attempts of an actionless monitoring study skip G3; one runtime across both sides.
- Frame generation studies state a presented-rate change and no performance verdict.
- Diagnosis: conditions from matched measured attempts by existing rules; block-I/O events archived; D2 planned with
  physical cores or `BlockedNoSeparateCores`; oracle rebuilt from the case studies; outside compile work measured with
  its threshold unavailable.
- Faults: physical records must show their fence and what stayed untouched; the wrong-target probe is a policy test and
  refused as physical evidence; ticket-replay probe; automatic matrix assembly.
- Long session: no input receipt is refused; readiness is attributed to the process group and teardown shown empty.
- Cleanup and accounting: load cgroups shown empty and removed; compiler only from the store; failed attempts' actions
  covered by receipts; provenance kept on abort; the required action's pressure control reserved from the start.
- Reports: feature states apart; export staged, exact, atomic, numeric identifiers redacted.

Done in the closure pass after this list: bounded retry under new attempt identities (interrupted tries kept as
`NNNN.tryK.json`); source-timestamp action epochs; evidence bytes held back for undecided mandatory attempts at the
observed cost per attempt, and the final bundle asking the cap for room; an allowlisted export; launch-cancellation and
unresolved-ownership records written by the driver when those events happen; the bystander fault record cross-checked
against the worker's own history; a failed attempt's action shown restored by the worker's own records; independent replay
of a qualified diagnosis study from its archived windows (it could not be confirmed before); and composed campaigns
through the production driver for oracle +/-, a lost source, an interruption with retry, and one campaign holding every
stage.

Not done: session definition generation and Steam routing, ACK sequence reconstruction and the loaded-scene contract
(all behind the missing loaded-scene witness); focus-interruption and worker-denial probes (not required classes);
verifying the exact upscaler algorithm or quality mode in the game; one value or mode per native factor per campaign is
by design. Every gate remains unaccepted: none has been shown by a real campaign.

**The long work unit has no loaded-scene witness (Audit 24, section 4).** Nothing independent of the input shows that
the game loaded the named save or moved along the route; a file hash and acknowledged keys show neither. The resident
controller therefore records every long-profile study `BlockedNoComparableLongWorkUnit`. This makes gate G5 (a real
supported action) unreachable until such a witness exists. The action machinery stays built and tested with fixtures.

**Production callers (Audit 24, section 7).** With every dead-code allowance removed, the unused items of the research
and runtime modules are the same as before this audit: superseded designs (`action_bridge`, `action_study`, `join`,
`prefix_init`, `summary`, funnel helpers), fixtures (`evidence_producers`), small accessors and the unconnected input
helper. Nothing built for the audit is uncalled. Being called is not being exercised on the host: no gate has been
accepted by a real campaign.

## Audit 25 (2026-12-02), as far as it has gone

Starting point `a99099c3`. Done, each with tests, at the commits after it:

- **Scene witness contract (section 1).** `scene_witness.rs`: a `SceneContract` a long unit freezes (provider kind, scene
  identity, ordered route markers, load deadline), process-bound raw `SceneObservation`s from a `SceneProvider`, a sealed
  `SceneReceipt` in the long record, and `verify` replaying them (wrong target, reorder, stale, loss, drift, late load,
  missing evidence, route not progressed, exposure under 90%, unbounded count). `LongAttemptHost::with_scene` watches the
  provider while the session runs and stops it on loss, drift or a missed load; `long_receipt::verify` requires the
  receipt when the unit froze a contract; admission (`scene_witness_blocker`) needs a frozen contract and an installed
  provider of that kind. **No provider exists for the real game** (`scene_witness::provider()` is `None`), so a long
  study there stays `BlockedNoComparableLongWorkUnit`; fixtures install one in tests only.
- **Fault grading derived, not asserted (section 2).** A cancellation is judged on its own asked and settled unix times
  against the frozen bound; the record's own bound and elapsed are not read. Wrong-target needs the live authorization
  fence and refusal (the campaign's copied-scope probe still cannot stand for it). The bystander check reads the worker's
  history carried inside the hashed evidence, so the final verifier reopens it. Two classes added to the required set:
  `focus_interruption_cancels_and_restores` (a desktop interruption of a launched attempt now leaves a record) and
  `worker_denial_restores_without_write` (graded from the carried worker history).
- **Campaign-wide retry allowance (section 4).** Two interruptions in all, counted over every study's journal
  (`journal::interruptions_in`); an unreadable journal leaves none.
- **Exact bundle accounting (section 4).** `write_within` asks for the bundle's missing bytes plus the exact size of the
  redacted copy (nothing if published), not twice the bundle.
- **Monitor stop (section 3).** The join after a drained stop shares the stop deadline; an aborted monitor is kept and
  seen to end (or reported) at `finish`, never detached.
- **Diagnosis exclusions (section 3).** `evaluate_reconstructed` leaves a case out only for the separated control ruled out
  as `BlockedNoSeparateCores` whose recorded raw topology recomputes to no separate physical core; any other blocked case
  is `OracleCaseExclusionUnsupported`.
- **EM archive (section 8).** The pinned Proton-EM archive (SHA-256 and SHA-512 verified) is kept in
  `StutterProtonStudies/source-archives/` beside its recorded digests; the upstream artifact expires 2026-12-27.

Not done, and why:

- No campaign-owned fault *stage*: nothing schedules the benign faults. The wrong-target (live path), unresolved-ownership
  and worker-denial classes have no producer, and focus interruption and cancellation are recorded only when they happen,
  so the matrix still cannot assemble. A worker-denial probe needs the real worker and game.
- No real scene provider, no deterministic session definition or Steam routing, no key/state ACK reconstruction (all
  need the game or live input, forbidden while the GPU halt holds).
- Monitor restart readiness now waits for `MonitorEvent::Started`, which `run_monitor` sends once its providers are up
  (each generation has its own channel, so a stale event cannot arrive). Done and tested.
- Streaming archive memory bound (parsed windows no longer all rehydrated at seal; chunk bytes still all held, see the addendum), throughput over actual load lifespan, (clock-uncertainty exclusion is now done for the objective epochs only; see the addendum), per-feature activation proofs, per-file schema value allowlists for the export (file names, numeric secrets, parent path components and the top-level keys of every fixed-shape file, verify-result.json included (kept in step with the `Verdict` struct by a test), are now closed; the verdict's `disposition` and gate names are checked against their closed sets; other values, free text, and the report.json shape are not), the
  single composed final-acceptance fixture and the exact NixOS integration were not reached.
- Every gate remains unaccepted: none has been shown by a real campaign.

## Gate audit after Audit 24 (what production requires, and what stands in the way)

Read from `gate_verdict` and its callers. No gate has been accepted by a real campaign. A GPU health incident blocks
every launch, so every gate that needs a launch is blocked first by that.

| Gate | What the verdict needs | Beyond the health halt |
|---|---|---|
| G0 | host, build, tools, client and entitlement unchanged since the campaign | a real campaign |
| G1 | lease chain, terminal phase, peer and admission facts | a real campaign |
| G2 | qualified CPU and GPU screens, replayed raw files, matched runtime, protected state unchanged | real launches |
| G3 | resident observation of every measured attempt (proven monitor-off attempts excepted) and the oracle rebuilt from the planned cases | real diagnosis attempts; the I/O and runnable contrasts must occur |
| G4 | qualified comparisons and verified child reports | real launches |
| G5 | a qualified action study, or a justified abstention with its control, and restoration | **long studies are `BlockedNoComparableLongWorkUnit`: no loaded-scene witness** |
| G6 | a fault matrix of every class | no campaign-run launch-cancellation or unresolved-ownership injection; the wrong-target probe is policy-only; destructive fixtures need a release test log beside the study |
| G7 | qualified feature studies | witnesses missing for several features; per-value and per-build children not planned |
| G8 | deployment receipt of the running binary | switching |
| G9 | qualified holdouts that replicate | real launches |

So with this build, a real campaign could at most reach a partial qualification: G5 cannot be accepted, and G6 only if
the two missing benign injections are supplied as physical records that show their fences.

### Audit 25 addendum: the campaign's own cancellation probe

`driver_attempts_probe::probe_owned_cancellation` runs once per action study beside the ticket-replay and wrong-target
probes. It starts an idle process the campaign owns, asks it to end, and records the asked and settled unix times (the
kernel no longer shows the process, which has been reaped) against the frozen 150 s bound, as `launch_cancellation_bounded`.
`fault_semantics` derives the grade from those times alone. This is a real, bounded, campaign-owned cancellation, not a
cancelled game launch: it proves the settlement path, and the ledger does not count it as more. A dedicated fault *stage*
with its own reserved slots, and producers for the live wrong-target path, unresolved ownership and worker denial, are
still not built.

### Audit 25 addendum: the D2 affinity union

`diagnosis_affinity::tree_allowed_cpus` reads every thread of the game and of all its descendants (parent links of every
process the kernel shows) and returns the union of their allowed CPUs; `start_case` uses it for the contention, separated
and compile cases, so a separated load keeps off the siblings of every CPU any thread of the tree may use. An unreadable
game, unreadable affinity or a tree over 16,384 threads is unknown, and the case does not start (it is unscorable, not
loaded on a guess). Not done: recording worker placement and continued separation throughout the measured exposure.

### Audit 25 addendum: outside-work throughput over the load's own lifespan

`driver_attempts_outside` now records, per attempt, how long the load itself lived (`load_seconds`: until it was first
seen to have ended on a tick, else the attempt's end) and whether it exited early, beside the attempt's own seconds. The
report's rate is units over load lifespan; a record from before this kept no lifespan and states no rate rather than a
guess. Still no invented starvation threshold (`safety_threshold` stays `Unavailable`). Granularity is the controller
tick, and exposure overlap with the matched action interval is not yet recorded.

### Audit 25 addendum: clock uncertainty in the objective population

`action_epochs::population` no longer trusts the least-delayed delivery blindly. The whole-second stamp truncates, so each
placement is known to `UNCERTAINTY_MS` (1 s) and an epoch whose span comes that close to an edge of the measured stretch
is a boundary interval and is left out; and the clock is calibrated only when at least three deliveries agree on the
least delay (within 1 s), otherwise there is no population (an incompatible clock, not an exact-phase claim). Existing
refusals (missing source time, a clock going back, a repeated source interval) stand. The guard populations
(`guard_events::guards_over`: foreground, frames, thermal/power) now leave out events stamped within the same second of
either edge, for seal and replay alike, and a stretch with no interior has no guard facts. They are still placed by
arrival second, not source time (the archived events do not carry a source clock), which a later format change could fix.

### Audit 25 addendum: session stop settlement

`SessionProvider::stop` and `LongSessionDriver::retire` now return a typed result. `CommandSession::stop` reports
`LongSessionTeardownUnproven` when a process group is not shown empty, and removes a ready path only if it is the very
file (device and inode) this session saw made ready: a replaced one is left alone and reported as
`LongSessionReadyPathReplaced` (a failed removal is `LongSessionReadyPathNotRemoved`). `start` refuses to start over a
session whose earlier teardown is not proven. `LongAttemptHost` treats a failed retirement as unsettled (`abort` errors,
`abort_step` is `Unsettled`, a settling poll reports unverified), so no success is reported and no lease or token is
released on it. Not done: a durable unresolved-cleanup record that survives a restart, and the group check still cannot
see a descendant that left its group by its own `setsid`.

### Audit 25 addendum: sealing no longer rehydrates every window

`archive_files` still reads back the very bytes of the released windows' chunks (to keep the archive's format and digests
unchanged) but no longer parses their events and epochs into memory, so `record_resident` returns released windows empty.
The two consumers (`latency_document_with` for the paired runnable-latency record, `seal_pressure_control`) load the one
window they need with `driver_attempts_stream::load_window` from its chunk. Memory for parsed raw events at seal is now
one window at a time, not the study's. The chunk bytes are no longer all held either: the
released windows' chunks are read, checked and summed (size and SHA-256) one at a time and let go (`resident_archive::Row::Written`),
and the manifest is byte-identical to one built over the held bytes. Not done: a 20-minute high-rate stream is not yet
tested against the bound, and the unreleased windows (at most the running attempt's) are held whole.

### Audit 25 addendum: the wrong-target probe asks the live scope

The campaign's wrong-target probe (`driver_attempts_probe`) now has the armed scope itself refuse the campaign's own
bystander (`ActionGate::refuses_other_target_live`: a copy is asked first so that a scope that unexpectedly granted would
lose nothing; then the live scope is, and must answer `WrongTarget`). The record carries the live fence
(`ActionGateAuthorize`), the refusal and the bystander's identity, and `fault_semantics::reconstructed` accepts it
(asserted in the long-study test); the policy-copy fence is still refused. This is the production authorization function on
the live scope, not the full controller-to-worker request chain, which a probe cannot send without risking a grant.

### Audit 25 addendum: NixOS preparation, state and the precise deferred steps (PLAN 8)

Inspected, not changed: the `nixosconf-stutter-integration` worktree is clean at `73cdf63`. `flake.nix` pins Stutter
`91b3706f` and `hosts/desktop/default.nix` pins the binary `b7554808…aa988`, with `research.enable`, `liveLaunch` and
`childFunnel = true` already set (so the explicit opt-in the plan asks for is there). It was not edited because the pin
must name the *final* source and its release binary, and this tree is still changing. The EM archive is retained (see the
EM section above). Deferred until the code stops changing, and until a build is authorized and the desktop is idle:

1. Final Stutter commit `C` (local, unpublished): point the flake input at an exact local snapshot of `C` with its content
   identity (no push); do not touch Zen Twilight, MO2-LINT persistence or unrelated inputs.
2. `cargo build --release -p stutter --features wayland-probe` (the CI builds here omit that feature, so their binary is
   not the one to pin); `nix-store --add-fixed sha256 <binary>`; `nix hash file --type sha256 --base16 <binary>` into
   `services.stutterBounded.binarySha256`.
3. `./scripts/validate fast` while editing, `./scripts/validate affected` on the clean feature state, `validate full` on
   the exact local merge state if policy requires it; no `nixos-rebuild switch`, no reboot, no activation.
4. The Stutter checks of PLAN 8 (lib tests, xtask tests, fmt, clippy, `xtask ci`, `xtask release-check`,
   `scripts/check-autotune-safety.sh`) are run in the clean CI worktree at `C`; the last green run is recorded in the
   session notes, and any later commit needs one more.

### Audit 25 addendum: the composed fixture reaches the real gate evaluator

`baseline_campaign_oracle_tests::one_campaign_with_every_stage_…` (six tools, the diagnosis cases, one injected
interruption, the pressure fixture, NtSync) now also feeds its verified dispositions and verification into
`gate_verdict::gates`, with every physical input left unsupplied. G4 (the comparison funnel) and G7 (features) are accepted
from the children's own verified evidence; every other gate is unaccepted and only for what a fixture cannot supply
(host, hardware, lease, socket, protected state, deployment, fault matrix, owned-pressure control, resident observation,
holdout replication, loaded runtime) or for a gate that is. That is the fixture's statement that it cannot produce a
physical acceptance. Not done: the plan's full composition (eligible scene provider with a matched CP-LONG action decision,
scheduler and I/O causal positives, the benign fault paths, the redacted bundle through Report/Verify, and the focused
tamper/loss/budget/denial variants of all of it), which waits on the missing stages above.

### Audit 25: what is left, and what each remaining item waits on (end of this working session)

Independently achievable work that remains (engineering, no outside condition): a campaign-owned G6 fault *stage* with its own
reserved slots (a new `Stage` variant through scheduling, journals, reservation and verification); the value-level export
allowlists and the `report.json`/`verify-result.json` shapes; the full composed final-acceptance fixture once the stage
exists. Items that wait on a condition this session cannot meet, each a genuine blocker:

| Item | Waits on |
|---|---|
| Real scene provider; deterministic session definition and Steam routing; key/state ACK reconstruction against a live helper | Game and live input, forbidden while the GPU incident halt holds (safety) |
| Focus-interruption and worker-denial fault producers | A controlled desktop focus change and the root worker's normal path: live-user interference and privileged action, not authorized here |
| Fork-FSR activation proof (replacement DLL vs native) | The installed GE/CachyOS/EM tool trees, whose real DLL paths are not on this machine (only the dispatcher is installed); paths are not guessed |
| NixOS pin of the final source and `wayland-probe` binary; validate affected/full | Build authorization and an idle desktop; exact steps are in the NixOS section above |
| §9 physical sequence | Everything above, the lifted halt, and existing physical authorization |

Verification state: clean-worktree CI (fmt, clippy, `xtask ci` including `cargo test -p stutter --lib`, release build,
`check-autotune-safety.sh`, `release-check`) green at 7440f46a; `cargo test -p xtask` green at f8358cd1.

### Audit 25: why a dedicated G6 fault stage is not built on its own

A fault stage would only schedule producers, and every producer that can run without the game already runs inside the
action studies (ticket replay, wrong target on the live scope, bystander, owned cancellation; unresolved ownership is
recorded when a launch genuinely goes unresolved). The producers that are missing are the ones the table above marks as
needing authorization (focus interruption, worker denial) and the destructive classes, which are fixture-only by the plan.
Adding a `Stage` variant through scheduling, journals and verification, without a producer to put in it, would change
nothing the matrix can assemble from, so it is held until those producers can be authorized. Likewise the value-level
export allowlists need a closed value domain per field, and the free-text fields (notes, reasons, paths) have none; that is
a design decision for the reviewer, not something to invent.

### Audit 25: the NixOS pin as prepared (supersedes the "deferred steps" above where they differ)

Done, in the `nixosconf-stutter-integration` working tree (branch `integration/stutter-research-zen`), **uncommitted**:
`flake.nix` points the Stutter input at the exact local snapshot `git+file:///home/p2949/Development/stutter?rev=f85eb581df39…`
(no push; `flake.lock` changed only in the `stutter` node); `hosts/desktop/default.nix` pins the release binary built from that
very commit with `--features wayland-probe`, SHA-256 `4ed13c359c42e51895f7f8b733221e29cf64fdfbd51beb7dcb39eb4b45258f22`, which
was added to the store as `/nix/store/q19zqf9hpl818sndp0jafi8794j3dnhr-stutter`. `childFunnel = true` was already set. The
desktop configuration evaluates (`…toplevel.drvPath` resolves; the pinned binary is found by `requireFile`). Zen Twilight,
MO2-LINT persistence and every other input are untouched.

Not done, and why: that repository's `AGENTS.md` says not to commit unless asked, and `./scripts/validate fast|affected|full`
runs on a committed `HEAD`, so none of them has been run against this state (the exact clean-state validation blocker); the
system closure was evaluated, not built; nothing was activated, deployed or rebooted. If a later Stutter commit changes
code, the rev and the binary hash must be redone. To finish: commit this change on that branch when asked, run
`./scripts/validate fast` and `affected`, and build the closure when a build is authorized and the desktop is idle.

### Audit 25: the blockers, as observed on this machine (2026-12-03, read-only)

- GPU incident halt: `~/Development/StutterProtonStudies/gpu-stability-incident-1794843957-1794843957875625981-4057272-0.json`
  (11 amdgpu events) is on disk, there is no `gpu-stability-acks` file, so it is unacknowledged; only a human may
  acknowledge it, and the controller refuses health-blocked launches. Game, GPU and live-input work is therefore not done.
- Proton tool trees: CORRECTED in Audit 26. `~/.steam/steam/compatibilitytools.d` holds only the dispatcher and the MO2 redirector,
  but that is not evidence of missing tools: all four fork trees are realized Nix store outputs (see the Audit 26 inventory
  below).
- NixOS repository: its `AGENTS.md` says not to commit unless asked, and `scripts/validate` reads a committed `HEAD`.

Pin refreshed to the code of `a3edd50d2c15…` (the export checks changed code after the first pin): `flake.nix` rev
`a3edd50d2c153656e71ae3b86f755afc9e06d956`, binary SHA-256 `1a96bc8763744132143056e9d941daa2489e21b5ec6b2561e5784e06d1abe14a`
(store path `/nix/store/hk839hfbm4l4nqqsi0sf1gmnfvw3p7jz-stutter`), the configuration still evaluates, and everything else
about the section above (uncommitted, unvalidated, not built, not activated) is unchanged. Any later Stutter commit that
changes code needs the rev and hash redone; ledger-only commits do not.

## Audit 26 (finite closure queue)

Baseline `ef056ba5` (code `a3edd50d`). Everything below is software, fixture or read-only; no physical gate is accepted
(0/10), the GPU incident halt is untouched and unacknowledged, and nothing was activated, deployed, pushed or published.

### Audit 26: the read-only Proton inventory (PLAN 6)

`proton-lab inventory` (not `probe`/`run`) lists all four fork trees as realized store outputs, from the generated manifest
`/nix/store/yil0jp9a0baj0485136g83dzrnpkzhcj-proton-lab.json`: CachyOS 11.0-20261015 SLR (`fq2sb89x…`), CachyOS v3
(`am1ass4h…`), Proton-EM 11 beta1-34-g57d3b63a (`98g8z2lf…`) and GE-Proton 11-12 (`3mdx7xqk…`), each with `proton`,
`toolmanifest.vdf`, `compatibilitytool.vdf` and `files/`. The earlier statement that they were not installed was wrong; it
looked only in `compatibilitytools.d`.

- Only the EM tree ships an FSR4 replacement: `contrib/amdxcffx64.dll` (65,657,608 bytes, sha256 prefix `4e7dc37aebea3a90`)
  with `protonfixes/verbs/amdxcffx64.verb`. CachyOS, CachyOS v3 and GE ship no `amdxcffx64.dll`, only the Wine
  `amdxc64.dll` (a different library); their `fsr4-cachyos` feature is "game-dependent; identify actual DLL".
- EM archive `proton-EM-11.0-1-beta1-34-g57d3b63a-x86_64.tar.xz` is in the store as the original archive
  (`ww928scg…-proton-EM-11.0-1-beta1-34-g57d3b63a-x86_64.tar.xz`, 334,084,700 bytes) and rooted by
  `~/Development/ProtonExperiments/gcroots/`. Recomputed here: sha256
  `37b22bc68459280e7e90ed8e4d5c9790aae065be6ea38dedec0a1901bb0baf49` (SRI `sha256-N7IrxoRZKA5+kO2OTVyXkKrgZb5uo43t7AoZAbsLr0k=`)
  and sha512 `904e42a4…e64230f`, both equal to `packages/proton/sources.nix`. It is recoverable before the 2026-12-27 upstream
  expiry; nothing was downloaded.

### Audit 26: what changed in code (all committed locally, none pushed)

- **Scene lifecycle** (`scene_witness`, `long_host`): the contract freezes `max_silence_seconds`; `verify` reconstructs
  continuity from the load to the end of the session and refuses a silent gap or a silent end (`LongSceneWitnessSilent`);
  `SceneEvent::Present` is the heartbeat and a heartbeat from another scene is a drift; while the session runs a silent
  witness stops it; `watch_scene` no longer truncates: more observations than a receipt keeps fail the attempt
  (`LongSceneObservationsOverflow`). `DriverHost::scene_admits` gates `arm_gate_for` (the gate permits nothing) and
  `arm_resident` (no measurement window) until the frozen scene is loaded, and again after a loss until relaunch.
- **ACK identity** (`seat_socket_sink`, `seat_helper`, `scripted_input`, `long_receipt`): an acknowledgement is now 13 bytes,
  sequence plus a digest of the exact key and state injected; the sink chains the acknowledged transitions
  (`transcript_sha256` in `InputReceipt`), the route chains what it sent, a receipt whose counts or chains differ is refused
  (`LongInputTranscriptDiffers`) and the verifier requires the transcript. Substituted key/state, stale or repeated number
  are refused.
- **Session teardown** (`session_provider`, `session_readiness`): every descendant of an owned process is named by pid and
  start time before the leader ends, ended through a pidfd and shown gone, so a `setsid` escapee no longer survives unseen;
  unresolved groups, descendants and ready paths are reconciled by every later stop, not erased by one that finds nothing to
  stop.
- **G6 evidence** (`driver_attempts_probe`, `fault_records`, `fault_semantics`, `fault_assembly`): the idle-process
  cancellation has its own class/file (`owned_idle_process_cancellation`, `fault-probe-owned-idle-cancellation.json`) and can
  neither satisfy nor occupy the immutable `launch_cancellation_bounded` receipt; that class (and the focus class) now needs
  the attempt's slot and attempt, and a monotonic `elapsed_seconds` the wall-clock stamps agree with. The carried worker
  history keeps transaction, success, order, boot and action from an intact lossless chain, and `history_settled` requires a
  non-empty history in which every transaction is exactly prepared/restored or prepared/applied/restored of one process and
  boot; a count-balanced wrong restoration and an empty history no longer pass.
- **D2** (`diagnosis_affinity`): an exited process or thread is told from an unreadable one; any unreadable part, an
  unlistable entry, or a tree that differs between two reads leaves the union unknown.
- **Budget** (`campaign_budget::replay`): every dispatch directory's `attempt-times.json` (failed and interrupted tries
  included) is charged as the driver charges it; a try with no times is charged the whole attempt window, so the study's
  recorded active seconds cannot be understated.
- **Export** (`final_bundle_*`): the redacted copy's failure is a typed `RedactedExportNotMade` carried to the response
  (blocked) instead of a log line; `verify_written` reopens and verifies the copy; the copy's `verify` repeats the schema
  checks on disk; `report.json` must read as the typed `ResearchReportV1` and write back as the identical document, which
  closes it recursively and rejects stray keys, wrong types and nested free text.
- **FSR4 identity** (`feature_proof`, `driver_attempts_resident`): `Backend::Replacement` shows the factor only when the
  process maps a file with the content of the tool's own `contrib/amdxcffx64.dll`; a native file of the same name shows
  nothing and a tool that ships none is refused (`FeatureProofToolBuildsUnknown`). Activation itself stays physical.
- Removed the stray tracked fragment `research/.fn2` (unreferenced).

### Audit 26: later commits (after `b75330bb`)

- **A long unit counts only measured time** (`scene_witness`, `MIN_MEASURED_MS` = 20 minutes): the minutes counted toward a
  long unit start at the confirmed scene, and a 20-minute window with a high event rate is exercised
  (`resident_stress_tests`).
- **Destination binding** (`route_driver`, `long_session_input`): the session definition a unit carries binds where it is
  delivered (socket, helper executable, live wayland/x/session).
- **Durable session cleanup record** (`session_provider`): an escaped descendant or an unremoved ready path is written beside
  the session file and read back by identity before the next start; an unreadable record refuses; the final reconciliation
  waits a bounded time for a killed descendant. Tested with a simulated crash.

### Audit 26: not done, and exactly why

- **Dedicated G6 fault stage**: adding a `Stage` variant touches every `Stage` match (35+ sites across plan, runner, driver,
  verification and report) and the frozen schedule; I judged a half-built stage riskier than the evidence-level
  strengthening above, so G6 still rests on the probes the driver runs inside ordinary studies plus automatic assembly. The
  physical producers for focus interruption and worker denial remain unauthorized in any case.
- **Composed final-acceptance fixture** (PLAN 7): the existing test still proves only partial qualification; extending it to
  every stage through the production funnel and ordinary worker IPC was not attempted.
- **Real route/measurement separation of setup from the 20-minute window**, deterministic session-definition preparation
  and Steam routing, and fixture-provider injection through `build_production_host`: not done.
- **Clock uncertainty** (`action_epochs`, `guard_events`): not done. `population` already places events by the source's own
  monotonic clock against the least delayed delivery, but a delay common to every delivery cannot be bounded without an
  independent anchor, and the repository has no such anchor to reuse; adding one is a new timing source, not a change to
  these functions. Outside-work binding to the exact retry is not done either.
- **Physical**: the GPU halt, the real scene provider, focus/worker-denial exercises, native activation and every §9 gate.

### Audit 26: exact-source validation and the prepared NixOS pin

Code frozen at `b75330bbd778932af498c659b329af98fdddc23d` (superseded: see the final paragraph). Guarded, in the clean worktree `stutter-ci` at that commit:
`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask ci` (which runs
`cargo test -p stutter --lib`: 4763 passed, 32 ignored), `cargo build --release`, `scripts/check-autotune-safety.sh` and
`cargo xtask release-check` all exit 0; `cargo test -p xtask` 620 + 1 passed. (An earlier run at `2ec6ecdd` failed two tests, a
file over 700 lines and the focus record test; both were real and fixed in `b75330bb`.)

Release binary `cargo build --release -p stutter --features wayland-probe` at that commit: sha256
`ff7fc37dcc8c3cd57e6b5c1fbc2518cc69181065c48d69087d1e3e3fc7f7be66` (superseded), store path
`/nix/store/mm835vs25831rgjp2hl9l2vj5v9mpc37-stutter`. In `~/Development/nixosconf-stutter-integration` (uncommitted, by its
policy) `flake.nix` pins that rev, `flake.lock` is updated, `hosts/desktop/default.nix` `binarySha256` is that hash. The
configuration evaluates; the non-activating toplevel was built
(`/nix/store/yb2zyr6bsqvw2ngsbg1p0lxamz46br62-nixos-system-desktop-…`); the rendered worker and controller units execute the
pinned store path and the rendered `autotune-bounded-p2949.toml` has `research_live_launch = true` and
`research_child_funnel = true`. Not done, by policy: `./scripts/validate fast|affected|full` (reads a committed HEAD, and the
repository forbids committing unasked), activation, deployment, reboot. Any later Stutter code commit invalidates the pin.

**Final pin (supersedes the paragraph above).** Last code change `436110a0`; ledger commit `68927572bf7383ec0fb12362a5f40b4c8e33faf6`
passed the same guarded checks in `stutter-ci` (fmt, clippy `-D warnings`, `xtask ci`, release build, safety matrix,
`release-check`: all rc 0). Release binary with `--features wayland-probe`: sha256
`f4b77980011816a4cf54797c23ce1f6e34037e7f139a5228a707ecf0d3a00546`, `/nix/store/8f8jsmycxb44agalhlzj8i167baa3ipq-stutter`.
NixosConf (uncommitted) pins that rev and hash; the non-activating toplevel
`/nix/store/781pv29fa24g1gw2g83rc3ymr8v4119y-nixos-system-desktop-26.05.20261025.1f607aa` builds and its worker and
controller units execute that path. Not activated, deployed or rebooted; `./scripts/validate` not run (commit policy). Any
further Stutter commit, including a ledger edit, moves HEAD past the pinned rev and the pin must be refreshed before deployment.

## Audit 27 progress

Source work extends `97c1f757`. See `PLAN.md` for acceptance and the private Audit 27 receipts for verification.

- **P1–P2 / §1**. Process identities use proc stat field 22; unknown state cannot authorize signals. Recovery records bind boot, UID, exact cgroup generation, attempt/session, launch definition, helper bytes and ready-path inodes, with write-ahead intent and atomic durable replacement. Restart fixtures cover a live owned child, definition/executable replacement, boot and UID mismatch, foreign cgroup/path replacement, and injected write/sync/rename failures. Additional foreign/interruption cases remain open. The delegated-kernel cgroup crash/restart tests are ignored because the required delegated scope is unavailable; fixture directory tests do not qualify kernel delegation.
- **P2 / §2**. Live and replay scene validators share target, scene, ordering, freshness, marker and failure-latching rules. Input replay regenerates the canonical transcript and checks exact helper generation, destination, transitions, releases and ACK capacity. Route time shares the attempt origin; measurement and restoration boundaries are distinct and replayed. A manual private session definition is still required, and no production scene/provider or authenticated routing path has been qualified; do not treat fixture route/input as physical input.
- **P3–P4 / §3**. Monitor and controller observations use bracketed monotonic/realtime mappings, with exposure-boundary intersections and fail-closed generation/uncertainty checks. Direct frame-source calibration at the original 2 ms limit and the full source-specific clock matrix remain open; absent alignment cannot support phase attribution.
- **P5–P10 / §4**. The campaign freezes and persists all ten G6 obligations with typed dispositions and reserved budgets. The composed interrupted campaign verifies that schedule and its unavailable focus/cancellation classes remain blocked. Safe worker refusal capture/replay is implemented for an actually observed refusal, but does not synthesize or guarantee a planned denial event. Automatic execution/terminal settlement of all eligible fixture obligations and all benign physical probes remain open; destructive classes stay fixture-only.
- **P5–P7 / §5**. Budget replay charges sealed tries, failed/interrupted tries, missing timing records and removed try directories conservatively; the admitted-rate resident archive fixture reaches child verification without truncation. Exposure-specific outside-work rates use completed work in matched intervals. D2 affinity/topology/worker placement is checked throughout the fixture exposure. Distinct diagnosis positives/negatives, provable prelaunch-refusal accounting, full resource-reservation replay and remaining diagnosis/topology cases remain open.
- **P8–P9 / §6**. The private export checks its mandatory file set, exact typed projections, integration ledger, feature cells, advanced-case joins, child-report joins and action-latency tails/counts/intervals on creation and reopen. A free-form feature verdict is refused. Static feature disposition is represented across the catalog, but several nested projections and physical activation/function evidence remain conditional or incomplete.
- **§7 composed fixture**. One campaign runs the existing comparison, feature, action/pressure and diagnosis fixtures through interruption and independent child verification. G0, G1, G2, G3, G4, G5, G7, G8 and G9 accept from simulated evidence derived through the real producers (hardware baseline, protected-state seal, control socket, lease, deployment receipt, host comparison, the children' sealed resident observations, the control child's pressure-control status). G6 is the one gate left unattested by design: its destructive classes are fixture receipts kept beside the study, its benign classes stand on physical probes, and a fixture is never reported as a physical PASS. All of it is simulated; physical acceptance remains 0/10.
- **G0–G9 / §9**. Physical acceptance remains **0/10**. The resident service state is `UnsafeToResume`; Steam entitlement and physical eligibility are not established, and the desktop seat is occupied. No game/GPU/seat input, worker fault probe, deployment, switch or reboot is authorized by this state. Continue independent software work; preserve the exact typed blockers and do not infer physical qualification from fixtures.

Audit 27 validation update (2026-12-04): current-source Stutter library tests pass 4,811/4,811 (35 ignored), `cargo test -p xtask` passes 620 unit tests plus one integration test, workspace formatting/Clippy (`-D warnings`), `git diff --check`, `scripts/check-autotune-safety.sh`, and `xtask ci` pass on the current dirty worktree. The Wayland-probe release build passes; exact binary SHA-256 is `5693a44765e5a5c78552a7b2f1f991079ce087a6cbe9c893b2c0f42bd4b56a43`, imported as `/nix/store/ijqfl7jnd368vhj9r0zcbzqh7qmfirxr-stutter`. `xtask release-check` builds the ordinary release binary but stops at `release packaging requires a clean committed tree`; no scoped Stutter commit authorization is established, and the staged baseline work is preserved. The clean NixosConf integration worktree remains at `6b76c76dce247884436be37c3b5956bf77587e0e`, pinning Stutter `97c1f7574a79bfcb7bdf5c01efe6b46ddbde55e4` and binary `b5b1bfbb2748b6329593ac537ae04893094355d37793b6461e0d646dda1a9559`; no integration pin, generation or activation was changed. Do not treat the dirty-worktree build hash as the final production pin until clean exact-source packaging and integration validation are authorized and completed.

The §6 nested export follow-up checks types for child report rows, gate rows, action-comparison rows and all fixed-file top-level projections during copy and reopen. Negative cases cover malformed nested fields and hash-consistent tampering; focused export suite passes 14/14. This remains partial: nested closed projections, the full G0–G9 composed fixture, and exact clean-commit packaging are open. Physical acceptance remains 0/10; resident state remains `UnsafeToResume`.

Audit 27 D2 through-exposure follow-up (2026-12-05): `diagnosis_affinity::tree_affinity_generation` now hashes the canonical per-process/per-thread start generations and CPU affinity after a stable double snapshot. The separated-case driver records this identity and the CPU topology at start and on each subsequent observation, latching any unreadable tree or topology as incomplete. Replay requires exposure observations to span the full treated attempt with monotonic timestamps and bounded gaps, unchanged affinity/tree/topology digests, and recomputes physical-core exclusion for every assigned worker. Focused replay, same-union thread-generation drift, and positive diagnosis-oracle tests pass. This closes the D2 source-side through-exposure check only; it is fixture-qualified, does not establish a physical diagnosis run, and does not close the other §5, full composed-funnel, exact packaging, or physical gates.

§2 isolated session-definition follow-up (2026-12-05): the CP-LONG work-unit definition now includes a digest of the private session file's owned-process launch plan and focus-probe configuration, in addition to the already-bound route, script, save identity, helper and destination. Tests verify changing either focus configuration or an owned process changes the definition hash; no private paths or command text are copied into receipts. This closes configuration identity only. The real provider, actual authenticated routing/setup, long gameplay and physical restoration remain unqualified or blocked.

Audit 27 exact-source verification update (2026-12-04): after the typed nested child-report projection change, `cargo test -p stutter --lib` passes 4,812 tests with 0 failures and 35 ignored; `cargo test -p xtask` passes 620 tests plus one integration test; workspace formatting and Clippy, the safety matrix, and `xtask ci` pass. The feature-enabled release build passes with SHA-256 `405645048ff00b00536422d7e42060750bd47eaa3f6ffe484b03aca7c95da664`, imported to `/nix/store/b2xj2m5fcgl6qyii2k4prnq2ybp199al-stutter`. `xtask release-check` refuses packaging because the source worktree is dirty; no scoped commit authorization is established. This binary is not a production pin. NixosConf remains unchanged at its prior clean integration revision and pin. The typed child-row projection is improved, but full nested schema closure, all independently implementable §1–§8 paths, the composed production-funnel fixture, clean-source packaging and exact integration remain open. Physical acceptance remains 0/10 and resident state `UnsafeToResume`.

Audit 27 continuation (2026-12-05): the current source fixed two CP-LONG lifecycle gaps. A scene-bound RouteDriver now receives the attested game process only after the provider validates the frozen scene, so route timing and scripted input do not begin during loading. Long-unit admission now requires the scene load deadline plus the measured route duration to fit the authorized attempt window. Focused scene/host and long-session suites pass 8/8 each; workspace formatting, whitespace, and Stutter library Clippy with warnings denied pass. The full prescribed library suite passed 4,817 tests (0 failures, 35 ignored), `xtask` passed 620 unit tests plus one integration test, the safety matrix passed, and `xtask ci` reported `ci: PASS` before these two changes; refresh full-source receipts after further implementation.

The prescribed release check built the ordinary release profile, then refused packaging because the source tree is dirty. The Wayland-probe release build passed with development artifact SHA-256 `108cacb922b796ed7d1f18ac9709b13b799b5910f26628ba59b93b5ba1909a09`, imported as `/nix/store/fmms4qb57niyiwfpsh1am1zyl9s6inhy-stutter`; this is not a production pin and predates the CP-LONG edits. A fresh read-only resident query returned `UnsafeToResume`; controller and worker are running with `Delegate=no`, and login manager reports the desktop seat occupied. No new integration pin, activation, commit, push, or physical trial occurred. §1 recovery interruption coverage, §2 measurement/restoration boundaries and real scene provider, §3 complete clock-domain capture, §4 automatic G6 obligations, §5 remaining budget/diagnosis/archive work, §6 static feature closure and composed validation fixture remain open. Physical acceptance remains 0/10.

Audit 27 exact-source verification update (2026-12-05): after the CP-LONG scene-admission and authorized-window changes, `cargo test -p stutter --lib` passes 4,819 tests (0 failures, 35 ignored); `cargo test -p xtask` passes 620 tests and its integration test; workspace format and Clippy (`--all-targets -- -D warnings`) pass; the autotune safety matrix passes; and `xtask ci` reports `ci: PASS`. `xtask release-check` builds the ordinary release profile then refuses packaging because the source tree is dirty. The Wayland-probe release artifact has SHA-256 `db88e51df418e1b8365a31970acdcc6c1764f4ff0efef520d2cebb665f450480` and Nix store path `/nix/store/qgg5q9s5wr6b3zn3hhqq49gm3xk5bkga-stutter`; development evidence only, not a production pin. `git diff --binary` SHA-256 is `fc7cefb04edf8d0609e7c8265c6f689a0bedae3c6d84629b27e92945cc6fcf5d` and staged diff SHA-256 is `82df3f2add21083059f6b580e49c16e083c77f08a5278dacafcf6b6d3ec22e9c`. HEAD remains `97c1f7574a79bfcb7bdf5c01efe6b46ddbde55e4`; preserve all staged and unstaged work. The resident socket still returns `UnsafeToResume`; physical acceptance is 0/10. Independent §§1–8 requirements, exact clean-source packaging and production integration remain incomplete.

§6 nested-schema follow-up (2026-12-04): redacted child report rows now validate exact keys and types for action latency, cache cohort, feature effect/state, mapped differences, outside-work rates, observation/planner counts and secondary metrics; row outcome and feature evidence strings are closed. Focused results: child-row projection 1/1, export 15/15, bundle 23 passed/1 ignored, library Clippy, formatting and whitespace checks pass. This remains partial: action receipt/telemetry/process array schemas and nested schemas in other fixed files need field-level validation; the full exact-source verification must be rerun after implementation freeze.

§6 continuation (2026-12-04): child telemetry receipts and completed-process projections now have exact nested keysets, typed values and closed frame-source verdicts; process identity numbers are replaced and checked as `<ID>`. New focused privacy/schema test passes 1/1; export suite 15/15, library Clippy, format and whitespace checks pass. Action receipts and other fixed-file nested projections remain to be closed. Full source CI remains pending after this implementation increment.

§6 action receipt update (2026-12-04): redacted child action receipts have an exact top-level schema; kernel state and bracketed clock data are typed. Per-thread IDs become a count and identity/exit IDs are replaced with `<ID>`. The focused no-leak receipt test passes 1/1, as do the child process/telemetry test, export suite, library Clippy, format and diff checks. The controller objective-evidence object is still only constrained to an object, other fixed-file projections remain partial, and exact-source CI needs refreshing after these changes.

## Audit 27 continuation and exact-source verification (2026-12-05)

CP-LONG replay now binds helper and optional destination digests in the authorized work unit and input receipt. Route admission compares the configured input helper/destination with those frozen values; offline receipt verification refuses substitutions. Route fixtures now carry the matching helper-bound session definition. The sealed receipt verifier also rejects restoration completion beyond the authorized attempt window. Crash-recovery replacement coverage simulates an interrupted temp write, restart/reopen and canonical record replacement while preserving the previous record until the replacement is durable.

Action-gate applied and settled Unix seconds are derived from their exact sampled clock brackets. The bracket-boundary replay check rejects a changed second. Synthetic gate fixtures now advance bracket samples per transaction and use their configured restoration interval; this restores CP-LONG latency replay and pressure-control campaign agreement without loosening source-clock checks. The completion enum boxes its larger work-unit payload, keeping workspace Clippy clean.

Final-source checks after those code edits: `cargo test -p stutter --lib` passes 4,821 tests, 0 failed, 35 ignored; `cargo test -p xtask` passes 620 tests plus its integration test; `cargo fmt --all --check` passes; `cargo clippy --workspace --all-targets -- -D warnings` passes; `nix develop --command scripts/check-autotune-safety.sh` passes; and `cargo run -q -p xtask -- ci` reports `ci: PASS` (including validation-runner, capability/docs checks and offline smokes). The first full-library attempt had one `/proc/locks` observation failure; its focused rerun passed, and the final full-library run passed with no failures.

The prescribed ordinary release check built, then refused release packaging at `release packaging requires a clean committed tree`. The separate Wayland-probe release build passes with SHA-256 `80c9a2d70c69c066d7ef911a3b19a31342e94a8a52000d446c27dfd46e85e467`, imported as `/nix/store/pbga4zdwnvif1lvk54sd0fyy1b4jjpid-stutter`. This is a dirty-tree development artifact only. Stutter HEAD remains `97c1f7574a79bfcb7bdf5c01efe6b46ddbde55e4`, with staged and unstaged Audit 27 work preserved; no clean source commit or scoped commit authorization exists. The exact integration checkout remains clean at `integration/stutter-research-zen` HEAD `6b76c76dce247884436be37c3b5956bf77587e0e`, still pinned to the prior Stutter commit and binary. No pin change, integration validation, activation, deployment, commit, push or physical trial occurred.

A fresh read-only request to `/run/stutter-autotune-p2949` still returns `UnsafeToResume`; the current user controller and worker units are inactive and report `Delegate=no`. The production scene provider is unavailable and desktop-seat/physical eligibility is not established. Acceptance remains 0/10. §1 recovery interruption/foreign-state closure; §2 actual measurement/restoration boundaries, real provider and production routing; §3 all-source clock-domain closure; §4 autonomous G6 event scheduling/binding; §5 remaining budget, diagnosis, throughput and archive requirements; §6 closed nested projections and static feature classification; and §7 the complete composed G0–G9 fixture remain open. §§8–9 cannot complete without exact clean-source packaging and later physical eligibility. Audit 27 is not complete.

§8 intermittent lock-observation follow-up (2026-12-05): a failure-only assertion diagnostic now reports the private test directory's device/inode and current FLOCK rows from `/proc/locks`. The focused owner-live test passed, and a fresh full Stutter library run passed 4,821 tests with 0 failures and 35 ignored in 261.94 s. It did not reproduce the prior transient `controller_holds_directory: Some(false)`, so the diagnostic produced no failure evidence and the underlying cause remains unresolved; the requirement to fix at cause is still open. `git diff --check` passes. No retry is counted as a fix and no production lock semantics changed.

§1 recovery write-failure case (2026-12-05): added a fixture that makes the pinned recovery directory read-only after a durable record exists, invokes the actual atomic replacement path and verifies the failed temp-file creation leaves the previous canonical record intact. After restoring directory permissions, restart reads the old record and a subsequent replacement succeeds. Focused case passes 1/1; all session-provider tests pass 18/18 with one delegated-cgroup test intentionally ignored. Formatting and `git diff --check` pass. This covers a pre-write failure only; injected partial-write/fsync/rename and additional foreign-state interruption cases remain open. No production service or cgroup was used.

§5 outside-work throughput closure evidence (2026-12-05): current source records bounded completed-work samples and computes exposure-specific On/Off rates only from successful journal tries, exact matched action pairs/process identities, and complete progress intervals wholly inside the uncertainty-trimmed comparison windows. Whole-load rates remain separately labeled; overlap alone yields no exposure rate. The correct focused module path `driver_attempts::pressure::outside::tests` passes 7/7, covering nonuniform progress, partial interval edges, absent/incomplete progress, matched pairs, failed final try and duplicate/overbound sampling. The earlier stale note that exposure rates remain unavailable is superseded for the implemented path; any absent or unaligned evidence remains null. Full-source validation after final implementation freeze is still required.

§6 source-specific backend verification (2026-12-05): current code binds the EM FSR replacement witness to the exact shipped `contrib/amdxcffx64.dll` content and refuses to reuse that witness for GE's unattested dynamic upgrade, CachyOS/CachyOS V3 game-specific replacements, or Valve builds. Backend evidence is read from the game process's kernel-visible mappings and must be present for every On try and absent in complete Off scans; content-based VKD3D and replacement paths compare actual hashes. Focused `feature_proof::tests` pass 11/11; `features::tests` pass 5/5. This closes the verifier's wrong-source/wrong-artifact checks, not the static source/factor/value/quality-mode catalog, native FSR/FG identity or physical functional qualification; those remain open.

§6 feature identity projection (2026-12-05): the final capability matrix now carries all 60 source/factor On/Off environment values from the frozen catalog, a closed backend-witness path classification, and the exact native setting value plus optional upscaler quality mode from the verified campaign intent. The redacted schema reconstructs and compares the static control matrix on copy and reopen, checks native value/mode shape and uniqueness, and refuses a tampered environment value or a mode attached to frame generation. The runtime response derives native identities directly from the validated intent. Focused projection tests pass 3/3; the full final-bundle suite passes 61/61 with one real-campaign fixture ignored; library Clippy, workspace format, whitespace and the autotune safety matrix pass. This adds identity and path evidence only: actual activation, factor function, independent native FSR algorithm/quality proof, frame presentation domains and performance remain unqualified or blocked. Exact-source full CI remains due after implementation freeze.

§6 effective-graphics nested schema (2026-12-05): closed the last fixed-file object-only projection found in the capability matrix. Reopened export now requires exactly four unsigned counts, one boolean, and the fixed explanation string; a type tamper is refused. The complete final-bundle suite remains 61 passed, 0 failed, 1 ignored; library Clippy, formatting and whitespace pass. All mandatory JSON files now have typed projections at copy and reopen; the export verifier still does not establish physical truth or complete G0–G9 acceptance.

§2 CP-LONG common origin and boundaries (2026-12-05): current LongAttemptHost starts one monotonic origin immediately before launch; scene observations and the route driver receive elapsed time from that same origin. Receipt replay binds the first/final phase to explicit scene-confirmed measurement start/end and requires teardown/restoration to start after measurement and finish inside the authorized window. Focused `long_receipt`, `long_host`, and `route_driver` suites pass 11/11, 18/18, and 11/11 respectively. This closes the shared-origin and separate measurement/restoration source path. Real provider/routing, actual launch/setup, ≥20-minute gameplay, and physical restoration remain conditional/unqualified.

§6 export projection organization and current-source checks (2026-12-05): moved capability feature disposition/control builders into the existing feature projection module and the shared string-array predicate into the allowlist projection module to keep production files within the 700-line architecture limit; no projection behavior changed. The full current-source library suite passes 4,824/4,824, with 35 ignored. Focused final-bundle suite passes 61/61 with one real-campaign fixture ignored; the source-file-size gate passes; `cargo test -p xtask` passes 620 tests plus its integration test; workspace format, Clippy (`--all-targets -- -D warnings`) and the autotune safety matrix pass. The first full-library run after the schema additions found the file-size regression (4,823 passed, 1 failed, 35 ignored); this was fixed at source and the second full run is clean. `xtask ci`, `release-check`, Wayland-probe release build/store import, and exact-source production pin remain to be run after remaining implementation is frozen. No production integration or physical state changed.

§8 prescribed verification refresh (2026-12-05): after the projection organization fix, `nix develop --command cargo run -q -p xtask -- ci` reports `ci: PASS`; it repeats the 4,824 passed/35 ignored library result and includes policy, lint, build, architecture/file-size, test, capability, smoke, campaign and safe fixture stages. Workspace format, Clippy (`--workspace --all-targets -- -D warnings`), safety matrix and `cargo test -p xtask` (620 unit tests plus one integration test) pass. Ordinary `xtask release-check` builds the ordinary release binary, then refuses package creation with `release packaging requires a clean committed tree`. The separate `wayland-probe` release binary builds and is imported for development inspection: SHA-256 `3d13ba28e298d63eb5b6d90c893f98fefee5e3e659d3ccd608d28c209fd73704`, `/nix/store/cmcx7r81i9mmj862zc40lqb16xx4h2i2-stutter`. This is not a production pin: source is dirty and no authorized exact commit exists. NixosConf and runtime state remain unchanged.

§1 write-failure injection follow-up (2026-12-05): the shared atomic publisher now has an internal operations seam exercised at partial-write, file-sync, rename and directory-sync boundaries. Partial write/file-sync/rename failures leave the prior canonical bytes readable; an interrupted temp is retired on retry. A directory-sync failure after rename reports failure while leaving only a complete new canonical record, and the caller must keep admission closed because durability is unproven. Focused `recovery_record_update_failures_never_publish_partial_bytes` passes 1/1. This verifies publication behavior under injected stage failures; broader recovery interruption, foreign-state and delegated-cgroup cases remain open. The `xtask ci`/release checks above predate this change and must be refreshed after the remaining implementation is frozen.

§1 focused recovery regression check (2026-12-05): session-provider tests pass 26/26, with one delegated-cgroup test ignored; library Clippy (`-D warnings`) passes after the atomic-writer seam. `git diff --check` passes. These focused results do not replace the required full-source CI rerun after implementation freeze.

§5 removed-try-directory accounting (2026-12-05): extended the existing budget replay fixture to assert that a sealed try whose dispatch directory vanished is charged at least the frozen full attempt window during admission, while final replay remains unqualified. Focused `a_study_that_charged_less_than_its_tries_ran_is_an_understated_spend` passes 1/1. This closes that conservative missing-directory case; separate provable prelaunch-refusal and complete resource-reservation accounting remains open.

§1 ready-path recovery follow-up (2026-12-05): when reconciling a recovery record, ready paths now retain their recorded device/inode identity. After the exact recorded cgroup generation is successfully settled, recovery removes a path only if that exact object remains; replacement paths and unreadable state remain unresolved and block admission. Without cgroup settlement, even a matching path is preserved as an obligation. Session-provider tests passed 20/20 with the delegated-cgroup test ignored; a new end-to-end recovery test also passes, proving an unresolved recorded ready path refuses restart before any new process is spawned. Workspace format and `git diff --check` pass. Library Clippy passed before that test-only addition. These focused checks do not close remaining recovery interruption/foreign-state cases or the ignored delegated-cgroup crash/restart qualification. The full exact-source validation remains due after implementation freeze.

§5 archive replay through child verification (2026-12-05): extended the 20-minute × 120-fps admitted-rate fixture to bind a fixture renderer on the final host look, seal and reread the mixed guard/epoch chunks, generate the resident observation from the sealed window, and invoke `child_verify_rules::resident_status` against the stored observation and raw archive. The child-verification rule accepts the complete non-truncated window. Exact evidence-byte accounting remains below the frozen cap and increases by exactly the resident-observation receipt size. The focused archive test passes 1/1; workspace format, `git diff --check`, and library Clippy pass. This is fixture evidence only and does not qualify a physical resident observation or close other §5 diagnosis/placement requirements. Full exact-source validation remains due after implementation freeze.

§3 controller measurement-boundary follow-up (2026-12-05): action receipts now record bracket samples on both sides of each controller-reported measurement start/end. Replay validates boundary crossings, monotonic ordering against apply/restoration, and intersects all four brackets with the monitor source-clock mapping. Missing, reversed, discontinuous, or unmappable boundaries leave the action population unavailable. The redacted action-receipt projection carries typed bracket pairs. Focused source-clock tests pass 7/7, action-gate tests 28/28, the composed long-action record/replay test passes, the controller receipt replay test passes, and the full baseline campaign action qualification/replay test passes. This closes only controller measurement-boundary capture/intersection; external-frame clock qualification, the complete §3 source matrix, and other open Audit 27 requirements remain open. No production service, pin, deployment, or physical acceptance changed.

§8 Rust source-size architecture follow-up (2026-12-05): split the action-gate clock capture and process identity helpers into focused modules, reducing `action_gate.rs` from 742 to 700 lines. Split six oversized test modules into nested files without architecture exceptions; all affected files are now at or below 700 lines. The architecture file-size test passes 1/1; workspace Clippy (`--workspace --all-targets -- -D warnings`), workspace format check, and `git diff --check` pass. The full library suite was not repeated for these source moves; exact-source prescribed validation remains due after implementation freeze. No production service, pin, deployment, commit, or physical acceptance changed.

§8 source-split regression follow-up (2026-12-05): direct tests of the moved modules pass: action gate 28/28; session provider 21 passed, 1 delegated-cgroup case ignored; CP-LONG input 15/15; baseline campaign action group 15/15; CP-LONG study group 16/16. The architecture file-size test and workspace Clippy/format checks also pass. One earlier filter matched zero tests and is not counted. These targeted results validate the test-module moves only; they do not close the still-open recovery, G6 scheduling, source-clock, complete composition, final exact-source CI or physical gates.

§4 G6 launch-fault provenance follow-up (2026-12-05): cancellation and unresolved-launch fault receipts now bind case, scheduler intent, child study, slot/try/arm, context, build/tool identity, boot, source/policy digests, exact intent bytes, and the durable `launch-requested` marker. Fault-matrix assembly reopens the private child intent, reconstructs its schedule, and checks the exact dispatch marker; cancellation/focus cases also require the exact sealed journal attempt, while unresolved launch requires that same exact started attempt to remain unsealed under journal recovery. Focused binding tests pass for cancellation and unresolved attempts, fabricated physical records without this state are refused, the fault semantics test passes, all 12 driver failure tests pass, library Clippy passes, and workspace formatting/whitespace checks pass. The refusal event itself remains caller-authored evidence, and no autonomous dedicated G6 schedule/event source or real worker denial/desktop interruption probe was qualified. This is a bounded provenance/replay improvement, not G6 closure or physical acceptance.

§4 worker-denial replay tightening (2026-12-05): `worker_denial_restores_without_write` no longer treats any nonempty label as a worker refusal. Replay accepts only the closed typed error-code set emitted by the privileged worker, and a regression rejects the former arbitrary `NotAutonomous` value. Focused fault-semantic test passes 1/1, library Clippy and the autotune safety matrix pass, and workspace formatting/`git diff --check` pass. This closes only a fabricated-label acceptance gap; there is still no scheduled ordinary worker denial probe with its exact request/response evidence, so this class cannot qualify from current production evidence.

§3 guard-interval ordering follow-up (2026-12-05): `guard_events::foreground_over` now refuses the whole guard population when adjacent scheduler interval source times are duplicated or reordered; it cannot salvage a subset around an ambiguous interval sequence. The guard-event suite passes 4/4, library Clippy, workspace format check and `git diff --check` pass. This covers scheduler interval ordering only; frame/GPU/CPU source-order evidence, external-frame calibration limits, restart/suspend invalidation and the full §3 source matrix remain separate requirements.

§3 external-frame source-order follow-up (2026-12-05): `FrameClock::align` now detects a decreasing timestamp within one frame-source epoch, discards the entire affected batch, clears its calibration, and invalidates the rolling frame window. The next batch must establish a fresh bound; reordered frames are counted as unplaced. The dedicated frame-clock suite passes 9/9 and the broader telemetry suite passes 86/86; library Clippy, workspace formatting and `git diff --check` pass. This does not replace the required frame-source physical 2 ms qualification or close other clock-domain/replay items.

§5 campaign attempt identity follow-up (2026-12-05): budget admission and replay now require each child `intent.json` to carry a valid frozen 64-character study digest whose prefix exactly matches the child directory name before reconstructing its journal schedule. A regression changes the child digest under an otherwise valid journal and confirms admission refuses the rebound identity. Campaign-budget tests pass 5/5, including conservative maximum charging for a sealed try whose dispatch directory vanished; library Clippy, workspace format and `git diff --check` pass. This strengthens schedule/identity binding only; prelaunch-refusal precision, complete mandatory/fault resource reservation, and other §5 work remain open.

§3 per-source guard ordering follow-up (2026-12-05): guard replay now refuses the whole guard population if frame, GPU, or CPU-frequency source elapsed time moves backward within an attempt. Equal millisecond timestamps remain valid for sampled sources. Regressions cover a reordered sequence for each of the three producers; the guard-event suite passes 4/4, library Clippy, workspace format and `git diff --check` pass. Combined with the scheduler interval ordering check above, this prevents a source-reordered subset from standing in for matched guard exposure. Source clock qualification and the full §3 clock matrix remain open.

§4 fixture evidence idempotence follow-up (2026-12-05): destructive-fixture production now reopens an existing digest-named private record and requires byte-for-byte equality before treating it as idempotent. A substituted existing record refuses fixture production. The fixture suite passes 7/7, launch-binding provenance tests 2/2, library Clippy with warnings denied, workspace format, and targeted `git diff --check`. This closes the existing-record substitution path only; automatic scheduling and physical benign G6 obligations remain incomplete.

§4 G6 contradictory-history follow-up (2026-12-05): fault-matrix assembly no longer accepts the first passing record while ignoring another record for the same class that is failed, foreign-binary, wrong-mode, or otherwise invalid; the expected immutable probe file also fails closed if unreadable or class-substituted. Consistent passing records are selected by observation time. A regression with pass plus later-class failure is rejected. Focused assembly tests pass 3/3, library Clippy with warnings denied, workspace format, and targeted whitespace checks pass. This does not implement a frozen obligation schedule or aggregate the complete planned worker/focus history; the absent worker-denial probe and physical G6 cases remain open.

§4 worker-denial provenance follow-up (2026-12-05): `worker_denial_restores_without_write` now requires the same frozen child intent/schedule binding as launch-bound cases, and assembly reopens the exact launch marker before accepting it. A regression rejects an otherwise passing refusal with its `planned` binding removed. The full focused fault-matrix suite passes 19/19, library Clippy with warnings denied, workspace format, and targeted whitespace checks pass. The actual request/response refusal event and scoped denial probe are still absent; this change only rejects unbound evidence.

§4 worker-denial evidence follow-up (2026-12-05): the privileged worker now records allowlisted pre-token `ApplyPrepared` refusals with the exact typed request and error response, canonical payload hashes, target identity, boot and refusal code in its existing root-owned hash chain. Study archival retains a refusal-only worker export even when there is no controller transaction; fault replay carries those fields and requires matching payload hashes, typed response, refusal code, target, boot and a separate settled worker transaction before the class can pass. Focused results: refusal export tests 8/8, worker-provenance tests 9/9, and the fault-semantics test 1/1. This closes source capture and replay validation only. The campaign still has no dedicated automatic planned denial probe, and no real worker refusal was observed; G6 and physical acceptance remain open. Full exact-source validation has not been rerun after this increment.

§4 worker-denial response-path test follow-up (2026-12-05): a safe prepared CPU-affinity request now exercises the worker connection handler through a typed prewrite service refusal; a separate service-token test verifies the exact request/response payload hashes and target identity in the worker export. The shared closed refusal-code set is used by both producer and replay. Focused refusal-filtered tests pass 14/14; the two new handler/export tests pass individually; library Clippy with warnings denied, workspace formatting, `scripts/check-autotune-safety.sh` and `git diff --check` pass. This qualifies the test path only: no campaign-planned denial slot or real production refusal has been observed, so G6 remains open.

§4 worker-denial lifecycle binding follow-up (2026-12-05): replay now additionally requires a successful prepared/restored lifecycle for the same target process identity, action and boot to finish before the exact refusal event; it rejects a later apply to that target. Regressions cover missing prior restoration, foreign process identity and post-refusal apply. Focused fault-semantics test passes 1/1; workspace formatting and whitespace checks pass. This tightens record replay only; no automatic planned denial slot or physical G6 obligation is qualified.

§4 worker-denial scope correction (2026-12-05): the no-write check now keys an apply event to the exact refused request transaction, so an unrelated later action on the same target does not invalidate a valid denial record. The fault-semantics regression passes 1/1, including a separate fully settled later transaction; formatting and whitespace checks pass. This is replay semantics only; the worker-denial obligation remains unscheduled and physically unqualified.

§7 composed funnel refresh (2026-12-05): the current-source `one_campaign_with_every_stage_scores_its_cases_survives_an_interruption_and_verifies` fixture passes in 49.02 seconds. It composes and verifies the existing G4/G7 child evidence and confirms physical-dependent gates remain blocked; it still does not compose all applicable G0-G9 evidence, schedule G6 obligations, or qualify physical acceptance. This refresh is a partial fixture result, not exact-source validation.

§4 automatic worker-denial evidence subphase (2026-12-05): action-study sealing now scans the already archived, intact worker chain for an allowlisted prewrite refusal tied by PID/start ticks and event time to a completed campaign process. It binds the refusal to that exact child schedule slot and its durable launch marker, then writes the physical probe record only if exact request/response hashes, same-target prior restoration and settled history replay. Assembly recognizes the dedicated record name. No synthetic request is sent. The action-study restoration test, fault semantics test and full 19-test fault-matrix suite pass; library Clippy, formatting and whitespace checks pass. This is automatic capture of an observed refusal, not a generated denial attempt: when no qualifying refusal occurs the class stays missing, and G6 remains physically unqualified.

§6 exact integration-ledger projection follow-up (2026-12-05): the redacted capability matrix now validates the embedded integration ledger's `source_sha`, record date, dossier IDs, tool lists and closed dispositions against the checked-in source, and validates every projected descriptive field against that source after applying the caller's exact redaction context. Crosswalk explanatory text is also fixed to its generated template. A digest-consistent authority-text substitution and source-digest substitution are refused. The focused tamper test passes; all 62 final-bundle tests pass (1 ignored) serially. This closes the integration-ledger projection tamper path only; other nested projections, composed G0-G9, exact packaging and production integration remain open.

§6 feature-cell projection follow-up (2026-12-05): redacted capability-matrix replay now requires `feature_dispositions` to equal the generated six-source by ten-factor catalog, so a missing or duplicated but otherwise well-typed cell refuses. The enum regression now mutates one cell in the complete catalog. Focused omission/duplicate and closed-code tests pass; the final-bundle suite passes 62/62 (one ignored). This closes feature-disposition matrix completeness only; source-specific runtime proof, native-feature activation and physical G7 qualification remain open.

§6 crosswalk projection follow-up (2026-12-05): redacted crosswalk replay reconstructs the 34 static dossier rows from the checked-in integration ledger and the row's observed-source digests, reapplies the same local redaction, and requires exact row equality. A digest-consistent edit to `cyberpunk_role` now refuses even though it remains a string. The focused crosswalk test passes and the final-bundle suite passes 62/62 (one ignored). This validates the static dossier projection; it does not independently re-open physical campaign evidence from the redacted copy or qualify any observed dossier.

§6 advanced-case projection follow-up (2026-12-05): the typed capability projection now reconstructs each static advanced-case row from `advanced_cases::matrix`, including exact factor/capability/reason and source applicability. It checks the campaign's studied/not-studied build partition against its reported study builds and rejects duplicate study digests. Substituted explanation and omitted applicable-source regressions pass; final-bundle suite passes 63/63 (one ignored). Cross-file binding of each advanced-case study to independently verified child evidence and physical feature qualification remain open.

§6 advanced-case child binding follow-up (2026-12-05): redacted export creation and independent reopen now join each advanced-case study to exactly one `child_studies` summary with the same digest, feature stage and result, then to at most one detailed child report whose study identifier is exactly the digest's canonical 16-character prefix, with matching stage, result and Proton control build. Missing report detail is accepted only when the advanced-case build is null. Regressions reject mismatched result, digest, build and shortened prefix; an end-to-end redacted export with the child result changed and its checksum recomputed is refused on reopen. Final-bundle tests pass 65/65 with one real-campaign fixture ignored; library Clippy with warnings denied, workspace format and `git diff --check` pass. This closes the redacted-export cross-file join only; it does not independently reconstruct source campaign evidence, close the composed G0–G9 fixture, or qualify physical features. Full exact-source validation remains due after implementation freeze.

§1 recovery definition binding (2026-12-05): durable session records bind exact argv and ready paths plus each configured helper file device/inode and SHA-256 content digest, without retaining argv or executable bytes; the cached identity is checked again before startup, and hashing accepts only trusted regular files opened with `O_NOFOLLOW` and `O_NONBLOCK`. Recovery checks the digest before reconciling cleanup obligations; schema version 6 rejects older records, and changed definitions refuse recovery. The focused session-provider suite passes 33/33 with one delegated-cgroup test intentionally ignored, including same-path byte and inode replacement plus post-configuration mutation regressions; library Clippy with warnings denied, workspace formatting, `scripts/check-autotune-safety.sh` and `git diff --check` pass. This closes configuration-mismatch recovery only. Broader crash/foreign-state interruption cases and delegated-cgroup physical qualification remain open; full exact-source verification is still due after implementation freeze.

§1 cgroup restart-generation mismatch (2026-12-05): factored the identity check behind production recovery so it can be exercised against a disposable parent directory while production still supplies its actual owned cgroup parent. A recovery regression records the exact device/inode, replaces the same pathname, and proves recovery refuses while preserving the foreign marker. `load_cgroup::tests` passes 5/5 with the two delegated-kernel tests intentionally ignored; session-provider tests pass 33/33 with one delegated-cgroup test ignored; library Clippy, workspace formatting and `git diff --check` pass. This is synthetic directory-generation evidence, not kernel cgroup recovery qualification; broader interrupted-resource and foreign-state cases remain open.

§1 recovery schema-version regression (2026-12-05): a durable record with the prior definition-digest schema version is refused on reopen and preserved. The provider definition module contains 6 tests, all of which passed within the definition-filtered run (8 matching tests across the workspace module names); library Clippy, workspace formatting and `git diff --check` pass. This prevents a v5 helper-argument-only digest from being interpreted as the v6 executable-bound digest; it does not close broader recovery or delegated-kernel qualification.

§3 controller measurement-boundary follow-up (2026-12-05): `ActionGate` now records the two clock brackets crossing each scheduled measurement-window boundary while the action is held. Replay requires both complete ordered crossings between the apply and settlement brackets before using the treated interval; missing or reversed brackets yield no population. `action_epochs::tests` passes 7/7 and the controller-bracket capture test passes 1/1. This closes the controller boundary capture/replay path previously noted open; source-specific clock completeness, uncertainty limits, and physical measurement qualification remain governed by their existing gates.

§4 G6 obligation scheduling follow-up (2026-12-05): each admitted campaign now freezes the ten required fault classes, prerequisites, execution points, dispositions, and attempt/active/evidence/settlement reserves in the lease header and a separately verified child-ledger schedule file. Dedicated cancellation and focus slots remain outside scientific study attempts; their bounded settlement time is also deducted from the shared active envelope. A missing or invalid comparable long work unit gives those slots the typed `BlockedNoComparableLongWorkUnit` disposition; missing attempt authorization remains separately typed. Evidence reserve uses the bounded fault-record size. Focused fault-matrix tests pass 7/7, child-ledger tests 13/13, campaign-budget tests 6/6, lease inspection 16 passed/1 ignored, and assembly tests 4/4. This closes frozen schedule and budget accounting only: automatic execution/terminal disposition of the safe fixtures and physical benign obligations, plus their complete evidence binding, remain open. No live campaign, worker, or game was exercised.

§4 G6 evidence bound follow-up (2026-12-05): the raw evidence writer, campaign evidence copy, assembly reader and independent matrix verifier now share the same 2 MiB per-record bound, large enough for a bounded worker-history record plus its fault detail. A 300 KiB fixture record now passes write and independent reopen; the assembly suite passes 4/4 and whitespace checks pass. This validates consistent size handling only; it does not create worker-history or physical evidence.

§1 session recovery generation follow-up (2026-12-05): session recovery now exercises an exact cgroup-path inode replacement through the session record reader and refuses while preserving the replacement marker. The focused case passes; session-provider tests pass 27 with one delegated-kernel test ignored, readiness tests pass 8/8, and load-cgroup tests pass 5 with two delegated-kernel tests ignored. This is fixture evidence for replacement refusal, not production cgroup containment or interrupted owned-child recovery under delegation; that host qualification remains unavailable. No provider session was launched outside the unit fixtures.

§6 action-latency projection closure (2026-12-05): redacted paired runnable-latency results now validate each nested Off/On tail's exact keys and nullable percentile types, require at least the production three pairs, reject reused attempt slots, reconcile all reported outcome counts with the measured rows, reconstruct the optional paired P99 interval from the sealed tails, and require the aggregate decision to follow the production keep/revert/null rules. Focused `action_latency_projection_closes_nested_tails_and_reconciles_its_verdict` passes; library Clippy with warnings denied passes. Other nested projection families and the composed G0–G9 fixture remain open. Full exact-source verification remains due after implementation freeze.

§6 action-comparison join follow-up (2026-12-05): `action-transactions.json` now validates the full nested paired-latency projection and requires the outer status, pair count, and numeric verdict to match that nested result. The action bundle fixture now checks the exported file with the production projection validator and rejects a hash-independent nested-tail substitution. `a_long_action_studys_measured_runnable_latency_result_reaches_the_bundle` passes; the focused allowlist tests pass 7/7; workspace Clippy and formatting pass. This closes the action-comparison nested join only; other projection families, full composed fixture and exact-source packaging remain open.

§6 feature-effect verdict closure (2026-12-05): redacted feature-effect rows now accept only the five verdict codes emitted by the typed research report; arbitrary strings no longer pass as numeric outcomes. The focused allowlist regression covers a valid improvement and a substituted free-form outcome. The remaining feature and report projections still require field and cross-file review; full composed fixture and exact-source packaging remain open.

§6 process and telemetry projection closure (2026-12-05): redacted completed-process rows now reject duplicate slots and reversed time bounds; telemetry rows reject duplicate attempt IDs and require ordered, positive integer frame-time buckets within the producer's `u32` duration bound. Focused fixture coverage checks duplicate and reordered records. This closes those structural/replay consistency checks only; exact cross-file joins to the child receipts and the rest of §6 remain open.

§4 G6 composition follow-up (2026-12-05): the composed interrupted campaign now reopens its persisted `child-studies/fault-obligations.json`, compares the full ten-case schedule to the intent-derived plan, verifies all three destructive cases remain `FixtureOnly`, and checks that cancellation/focus cases with no comparable scene unit remain typed blocked. The expanded `one_campaign_with_every_stage_scores_its_cases_survives_an_interruption_and_verifies` passes in 49.40 seconds. This proves schedule persistence through the composed campaign only; automatic collection/execution of all eligible fixture obligations, the full G0–G9 fixture acceptance, and physical G6 remain open.

§6 typed-export continuation (2026-12-05): the action-latency projection now reconstructs reported P99 intervals from paired tails and reconciles outcome totals, decision and reused slots; action-transaction projection binds the full nested result to its outer verdict. Feature-effect projections use only the closed report verdict enum. Completed-process rows reject duplicate slots and reversed times; telemetry rows reject duplicate attempt IDs and unordered or invalid time buckets. Focused schema regressions pass; the full final-bundle suite passes 68 with 1 ignored; workspace Clippy, formatting and `git diff --check` pass. The last full `xtask ci` run predates these later source edits, so exact-source CI is still due after the remaining implementation.

Current integration-preparation snapshot: Stutter HEAD remains `97c1f7574a79bfcb7bdf5c01efe6b46ddbde55e4` with staged and unstaged work preserved (155 changed/untracked paths at this check). NixosConf remains clean at `integration/stutter-research-zen` HEAD `6b76c76dce247884436be37c3b5956bf77587e0e`, pinned to the prior Stutter commit and binary. The most recent `xtask release-check` stopped at `release packaging requires a clean committed tree`; no scoped local Stutter commit permission is established. The prior wayland-probe hash `d80cedf29b4d2abf8f91cb5649fe0e0a6898560ee2a8395134b449d13c14e7c8` was built before the latest projection and fixture edits and is not their binary hash or a production pin. User Stutter units are currently inactive/not loaded; the bounded controller process and Minecraft server remain present. A current resident-socket response is unavailable; the previous observed response was `UnsafeToResume`. No integration pin, service, generation, or physical state changed.

§6 child receipt join follow-up (2026-12-05): redacted child rows now require unique completed-attempt slots and bind every telemetry/process receipt to one of those slots; null attempt lists are accepted only when both receipt collections are null. The focused regression checks valid joins, unknown slots, duplicated attempts, and null semantics. Focused final-bundle suite and exact-source validation are being refreshed; this closes the child receipt cross-field join only.

§8 CI concurrency regression (2026-12-05): `xtask ci` exposed an intermittent process-domain attribution test failure: concurrent same-user test processes with unreadable `/proc/PID/environ` correctly fail closed, but contaminated the test's real `/proc` ownership fixture. The test now exposes only its six spawned fixture PIDs through a private proc view with the real process records, leaving production fail-closed behavior unchanged. The targeted cleanup test passes; exact `xtask ci` must be rerun to validate the correction.

§8 exact-source validation refresh (2026-12-05): after the typed export child-receipt join and private-/proc process test fixture fixes, `cargo test -p stutter --lib` passes 4,861, `cargo test -p xtask` passes 620 plus its integration test, workspace formatting and Clippy pass, and the prescribed `xtask ci` reports `ci: PASS` including the 4,861/35-ignored library suite, runner/campaign checks, safety suite and smoke stages. The first CI attempt had one intermittent process-fixture contamination failure; the isolated proc-view regression fix passed exact CI. `scripts/check-autotune-safety.sh` passes. Ordinary `xtask release-check` builds release then refuses packaging because the source is dirty and not an exact committed tree. The `wayland-probe` release build succeeds; its local store path is `/nix/store/8jpd3fpmhgxqyh1p8sa1633n5bprdd9y-stutter`, SHA-256 `d10e6ac36b11b90cf1ba2c535e9448e50aca47d365b5334f2d25b940ad607862`. This artifact is source-state evidence only, not a production pin or qualified package.

§8 NixosConf integration preparation (2026-12-05): the clean `integration/stutter-research-zen` checkout remains at its existing baseline and was not edited. `./scripts/validate fast` passes, including flake evaluation of `nixosConfigurations.desktop` and `checks.x86_64-linux.stutter-research-config`. It still pins Stutter `97c1f7574a79bfcb7bdf5c01efe6b46ddbde55e4` and binary SHA-256 `b5b1bfbb2748b6329593ac537ae04893094355d37793b6461e0d646dda1a9559`. The new artifact cannot be paired with an exact committed source revision while this broad Stutter worktree remains dirty; release packaging and production pin update remain blocked by source provenance/commit authorization. No dry activation, switch, reboot, commit, push or public repository operation occurred.

Audit 27 §7 composed-fixture progress (2026-12-05, commits 8170e1e3–d4106b08): the composed campaign test now derives G0's hardware status, G2's protected-state status (baseline, seal, replay) and G1's control-socket facts from the real producers over simulated hosts/saves, and feeds `gate_verdict::gates` the verified children's own runtime-qualification, resident, telemetry and holdout-replication summaries. G2, G4 and G7 accept from simulated evidence; none of it is physical evidence. Still blocking the full G0–G9 fixture acceptance, read from the gate output: G0 host baseline (`HostNotInspected`), G1 lease (`LeaseNotInspected`), G3 resident observation and direct-frame evidence (the fixture's children seal no `resident-observation.json` or telemetry receipts; `driver_attempts_long_qualified_tests` shows the sealing path), G5 pressure-control receipt, G6 fault-matrix receipt, G8 deployment receipt, and G9 (follows G5). Physical acceptance remains 0/10, the resident halt `UnsafeToResume`, and nothing is pushed; the NixosConf pin is unchanged.

Audit 27 §7 composed-fixture progress, second increment (2026-12-05, commits 6ad4fb47–44334e89): G8 (a healthy two-unit receipt bound to the verifying build's campaign source, through `deployment_attested`), G0 (`host_baseline::compare` over an unmoved simulated host) and G1 (a real lease for the campaign's own intent walked to a terminal phase and inspected read-only) now come from the real producers, so G0, G1, G2, G4, G7 and G8 accept from simulated evidence in `one_campaign_with_every_stage_scores_its_cases_survives_an_interruption_and_verifies`. Still blocked, read from the gate output: G3 (every child reports `ResidentObservationNotCollected`: the fixture feeder `baseline_campaign_oracle_tests::feed` drives resident windows only for diagnosis children, and `driver_attempts_resident::seal_resident_observation` seals nothing unless every completed attempt has a window with its pid/start ticks, cgroup, CPU samples and renderer binding that `resident_observation::verify` accepts; the direct-frame telemetry receipts are likewise absent), G5 (no pressure-control evidence), G6 (no fault-matrix receipt) and G9 (follows G5). All simulated; physical acceptance remains 0/10, the halt `UnsafeToResume`, nothing pushed, NixosConf pin unchanged.

Audit 27 §7 G3 diagnosis (2026-12-05): feeding the resident observer neutral readings for every non-diagnosis, non-control child in the composed campaign gives those children resident windows, but `resident_observation::verify` then refuses 15 of them with `ResidentObservationOutsideTheAttempt`: the fixture's native completions are hard-coded to unix seconds (1, 2) in `baseline_campaign_tests.rs`, while the observer's windows follow the route fake clock (starting at 12, 167, 12 493, …), and the long-unit and no-process-identity attempts do not name the observed pid at all (`SEAL nomatch`, `windows=0`). G3 therefore needs the fixture's attempt timeline and process identities made one coherent clock across every stage, not just extra feeding; that change was not made, so the experiment was reverted and nothing in the source changed. G5, G6 and G9 are as recorded above.

Audit 27 §7 composed-fixture progress, third increment (2026-12-05): G5 now comes from the real `pressure_control::status` over the composed campaign's own qualified pressure-control child (`verified.qualified_controls`), and G9, which follows G5, accepts with it. In `one_campaign_with_every_stage_scores_its_cases_survives_an_interruption_and_verifies` G0, G1, G2, G4, G5, G7, G8 and G9 accept from simulated evidence. Still blocked: G3 (resident observation; the fixture's attempt timeline and process identities are not one coherent clock, see the G3 diagnosis above) and G6 (no fault-matrix receipt). All simulated; no physical acceptance (0/10), halt `UnsafeToResume`, nothing pushed, NixosConf pin unchanged.

Audit 27 §7 G6 in the composed fixture (2026-12-05): the composed campaign test now produces the three destructive classes' fixture receipts through `fault_fixtures::produce` and runs the real `assemble_from_campaign` over the campaign. With no physical probe made, assembly writes its note (the destructive classes kept, only the benign physical classes missing) and no matrix, and `fault_matrix::gate_status` stays `NoFaultMatrixReceipt`: G6 remains unattested by design, since a fixture is never a physical PASS (PLAN §7). G3 remains blocked on the fixture's incoherent attempt clock. No physical acceptance (0/10), halt `UnsafeToResume`, nothing pushed.

Audit 27 §7 G3 second experiment (2026-12-05): giving the composed campaign's native attempts a wide authorized-window span (so the observer's route-clock windows fall inside them) makes the resident windows fit but then fails the independent budget replay (`BudgetActiveSecondsUnderstated`), because the same attempt times are what `attempts_charge` bills as active seconds. A coherent G3 fixture therefore needs the observer's windows and the attempts' recorded times derived from one simulated timeline whose attempt durations are the real ones (hundreds of seconds, not the whole campaign), with each stage's process identity named to the observer; narrowing either side alone fails one of the two independent checks. Reverted; no source change. G3 stays blocked; nothing pushed; physical acceptance remains 0/10.

Audit 27 §7 G3 third experiment (2026-12-05): stamping the composed campaign's native attempts on the campaign's own shared clock (launch time to completion plus five seconds) removes `ResidentObservationOutsideTheAttempt`, but G3 still cannot seal, and a second independent check now fails. Remaining layers, each observed: (1) the independent budget replay reports `BudgetActiveSecondsUnderstated` for a child, because the attempt time now exceeds what the driver's per-attempt charge covers; (2) `resident_observation::verify` returns `ResidentObservationIncomplete` for 16 children: the observer reads `/proc/<pid>/cgroup` of the fixture's invented pids, which is empty (the observer has a `host_root` test hook for this), the renderer is not bound without a telemetry receipt or a native renderer authentication, and owners are identified only when CPU samples are seen with no unattributed intervals; (3) one long-unit child names pid 4242 to no window and the first set of diagnosis children has no windows at all (`windows=0`). A coherent G3 fixture is therefore a staged rework of the shared fixture host (clock, cgroup root, renderer binding, process identities), not a patch; it was reverted and the source is unchanged. G3 stays blocked; physical acceptance remains 0/10; nothing pushed.

Audit 27 §7 G3 fourth increment (2026-12-05): the composed fixture's stand-in game now stamps its native attempts on the campaign's own shared clock (`baseline_campaign_coherent_tests.rs`), a test-only seam in `resident_cgroup.rs` names the cgroup a fixture game stands in, every attempt is watched for the verifier's minimum readings of each source, and the pressure control's session also feeds GPU samples. Of the 17 measuring children, 16 now seal a resident observation that the real `resident_observation::verify` accepts (previously none); the composed test asserts exactly that, with the Long-profile action study the one exception. Its windows are the acting stand-in controller's to write: letting the observer arm it makes the stand-in and the observer interfere and the campaign stops with `InterruptedReportPersistenceFailed`, so G3 remains unaccepted. This is the last G3 layer; closing it means reconciling the action stand-in's own window writing with the observer. Fixture only; physical acceptance remains 0/10; nothing pushed.

Audit 27 §7 G3 closed in the composed fixture (2026-12-05): the action study's stand-in controller now also seals, beside its planner observation, the raw windows (fixture cgroup, 600 samples of each source, one named render device) and the resident observation derived from them with the production collector (`baseline_campaign_action_resident_tests.rs`); the real `resident_observation::verify` and `matches_windows` accept it. Every measuring child now seals its resident observation, `ChildrenVerification::resident_summary` is `Ok`, and G3 accepts together with G0, G1, G2, G4, G5, G7, G8 and G9 in `one_campaign_with_every_stage_scores_its_cases_survives_an_interruption_and_verifies`. G6 alone stays unattested by design: its benign classes stand on physical probes and a fixture is never a physical PASS (PLAN §7). All evidence is simulated; physical acceptance remains 0/10, the halt `UnsafeToResume`, nothing pushed, the NixosConf pin unchanged. `xtask ci` passes on this tree.

Audit 27 §5 prelaunch accounting and §6 classification review (2026-12-05): `campaign_budget::attempts_charge` now separates a proved prelaunch refusal from every other try without guessing failure codes. A try costs no active seconds only when its timing file is cleanly absent and its attempt directory shows no launch request marker, no prepared/sent/outcome launch record phase and no dispatcher claim; an unreadable timing file, an inconsistent record, a launch marker or a vanished directory is still charged the whole frozen attempt window, so spend is never understated (`a_proved_prelaunch_refusal_is_not_charged_but_every_ambiguous_try_is`). The §6 per-source feature classification was reviewed against the source: `feature_proof::verify` already classifies EM's shipped replacement by content (a native file of the same name, a tool with no copy, an Off attempt mapping the tool's copy and a replacement receipt presented for GE, CachyOS or Valve are each a distinct typed refusal, tested in `feature_proof_tests.rs`), and `features::feature_dispositions` reports the unavailable, not-observable and not-functionally-proven cells. GE's obtained upgrade hash, a demonstrated CachyOS game-specific path and native frame-generation domains need real artifacts and witnesses that do not exist offline, so they stay typed `…Unattested` refusals rather than guessed paths. Nothing pushed; physical acceptance remains 0/10; halt `UnsafeToResume`.

Audit 27 §5 reservation replay review (2026-12-05): the independent replay (`campaign_budget::replay`) already holds the cumulative active seconds, evidence bytes (sealed evidence, sidecars and campaign files measured on disk) and attempts against the scientific limits, which are the operator's 8 h / 20 GiB / attempt limits less the frozen G6 fault-obligation reserve (`ObligationPlanV1::scientific_*`), and counts the shared two-retry interruption total from the journals. Admission reserves the mandatory remainder and the terminal work for optional studies (`would_consume_the_mandatory_reserve`, `would_consume_the_evidence_reserve`, `TERMINAL_RESERVE_SECONDS`). A replay that also subtracted the terminal or mandatory reserve would be an invariant the plan does not state and a legitimate mandatory study may violate (mandatory work runs up to the limit), so none was added. Nothing pushed; physical acceptance remains 0/10; halt `UnsafeToResume`.

Audit 27 §3, §4 and Proton-inventory review (2026-12-05): (§3) the bracketed monotonic/boottime/realtime origin, suspend and foreign-capture rejection, shared gate-boundary mapping, reversed/duplicate/restarted source refusal and the whole-second boundary check are implemented and tested (`metrics/source_clock.rs`, `action_epochs_tests.rs`); the unchanged ≤2 ms external-frame gate and the ~0.5 s historical MangoHud alignment can only be changed by real frame-source evidence (PLAN D10: its failure leaves native and scheduler evidence valid), so no calibration was written offline. (§4) `fault_matrix::attested` requires physical cases for the benign classes by design; the destructive classes are assembled from fixtures and the composed fixture runs the real `assemble_from_campaign`, so scheduling of benign probes beyond the existing action-study probes (wrong target, bystander, ticket replay, worker denial) and the dedicated cancellation/focus slots needs a real worker-denial slot, desktop interruption or game and is not scheduled while the GPU halt stands. (NixosConf) `packages/proton/lab.nix` already records every tool's realized `steamcompattool` store path in the `proton-lab` manifest and `proton-lab inventory` prints it; checking the population (Valve, GE, CachyOS, EM builds) needs the Proton packages built, which was not done and no NixosConf commit was made. Nothing pushed; physical acceptance remains 0/10; halt `UnsafeToResume`.

Audit 27 Proton inventory and §4 verification (2026-12-05): the NixosConf `integration/stutter-research-zen` manifest (`nix eval .#packages.x86_64-linux.proton-lab.manifest`, read-only, nothing built or fetched) realizes exactly the plan's population, each store path present: CachyOS 11.0-20261015 SLR x86_64 (`fq2sb89x…`) and x86_64-v3 (`am1ass4h…`), GE-Proton 11-12 (`3mdx7xqk…`), Proton-EM 11.0-1-beta1-34-g57d3b63a (`98g8z2lf…`), each a `steamcompattool` path and not a home compatibilitytools.d entry. The EM original archive (`ww928scg…`, 334,084,700 bytes) is GC-rooted in `ProtonExperiments/gcroots` and its sha512 equals the pinned `904e42a4…` in `sources.nix` (artifact expiry 2026-12-27 recorded); it was not re-downloaded. Valve Stable/Experimental and the Steam client are not in this manifest and are attested by the Stutter-side freeze, not here. The §4 fault and probe suites (`fault_`, `probe`, `worker_denial`, `cancellation`: 201 passed, 0 failed) pass at this tree. No NixosConf change was needed or made; nothing pushed; physical acceptance remains 0/10; halt `UnsafeToResume`.

## Audit 28 (2026-12-05)

Closed in code, each with tests and a commit on `feat/system-wide-autotune` (nothing pushed):

- §1 session lifecycle: `retire` is separate from `stop`; the cgroup settles through persisted phases `Active → Requested → Emptied → removed → cleared`, removal only from `Emptied`, record-owned groups are never removed by `Drop`; the long work unit admission reserves the single `SETTLE_WINDOW_SECONDS`; per-transition ACK due times are verified against a common clock offset (`MAX_STEP_LATENESS_MS`).
- §2 G6: the fault matrix and every benign case are bound to the campaign that produced them (`CampaignBinding`, `AttemptRef`, schema 2), closing the cross-campaign leak; each fault record is joined to the journal outcome of its exact try; each obligation leaves a terminal outcome record at the campaign root.
- §3: a phase population (action epochs and guard intervals) admits an interval only when its scheduler span (earliest wakeup, latest switch-in) is also inside the phase at the least favorable clock bracket (`SourceClockMap::span_inside`).
- §4: `feature_proof::source_blocker` refuses, before any attempt, a source that could never prove a replacement backend (GE dynamic upgrade, CachyOS game-specific replacement); treatment source selection and `verify` share it, so those FSR4 studies spend no attempts.
- §5: `final_bundle_semantics` refuses hash-consistent semantic tampering: exactly one verdict for each of G0–G9, accepted versus blockers, verdict/disposition consistent with gates and facts, unique planned studies and child rows that each name exactly one. Checked before writing and on replay.

Not done, and why: §1 autonomous session preparation/restore needs a real scene provider (none installed); §3 guard-source clock mapping for the frame source and the fault-slot cost reconciliation in `campaign_budget::replay` are not implemented; §4 dedicated G6 slots/deferral only has the frozen-plan reservation; §6 the composed fixture still injects its resident summary and does not run `oracle_cases::evaluate_campaign` with two causal positives; §8 physical acceptance stays 0/10, blocked by the GPU halt `UnsafeToResume` and the missing provider. The halt was not acknowledged.

Verification on this tree: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p xtask`, `cargo test -p stutter --lib`, `xtask ci`, `xtask release-check` and `scripts/check-autotune-safety.sh` pass.

Audit 28 continuation (2026-12-05):

- §3 fault-slot reconciliation: dedicated fault slots cannot run in this build, so `campaign_budget::replay` has no fault tries to reconcile; its scientific limits are already the operator's limits less the frozen reservation, and `a_reservation_is_held_back_from_the_limits_and_is_never_counted_as_spend` pins that a reservation is never spend and never added on top of the limits. No replay change was needed.
- §3 guard-source clock mapping (frame/GPU/CPU-frequency): not implemented, with a demonstrated reason. The resident observer receives these from the monitor's own events (`MonitorEvent::Frame`, `GpuSample`, `CpuFreqSample`), whose records carry only `elapsed_ms`; no per-source clock bracket relates them to the scheduler origin, so an authenticated same-origin relationship cannot be established from sealed data. Establishing one needs a monitor/recorder schema change, which is outside this plan's scope. The MangoHud path (`FrameClock::align`) already keeps a measured offset with bound, resets on epoch change, restart and source replacement, and withdraws attestation on revision; it feeds the controller window only, not the research guard events.
- §6: G3 in the composed fixture is now derived through `oracle_cases::resident_gate`, the same function the production report path calls, instead of an injected `resident_summary()`. The fixture's block-I/O case has a competing writer on the game's device (test hooks `io_worker`, `game_shares_device`) with block-I/O evidence, so the oracle gate sees two distinct causal positives (runnable delay, device-qualified I/O pressure) plus the clean and GPU controls, and only the host's own ruling out of the separated control is left out. The quiet variant refuses block-I/O with `DiagnosisNoIoContrast`. All evidence is simulated; physical acceptance stays 0/10 and the GPU halt `UnsafeToResume` stands.

Audit 28 §3 correction (2026-12-06): the earlier statement that no guard source can be related to the scheduler clock without a monitor schema change was wrong for CPU frequency. `CpuFreqRecord.timestamp_ns` is the kernel's own stamp (`bpf_ktime_get_ns`, the monotonic clock the scheduler spans are on), whereas its `elapsed_ms` is the userspace handling time. `guards_over` now places a CPU-frequency event by that stamp through the scheduler clock mapping and its measured bracket (`SourceClockMap::monotonic_inside`), so a late read can no longer move it into another phase; an event with no kernel stamp has no source time and voids the signal; kernel stamps stepping backwards void the population. Still on the existing source-clock placement, with the reason: GPU samples are userspace-sampled and carry no kernel stamp (their `elapsed_ms` is the sampler's own read time), and the frame source carries only the game's own clock, related to the monitor through `FrameClock::align`'s measured bounded offset (reset on epoch change, restart and replacement) which feeds the controller window and not the research guard events; relating either to the scheduler origin would need a per-record clock bracket the recorder does not emit today.

## Audit 29 (2026-12-06)

§2 budget (2026-12-06): `campaign_budget::attempts_charge` no longer returns zero for a try with missing `AttemptTiming`; this supersedes the Audit 27 prelaunch-zero rule. A try without a readable, valid timing is charged the whole frozen attempt window plus one second, whether or not any launch can be shown. A valid timing is charged what it measured, and a timing that belongs to another try or runs backwards is the integrity refusal `AttemptTimingContradictsItsTry` (replay reports `BudgetReplayFailed`). Covered by `a_try_without_a_valid_timing_is_charged_in_full_and_never_zero` (missing, corrupt, timed refusal, foreign slot, backwards, vanished directory) plus the existing retry/understated-spend fixtures; 145 budget and driver-attempt tests pass. Nothing pushed; physical commissioning (§3) remains blocked by the unacknowledged GPU incident and the unsettled `launching` campaign ownership fence.

§2 successive-campaign retirement (2026-12-06): no approved runbook or code path moved a settled terminal campaign out of the single controller location, so `stutter research retire` (`ResearchRequest::Retire`, `research/campaign_retire.rs`, `runtime/research_control_retire.rs`) is the one explicit way. It works only from the controller's own terminal state with nothing owed: no active campaign, no pending finalization recheck, a Completed campaign only after its finalization verified, no unresolved launch, mutable action or recovery, and a quiescent driver. It then re-inspects the lease independently (intact chain, valid transitions, header and fault obligations, terminal, no live owner), takes the directory's exclusive lock, re-checks the same chain under the lock, requires a tree of plain files owned by the user, and atomically renames (`RENAME_NOREPLACE`, never overwriting) the directory to the sibling `research-campaign.retired-<intent digest>`, syncs, and only then makes a fresh empty private directory and resets the in-memory submission state. Nothing is copied, rewritten or deleted, so evidence, lease and history stay re-openable (checked after the move). The verdict is preserved and a partial or blocked outcome retires without becoming a pass; `verify_completed_receipt` is untouched. A retired intent is refused (`IntentAlreadyRetired`); re-admission needs a distinct, separately authorized intent. A crash between the keep and the recreation is finished at the next start by creating only the missing private directory, and only when a retired sibling proves it. Tests: `campaign_retire` 4/4 (completed, blocked and aborted retirement, unsettled/owned/tampered refusal, link and existing-archive refusal, interrupted-crash completion) and coordinator `retire_tests` 2/2 (active, no-campaign, pending finalization, held action slot, storage fence, restart, same-intent refusal, distinct-intent admission). It is not applicable to the real stuck Nov 15 campaign: that lease is in `launching`, not settled, so retirement refuses it and the `UnsafeToResume` fence stays.

§4 G6 replay (2026-12-06): the final verifier now repeats the original join rather than trusting copied evidence. `fault_matrix::gate_status` takes the campaign's frozen parent intent (the one production call site, `research_control_report`, already had it) and, after the structural and attestation checks, `campaign_join_verified` reads back every physical, passing, launch-bound case's raw record and requires (a) the exact `AttemptRef` the receipt claims to equal the one `fault_assembly::attempt_ref` derives from that campaign's own plan and the child study's private intent, and (b) `launch_binding_in` (private intent, immutable schedule, durable launch request and the journal's own outcome for that exact try) to hold; any miss is `FaultEvidenceNotFromTheCampaign`. `artifacts_verified` keeps its structural meaning and fixtures keep a structure-only seam (`gate_status_structure`, test builds only). `record_obligation_outcomes` no longer treats `AlreadyExists` as success: it reads the first record back and requires exact byte agreement (`ObligationOutcomesConflictWithTheFirstSettlement`), the same pattern as `write_identical`, so a restarted assembly for another binary or evidence set is refused instead of silently standing on the first. Campaign-only matrix selection and the destructive fixtures are unchanged. Tests (`fault_join_tests.rs`): a genuine cancelled attempt joins; rehashed records with another slot, try, launch request or tool identity, a claimed attempt that is not the proven one, a missing claim and a record presented as another fault class are each refused; a prior campaign's intent, a missing launch-request source and a missing child study are refused; and conflicting restarts leave the first settlement byte-identical. The campaign oracle and assembly tests were updated for the stricter replay. No new evidence format.

§4 CP-LONG recovery (2026-12-06): `session_provider::attach_record` no longer calls the recovered group's `settle()` as one unrecorded step. It runs the same durable sequence a live teardown uses (`begin_settle` → Requested written, `kill_until_empty` → Emptied written, `remove`), and every intermediate write is the complete original `Left` (active/escaped identities, ready paths, stuck paths, leftover groups, planned flag, binding, process definition) with only the cgroup phase advanced, so a crash or failed write between steps never drops an obligation. A write that fails stops before the next step; a missing group is accepted only through the existing exact durable-Emptied proof (`LoadCgroup::recover_at`), never arbitrary absence or a replaced generation. After removal the session installs its record and persists what is still owed (or clears the record when nothing is), and a failure to do so keeps admission blocked. Tests (`session_provider_durable_recovery_tests.rs`, 3): failure with no kill control leaves Requested plus all original obligations, a still-populated group is never recorded Emptied, Emptied is written before removal is attempted and a refused removal removes nothing and keeps everything, repeat recovery completes from the durable Emptied proof while unrelated obligations stay owed, and an unwritable record stops recovery before the kill control is touched. The ignored real-containment tests were not run: they need an authorized caller-owned delegated scope and fixtures are not kernel proof. Not started: G6 execution subphases, GPU/frame guard clocks, session feasibility.

Audit 29 disposition of the remaining §4 items (2026-12-06): **GPU/frame guard clocks** — re-checked and not changed. The research guard events already place CPU-frequency events by their kernel stamp and GPU/frame events through the scheduler clock mapping. `FrameClock`'s measured offset, epoch reset and uncertainty feed the controller's rolling window only, and `resident_observer::observe_frame_at` receives no alignment, epoch or bound; carrying them into `GuardEvent::Frame` and rejecting stale epochs or uncertainty crossing a boundary needs a compatible envelope extension plus a producer wired to a real frame source, and the ≤2 ms qualification of that source can only come from physical evidence (PLAN D10: its failure leaves native and scheduler evidence valid). No offline calibration or fabricated bracket was added. **G6 execution subphases** (dedicated non-scientific obligation slots in `funnel_driver`/`child_runner`) and **session feasibility** (deterministic preparation/restoration of a frozen scene/route, `BlockedNoComparableLongWorkUnit` when unavailable) were not implemented in this pass: the first is a new bounded subphase machine whose acceptance is a real game launch and settlement, and the second has no installed scene provider; both stay open queue items and neither is claimed. Nothing pushed; physical acceptance remains 0/10 behind the GPU incident and the stuck `launching` campaign.

Audit 29 G6 prerequisite-split finding (2026-12-06): the plan asks that `launch_cancellation_bounded` stop requiring a comparable long work unit (a genuine bounded native launch would suffice) while the focus slot keeps its session capability. That changes `ObligationPlanV1::for_intent`, whose result is frozen into every lease header (`fault_obligations`) and bound into `CampaignBinding.obligation_plan_sha256`; `lease_inspect` and the final G6 join both compare against the freshly derived plan. The preserved Nov 15 campaign (intent without long authorization, `max_attempts` 2, schema 1) would derive a different plan and its evidence would stop re-verifying, so the split cannot be made by editing the derivation in place. It needs a plan schema discriminator (a new `ObligationPlanV1.schema` selected by an explicit intent field) so old and new campaigns each verify under the plan they froze, plus an intent schema change that Audit 29 does not authorize. Left unimplemented on that ground, with the preserved campaign's re-openability taking precedence. Session feasibility's unavailable path (`BlockedNoComparableLongWorkUnit`) and repeated-attempt fixtures already exist and are tested; real deterministic preparation needs a real scene provider and saves, which are not installed.

## Audit 30 (2026-12-06)

§1 historical settlement (`afaec8fe`, `2000602c`): a schema-1 lease left `launching` by an earlier boot is settled, never resumed, by `research/historical.rs` (`settle`): the raw hash chain is verified from its own bytes (unknown version or corrupt chain refuses), the records are validated against the original boot, the present host is asked for fresh witnesses (unit state, process tree, worker tokens, restoration; the old boot's identities are never trusted), and `recovery_plan::decide` runs with `same_boot: true` only after the boot is proven different. The result is a sealed `HistoricalSettlementV1` receipt beside the study; the lease is not rewritten. The resident controller retries every 300 s. It has not been exercised on the real Nov 15 campaign: that needs deployment and no running game.

§2 retirement (`dc36c8c7`): retirement records a durable transaction first (`campaign_retire_txn.rs`: prepared, completed, abandoned), asks fresh worker-token and per-attempt witnesses, treats an archive lookup that cannot be answered as an error rather than absent (`is_retired` is tri-state and `submit` refuses an unknown one), finishes an interrupted retirement from its record, and propagates an unverified transaction at `ResearchCoordinator::new` as `BlockedRetirementUnverified`.

§3 (`fbfd5e31`, `6b271fa4`, `cf0fa3ae`): the original-evidence join reads child studies at `<study-root>/<parent-digest[..16]>/studies/<child16>`. `ResearchIntentV1.obligation_plan` selects the obligation plan: absent is `ObligationPlanV1` exactly as before (digests unchanged), `Some(2)` reserves the native launch-cancellation slot (one attempt, `max_attempt_seconds` plus the cancellation bound, no scene or long window) and leaves the focus slot on its long-session requirements; any other value refuses. `launch_binding_in` accepts the exact try for `unresolved_launch_retains_ownership` either still unsealed or since settled and sealed. Not implemented: execution of the dedicated slots as bounded subphases and their `campaign_budget::replay` accounting.

§4 CP-LONG (`8ecbdd16`, `e15c23d8`): a removed load cgroup keeps its exact Emptied generation in the session record (`Left.removed`) while any other teardown obligation is outstanding; a restart accepts only that generation, gone from its own parent. Not implemented: guard-event clock provenance for GPU and frame sources.

§3 dedicated-slot subphase (2026-12-06, `01dfed35`): `fault_matrix::dedicated_slots` consumes a version 2 plan's `DedicatedLongSlot` reservations. After every scientific study is decided, `FunnelDriver` runs each reserved slot once through a `SlotBackend` (`settle_pending`) and writes exactly one never-replaced terminal record per slot (`dedicated-slots/<case>.json`: executed, blocked or failed, with the real spend); a restart reruns nothing, a slot that spends beyond its reservation is recorded as failed with what it really spent, and unresolved ownership writes no record and keeps the campaign. The production backend is `UnavailableBackend`: every dedicated case is truthfully `blocked` (`BlockedNoDedicatedSlotBackend`) and nothing is launched; the fixture backend of the tests proves orchestration only and is never a physical pass. `child_verify` replays the records against the reservations (`DedicatedSlotExceeded`, `DedicatedSlotRecordForeign`), and `record_obligation_outcomes` reports each slot's own recorded outcome instead of `dedicated_slot_not_executed`. The original plan (no `obligation_plan`) has no dedicated slots and is unchanged. Still not implemented: a physical backend (real launch, bounded cancellation, settlement), which needs an eligible commissioning, and guard-event clock provenance.

§4 guard-event source origin (2026-12-06): `GuardEvent::Frame` and `GuardEvent::Gpu` carry an optional `SourceOrigin` (`guard_origin.rs`: boot, clock, epoch, generation, uncertainty bound, acquisition-not-delivery flag, loss count). `guards_over` now returns no facts when any source's origins are unknown-clock, delivered rather than acquired, lossy, uncertain beyond 2 ms, partly absent, or change boot, clock, epoch or generation within the attempt. Events with no origin at all are the legacy descriptive evidence and keep their existing placement; the live producers (`resident_observer`) still attach none, because no frame or GPU source here measures a bracket against the scheduler clock yet. This is validated only by synthetic rejection tests, not by an actual calibration; no source is claimed qualified.

## Audit 31 (2026-12-06)

§1 historical settlement evidence (`ae5c621c`, `91c1bd34`): the settlement now reads each launch ticket and its claim marker read-only (`launch_ticket::verify_claims_readonly`, never the mutating `retire_tickets`); a marker must equal the ticket's sha256 or the literal `revoked-v1`, and both frozen ticket ids must be present. The forged `same_boot: true` is gone: `recovery_plan::decide_historical` makes an explicit historical decision (unsafe on a claim without a launch request, non-zero worker tokens or unproven restoration). The receipt is `historical-settlement-v2.json` with the claims and the attempt's file population; verification re-derives and compares every field. A repeated identical historical failure backs off (300 s doubling to a 6 h ceiling) and is reported persistent after five. Every other started try is reconciled (`2dd66bd7`): each dispatch directory other than the adopted one must be a journal-sealed try whose context is its own, listed in the receipt as `reconciled`; a stray or unsealed try refuses. Historical restoration now reads the worker's own export history for the original boot (`worker_provenance::boot_settled`, via `session_host::build_historical_witnesses`): every transaction that boot caused must end `restored` or `voided` with the export chain intact, in addition to zero outstanding tokens; an unreadable or lossy export keeps the fence. It is unit-tested on synthetic exports only, not against a real worker. Not done: a typed (non-string) transient/persistent split; records that contradict themselves (an unknown version, a stray or foreign try, a forged claim marker or ticket set) are now persistent from the first look, every other failure is retried on the backoff.

§2 retirement (`dcc37b29`, `12e7f0ca`): an `Abandoned` retirement record has an explicit retry transition (`Abandoned` to `Prepared`), accepted only for the same directory, destination, event count and binding digest (the sealed receipt's sha256 for a historical retirement); anything else is `RetirementRecordNotRetryable`. A missing study directory no longer means "nothing to settle" when the lease records that a launch began (`LeaseInspection::ever_launched`). The historical binding digest now also covers the study root's device and inode (`campaign_retire::retire_historical`). A historical retirement record also stores the retired chain's head, and finishing an interrupted retirement verifies the archive is still exactly that chain generation (`archive_head_sha256`). `set_study_dir` now re-verifies every historical retirement record against the receipt beside the study (`campaign_retire::verify_historical_bindings`), and a mismatch keeps admission blocked as `BlockedRetirementUnverified`; `finish_interrupted` itself still checks only the chain head because the study root is not known when the coordinator is built.

§3 two roots (`53409001`, `690e72ad`): `fault_matrix::{gate_status,campaign_join_verified}` take `Roots { receipt, original }`; the report passes the judged (live or indexed) receipt root and the configured study root, and the planned child studies are read only from the latter. Test: an indexed receipt root joins against the original root and neither stands in for the other. A test now drives the production index path (`evidence_index::record` then `judged` then `read_latest`) live and indexed and joins each against the original root, and shows the indexed root cannot stand in for it; the Report/Verify wrappers themselves are not driven end to end.

§3 next plan version (this commit): `ResearchIntentV1.obligation_plan = Some(3)` freezes plan schema 3: version 2's native cancellation slot plus the focus slot, with every reservation checked together (`fault_plan_v2::fit_cumulative`: attempts, active plus settlement seconds and evidence summed with checked arithmetic, leaving the science at least two attempts, some active time and its own evidence). When they do not fit together the later slot (focus) is deferred, then the earlier; nothing is trimmed. Versions absent and 2 are unchanged (digests and serialization), 4 and above refuse. Tests are plan-level only; it has not been admitted by any real campaign and the lease, child ledger and budget consumers were exercised only through the existing suites.

Not started in Audit 31: §3 (two-root join now done, see above), next-version planning, resident dedicated-slot ticks and a physical dedicated-slot backend; §4 live origin wiring. `dedicated_slots::replay` now also rejects a terminal record whose outcome contradicts its claim (blocked with spend or without a code, executed without a digest or with a failure code, failed with evidence, unknown outcome) and any file in `dedicated-slots/` that is no reserved slot's record. §4 was looked at and deliberately not wired: the research observer receives `MonitorEvent::Frame` and GPU samples from the monitor path, which carries no acquisition bracket, while `poll_frame_source` feeds only the controller window; stamping `acquired: true` on them would be an unmeasured claim, and attaching an origin to only one source would void the placement of every attempt. No physical qualification or deployment was done; commissioning remains blocked by the unacknowledged GPU incident, a running game and no deployment authorization.

§4 live-origin finding (Audit 31, tried and reverted): making events without an origin descriptive-only, with the observer attaching a sound `SourceOrigin` per event, broke the qualified-campaign fixtures for a reason beyond fixtures: the origin (boot, clock, epoch, generation, bound, flags) is repeated on every Frame and GPU event, which roughly doubles the encoded evidence (a latency fixture went from under 1 MiB to 2.19 MiB against the 1 MiB campaign budget; a streamed 20-minute window no longer fit its chunk). The origin therefore has to be recorded once per source per attempt (an epoch/generation record the events reference), not per event, before legacy events can be made unable to qualify phase guard facts. Nothing of this experiment is committed.

## Audit 32 (2026-12-06)

§1 activation diagnosis (read-only): the running generation `16asingwg…-nixos-system-desktop` (activated 2026-12-05 18:37) and the candidate `vxbszai9…` differ in their closure only in `stutter`, `proton` and `proton-lab`. The extra `polkit.service` restart and `dbus-broker.service` reload are not caused by the Stutter pin. The polkit unit and ExecStart are unchanged; only its `X-Restart-Triggers` file changed, and it names `system-path` (`ig54g9mm…` → `d87hjvk8…`). The D-Bus `session.conf`/`system.conf` differ only in that store path, and the D-Bus and polkit trees inside both `system-path`s are identical. `system-path` changes because `proton-lab` (a `modules/gaming` system package) was rebuilt by the host's own refactors `da851d9` and `f62bcb2` (2026-12-06, a packaged `-P -m lab` entry point). Those commits are already on `/etc/nixos` HEAD `1817e4f`, and evaluating that HEAD without the Stutter re-pin gives the identical `system-path` `d87hjvk8…`. Every activation of the current host configuration therefore restarts polkit and reloads D-Bus. The dispatcher stays under `/etc/stutter/research-dispatcher`, not the Steam package set. No narrower closure exists without reverting the host's foundation changes or suppressing triggers, both of which the plan forbids. This is a sealed authority blocker: activation needs a decision that accepts the host's own polkit/D-Bus change (or activates the host foundation separately first), and remains blocked anyway by the unacknowledged GPU incident and a running game.

Actual historical population (read-only): the Nov 15 lease (schema 1, events 1–4, `launching`) belongs to study campaign `6f719803c6d06e35`. Its journal holds only `0000.started` (no seal), and `dispatch/0000` holds the context, both dispatcher records, both tickets with claim markers, and the prepared, sent, requested and outcome launch records. `evidence/` is empty, there are no child studies and no earlier tries. The intent has `actions: []` (observation-only).

§2 historical settlement: the started tries are reconciled with the dispatch root in both directions (`historical_tries::started_population`). A started try with no records refuses (no prelaunch proof exists), and so does a stray one. Every earlier sealed try is proved on its own records (context, every ticket and claim read-only, the launch record of the original boot, its unit name) and on present witnesses (its launch request can no longer start anything, its study domain is clear). Its evidence is kept in the receipt. The worker obligation is `worker_provenance::historical_history`: an intact export that covers the campaign (genesis, or a first retained record older than the intent), with every transaction of the original boot exactly prepared→applied→restored or prepared→voided, or an observation-only intent. A missing export is `WorkerHistoryUnavailable` (unknown), never "nothing happened". The proof actually used is kept in the receipt (`WorkerHistoryProof`), and `boot_settled` is removed. The receipt is now `historical-settlement-v3.json`, binding:
- the journal population (every file digest);
- the adopted try;
- every earlier try's evidence;
- the worker proof.

`verify_receipt` reopens the journal to re-derive the adopted try, and compares the sealed tries, the exact dispatch directory set, the empty evidence directory and every try's claims and files. A v2 receipt is left as written and never read as proof.

The persistent/transient split is typed: `historical::Contradiction`, assigned at the source (and to non-I/O decode failures of the original records). `HistoricalPending { persistent }` carries it, and a contradiction is fenced with no further look. Transient failures share one finite allowance of 8 looks per controller process (300 s doubling to 6 h), which a changing failure cannot reset; past it the fence is persistent. Tested on synthetic fixtures, including an earlier sealed try. Not exercised on the real campaign: that needs the deployed build and a host with no game running.

§3 retirement: `retirement_witnesses` derives the attempts from the same `started_population`, per study (flat and each child), with the journal reopened for recovery. Every ticket and claim is verified read-only, in addition to `gather().settled_for_completion()`. An empty population counts only when a journal says so; with no journal, the lease must prove no launch began. New retirement records are schema 2. A historical record must carry both its binding and archive head; a weaker one is refused (`HistoricalRetirementRecordIncomplete`), never read as a lesser proof. `verify_archive` requires the recorded head. `set_study_dir` also refuses when historical records exist but no study root is configured. A failed check sets a sticky `retirement_blocked` that admission reads and that no recovery or settlement transition clears. Test: after a historical retirement, a restart without its study root or without its receipt admits nothing; with both it does.

§6 checkpoint (`2db546f0`): `ci`, `release-check`, `check-autotune-safety.sh`, xtask tests and the full lib suite pass. The release executable sha256 is `7b6d60586083266785c4049fe776015a11c87e213c05fd70db1d03df7ee7e81a`. The NixosConf integration worktree is re-pinned locally (`git+file`, flake.lock, `binarySha256` together) and not pushed, so the pin is not portable until a push is authorized.

§4 dedicated slots (orchestration): `SlotBackend` is now `blocked`/`poll`/`settle_interrupted`. Before a slot's backend is first polled, a never-replaced `<case>.started.json` (`SlotStartedV1`: intent, plan digest, boot, time) is written. Each controller tick advances a running slot once (`Settled::Pending` → `Step::Waiting`), and the tick is never held. A started slot that this process did not start is never rerun: without a backend that can settle it, ownership stays unresolved (`DedicatedSlotInterrupted`); a settled interruption is a failure charged its whole reservation. A slot that started and then reports blocked is a failure charged its reservation, not a free block. Replay rejects:
- an executed or failed record with no started record (`DedicatedSlotStartUnbound`);
- a blocked slot that has one;
- a started slot with no terminal record (`DedicatedSlotUnsettled`);
- a foreign started record.

Still not implemented: a physical backend (a real native launch through `StudyExecutor` with launch fence, fault and independent settlement). It needs an eligible commissioning, and production keeps `UnavailableBackend`, so every dedicated case is truthfully blocked. Spend is still each backend's own account, bounded by its reservation; a slot's actual timing is not yet joined from its own journal.

§5 compact source origin: `guard_events::{encode_events,decode_events}` is now the single codec for guard events, used by:
- the study record (`record`/`events_of`);
- sealed chunks (`load_window` no longer bypasses it);
- live batches (`stream_batch`);
- `pressure_binding`;
- `diagnosis_campaign`.

An event's origin is written as `src` (a stable id: the first 16 hex characters of the sha256 of its `SourceDescriptor`), plus `src_lost` when the source dropped events. The descriptor (boot, clock, epoch, generation, calibration bound, acquired) is stated once in the document's `sources` table, so a batch and a chunk name the same source by the same id. Decoding refuses a dangling reference, a descriptor that does not answer to its id, an unused descriptor, and a loss count without a source. The earlier format (no table) decodes unchanged. Measured with 20 minutes at 144 frames per second: at most 30 bytes per event over the origin-less encoding, against roughly twice the size inline.

Not done, deliberately: the live producers still attach no origin, and origin-less events still place guard facts. Making them descriptive-only now would void every physical attempt's guard facts, because no frame or GPU source in the monitor→observer path measures an acquisition bracket yet. That needs `ClockBracket`/`MonitorClockAnchor` carried with each monitor batch into `resident_observer`, which is the next §5 step. No calibration is claimed.

NixosConf integration `42b00d3` (local `git+file` pin of `2db546f0`, executable `7b6d6058…`): `./scripts/validate fast` and `affected` pass (receipt `affected.json`).

§5 frame producer wiring: managed-source frames now carry a measured origin into the research record.
- The runtime takes the monitor clock (`MonitorClockAnchor`) from the newest valid `SchedulerTiming` in each interval batch (`adopt_monitor_clock`). No clock is assumed when none is stated.
- A `frame_generation` counter marks every placement change: a new monitor clock, a monitor restart (which also drops the anchor), a new managed source, a frame-epoch change, and an alignment invalidation.
- `frame_source::frame_origin` states each aligned frame as `Monotonic` on the monitor's boot. Its bound is the `FrameClock` alignment uncertainty plus 1 ms quantization, rounded up, and only the first frame of a poll carries the unplaced-row count. There is no origin, and no research frame, without a stated monitor clock or with an alignment that is not yet bounded. A bound past `MAX_UNCERTAINTY_NS` is still stated, and the guards refuse to place it.
- `ResidentObserver::observe_sourced_frame` keeps those frames with their origin. While a managed source runs, the monitor's origin-less frames stay out of the research record, so one attempt never mixes the two.

Tests are in `runtime/tests/frame_attestation.rs`. Not done: GPU samples (no acquisition bracket in their path yet) and source-less frames are still origin-less, and they still place guard facts as before. No calibration is claimed.

§5 GPU collection bracket: the GPU sampler now records the whole monotonic interval of its reads.
- `HwmonReader::sample_bracketed` takes an `AcquisitionRange::around` the sysfs reads. A reader with a background NVIDIA worker states no range, because its cached values were not read inside the interval.
- `MonitorEvent::GpuSample` carries the range (in memory only; the recorder's artifact is unchanged).
- The runtime states a GPU origin only on the stated monitor clock. `AcquisitionRange::placement_bound_ns` requires both ends on the anchor's boot and continuous clock (a suspend inside the read voids it) and a forward range. Its bound covers the whole read, the anchor origin's own bracket and the stamp's millisecond truncation.
- GPU origins use `clock_generation`, which only a new monitor clock or a monitor restart changes. A new frame source does not unsettle them.

Each source states its bound by calibration class (`guard_origin::stated_bound`): frames round up to 0.25 ms, GPU to the next power of two in nanoseconds. A steady source is therefore a handful of descriptors in the attempt table, never one per event, and the stated bound is never below the measurement.

Tolerances are now per source. Frames keep the 2 ms direct-frame rule. A GPU origin is held to the existing phase-boundary allowance (`MAX_GPU_UNCERTAINTY_NS`, 1 s), as the plan permits. Mixing origin-bearing and origin-less samples from one source in an attempt still makes that source unplaceable.


§5 origin contract: in new records, a frame or GPU event without an origin is descriptive only.
- Every study-record entry is written with `origin_contract: 2`.
- Under the contract, `guard_events::placeable` leaves origin-less frame and GPU events out of placement. They stay in the record as description. This applies on both the live latency-pair path and the sealed-record verification (`events_of` → `record_matches_events`).
- A phase with nothing placeable has no guard facts, so the required frame and thermal guards fail closed, never pass.
- An entry without the marker was written before the contract. It keeps its legacy placement, so historical attribution replays unchanged and is not upgraded. An entry with any other contract value is refused.
- What this means in operation: frames from the monitor-only path and samples from NVIDIA-worker GPU readers no longer place guard facts for new attempts. Only managed-source frames (a configured `frame_capture_root`) and bracketed sysfs GPU reads do.

Compact references: an event now names its descriptor by its index among the document's stable ids in sorted order (`"src":0`), about 8 bytes, where the 16-character id cost about 25. The stable id stays the table key, identical across batches and chunks. Decoding refuses a reference that is not an index into the table, a forged or unused descriptor, and a stray loss count.

The admitted-rate fixtures (latency, long-qualified, streaming, baseline hook/oracle/pressure, stress) now carry descriptor-bearing origins (`origin::fixture_origin`; no physical calibration claimed from it). The 20-minute admitted-rate window streams, seals and replays within the unchanged 1 MiB evidence budget; no limit was raised.

Operational consequence, checked against the host: neither `/etc/stutter/autotune-bounded-p2949.toml` nor the NixosConf integration worktree `42b00d3` sets `frame_capture_root`. Under the origin contract, a new attempt on this host therefore places no frame guard facts. Its action latency windows fail closed until a managed frame source is configured, which is a host configuration decision this queue does not make. Observation-only screens (M3) are unaffected, since they take no actions.

§4 dedicated-slot backend over the campaign's own host. `FunnelDriver` now runs the reserved slots through `DriverStudyAttempts` (`driver_attempts_slot.rs`), which implements `SlotBackend` with the same host, clock, launch fence and claim settlement verifier as the scientific studies. `UnavailableBackend` remains for orchestration tests only.
- `launch_cancellation_bounded` gets its own child intent under `dedicated-slots/<case>.launch/`: the campaign's first authorized arm, launched once supervised and non-measuring (the initialization schedule), with no action, factor, native value or owned pressure, bounded by the slot's reservation and bound to the case.
- It ticks the ordinary journalled `Driver` through `tick_with_launch_fence`, one bounded tick per controller tick. It asks the driver to cancel on the first tick after `AttemptHost::game_process` attests the native game, and at the latest when the reservation's active time runs out.
- It keeps ticking until the driver seals the cancellation with its own settlement. It then writes `report.json` and `cancellation.json` (attested pid and start ticks, asked and settled times, the `CANCEL_BOUND_SECONDS` bound, report digest).
- Results:
  - `Executed` when settled within the bound;
  - `Failed` as `CancellationExceededBound`, `NativeGameNotAttested`, `CancellationNotExercised` or `HealthHaltDuringCancellation`;
  - `OwnershipUnresolved` when the driver's settlement is unproven or the launch is unresolved;
  - `Failed` as `DedicatedSlotRefused` when nothing was launched, for example when the slot's directory already exists, so it is never run again.
- Blocked before anything starts:
  - `focus_interruption_cancels_and_restores` (`BlockedNoIsolatedLongSessionProvider`);
  - a still-owned scientific study (`BlockedScientificStudyStillOwned`);
  - a recorded health halt (`BlockedHealthHalt`);
  - no authorized arm (`BlockedNoNativeArm`).
  Each code has its unblock condition registered.

Tests use the fixture host and prove the orchestration only, never a physical pass. A physical run needs an eligible commissioning, which the unacknowledged GPU incident currently prevents.

§5 CP-LONG scene provider, read-only investigation (2026-12-07). `scene_witness::installed/provider` are still `None`. The plan asks for an actual safe, independent provider and forbids simulated scene or containment expansion, so the host was checked for one:
- The stock Cyberpunk 2077 installation (build 26161058) writes no scene, quest or loading log. `bin/x64/Cyberpunk2077.exe-*.txt` are 31-byte crash-registration stubs.
- No script-extension framework is installed (no `red4ext`, no `r6/scripts`, no `bin/x64/plugins`). Installing one would edit the game's files and change its integrity identity, which this queue may not do.
- Screen capture of the seat, or reading the game's memory, would not be an independent, safe witness under the plan's constraints.

There is therefore no provider to implement. `BlockedNoComparableLongWorkUnit` is preserved and the focus-interruption slot stays `BlockedNoIsolatedLongSessionProvider`. The question returns only with a provider the game itself exposes after native commissioning. Saves and private Steam data were not read.

§4 dedicated slots end to end, checked against their consumers (2026-12-07). The backend existed, but five consumers did not yet treat a slot's launch as owned, accounted and verified. Each gap was found in the production composition, not in a component test:
- Replay rejected a real executed slot: `unexpected_entries` did not allow the `<case>.launch` tree the backend writes. Replay also trusted the record's own `Spent`. `dedicated_slots_proof::launch_problem` now joins every terminal record to the slot's own tree. The tree's `intent.json` must equal the slot intent re-derived from the parent (`slot_intent`, now shared by backend and verifier). The record may not claim fewer bytes than the tree holds, or fewer seconds than its journal and dispatch `AttemptTiming` charge (`campaign_budget::launch_charge`, the same accounting as a study). An executed claim needs the `cancellation.json` its digest names, bound to `report.json`, the case, the intent, the `CANCEL_BOUND_SECONDS` bound and the durable started time, plus the driver's own passing `fault-probe-launch-cancellation.json`. An executed record with only a digest (`DedicatedSlotEvidenceMissing`), an understated spend, a foreign intent, an unbound record or an unknown file is refused.
- The backend held the slot driver, and with it the journal lock, after the slot finished, and it reported zero bytes for a failed slot. A finished slot now releases its driver, and its spend is read from its own tree. An unreadable tree is charged the whole reservation.
- The slot tree was counted against the scientific evidence cap as well as its reservation. `campaign_budget` now skips `dedicated-slots`, and `dedicated_slots::replay` charges the whole slots directory against the slots' reserved bytes, once.
- Recovery and retirement did not see a slot's try. After a crash mid-slot, `recover_launched` settled only the flat and child journals, then blocked the campaign and restored profiles. `research_recovery_slots::recover_slots` now settles each launched slot tree exactly as a child (journal reopened for recovery, the adopted try retired only through the independent witnesses, never relaunched), before anything is restored. It then seals the slot `failed`/`DedicatedSlotInterrupted`, charged its whole reserved time (`seal_recovered`). `verify_no_attempts` refuses a slot that journalled a launch under a lease that recorded none. Retirement's `started_tries` now includes every slot launch tree in the population it re-proves.
- Cancel, shutdown and pause ignored a running slot. `runner.abort` settled only a scientific study, and executor quiescence ignored the slot, so a campaign could be paused or cancelled while a slot's launched game was owned. `FunnelDriver::stop_slots` now settles a running slot through its own driver (`abort_slot`: `tick_cancelled_to_settlement`, never a bare host abort or a new launch). It writes the slot's record (`DedicatedSlotCancelled`, its measured spend), and the closed slot phase blocks every unstarted slot as `Cancelled`, before the studies are aborted. An unproven stop keeps the ownership. `is_quiescent` is false while a slot runs.
- G6 assembly never saw slot evidence. Probes were collected only from `studies/*`, `attempt_ref` accepted only planned studies, and the final verifier resolved an attempt only to `studies/<prefix>`. Assembly now also reads the slot launch trees. `attempt_ref` accepts a slot tree only when its intent equals the slot's derivation, which is stronger than the field checks a study gets. `launch_binding_in` accepts the slot's directory name under `dedicated-slots`, and `campaign_join_verified` resolves a claim naming the slot's derived study to that tree. A claim naming another study is refused.

Tests (fixture host and synthetic records; no physical pass is claimed):
- the funnel's own composition runs the cancellation slot and replay joins its tree, with tampered bytes, time, cancellation record, intent and an extra file each refused;
- a slot cancelled mid-run is settled, recorded and starts nothing more, while an unproven stop keeps the ownership;
- a slot interrupted by a crash is refused by recovery with an unsettled process tree, settled with every witness agreeing, never relaunched, then accounted by replay and counted by retirement;
- an executed slot's probe is accepted by assembly (obligation `executed` with its evidence digest) and by the final join, and a foreign claim is refused.

Still physical: a real native cancellation needs an eligible commissioning, which the unacknowledged GPU incident prevents.

§4 unresolved-launch binding to the journal boundary. The driver's `unresolved_launch_retains_ownership` record now states `journal_sealed_before`: how many tries were sealed while the refused try was the open, owned one. `launch_binding_in` reopens the journal for recovery and accepts the record only in one of two cases:
- the same try is still the active one at that same boundary;
- its later independent settlement is the single seal added since, and nothing else was sealed in between.

A moved or missing boundary, a different active try, or a try never sealed is refused. `fault_semantics` requires the field. Previously any later seal of that slot was accepted.

§6 checkpoint (`8424fbda`): `ci`, `release-check` and the full lib suite (4966) pass on the clean tree. `ci` first failed on two new advisories against `serde_json` 1.0.149 (RUSTSEC-2026-0649 and RUSTSEC-2026-0650). The fix is a lockfile-only update to 1.0.157; no advisory is ignored. The `wayland-probe` release executable was built from a worktree at the exact revision (`stutter 0.2.0 (git 8424fbda…)`); its sha256 is `c6bb0773f1d97a8a731f9580ee7e897d4ac5b5a1db54844cfdebabe305b931e5`. NixosConf integration `d3c79aa` pins it locally (`git+file`, flake.lock and `binarySha256` together; not portable until a push is authorized). `./scripts/validate fast` and `affected` pass. Fresh dry activation: only the two Stutter units stop and start, plus the host's own inherited polkit restart and dbus-broker reload (§1). `current-system` is unchanged and generation 135 remains the rollback.

## Audit 34 (2026-12-07)

§1 narrow deployment. Generation 135 is `/etc/nixos` `a303da1` (`feat/stutter-cyberpunk-research`), which evaluates exactly to the running system. A narrow candidate branch on it (`narrow/gen135-stutter-8424fbda`, local) changes only the Stutter pin, its `binarySha256` and the Stutter module wiring already on the integration branch. Its system path is otherwise identical to generation 135, and dry activation restarts only the two Stutter units: no polkit or dbus change. It is prepared, not activated: activation needs a human GPU-incident acknowledgement and an explicit authorization.

§2 historical receipts. `historical_receipt::verify_receipt` now re-derives the receipt's own claims from the original records, not only its file populations:
- the unit name and invocation id, the claim status and launch request;
- a valid settled boot;
- the decision, through the same `decide_historical` the settlement used, over the witness answers the receipt keeps (`present`);
- the worker basis (an intent with actions needs the raw worker proof, and `intent_excludes_mutation` carries no transactions).

A receipt whose populations match but whose decision, claim, unit, worker basis or kept answers do not is refused, so retirement refuses it. Retirement's population now comes from `dedicated_slots::population`, and a lease with no launched try must also prove it never launched.

§3 dedicated slots, connected to production:
- (A) dispatcher discovery: `dispatch_select::armed_dedicated` finds a slot's dispatch under `dedicated-slots/<case>.launch/` only for the campaign's own intent.
- (B) controller fence: the slot's poll runs under the controller's real launch fence and clock. A fence refusal before anything is owned records `DedicatedSlotRefused` with its measured spend. After ownership it is `OwnershipUnresolved`.
- (C) terminal paths: a health halt mid-slot stops the slot through its own driver before the funnel halts. A terminal result is held until its record is durably written.
- (D) recovery: `dedicated_slots::population` reconciles terminal, started and launch-tree records per slot. A launch tree with no started record, or any other contradiction, is `UnsafeToResume`. A started slot with only an empty pre-launch tree is sealed `DedicatedSlotInterruptedBeforeLaunch` and needs no settlement. A slot started in another boot is never treated as this process's own.
- (E) replay joins an executed slot's fault probe to the driver's own account: exactly one try, sealed `Cancelled`, the same slot, context and launch request, the attested pid and start ticks, the settle time and the report's digest.
- (F) the unresolved-launch boundary is preserved.

§4 clock residuals:
- P1.5: a Frame or GPU origin now carries `anchor_key`, the first 64 bits of the SHA-256 of the monitor anchor it was mapped onto (boot and whole origin bracket). `guards_over_with_gate_boundaries` refuses any origin that does not name the scheduler timings' own anchor: another boot, a restarted monitor on the same boot, or an unbound descriptor. Each source's widest stated bound widens phase containment (`timestamp_inside_within`). The key is 8 bytes because an inline bracket grew `GuardEvent` from 240 to 280 bytes and broke the unchanged 64 MiB budget of the 20-minute window; no limit was raised. Fixtures that place frames bind to their own timing's anchor (`fixture_origin_on`). An unbound legacy descriptor keeps its former encoding and id.
- P1.6: `poll_frame_source` reads the monitor clock's current time from `CLOCK_MONOTONIC` against the anchor's own origin bracket (`MonitorClockAnchor::elapsed_now`), adding the capture and origin bracket widths to the frame bound. It no longer uses the reception instant of the newest interval. An anchor that cannot be read now (another boot, a suspend) places nothing. The reception estimate remains only for the controller when no anchor exists, and no research origin is stated for it.
- `frame_capture_root`: there is no study-owned producer to configure. The only writer of capture directories is `stutter game-run --mangohud`, a user-chosen Steam launch option. Research launches go through the Steam compatibility-tool dispatcher, which execs the real entry point under the frozen arm environment and composes no frame capture. Wiring MangoHud into the dispatcher would be a new producer and a change of the frozen launch environment, and setting a path alone is not a producer. The action-frame blocker therefore stands: action latency windows fail closed for want of placeable frame guards (as above). Native observation-only comparisons need no frames and are independent of it.

§3 P1.4 enforcement during execution. The slot's reserved bytes are enforced while it runs, as its reserved time already was. On every tick before the cancellation, `tick_slot` measures the launch tree. A tree larger than the reservation, or one that cannot be measured, is cancelled at once through the slot's own driver. Such a slot is never sealed as an executed cancellation: it is recorded `Failed`/`DedicatedSlotReservationExceeded` with the bytes it actually measured. A slot whose tree outgrows the reservation after its cancellation is recorded the same way. Replay's detection of understated or excess spend remains the independent check.

§5 deployment finding and fix (2026-12-07). After the authorized switch to generation 136, the controller's own historical settlement of the 15 November campaign stayed pending ("a claimed launch has no settlement proof"), because the user-manager witness could not authenticate. On this host `user@1000.service`'s systemd holds `CAP_WAKE_ALARM`. Stutter already treats that capability as benign (`USER_MANAGER_BENIGN_CAPS`), but the kernel hides the exe link of a process holding a capability its reader lacks. The unprivileged controller therefore got `EACCES` on `/proc/<pid>/exe`, and `verify_manager_executable` (deliberately strict since `1773563f`) refused the manager on every look.

The fix keeps the exe check wherever it is readable. Only on `PermissionDenied`, `attest_by_system_manager` asks PID 1 instead, over the system bus:
- the owner of `org.freedesktop.systemd1` must be process 1;
- `user@UID.service`'s `MainPID` must be the inspected pid;
- its single `ExecStart` must run exactly the trusted systemd executable with exactly one `--user`.

The answer is bracketed by the existing before/after same-process observation, so a reused pid cannot pass. The cmdline, cgroup and capability checks are unchanged, and the controller gains no privilege. Decision tests cover a foreign owner, a wrong or absent main pid, a foreign executable, a missing or repeated `--user` and several commands. An ignored live test (`the_live_user_manager_is_attested_on_this_host`) passes on this host as the unprivileged user.

## Audit 35 (2026-12-08)

§1 historical retirement (authorized). Generation 137 settled the 15 November campaign (`HistoricalSettled`). The try the journal adopted on reopening, 0000, was adopted for settlement only and never resumed: no try was resumed or relaunched. The user then authorized retirement, which completed with `kept_as` `research-campaign.retired-6f719803…`, a completed retirement transaction whose archive head equals the original chain head, a byte-identical archived chain, an empty active directory and unchanged study evidence. An ignored live test (`the_live_historical_receipt_verifies_against_its_original_records`, from `STUTTER_LIVE_LEASE`/`STUTTER_LIVE_STUDY`) re-verifies the sealed receipt against its original records. The deployment evidence for generations 135-137 is kept privately beside the study.

§2 PID 1 fallback hardening. The fallback (now `user_manager_system.rs`) accepts only the fixed system bus: a root-owned socket in a root-owned directory nobody else may write, whose kernel-recorded peer is a system account that is not the caller. Bus identity queries must be answered by the bus itself, and `GetUnit` and every property only by the exact unique owner of `org.freedesktop.systemd1`. Every reply must have its exact shape, and the owner and `MainPID` are asked again at the end; a change is a refusal. The whole fallback must finish within 1.5 s and is never extended. The documented assurance is weaker than exe observation: `MainPID`/`ExecStart` are PID 1's attribution and configuration, and the caller's before/after same-process bracket remains the guard against reuse. Fake-bus tests cover a foreign sender on each answer, malformed replies, a changed owner or main pid, and the peer rule. An ignored live test measured the whole fallback at under 1 ms on this host.

Deployment finding: the host-facts refresh never resumed after retirement. The session aborts its 30-second host-facts refresh once a campaign no longer needs it (`host_refresh_complete`). Retirement clears that state, but nothing respawned the refresh. After the retirement the live controller therefore kept the constructor's `BlockedHostIdentity` status and could not admit a new intent until restarted. The read-only inventory shows the host's real first blocker would be different (the Steam client reports `logged_in: false`). The refresh is now a respawnable task (`spawn_host_context_refresh`): when management work returns a coordinator that needs facts and no refresh runs, it starts again. The historical retirement test asserts that the need returns.

§6 dedicated-slot residuals:
- 6.2 population: recovery and retirement now hold the same tree relationship replay enforces. An executed record needs its complete launch tree. A partial tree is kept only by a slot sealed `DedicatedSlotInterruptedBeforeLaunch` (`PRELAUNCH_CODE`). A failure with no tree failed before it. Any other combination is `UnsafeToResume`. Prelaunch rests on durable ordering: `begin_slot` fsyncs the slots directory after creating the launch tree, and the tree after its three directories, before the intent that could arm anything is written. A started slot with no tree therefore provably never wrote its intent.
- 6.3 boot binding: a started record is the campaign's own only if it names the boot the campaign was admitted in (`intent.boot_id`), not merely a valid boot. This applies in population, replay, settlement and recovery records. `settle_pending` never starts a slot outside that boot (`DedicatedSlotBootForeign`). Cross-boot settlement still reads the same record and never asks that its own boot match.
- 6.4 settlement storage: the launch tree is measured on every tick, the settlement's included. Exceeding the reservation is sticky, and the settlement still runs to its end (restoration is never cut short), recorded `DedicatedSlotReservationExceeded` with what it really spent. The active phase cancels once the tree leaves less free than the settlement's own bounded writes (`SETTLEMENT_RESERVE_BYTES`: the report and cancellation records at 64 KiB each, plus four 16 KiB journal records). The final accounting already caught a settlement-phase exceedance; what is new is the per-tick measurement and the reserved headroom.

§7.3 clock domain: `origins_bound` places only `Monotonic` origins, because the anchor relates the monitor's `CLOCK_MONOTONIC` and the descriptor carries no measured conversion from another clock. `Boottime` and `Unknown` stamps are refused even on the right anchor (negative tests). The only production producers (`frame_source.rs`) state `Monotonic`.

§8 managed frame source: the typed blocker stands. `stutter game-run --mangohud` is a wrapper process around Steam's `%command%` that sets `MANGOHUD=1` and `MANGOHUD_CONFIG`, tied to its own capture lifecycle. The research path launches through the compatibility-tool dispatcher, which execs the real entry point under the frozen arm environment. Composing the two would either add a second launcher in the research path or inject an undeclared Vulkan layer into every arm's frozen environment; neither is safe. Observation for review: `MANGOHUD*` is not among the dispatcher's controlled prefixes, so a user launch option could carry it into an arm undeclared. That is left unchanged here; a change would need its own authorization because it could refuse the user's existing launches.

## Audit 36 (2026-12-08)

§7.1/7.2 Steam sign-in (found on this host): `BlockedSteamLogin` was a false blocker. The webhelper's `-steamid=` is fixed when it starts. This host's client restores its saved session about two seconds later: the connection log shows the logon response `'OK'` and `[Logged On]` at 02:14:10, against a webhelper started at 02:14:08 with `-steamid=0`. The hint therefore never becomes nonzero, before or after a client restart.

`proton/steam_login.rs` now reads the client's own current connection-log session. That session must begin with the running client's exact version, no earlier than the running client process (from `btime` and its start ticks). The log is owner-checked, bounded and unchanged while read. The session yields one of four states:
- `Authenticated{account}`: exactly one accepted account, and logged on;
- `Unauthenticated`: a refused logon, or a settled logged-off state;
- `Starting`: no settled state within 120 s of the process start;
- `Unknown`: unbindable, another version, two accounts, a missing account, or logged on without a response.

Only `Authenticated` admits. `logged_in` is the webhelper hint or an authenticated session. Host facts name `BlockedSteamLogin`, `BlockedSteamStarting` or `BlockedSteamLoginUnknown`. Entitlement uses the hint's account, or else the session's account; the rest of the entitlement check is unchanged. An earlier client's session, even one left logged on, never signs in the running one. Live test (`the_live_client_sign_in_is_observed`): `logged_in=true state=Ready`. No Steam restart, credential entry or private auth file was touched.

§7.3 Valve update state:
- Valve tools now report `UpdateStateUnknown` distinctly from `Updating`.
- The completion predicate wrongly treated `TargetBuildID` equal to the installed `buildid` as a pending update. This host's Proton 11.0 (app 4628710: `StateFlags 4`, downloads and staging complete, target 26870980 = buildid 26870980) was reported "updating" for that reason. Only a different nonzero target is now pending.
- Proton Experimental (app 1493710: `StateFlags 6`, target 27190708) genuinely is updating and stays `Updating`. No manifest was edited and no update was triggered.

§8.1/8.2 Research instrumentation:
- The dispatcher's controlled environment now covers `MANGOHUD*`, `VKBASALT*`, `ENABLE_VKBASALT`, `VK_INSTANCE_LAYERS` and `VK_LOADER_LAYERS_ENABLE`. An arm whose launch environment carries any of them, without the study declaring it, is refused before exec (`undeclared_instrumentation_refuses_the_arm`). Steam's own overlay and fossilize layer switches (`ENABLE_VK_LAYER_VALVE_*`) stay allowed.
- Witness: the loaded-runtime summary records `instrumentation_loaded` when a mapped object's file name begins `libmangohud` or `libvkbasalt`. The Steam host fails the attempt as `Integrity`/`UndeclaredInstrumentation` after the runtime identity check. The field is omitted when false, so existing records parse unchanged.
- The user's Steam launch options and MangoHud configuration were not read or edited.

§8.3 Managed capture composition: feasible without a second launcher. The design reuses `create_capture_dir`, `mangohud_config` and the `LaunchRecord` capture fields as a declared arm factor with a study-owned capture directory. It still needs two things: a frozen-intent instrumentation field, which is a schema change outside this audit's scope, and authentication of the capture producer. The typed blocker therefore stays.

§5.2 One absolute deadline: `DbusClient` carries an optional overall deadline (`connect_stream_until`, `from_stream_until`). Every connect, handshake and call is bounded by the sooner of its own timeout and that deadline. The PID 1 fallback opens its system bus client with `started + SYSTEM_MANAGER_BOUND`. `a_stalled_bus_ends_the_fallback_at_its_deadline`: a peer that stalls 3 s on `GetUnit` ends the exchange with `TimedOut` in under 1 s, against a 300 ms deadline. Live fallback: 806 µs.

§5.3 Trust convention: `system_bus_peer_trusted` documents the "system account (UID < 1000), not the caller" rule as a NixOS host trust convention, not a kernel guarantee.

§6.2 Refresh generations: the host refresh (`session_host_refresh.rs`) numbers each refresh task. The session drops any observation whose generation is not current, so a stopped or superseded task cannot publish. A successful retirement invalidates the coordinator's host facts. Until a fresh inventory arrives, status and submissions report `BlockedHostRefreshPending`; only fresh facts make the controller ready again (`a_settled_partial_campaign_retires_once_and_a_distinct_intent_is_then_admitted`).

§6.3 Admission status: the idle status reply carries `admission` with `blocker`, `last_attempt_unix`, `last_success_unix` and `refresh_active`. Each blocker transition is logged once at warn level.

§9.2 Settlement reserve: the population of writes is not statically bounded. The number of journal settlement records is estimated, and the tree is measured after each driver tick, so the crossing tick may already have written more. `SETTLEMENT_RESERVE_BYTES` (192 KiB: report and cancellation record at 64 KiB each, and four 16 KiB journal records) is therefore documented as conservative preventive headroom, not an upper bound. Restoration never depends on it: a settlement always runs to its end, and any exceedance is measured and recorded as `DedicatedSlotReservationExceeded` (unchanged, `a_settlement_that_outgrows_the_reservation_still_settles_and_is_recorded_exceeded`).

§9.3 Storage trigger in isolation (`driver_attempts_slot_headroom_tests.rs`): the fixture clock advances one second per tick and no game is attested. A tree grown just past `evidence_bytes - SETTLEMENT_RESERVE_BYTES` after the first tick is cancelled on the next tick (`active_seconds <= 2` of 30), and its settlement still fits within the reserved bytes. The control, without growth, runs to its reserved time.

§9.4 Failed records without a tree: replay and pre-retirement reconciliation now agree. A failed record without a launch tree stands on its own only if it charges zero evidence bytes. Any slot that wrote its intent has a nonzero tree, and every launched outcome charges its measured tree or the whole reservation. A charged failure whose tree is gone is `DedicatedSlotEvidenceMissing` on replay and contradictory (`UnsafeToResume`) in `population`. No slot schema change.

§16.5 Generation 138 seal (read-only, private, mode 0600, in the study directory):
- `research deploy-receipt`: both units run the pinned `5b42c7ef…` binary and are active.
- Controller and worker UID/capabilities match the smoke's expected masks.
- Unit templates, config and proton-lab manifest are hashed.
- Kernel 6.18.57; RX 9070-class GPU.
- The retirement archive is hashed, and the active campaign directory is empty.
- `research health-check`: the GPU incident is still unacknowledged. That is human-only and was not touched.

Read-only inventory:
- Deployed binary: 4 eligible tools; Valve Stable still misreported as updating, and `logged_in=false`.
- Exact candidate `056cc50c…` (Stutter a3ed7242): `logged_in=true`, 5 eligible tools, only Proton Experimental updating.

Guarded production smoke: `xtask production-smoke` was blocked by the environment before measuring or mutating anything. Its fail-closed isolation guard counts the running Steam client's own pressure-vessel container (`steamrt64/steam`, `steamwebhelper`) as a competing workload. The guard was not weakened: the installed controller selects its target heuristically. The smoke can run only on a host without the Steam client running.

Guarded production smoke, Steam-free window (2026-12-08, generation 138, exact binary `5b42c7ef…`, Stutter 0acb5633): **PASS, 37/37 checks**. Raw evidence is private. Two earlier attempts in the same window were not product results and are kept:
- An invocation outside `nix develop` ran every case. Evidence capture then failed on `rustc -Vv` (ENOENT), so no verdict was written.
- An immediate rerun failed `exit_while_applied` (34/35). The controller correctly refused the action: "same action 'cpu-affinity-profile:game-isolate-render' is still cooling down; minimum_time_between_same_action is 300s". The cooldown came from the aborted run's last case. The harness waits out cooldowns only between its own cases.

The passing run was started after that cooldown expired. It confirms:
- exact binary, accounts, capabilities and the deny-all fence;
- bounded idle cost;
- exit-while-applied and controller-killed-while-applied restore and settle;
- a workload is discovered and physically re-placed through the worker;
- no token is left outstanding;
- only the run's own fixtures were changed.

Remaining blockers for commissioning:
- the GPU incident acknowledgement (human-only);
- authorization to switch to the a3ed7242 candidate (dry-activate: only the two Stutter units restart).

## Audit 37 (2026-12-08)

§1 Steam authentication consistency (5b0cbe5d):
- One sign-in authority: `effective_login(hint, session)`. A hint that names a different account from the client's current session is `Unknown`. Otherwise the current session decides.
- Admission (`steam_client`) and entitlement use the same predicate. The entitlement check also requires the webhelper's start ticks to be unchanged.
- The session observer tracks an epoch. Logging off or a refused logon clears the current account. More than one account seen, or a stamp that goes backwards or lies in the future, gives `Unknown`. Being logged on without a current account gives `Unknown`.

§2 Production smoke hardening (5e488e3e):
- Refuse before mutating: `pre_mutation_refusal` runs before any change is made.
- Own the fence:
  - arming refuses any existing fence, and the first write is exclusive;
  - a later write requires the digest of the fence the run owns;
  - the fence is lifted only if it is owned, unchanged and settled; otherwise it is narrowed back to deny-all.
- Attest the running executable: `/proc/PID/exe` is hashed and bracketed by start ticks, and re-attested after every restart.
- The harness waits out a carried-over cooldown before the first case.
- Journal and audit cursors carry dev/ino identity. Rotation or replacement marks the evidence incomplete, and incomplete evidence fails the run. `result.json` carries a provenance block.

§3a Instrumentation contract (4296e8cc):
- The loaded-runtime summary records an explicit observation: `Unknown`, `NotObservedInQualifiedCapture` or `Observed`.
- A running look rescans for late-loaded layers.
- `RuntimeWitness::matched` and replay use the one `runtime_qualified` predicate.
- The dispatcher's controlled environment adds `LD_AUDIT` and the `VK_*LAYER*PATH`/`VK_LOADER_LAYERS_ALLOW` variables.

§3b Managed capture (68bd8c26):
- The frozen intent may declare `instrumentation: InstrumentationContractV1 { producer: MangoHudFrameLog }`.
- The Steam host prepares a study-owned capture directory and environment, binds the capture to the running process (`LaunchRecord`), and authenticates the producer at completion.
- Settlement is `ManagedCaptureProducerAbsent` or `ManagedCaptureUnauthenticated` otherwise.
- The report requires each native capture contract to equal the intent's.

§3c Resident ingestion of the managed capture:
- When the frozen intent declares instrumentation, the funnel shares the study-owned capture root (`declared_capture_root`) and the coordinator installs it in the runtime.
- While that root is set, the runtime's ordinary frame source discovers launches there in place of `frame_capture_root`. That means:
  - the same `LaunchRecord` verification (boot, user, live pid and start ticks);
  - the same target match;
  - the confined MangoHud tail;
  - the clock-anchored origin into the resident observer.
- A change of root retires the current source at once.
- Regressions:
  - `a_declared_study_capture_root_is_where_the_bound_game_is_discovered`;
  - `only_a_declared_capture_shares_the_study_capture_root`.
- An intent without a declaration is unchanged.

Not done: physical qualification needs a game run, so it waits on the GPU acknowledgement. Observer overhead is measured separately, in that run.

§6 GPU incident: still unacknowledged. A private review receipt (0600, study directory) records:
- the original fault evidence;
- the corrective commits;
- the current limitations;
- that uptime is not GPU workload qualification.

The agent did not create `gpu-stability-acks`.

Remaining blockers for commissioning:
- the GPU incident acknowledgement (human-only);
- an owner-granted switch scope for the Audit 37 candidate. The candidate was dry-activated only; it was not switched.

## Reading the crosswalk correctly (Audit 49, B-18)

- The twelve rows the plan closes as Observed name a closure role (`planned_closure`), not a physical test. A row
  reads as observed only through `observed_disposition` with a digest of the campaign's own evidence; with none it is
  `NotObservedInThisCampaign`, and a row the plan blocks or excludes is never a missing signal.
- The live G1 reading in `RESEARCH_CHILD_FUNNEL.md` (`g1-live-ipc-2026-11-17.json`) describes the controller at that
  date. It is a historical observation, not a statement about the currently deployed build, and a later controller may
  answer differently; re-observe before relying on it.
- Documentation here follows code and evidence. A claim with no passing test or retained evidence file is a plan, not a
  result, and nothing in these files authorizes a physical run, a deploy or an acknowledgement.
