#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Shared cargo test helper. Source this file; do not run it.

# cargo_test_selected <cargo test args> [-- <harness args>]: run `cargo test`,
# but fail first when the filter selects no test. A stale filter otherwise
# passes with "0 passed" and the suite silently stops running.
cargo_test_selected() {
  local cargo_args=() harness_args=() list_args=()
  while [[ $# -gt 0 && "$1" != "--" ]]; do
    cargo_args+=("$1")
    shift
  done
  [[ "${1:-}" == "--" ]] && shift
  harness_args=("$@")

  while [[ $# -gt 0 ]]; do
    case "$1" in
    --skip)
      list_args+=("$1" "${2:-}")
      shift
      ;;
    --exact) list_args+=("$1") ;;
    esac
    shift
  done

  local selected
  selected="$(cargo test "${cargo_args[@]}" -- --list --include-ignored ${list_args[@]+"${list_args[@]}"} |
    grep -c ': test$' || true)"
  if [[ "$selected" -eq 0 ]]; then
    echo "cargo_test_selected: no test matches: cargo test ${cargo_args[*]}" >&2
    return 1
  fi
  cargo test "${cargo_args[@]}" -- ${harness_args[@]+"${harness_args[@]}"}
}
