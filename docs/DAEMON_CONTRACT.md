# Daemon Contract

This document records the daemon/product contract enforced by the central policy code in `stutter/src/daemon_policy.rs`.

The source of truth for policy enforcement is `DaemonMode`, `DaemonPolicy`, `ActionDescriptor`, `ActionEffectScope`, and `RollbackRequirement`. This document does not enable unsupported runtime modes. Live `stutter autotune --mode` currently supports `observe`, `suggest`, `apply-low-risk`, and `apply-medium-risk` when explicitly unlocked with `--allow-medium-risk` or `autotune.allow_medium_risk_apply = true`; `apply-high-risk` remains a policy label for future high-risk apply work.

## Modes

| Mode | Contract |
| --- | --- |
| `observe` | Never changes system state. Permits monitoring, reports, dry-run/preflight checks, verify steps, and rollback operations. It does not emit suggestions as controller decisions and it does not apply actions. |
| `suggest` | Proposes changes and may emit candidate actions. It never applies changes. Suggestion output must state that suggest mode did not apply the change and must separate dry-run commands from policy-gated manual apply commands. |
| `apply-low-risk` | Applies only `SafetyClass::ReversibleLowRisk` actions whose `ActionEffectScope` is `LocalProcess` or `LocalProcessTree`, with rollback available before apply. This is the default apply ceiling. The currently implemented low-risk apply family is CPU-affinity candidates for explicit target process trees. |
| `apply-medium-risk` | Opt-in live/policy mode for reversible but more invasive process-local or cgroup-scoped changes. It requires explicit medium-risk unlock, allows at most `SafetyClass::ReversibleMediumRisk`, and is limited to `Nice`, `IoPrio`, `Uclamp`, `CgroupPlacement`, and CPU-affinity profiles that become medium-risk through priority actions. It still requires explicit target scope, rollback before apply, sufficient confidence, non-persistent effects, and non-system-wide state. It rejects IRQ, GPU power, VM knob, persistent, and high-risk candidates, and rejects system-wide candidates unless system-wide apply is separately allowed (a system-wide operation must also be allowlisted for the privileged worker; only a Supported tuple is ever applied autonomously). |
| `apply-high-risk` | Never default. High-risk actions require explicit high-risk unlock through `DaemonPolicy::allow_high_risk`. Remote high-risk support is not available by default and must not be exposed as a default remote mode. |

## Suggestion output contract

Candidate suggestions are non-mutating.

Suggestion output must include:

- `suggest mode did not apply this change`;
- `required_mode`;
- `required_safety_class`;
- `rollback=stutter restore`;
- a dry-run command.

A manual apply command may be printed only when a `DaemonPolicy` for `ActionSource::Cli` would allow the candidate descriptor. High-risk candidates must not print direct manual apply commands until high-risk CLI unlock and documentation exist. CPU-affinity-profile suggestions may use `stutter apply-profile ...`; generic candidate suggestions must use stable candidate plan files under `$HOME/.local/state/stutter/autotune/candidate_plans/<action_kind>-<candidate_name>.json` and expose `stutter autotune apply-candidate --candidate-json <file> --dry-run`. System-wide candidates remain subject to their individual operation contracts. `vm.swappiness` is reversible medium-risk, Experimental/DeferredEvidence, and is not authorized for autonomous apply. Dirty-ratio knobs remain HighRisk/manual-only; high-risk manual apply is not implemented.

## Free performance invariants

A daemon action may be treated as "free performance" only when all of these invariants hold:

- no persistent degradation;
- no unrecoverable state;
- no changes without a rollback path;
- no action when confidence is low;
- no system-wide mutation by default (suggestions allowed with `allow_system_wide_suggestions`, apply requires `allow_system_wide_apply`).
- no CPU governor/EPP suggestion while a battery is discharging unless `autotune.allow_cpu_power_on_battery = true` is explicitly configured; provider-side thermal headroom is also required.
- no VM knob autonomous apply: `vm.swappiness` is reversible medium-risk and Experimental/DeferredEvidence; dirty-ratio knobs remain HighRisk/manual-only. Suggestions require direct swap or dirty-writeback evidence as appropriate.

`DaemonPolicy::check_action` enforces the policy-side parts of this contract by rejecting system-wide suggestions without explicit suggestion permission, low-confidence apply actions, missing rollback, unavailable rollback, persistent effects without explicit permission, system-wide apply without explicit `allow_system_wide_apply` (a reversible medium-risk system-wide operation additionally needs its exact operation on the `system_wide_allowlist.operations` list; the permission never implies `allow_high_risk`), and effect scopes outside the selected mode.

## Default allowed touch points

By default, stutter may touch only these areas:

- read-only `/proc` inspection, supported eBPF monitoring, and run artifacts under `~/.local/state/stutter/runs/`;
- CPU affinity of explicit target process trees for low-risk apply;
- audit, history, journal, and restore state under the stutter state directory:
  - `~/.local/state/stutter/last_profile_restore.json`;
  - `~/.local/state/stutter/last_affinity_restore.json`;
  - `~/.local/state/stutter/audit/actions.jsonl`;
  - `~/.local/state/stutter/autotune/controller_journal.json`;
  - `~/.local/state/stutter/autotune/history.jsonl`.

## Forbidden by default

These are forbidden by default:

- arbitrary system-wide process mutation;
- sysfs power knobs;
- VM knobs;
- IRQ affinity;
- GPU power settings;
- CPU power settings;
- cgroup moves;
- high-risk actions;
- foreground title capture in unsafe remote mode.

