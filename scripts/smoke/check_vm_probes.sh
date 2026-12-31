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
# A count is a nonnegative integer. A field the session does not carry, or one that holds anything else, is evidence
# that is missing or malformed, never a zero.
count() {
  jq -r "($1) as \$v | if \$v == null then \"missing\"
    elif (\$v | type) == \"number\" and \$v >= 0 and \$v == (\$v | floor) then \$v else \"invalid\" end" "$session"
}

# The two files are of one recording: the session stopped for the reason the log gives, and holds every task the
# log summarised.
stop=$(jq -r '.stop_reason // ""' "$session")
{ [ -n "$stop" ] && grep -Eq "exiting stop_reason=$stop( |$)" "$log"; } || fail "the log and the session are not of one recording: stop reason"
tasks=$({ grep -oE '\] session task=[0-9]+ ' "$log" || true; } | grep -oE '[0-9]+' | sort -u)
[ -n "$tasks" ] || fail "the log summarises no task"
for task in $tasks; do
  jq -e "[.tasks[].task] | index($task) != null" "$session" >/dev/null || fail "the session has no task $task"
done

# Attached means no activation or attach warning; the recorder logs no positive attach record.
printf 'probe\trequested\temitted\n'
report() {
  local probe=$1 option=$2 emitted=$3
  requested "$option" || fail "$probe was not requested"
  case $emitted in
    0) printf '%s\tyes\tno: not exercised by this guest, so not tested beyond attaching\n' "$probe" ;;
    missing | invalid) fail "$probe: its count is $emitted" ;;
    unrecorded) printf '%s\tyes\tunknown: the session does not count it\n' "$probe" ;;
    *) printf '%s\tyes\t%s\n' "$probe" "$emitted" ;;
  esac
}
stat_waits=$(count 'if (.tasks | length) > 0 and all(.tasks[]; (.stat_wait_count | type) == "number" and .stat_wait_count >= 0
  and .stat_wait_count == (.stat_wait_count | floor)) then [.tasks[].stat_wait_count] | add else null end')
report stat-wait stat_wait "$stat_waits"
report faults faults unrecorded
report cpu-freq cpu_freq "$(count '.cpu_freq_sample_count')"
report block-io block_io "$(count '.block_io_event_count')"
report kms-timing kms_timing "$(count '.kms_flip_event_count')"
report drm-fence drm_fence_latency "$(count '.drm_fence_event_count')"
report irq-latency irq_latency "$(count '.irq_event_count')"
case $stat_waits in
  0 | missing | invalid) fail "sched_stat_wait recorded nothing that can be counted" ;;
esac
# A runnable-latency sample is a wait on a run queue, which sched_stat_wait reports too. A wakeup of a task that
# was already on a CPU is not one, so more samples than stat-waits means such wakeups were counted. Only the fair
# class has stat-waits; one sample is allowed for the order in which the two programs attach.
jq -e '[.tasks[] | select(.sched_policy == "SCHED_NORMAL" or .sched_policy == "SCHED_BATCH")] as $fair
  | ($fair | length) > 0 and all($fair[]; (.latency.samples | type) == "number"
    and .latency.samples <= .stat_wait_count + 1)' "$session" >/dev/null 2>&1 ||
  fail "a task has more runnable-latency samples than sched_stat_wait events, or none can be compared"

exit "$failed"
