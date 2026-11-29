#!/usr/bin/env bash
# Sequential Cargo build benchmark used by context/reports/cargo-build-optimization.md.
#
# Usage (from inside `nix develop`, repository root):
#   context/reports/cargo-build-optimization-bench.sh <config-label> <results.csv> [phases...]
#
# Environment:
#   BENCH_TARGET_DIR   Cargo target dir used for the run (deleted at start of clean phases).
#   BENCH_GEN_INPUT    Pre-produced generated-input handoff (scripts/produce-cli-generated-input.sh).
#   BENCH_ITERATIONS   Incremental iterations per phase (default 3).
#
# Phases (default: all, in this order):
#   clean-build noop-build impl-build test-nr-clean test-edit impl-test-nr noop-test-nr test-run clippy sizes
# Optional phase: switch (clean build, then test --no-run, then build again).
#
# Each measured command runs in its own transient systemd user scope so that the
# cgroup peak memory and the sampled anonymous-memory peak cover rustc, the linker
# and build scripts together. Disk writes are rusage block outputs (bytes the
# process tree dirtied in the page cache), not device-level writes.
set -euo pipefail

config="$1"
results="$2"
shift 2
phases=("$@")
if [ "${#phases[@]}" -eq 0 ]; then
  phases=(clean-build noop-build impl-build test-nr-clean test-edit impl-test-nr noop-test-nr test-run clippy sizes)
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cli="${repo_root}/cli"
target="${BENCH_TARGET_DIR:?set BENCH_TARGET_DIR}"
gen_input="${BENCH_GEN_INPUT:?set BENCH_GEN_INPUT}"
iterations="${BENCH_ITERATIONS:-3}"
gnu_time="$(command -v /run/current-system/sw/bin/time || command -v time)"

impl_file="${cli}/src/services/version/mod.rs"
test_file="${cli}/src/services/style.rs"

[ -f "${results}" ] || echo "config,phase,iteration,wall_s,user_s,sys_s,max_proc_rss_mb,cgroup_peak_mb,anon_peak_mb,writes_mb,exit" > "${results}"

measure() {
  local phase="$1" iteration="$2"
  shift 2
  local out
  out="$(mktemp)"
  systemd-run --user --scope -q -p MemoryAccounting=yes \
    env CARGO_TARGET_DIR="${target}" SCE_CLI_GENERATED_INPUT_DIR="${gen_input}" \
    bash -c '
      cg="/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)"
      peak_file="$1"; shift
      gnu_time="$1"; shift
      ( max=0; while :; do a=$(awk "/^anon /{print \$2}" "$cg/memory.stat"); [ "$a" -gt "$max" ] && max=$a && echo "$max" > "$peak_file.anon"; sleep 0.25; done ) &
      sampler=$!
      status=0
      "$gnu_time" -f "%e,%U,%S,%M,%O" -o "$peak_file.time" "$@" || status=$?
      kill "$sampler" 2>/dev/null || true
      cat "$cg/memory.peak" > "$peak_file.peak"
      echo "$status" > "$peak_file.status"
    ' _ "${out}" "${gnu_time}" "$@" >"${out}.log" 2>&1 || true
  local wall user sys rss oblk
  IFS=, read -r wall user sys rss oblk < <(grep -E '^[0-9.]+,' "${out}.time" | tail -1)
  local status anon peak
  status="$(cat "${out}.status" 2>/dev/null || echo 99)"
  anon="$(cat "${out}.anon" 2>/dev/null || echo 0)"
  peak="$(cat "${out}.peak" 2>/dev/null || echo 0)"
  awk -v c="${config}" -v p="${phase}" -v i="${iteration}" -v w="${wall}" -v u="${user}" -v s="${sys}" \
    -v r="${rss}" -v pk="${peak}" -v a="${anon}" -v o="${oblk}" -v st="${status}" \
    'BEGIN { printf "%s,%s,%s,%s,%s,%s,%.0f,%.0f,%.0f,%.0f,%s\n", c, p, i, w, u, s, r / 1024, pk / 1048576, a / 1048576, o * 512 / 1048576, st }' \
    | tee -a "${results}"
  if [ "${status}" != 0 ]; then
    tail -40 "${out}.log" >&2
  fi
  cp "${out}.log" "${results%.csv}-${config}-${phase}-${iteration}.log"
  rm -f "${out}" "${out}".*
}

