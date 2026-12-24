# Auto-tune Configuration

`stutter` supports daemon autotune configuration through the user config parser in `stutter/src/config_file/`.

This document describes the active `[autotune]` configuration surface plus the policy fields used by the daemon runtime.

## Example

```toml
[autotune]
mode = "observe"             # observe | suggest | apply-low-risk | apply-medium-risk
target = "watch-process"
watch_process = "Game.exe"
preset = "diagnosis"

max_safety_class = "ReversibleLowRisk"
one_action_at_a_time = true
rollback_on_exit = true
rollback_on_crash_recovery = true

baseline_window_seconds = 30
candidate_window_seconds = 30
washout_seconds = 10
cooldown_seconds = 60

privileged_worker_socket_ready_timeout_ms = 2000
privileged_worker_socket_ready_retry_ms = 50
privileged_worker_shutdown_poll_ms = 25

min_scored_samples = 100
min_scored_intervals = 5
max_drop_counters = 0
require_stable_target_identity = true

min_improvement_percent = 12.5
max_regression_percent = 7.5
max_frame_p99_regression_ms = 2.0
max_over_5ms_regression_per_1k_samples = 0.0
max_runnable_p99_regression_ms = 1.0

allowed_actions = [
  "cpu_affinity_profile"
]

denied_actions = [
  "irq_affinity",
  "gpu_power_profile",
  "global_cpu_governor"
]
```

## Where the live session reads it

`stutter autotune` applies the user config file (`--config PATH`, else `STUTTER_CONFIG`, else `~/.config/stutter/config.toml`) to its daemon policy before the command-line flags: `daemon_game_cgroup` and the other cgroup targets, `daemon_enabled_action_families` / `daemon_denied_action_families`, workload policy rules, and the `[autotune]` worker keys (`manage_privileged_worker`, `privileged_worker_socket`, `privileged_worker_restart_limit`). A flag given on the command line wins. The candidate window of an apply session is `--duration-seconds` (30 s when omitted). A live apply session restores what a crashed controller left applied (the kept-action ledger and the journal) before it plans anything, and refuses to start if a token cannot be restored.

## Mode

`mode` controls how far the controller may go.

```text
observe:
  Collect evidence only.
  This is the default.

suggest:
  Collect evidence and emit candidate actions.
  Do not apply changes.

apply-low-risk:
  May apply actions up to ReversibleLowRisk.
  Must still satisfy all safety gates, data-quality gates, verification, audit logging, and rollback requirements.

apply-medium-risk:
  May apply actions up to ReversibleMediumRisk.
  Must require explicit configuration and stronger preflight than apply-low-risk.
```

`HighRisk` actions are not enabled by any mode in this contract. They require manual approval or a separate explicit future configuration key.

## Privileged Worker Timing

Apply-medium-risk autotune can manage a separate privileged worker process. The timing fields under `[autotune]` tune process handoff without changing the safety policy:

```toml
[autotune]
privileged_worker_socket_ready_timeout_ms = 2000
privileged_worker_socket_ready_retry_ms = 50
privileged_worker_shutdown_poll_ms = 25
```

All three values must be greater than zero. Socket-ready timeout is capped at `60000` ms; retry and shutdown poll intervals are capped at `10000` ms.

## End-to-End Dry Run

Use the live suggest-mode dry run to exercise provider selection, static gates, safe action dry-runs, planner summaries, and candidate plan-file output without mutating system state:

```bash
stutter autotune --mode suggest --dry-run-all-safe --tree-pid <PID>
```

`--dry-run-all-safe` is valid only with `--mode suggest`. It writes candidate plan files for candidates that reached the dry-run stage under daemon policy, reports dry-run affected-task counts and deny reasons in the planner summary, and refuses to start live experiments. High-risk/system-adjacent dry-run diagnostics are still opt-in through `--high-risk-dry-run`.

## Target

`target` selects the future target-resolution strategy.

```text
watch-process:
  Resolve the target from watch_process.

tree-pid:
  Resolve the target from an explicit process-tree root.

cgroupv2:
  Resolve the target from an explicit cgroup v2 path.
```

