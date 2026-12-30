# Loads the eBPF programs into a real kernel as root, in a throwaway VM, and runs the live smoke
# scripts there. See README.md for how to run it. Nothing here uses Python: the NixOS test driver
# does, so the VM is vmTools' plain build VM.
{
  # The kernel to verify against, such as the host's own. The default is the flake's.
  kernel ? null,
  # The run keeps the host CPUs busy for about a minute. Only pass `true` on a host whose
  # machine-check history permits CPU load.
  allowCpuLoad ? false,
}:
assert allowCpuLoad || throw "ebpf_vm.nix loads host CPUs: see scripts/smoke/README.md before passing --arg allowCpuLoad true";
let
  repo = builtins.getFlake "git+file://${toString ../..}";
  pkgs = repo.inputs.nixpkgs.legacyPackages.x86_64-linux;
  guestKernel = if kernel == null then pkgs.linux else kernel;
  vmTools = pkgs.vmTools.override { kernel = guestKernel; };
  binary = builtins.path {
    path = ../../target/release/stutter;
    name = "stutter-under-test";
  };
  scripts = builtins.path {
    path = ./.;
    name = "stutter-smoke-scripts";
  };
in
vmTools.runInLinuxVM (
  pkgs.runCommand "stutter-ebpf-vm"
    {
      nativeBuildInputs = [
        pkgs.jq
        pkgs.util-linux
        pkgs.procps
      ];
      memSize = 3072;
      # A disk of its own, so that the target tree's direct reads are block requests to attribute.
      preVM = vmTools.createEmptyImage {
        size = 256;
        fullName = "stutter-block-target";
        destination = "./disk";
      };
    }
    ''
      set -eu
      mkdir -p $out
      mountpoint -q /sys/kernel/tracing || mount -t tracefs tracefs /sys/kernel/tracing
      mountpoint -q /sys/kernel/debug || mount -t debugfs debugfs /sys/kernel/debug
      mountpoint -q /sys/fs/bpf || mount -t bpf bpf /sys/fs/bpf
      # The guest kernel is a receipt, not an assumption: it is kept so a run can be compared with the host kernel.
      uname -r > $out/guest_kernel
      sha256sum ${binary} > $out/binary_sha256

      repo=/tmp/repo
      mkdir -p $repo/target/debug $repo/scripts /tmp/shim
      cp -r ${scripts} $repo/scripts/smoke
      cp ${binary} $repo/target/debug/stutter
      chmod -R u+w $repo
      chmod +x $repo/target/debug/stutter $repo/scripts/smoke/*.sh
      # The binary under test is built on the host, so the scripts' build step does nothing here.
      printf '#!${pkgs.runtimeShell}\nexit 0\n' > /tmp/shim/cargo
      chmod +x /tmp/shim/cargo

      for script in sleep_tree_churn record_minimal; do
        # The scripts exit 77 when they cannot load; as root nothing may skip.
        (cd $repo && PATH=/tmp/shim:$PATH timeout 120 ${pkgs.bash}/bin/bash scripts/smoke/$script.sh) > $out/$script.log 2>&1 \
          || { cat $out/$script.log; exit 1; }
        grep -q '^PASS:' $out/$script.log && ! grep -q '^SKIP:' $out/$script.log || { cat $out/$script.log; exit 1; }
      done

      flags="--block-io --stat-wait --faults --cpu-freq --kms-timing --drm-fence-latency --irq-latency --irq 1"
      # More spinners than CPUs, so tasks wait on the run queue. One long-lived reader in the same tree reads the
      # disk past the page cache, held back by a slow consumer of its pipe.
      # A partition of it: every block tracepoint must name the whole disk, or no request from it is attributed.
      test -b /dev/vda
      echo ',,' | sfdisk --quiet /dev/vda
      test -b /dev/vda1
      cat /sys/kernel/tracing/events/block/block_bio_frontmerge/format > $out/block_bio_frontmerge.format
      ${pkgs.bash}/bin/bash -c '(dd if=/dev/vda1 bs=64k iflag=direct | while head -c 65536 >/dev/null; do sleep 0.25; done) & while true; do pids=; for i in 1 2 3 4; do (j=0; while [ $j -lt 200000 ]; do j=$((j+1)); done) & pids="$pids $!"; done; wait $pids; done' >/dev/null 2>&1 &
      churn=$!
      echo 1 > /proc/sys/kernel/sched_schedstats
      (cd /tmp && RUST_LOG=info timeout -s INT 60 $repo/target/debug/stutter record --tree-pid $churn --duration 20 --out-dir /tmp/all $flags) > $out/all.log 2>&1 \
        || { cat $out/all.log; kill $churn; exit 1; }
      kill $churn
      cp /tmp/all/session.json $out/session.json
      # The guest has these tracepoints, so every requested probe must load and attach without a warning.
      ${pkgs.bash}/bin/bash $repo/scripts/smoke/check_vm_probes.sh $out/all.log $out/session.json > $out/probes.tsv \
        || { cat $out/all.log $out/probes.tsv; exit 1; }
      cat $out/probes.tsv
      grep -Eq '^block-io[[:space:]]+yes[[:space:]]+[0-9]+$' $out/probes.tsv \
        || { echo 'no block request was attributed to the target tree'; cat $out/all.log; exit 1; }
    ''
)
