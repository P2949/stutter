# Stutter Smoke Tests

This directory contains smoke tests for validating the `stutter` tool in both build-time and live environments.

## Scripts

- **`build.sh`**: Non-root script that performs a full validation suite: formatting check, build, clippy, and unit/integration tests.
- **`sleep_tree_churn.sh`**: Live smoke test that monitors a high-churn process tree using eBPF.
- **`record_minimal.sh`**: Live smoke test that records a short session and validates the structural integrity of the generated JSON/NDJSON artifacts.

## Live Test Requirements

- Live smoke tests (`sleep_tree_churn.sh`, `record_minimal.sh`) require **root** privileges or appropriate capabilities (e.g., `CAP_BPF`, `CAP_PERFMON`, `CAP_SYS_RESOURCE`) to load eBPF programs.
- If the required privileges are missing, these scripts will gracefully **skip** with a message and exit with code 0.

## Notes

- These are **smoke tests**, not benchmarks. They are intended to verify functional correctness and artifact structure, not to measure performance characteristics.
- Output from live tests is directed to `target/stutter-smoke/` by default.

## What CI does not check

The CI stages build the eBPF object but never load it, so the kernel verifier is not exercised there: only the
live tests (on a host with capabilities, or in the VM below) show that the programs are accepted by a kernel. A live
script that lacks the privilege to try exits 77, which is not a pass.

## Live tests in a VM

`ebpf_vm.nix` boots a throwaway VM, runs both live smoke scripts as root and records with every optional probe
requested, so the kernel verifier sees the programs without root on the host. It needs KVM, uses no Python, and tests
the release binary already built in `target/release`.

The run keeps the host CPUs busy for about a minute, so it is a CPU-load experiment on the host: do not start it on a
host with unexplained machine-check events. It refuses to evaluate without `--arg allowCpuLoad true`:

```sh
cargo build --release -p stutter
nix build --impure -L -f scripts/smoke/ebpf_vm.nix --arg allowCpuLoad true -o /tmp/ebpf-vm
```

The result directory holds the guest kernel version, the binary's digest, the script logs, the recorded session and
`probes.tsv`. `check_vm_probes.sh` fails the run on any warning it does not name and on a scheduler probe that
emitted nothing. The other probes are only shown to load and attach: `probes.tsv` says which emitted nothing.

The guest runs the flake's default kernel; to verify against the host's own, pass it as the `kernel` argument:

```sh
nix build --impure -L --expr 'import ./scripts/smoke/ebpf_vm.nix {
  allowCpuLoad = true;
  kernel = (builtins.getFlake "git+file:///etc/nixos").nixosConfigurations.desktop.config.boot.kernelPackages.kernel;
}' -o /tmp/ebpf-vm
```

A guest kernel without one of the tracepoints fails the run rather than skipping the probe. A VM result
is not physical qualification.