bump_impl() {
  sed -i -E "s/\"failed to serialize version report to JSON[^\"]*\"/\"failed to serialize version report to JSON (bench $1)\"/" "${impl_file}"
}
bump_test() {
  sed -i -E "s/error_text_with_color_policy\(\"boom[^\"]*\", false\), \"boom[^\"]*\"/error_text_with_color_policy(\"boom-bench-$1\", false), \"boom-bench-$1\"/" "${test_file}"
}
restore_sources() {
  git -C "${repo_root}" checkout -- "${impl_file}" "${test_file}"
}
trap restore_sources EXIT

cd "${cli}"
cargo_cmd=(cargo)

for phase in "${phases[@]}"; do
  case "${phase}" in
    clean-build)
      rm -rf "${target}"
      measure clean-build 1 "${cargo_cmd[@]}" build ;;
    noop-build)
      measure noop-build 1 "${cargo_cmd[@]}" build ;;
    impl-build)
      for i in $(seq 1 "${iterations}"); do bump_impl "b${i}"; measure impl-build "${i}" "${cargo_cmd[@]}" build; done ;;
    test-nr-clean)
      rm -rf "${target}"
      measure test-nr-clean 1 "${cargo_cmd[@]}" test --no-run ;;
    test-edit)
      for i in $(seq 1 "${iterations}"); do bump_test "t${i}"; measure test-edit "${i}" "${cargo_cmd[@]}" test --no-run; done ;;
    impl-test-nr)
      for i in $(seq 1 "${iterations}"); do bump_impl "tn${i}"; measure impl-test-nr "${i}" "${cargo_cmd[@]}" test --no-run; done ;;
    noop-test-nr)
      measure noop-test-nr 1 "${cargo_cmd[@]}" test --no-run ;;
    test-run)
      restore_sources
      measure test-run 1 "${cargo_cmd[@]}" test ;;
    clippy)
      measure clippy 1 "${cargo_cmd[@]}" clippy --all-targets ;;
    switch)
      rm -rf "${target}"
      measure switch-build 1 "${cargo_cmd[@]}" build
      measure switch-test-nr 1 "${cargo_cmd[@]}" test --no-run
      measure switch-rebuild 1 "${cargo_cmd[@]}" build
      echo "switch_target_mb=$(du -sm "${target}" | cut -f1)" | tee -a "${results%.csv}-sizes.txt" ;;
    sizes)
      {
        echo "## ${config}"
        echo "target_total_mb=$(du -sm "${target}" | cut -f1)"
        echo "debug_deps_mb=$(du -sm "${target}/debug/deps" | cut -f1)"
        echo "debug_incremental_mb=$(du -sm "${target}/debug/incremental" 2>/dev/null | cut -f1 || echo 0)"
        echo "debug_build_mb=$(du -sm "${target}/debug/build" | cut -f1)"
        echo "sce_bin_mb=$(du -m --apparent-size "${target}/debug/sce" | cut -f1)"
        echo "linked_executables:"
        find "${target}/debug/deps" -maxdepth 1 -type f \( -executable -o -name '*.so' \) ! -name '*.d' -printf '  %s %f\n' \
          | awk '{printf "  %.1fMB %s\n", $1/1048576, $2}' | sort -k2
        echo "incremental_dirs:"
        du -sm "${target}"/debug/incremental/* 2>/dev/null | sed 's/^/  /' || true
      } | tee -a "${results%.csv}-sizes.txt" ;;
    *) echo "unknown phase ${phase}" >&2; exit 2 ;;
  esac
done