These actions require explicit policy support before use. A command-line flag, config file entry, remote request, or local helper must not bypass `DaemonPolicy::check_action`.

## Rollback contract

Rollback is part of the product contract, not a best-effort comment.

- `stutter restore` restores managed profile state from the normal restore files.
- `stutter restore --dry-run` previews pending restore work without changing live state.
- `stutter autotune restore` restores autotune controller state from `controller_journal.json`.
- `stutter daemon restore` and `stutter daemon emergency-restore` run both restore paths and report combined restored/skipped/error counts.
- The audit log at `~/.local/state/stutter/audit/actions.jsonl` records system-changing action events.
- The controller journal at `~/.local/state/stutter/autotune/controller_journal.json` records in-flight and applied autotune actions with rollback tokens.
- Apply-medium-risk process-local changes are sent to `stutter privileged-worker --socket <path>` over a local Unix socket. Configure `[autotune].privileged_worker_socket` when the worker does not use the default runtime path.
- An operation with a prepared-before-mutation transaction (`TuningAction::prepared_before_mutation`) is applied in two phases on one connection (IPC schema 4): the worker answers `ApplyPrepared` with `Prepared` (policy and identity checked, original state read, restore snapshot durable, nothing written to the target; a cgroup snapshot carries an identity of its own, so a replayed rollback of an earlier transaction with the same original placement restores nothing), the controller journals `Applying(token)` durably, and only its `CommitPrepared` for exactly that snapshot digest lets the worker perform the first write. An abort, a closed connection, silence (the commit window expires), a digest that differs, or a commit that is not the answer to a prepare all end the apply with the target untouched; a second commit is never read. Operations without the transaction are refused for a two-phase apply and never autonomous.
- Startup recovery must inspect the controller journal before planning new actions.
- The controller journal names only the experiment in flight. Every kept action is also written to `kept-actions.json` beside it (synced before the action counts as kept, retired only after its rollback succeeded), so an earlier kept action stays recoverable when the next experiment replaces the journal. Startup recovery restores the ledger first, then the journal; an entry that cannot be restored stays on disk and the start is Faulted. Candidate memory is persisted beside the journal (`candidate-memory.json`) so a restart does not retry a losing candidate immediately. A rollback that returns is only an acknowledgement: the action counts as restored when a read-back matches the values from before the apply, or when every task the token names is proved gone (absent, or its id reused by a later start). Otherwise it stays held, the ledger entry is marked `restore_acknowledged`, and a token issued by the privileged worker is read back again but never sent again, including at startup. Emergency restore and target resynchronisation do not yet apply this read-back rule.
- A stop restores the active experiment and every kept action; the same release runs when the workload a kept action was kept for exits. A restore that fails leaves the action kept and in the ledger, and the stop reports it. A cooldown decision never clears a Faulted controller; only recovery or a restart does.
- The deterministic fault simulation (`autotune::fault_simulation_tests`, [AUTOTUNE_FAULT_SIMULATION.md](AUTOTUNE_FAULT_SIMULATION.md)) drives the real controller, journal, manager and recovery against a simulated host and checks these properties after every event.
- If target tasks exit before rollback, restore reports skipped/dead tasks instead of treating task exit as corruption.
- If task identity no longer matches, restore skips the task to avoid TID reuse damage.

## Disable path

To disable daemon/autotune behavior:

1. Run `observe` mode, for example `stutter autotune --mode observe ...`.
2. Stop any active remote/autotune controller.
3. Run `stutter daemon emergency-restore --dry-run`.
4. Run `stutter daemon emergency-restore`.
5. Remove, disable, or ignore any installed agent service if one was installed.

## Developer rules

New system-changing code must follow these rules:

- every new action must implement or expose an `ActionDescriptor`;
- every new apply path must call `DaemonPolicy::check_action` before mutation;
- no new direct mutation helper may be public without a policy parameter;
- docs and CLI help must not claim a mode can apply actions before the policy gate and runtime path both support it.

## Bounded service boundary (Experimental)

The `system-bounded-autotune` service runs as the monitored desktop user with heuristic focus.
`STUTTER_SERVICE_WORKER_SOCKET` explicitly selects worker-only mutation, including CPU affinity,
normal revert, kept-action release, startup recovery and the stop hook. An unavailable worker
must fault recovery/apply rather than fall back to in-process mutation. The worker accepts only
prepared service applies whose operation/objective/scope appear in `AUTONOMOUS_CONTRACTS`, and
applies its root-owned configured policy instead of trusting client policy.

Controller journals and kept entries carry Linux boot identity. Task-scoped entries from another
boot retire without touching PIDs/TIDs, with `boot_superseded` audit evidence. Missing or malformed
task boot identity fails closed. CPU EPP retains its own typed boot-aware resource identity;
manual-only resource tokens do not acquire automatic recovery from this metadata.

Bounded-service auto-focus additionally requires a unique high-confidence game root and repeated
stable polls. Ambiguity is checked before the output root limit, and process replacement clears
qualification even when the numeric PID is unchanged. Selected root start times travel with focus
events into observations; mismatches remove workload identity and deny apply. Affinity and cgroup
plans carry the expected root start time, revalidated by the worker both before and after the
prepared commit barrier. Focus confidence refreshes reach the controller without resetting a
valid measurement window. Other apply entry points retain their explicit-target requirement.