`watch_process` names the process to wait for when `target = "watch-process"`.

`preset` names the monitoring preset used for evidence collection. The preset must not silently enable high-risk actions.

## Safety

`max_safety_class` is the highest action safety class the controller may select. Valid values are:

```text
ObserveOnly
ReversibleLowRisk
ReversibleMediumRisk
HighRisk
```

`one_action_at_a_time = true` means the controller must not overlap experiments. This should be true for autonomous mode.

`rollback_on_exit = true` means a live autonomous session must rollback applied changes when it exits unless the user explicitly keeps them.

`rollback_on_crash_recovery = true` means the next run must attempt rollback from durable restore state before planning new actions.

## Timing Windows

`baseline_window_seconds` controls how long to measure before planning a candidate.

`candidate_window_seconds` controls how long to measure after applying a candidate.

`washout_seconds` controls how long to wait after applying or reverting before scoring measurements.

`cooldown_seconds` controls how long to wait after keeping or reverting before planning another candidate.

## Data-quality Gates

`min_scored_samples` is the minimum number of scored latency samples required before candidate planning or final scoring.

`min_scored_intervals` is the minimum number of scored intervals required before candidate planning or final scoring.

`max_drop_counters` is the maximum allowed eBPF drop-counter value for autonomous action. A value of `0` means any observed drop blocks action.

`require_stable_target_identity = true` means target process identity must remain stable across baseline and candidate windows.

Data-quality failure blocks action before apply and forces revert during measurement.

## Scoring Gates

`min_improvement_percent` is the minimum improvement required to keep an applied candidate.

`max_regression_percent` is the maximum tolerated regression before a candidate must be reverted.

Keep/revert is decided by the candidate's own objective (`candidate.objective()`; see [AUTOTUNE_OBJECTIVES.md](AUTOTUNE_OBJECTIVES.md)). The normalized `StutterScore` rate below is the metric of the `StutterScore` objective only, which stays Experimental and composite; CPU-affinity candidates under game scheduler pressure use `GameRunnableLatency`. Normalized score rates:

```text
score_per_sample = score.total / scored_samples
```

Raw score totals are retained in diagnostics only. This keeps baseline and candidate windows comparable even when their durations or scored sample counts differ.

`max_frame_p99_regression_ms` is the maximum tolerated frame p99 regression in milliseconds.

`max_over_5ms_regression_per_1k_samples` is the maximum tolerated increase in over-5ms latency events per 1,000 scored samples. A value of `0.0` means the candidate must not increase the normalized over-5ms rate.

`max_runnable_p99_regression_ms` is the maximum tolerated runnable-latency p99 regression in milliseconds.

If scoring is inconclusive, the controller must revert unless an explicit future policy says to keep the baseline.

## Action Lists

`daemon_enabled_action_families` is an allowlist of action families the daemon may consider.

`daemon_denied_action_families` is a denylist of action families the daemon must never apply.

The denylist wins over the allowlist.

A list written in the config file replaces the preset's list; the two are not merged. Name every
family that should stay enabled, or denied, when overriding a preset.

Current action family names are:

```text
cpu_affinity_profile
nice
ionice
uclamp
cgroup_placement
irq_affinity
cpu_power
gpu_power
vm_knob
```

## System-Wide Target Allowlists

System-adjacent suggestions for CPU power, GPU power, IRQ affinity, and VM knobs require explicit target allowlists. Empty lists allow no system-wide targets by default.

```toml
[system_wide_allowlist]
cpu_policies = ["policy0", "policy1"]
gpu_cards = ["card0"]
gpu_pci_ids = ["1002:*"]
irq_devices = ["amdgpu", "xhci_hcd"]
vm_knobs = ["proc/sys/vm/swappiness"]
operations = ["cpu_power_epp"]
```

Candidates outside these lists are denied with `system_wide_target_not_allowlisted` and are not dry-run or applied.

