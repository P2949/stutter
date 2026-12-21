# Unsafe Inventory

Every non-eBPF `unsafe` site in the workspace, counted per file. The architecture
tests in `stutter/src/architecture_tests/unsafe_safety.rs` enforce it:

- each site has a `// SAFETY:` comment immediately before it;
- product unsafe (`stutter/src`, `shared`) lives in `syscall`, `syscalls`, `ffi`,
  `memfd` or `decode` wrapper modules, or in tests;
- the table below lists exactly the files with unsafe code and their counts. The
  failing test prints the rows to paste here.

`stutter-ebpf` is outside this inventory: its programs read kernel memory by
design and are checked by the verifier.

## What the unsafe code is for

| Area | Purpose |
| --- | --- |
| Product syscall wrappers (`stutter/src/**/syscall*.rs`, `ffi.rs`, `memfd.rs`) | libc calls for scheduling, affinity, priority, perf events, namespaces, capabilities, sockets and Wayland. |
| `events/decode.rs`, `stutter-common` | Unaligned reads and byte casts of the eBPF event ABI. |
| `shared/linux_peer/ffi.rs` | `SO_PEERCRED` for the product worker and the validation runner. |
| `stutter-validation-runner` | Validation-only crate, never part of the product package: credential drop, containment, descriptor-relative file creation and signalling. |
| `xtask` | Development tooling: process ownership and supervision, output capture. |
| Test files and `community_rules/paths.rs` | Process environment mutation in parser and provider fixtures. |

## Counts

| File | Count |
| --- | ---: |
| `shared/linux_peer/ffi.rs` | 1 |
| `stutter-common/src/lib.rs` | 9 |
| `stutter-validation-runner/src/bounded_log.rs` | 2 |
| `stutter-validation-runner/src/containment.rs` | 11 |
| `stutter-validation-runner/src/containment_journal.rs` | 2 |
| `stutter-validation-runner/src/containment_signal.rs` | 3 |
| `stutter-validation-runner/src/containment_tests.rs` | 3 |
| `stutter-validation-runner/src/credentials.rs` | 1 |
| `stutter-validation-runner/src/delegation.rs` | 2 |
| `stutter-validation-runner/src/process.rs` | 1 |
| `stutter-validation-runner/src/secure_output.rs` | 26 |
| `stutter-validation-runner/src/sys.rs` | 19 |
| `stutter/build.rs` | 1 |
| `stutter/src/actions/syscalls.rs` | 6 |
| `stutter/src/affinity/syscall.rs` | 7 |
| `stutter/src/autotune/research/session_provider_tests.rs` | 1 |
| `stutter/src/cli/tests/monitor/bench.rs` | 3 |
| `stutter/src/community_rules/paths.rs` | 4 |
| `stutter/src/community_rules/tests/commands.rs` | 4 |
| `stutter/src/config_file/tests/parse.rs` | 3 |
| `stutter/src/daemon/privilege/syscall.rs` | 11 |
| `stutter/src/ebpf/ffi.rs` | 1 |
| `stutter/src/events/decode.rs` | 3 |
| `stutter/src/foreground/tests/command.rs` | 4 |
| `stutter/src/foreground/tests/gnome_kde.rs` | 6 |
| `stutter/src/foreground/tests/hyprland.rs` | 12 |
| `stutter/src/foreground/tests/mod.rs` | 3 |
| `stutter/src/foreground/tests/sway_parse/malformed.rs` | 2 |
| `stutter/src/foreground/tests/sway_parse/workspace.rs` | 3 |
| `stutter/src/foreground/tests/x11_parse.rs` | 4 |
| `stutter/src/perf_counters/syscall.rs` | 4 |
| `stutter/src/scenario/tests.rs` | 1 |
| `stutter/src/session_io/load_json_tests.rs` | 1 |
| `stutter/src/syscall.rs` | 48 |
| `stutter/src/syscall/ambient/syscall.rs` | 2 |
| `stutter/src/syscall/peer/syscall.rs` | 2 |
| `stutter/src/syscall/syscalls.rs` | 2 |
| `stutter/src/syscall/unix_diag/syscall.rs` | 7 |
| `stutter/src/wayland_probe/ffi.rs` | 1 |
| `stutter/src/wayland_probe/memfd.rs` | 2 |
| `xtask/src/evidence_bundle/export.rs` | 1 |
| `xtask/src/kpi_observation.rs` | 1 |
| `xtask/src/owned_study/workspace.rs` | 1 |
| `xtask/src/process/ownership.rs` | 3 |
| `xtask/src/process/supervisor.rs` | 7 |
| `xtask/src/process/tee.rs` | 9 |
| `xtask/src/release_output.rs` | 1 |
| `xtask/src/soak/mod.rs` | 1 |
| `xtask/src/soak/world.rs` | 1 |
