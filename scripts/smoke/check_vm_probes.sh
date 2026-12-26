#!/usr/bin/env bash
# What a recording with every optional probe requested shows about each of them: LOG is its log at
# `info` level and SESSION its session.json. Prints one line a probe, and fails on a warning this
# script does not name, a probe that was not requested, or a scheduler probe that emitted nothing.
# It only reads the two files.
set -eu
log=$1
session=$2
failed=0
fail() {
  echo "check_vm_probes: $*" >&2
  failed=1
}

# A log that never reached the recording shows no warnings either.
grep -q 'monitor_session_config ' "$log" || fail "the log has no monitor session"

# The only warnings a run may carry: the block tracepoints have no request pointer.
expected='tracepoint_field_missing path=[^ ]*/block/block_rq_(issue|complete)/format field=(rq|req|request) '
expected="$expected|Block I/O correlation is approximate: "
unexpected=$({ grep -E '(^\[| )(WARN|ERROR) |probe_activation_warning|optional_probe_attach_failed' "$log" || true; } \
  | { grep -Ev "$expected" || true; })
[ -z "$unexpected" ] || fail "unexpected warnings:
$unexpected"

# The session's configuration leaves cpu-freq out, so the log's session line says it.
requested() {
  if [ "$1" = cpu_freq ]; then
    grep -q 'monitor_session_config .* cpu_freq=true ' "$log"
  else
    jq -e ".config.$1 == true" "$session" >/dev/null
  fi
}
count() { jq -r "$1" "$session"; }

# Attached means no activation or attach warning; the recorder logs no positive attach record.
printf 'probe\trequested\temitted\n'
report() {
  local probe=$1 option=$2 emitted=$3
  requested "$option" || fail "$probe was not requested"
  case $emitted in
    0) printf '%s\tyes\tno: not exercised by this guest, so not tested beyond attaching\n' "$probe" ;;
    unrecorded) printf '%s\tyes\tunknown: the session does not count it\n' "$probe" ;;
    *) printf '%s\tyes\t%s\n' "$probe" "$emitted" ;;
  esac
}
stat_waits=$(count '[.tasks[].stat_wait_count // 0] | add // 0')
report stat-wait stat_wait "$stat_waits"
report faults faults unrecorded
report cpu-freq cpu_freq "$(count '.cpu_freq_sample_count')"
report block-io block_io "$(count '.block_io_event_count')"
report kms-timing kms_timing "$(count '.kms_flip_event_count')"
report drm-fence drm_fence_latency "$(count '.drm_fence_event_count')"
report irq-latency irq_latency "$(count '.irq_event_count')"
[ "$stat_waits" != 0 ] || fail "sched_stat_wait recorded nothing"

exit "$failed"
