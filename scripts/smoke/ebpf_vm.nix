# Loads the eBPF programs into a real kernel as root, in a throwaway VM, and runs the live smoke
# scripts there. See README.md for how to run it.
let
  repo = builtins.getFlake "git+file://${toString ../..}";
  pkgs = repo.inputs.nixpkgs.legacyPackages.x86_64-linux;
in
pkgs.testers.runNixOSTest {
  name = "stutter-ebpf-vm";
  nodes.machine =
    { pkgs, ... }:
    {
      virtualisation.cores = 2;
      virtualisation.memorySize = 3072;
      environment.systemPackages = [ pkgs.jq ];
    };
  testScript = ''
    import json
    import os

    repo = os.environ["STUTTER_REPO"]
    machine.wait_for_unit("multi-user.target")
    # The guest kernel is a receipt, not an assumption: it is printed so a run can be compared with the host kernel.
    print("guest_kernel=" + machine.succeed("uname -r").strip())
    machine.succeed("mkdir -p /root/repo/target/debug /root/repo/scripts /root/shim")
    machine.copy_from_host(repo + "/scripts/smoke", "/root/repo/scripts/smoke")
    machine.copy_from_host(repo + "/target/release/stutter", "/root/repo/target/debug/stutter")
    machine.succeed("chmod +x /root/repo/target/debug/stutter /root/repo/scripts/smoke/*.sh")
    # The binary under test is built on the host, so the scripts' build step does nothing here.
    machine.succeed("printf '#!/bin/sh\\nexit 0\\n' > /root/shim/cargo && chmod +x /root/shim/cargo")

    for script in ["sleep_tree_churn", "record_minimal"]:
        out = machine.succeed(f"cd /root/repo && PATH=/root/shim:$PATH timeout 120 bash scripts/smoke/{script}.sh 2>&1")
        # The scripts exit 0 when they skip for lack of privilege; as root nothing may skip.
        assert "PASS:" in out and "SKIP:" not in out, out

    flags = "--block-io --stat-wait --faults --cpu-freq --kms-timing --drm-fence-latency --irq-latency --irq 1"
    # More spinners than CPUs, so tasks wait on the run queue.
    machine.succeed("bash -c 'while true; do for i in 1 2 3 4; do (j=0; while [ $j -lt 20000 ]; do j=$((j+1)); done) & done; wait; done' >/dev/null 2>&1 & echo $! > /root/churn.pid")
    machine.succeed("sysctl -w kernel.sched_schedstats=1")
    machine.succeed(f"cd /root && RUST_LOG=info timeout -s INT 60 /root/repo/target/debug/stutter record --tree-pid $(cat churn.pid) --duration 20 --out-dir /root/all {flags} > all.log 2>&1")
    print(machine.succeed("grep -E 'WARN|ERROR' /root/all.log || true"))
    # The kernel has these tracepoints, so discovery must use them and the verifier must accept the programs.
    machine.fail("grep -E 'DRM fence tracepoints missing|failed to load|optional_probe_attach_failed' /root/all.log")
    session = json.loads(machine.succeed("cat /root/all/session.json"))

    def values(node, key):
        if isinstance(node, dict):
            for name, value in node.items():
                if name == key:
                    yield value
                yield from values(value, key)
        elif isinstance(node, list):
            for item in node:
                yield from values(item, key)

    waits = [count for count in values(session, "stat_wait_count") if count]
    assert waits, "sched_stat_wait recorded nothing"
  '';
}
