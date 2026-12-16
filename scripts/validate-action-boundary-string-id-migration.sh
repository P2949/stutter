#!/usr/bin/env bash
set -euo pipefail

: "${RUSTUP_TOOLCHAIN:=nightly-2026-06-06}"

# Every filter must run at least one test: a renamed or removed test would otherwise leave an exit-0 "running 0 tests".
run_test() {
  local filter="$1"
  echo
  echo "+ cargo test -p stutter ${filter}"
  local output
  if ! output=$(RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN}" cargo test -p stutter "${filter}" 2>&1); then
    printf '%s\n' "${output}"
    exit 1
  fi
  printf '%s\n' "${output}"
  if ! grep -Eq '^test result: ok\. [1-9][0-9]* passed' <<<"${output}"; then
    echo "FAIL: no test matched '${filter}'" >&2
    exit 1
  fi
}

run_test action_error_framework_path_excludes_rollback_directory
run_test action_error_framework_path_does_not_overmatch_rollback_prefix
run_test action_boundary_error_round_trips_through_action_error_serde
run_test raw_string_action_and_experiment_ids_are_tracked_until_migrated
run_test raw_string_id_allowlist_entries_have_reasons_and_exit_criteria
run_test architecture_tests::action_errors
run_test architecture_tests::string_id_validation
run_test actions::error