A reversible, medium-risk system-wide operation is applied only when **all** of these hold: the daemon mode is `apply-medium-risk` with its explicit unlock, `daemon_allow_system_wide_apply = true`, the exact operation (`MutationOperationKind` name such as `cpu_power_epp`) is listed in `operations`, and its target is allowlisted. The permission is independent of `allow_high_risk`: it never enables high-risk apply, which remains unimplemented. A remote caller's limits can only narrow it.

## Workload Policy Rules

`[autotune.workload_policy]` can override the built-in workload policy matrix.

Empty workload policy config means built-in defaults are used.

Each rule overrides one situation. Any situation not listed keeps its built-in default.

```toml
[autotune]

[[autotune.workload_policy.rules]]
situation = "browser_focused"
allowed_families = ["nice", "ionice", "uclamp"]
allowed_objectives = ["browser_interactivity", "desktop_interactivity"]
autonomous_families = []
```

`allowed_families` controls which action families may be proposed for that situation.

`allowed_objectives` controls which planner objectives are allowed. An empty list means all objectives are allowed for that rule; a rule with action families and an empty list is reported by the `empty_objectives_allow_all` lint warning.

`autonomous_families` controls which allowed families may be selected in autonomous apply modes. An empty list is valid and means the rule allows suggestions but no autonomous apply for that situation.

Invalid action family names, invalid objective names, duplicate situation rules, and conflicting workload policy locations produce config diagnostics and validation errors.

Run `stutter daemon policy-lint` to inspect the resolved workload policy matrix. Use `--json` for structured output, and `--preset <name>` to lint a specific daemon preset.

Policy lints are warnings when a rule is intentionally suggestion-only, such as an empty `autonomous_families` list. Lints are errors when policy would make denied, system-wide, high-risk, or medium-risk families autonomous in a mode that cannot safely apply them. Critical workload-policy lint errors fail daemon config loading.

The legacy alias `[[autotune.workload_policy_rules]]` is still accepted, but new config should use `[[autotune.workload_policy.rules]]`.

## Autonomous apply is gated by product maturity

Normal autonomous apply (`apply-low-risk`, `apply-medium-risk`) requires, in addition to every
policy, health and conflict check above:

1. the candidate's objective is `Supported` and allows autonomous apply;
2. the product capability that governs the candidate's operation is `Supported`;
3. an exact contract for the operation, workload, pressure, objective and effect scope exists
   in `stutter/src/autotune/autonomous_support/`.

The registry holds only operations that completed a graduation campaign. Today it has two exact
contracts, both for a game under scheduler pressure and judged by `GameRunnableLatency`: CPU
affinity for a stable game, and cgroup placement into the administrator-configured game cgroup
(the second does not inherit the first's grant). It grants nothing for compile, browser, GPU or
system-wide autonomy. Everything else is denied with
the stable reason codes `objective_not_supported`,
`capability_tier_not_supported`, `operation_not_in_support_registry` or
`operation_not_autonomous`. Suggest and benchmark modes are unaffected. A validation campaign
may hold an override for exactly one operation and objective; it never authorises other
operations, remote callers or high-risk operations.

## Opt-in frame source: `frame_capture_root`

```toml
[autotune]
frame_capture_root = "/run/user/1000/stutter/game-run"
```

Unset (the default), the controller stays source-less: no launch is searched for, frames stay
unattributed and runnable-latency tuning behaves exactly as before. When set to an absolute
directory of `stutter game-run --mangohud` capture directories, the controller looks, every five
seconds, for a *verified* launch whose process tree contains the focused target. A launch is
verified when its capture directory is owner-only and not a symlink, its record names this boot and
this user, and the recorded process is still the same live process (same start time). It then tails
that launch's MangoHud log through a confined session and feeds the frames into the rolling window.

Frames count as a direct frame-primary signal only while every tick re-verifies that the producer
is still the recorded process inside the target's tree, the target is focused, the source is fresh,
and nothing was dropped or malformed. A launch id is correlation only: it can raise a source to
`LaunchBound` at most, and only the verified log owner and ancestry give `ValidatedDirect`. Direct
frames never authorise an operation; the existing 50 percent and 2400-frame calibration is
unchanged.
