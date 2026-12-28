#!/usr/bin/env bash

repo_root() {
    # Resolve relative to scripts/smoke where this helper resides
    local script_dir
    script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    echo "$(cd "${script_dir}/../.." && pwd)"
}

make_smoke_dir() {
    local name="$1"
    local timestamp
    timestamp=$(date +%Y%m%d-%H%M%S)
    local base_dir="${STUTTER_SMOKE_OUT:-$(repo_root)/target/stutter-smoke}"
    local smoke_dir="${base_dir}/${name}-${timestamp}"
    mkdir -p "${smoke_dir}"
    echo "${smoke_dir}"
}

write_basic_metadata() {
    local out_dir="$1"
    uname -a > "${out_dir}/uname.txt"
    env | sort > "${out_dir}/env.txt"
}

run_or_skip_live() {
    # Run command and capture stdout/stderr to output.log in the current directory
    local status=0
    "$@" > output.log 2>&1 || status=$?

    if [ $status -eq 0 ]; then
        return 0
    fi

    # A time limit that was reached means the program ran: its log is not a reason to skip.
    if [ $status -eq 124 ]; then
        return 124
    fi

    # Only the program's own final error line may excuse a failure as missing privilege: a
    # "permission denied" anywhere else in the log (a real defect that happens to mention it)
    # must still fail. A load failure alone is not an excuse, and a verifier rejection reports "permission
    # denied" while being a defect, so any verifier output rules out the skip.
    if ! grep -qi "verifier" output.log && grep -E "^Error:" output.log | tail -n 1 | grep -qiE "permission denied|operation not permitted|insufficient (privileges|permissions|capabilities)|missing capabilit"; then
        echo "SKIP: live eBPF smoke requires root/capabilities"
        return 77
    fi

    return $status
}

# The decision log must show that the run observed the given target in the given mode, and that it started no
# experiment. A banner or an empty target cannot satisfy this.
require_decisions_about_target() {
    local log="$1" mode="$2" tree_pid="$3"
    if ! jq -se --arg mode "$mode" --argjson pid "$tree_pid" '
        length > 0
        and all(.[]; .mode == $mode and (.decision == "observed" or ($mode == "Suggest" and .decision == "suggested")))
        and any(.[]; .target_root_pid == $pid and .active_target_count >= 1
            and ($mode != "Suggest" or .planner != null))
    ' "$log" >/dev/null; then
        echo "FAIL: ${log} does not show ${mode} decisions about target ${tree_pid}" >&2
        return 1
    fi
}

# The session schema version the current source writes, so fixtures do not carry their own copy.
session_schema_version() {
    local version
    version=$(sed -n 's/^pub const SESSION_SCHEMA_VERSION.*new(\([0-9][0-9]*\));$/\1/p' \
        "$(repo_root)/stutter/src/recorder/mod.rs")
    if [ -z "$version" ]; then
        echo "FAIL: cannot read SESSION_SCHEMA_VERSION from the source" >&2
        return 1
    fi
    echo "$version"
}

# Well-formed but empty means nothing was recorded.
require_recorded_tasks() {
    if ! jq -e '(.tasks | length) > 0' "$1" >/dev/null; then
        echo "FAIL: the session records no task" >&2
        return 1
    fi
}
