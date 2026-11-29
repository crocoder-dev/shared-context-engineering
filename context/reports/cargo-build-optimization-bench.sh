#!/usr/bin/env bash
# Sequential Cargo build benchmark used by context/reports/cargo-build-optimization.md.
#
# Usage (from inside `nix develop`, repository root, Linux with systemd user session):
#   context/reports/cargo-build-optimization-bench.sh <config-label> <results.csv> [phases...]
#
# Environment:
#   BENCH_TARGET_DIR   Dedicated Cargo target dir owned by this script. It must be an
#                      absolute path outside the repository that either does not exist
#                      or was created by this script (contains .sce-cargo-bench-target).
#                      It is wiped at the start of clean phases.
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
# process tree dirtied in the page cache), not device-level writes. Memory figures
# that could not be collected are recorded as NA. The run stops at the first
# failing measured command.
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "usage: $0 <config-label> <results.csv> [phases...]" >&2
  exit 2
fi
config="$1"
results="$2"
shift 2
phases=("$@")
if [ "${#phases[@]}" -eq 0 ]; then
  phases=(clean-build noop-build impl-build test-nr-clean test-edit impl-test-nr noop-test-nr test-run clippy sizes)
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
cli="${repo_root}/cli"
target="${BENCH_TARGET_DIR:?set BENCH_TARGET_DIR}"
gen_input="${BENCH_GEN_INPUT:?set BENCH_GEN_INPUT}"
iterations="${BENCH_ITERATIONS:-3}"
target_marker=".sce-cargo-bench-target"

impl_file="${cli}/src/services/version/mod.rs"
test_file="${cli}/src/services/style.rs"

die() {
  echo "bench: $*" >&2
  exit 1
}

gnu_time=/run/current-system/sw/bin/time
[ -x "${gnu_time}" ] || gnu_time=/usr/bin/time
[ -x "${gnu_time}" ] || die "GNU time not found"
command -v systemd-run >/dev/null || die "systemd-run not found"

for file in "${impl_file}" "${test_file}"; do
  if ! git -C "${repo_root}" diff --quiet -- "${file}" \
    || ! git -C "${repo_root}" diff --cached --quiet -- "${file}"; then
    die "refusing to run: ${file} has staged or unstaged modifications"
  fi
done

validate_target() {
  case "${target}" in
    /) die "BENCH_TARGET_DIR is not a dedicated directory: ${target}" ;;
    /*) ;;
    *) die "BENCH_TARGET_DIR must be an absolute path: ${target}" ;;
  esac
  case "/${target}/" in
    */./*|*/../*) die "BENCH_TARGET_DIR must not contain . or .. components: ${target}" ;;
  esac
  [ ! -L "${target}" ] || die "BENCH_TARGET_DIR must not be a symlink: ${target}"
  local parent resolved
  parent="$(dirname "${target}")"
  [ -d "${parent}" ] || die "BENCH_TARGET_DIR parent does not exist: ${parent}"
  resolved="$(cd "${parent}" && pwd -P)/$(basename "${target}")"
  [ "${resolved}" = "${target%/}" ] || die "BENCH_TARGET_DIR must not contain symlinked components: ${target}"
  case "${resolved}" in
    /|"${HOME%/}") die "BENCH_TARGET_DIR is not a dedicated directory: ${target}" ;;
  esac
  case "${repo_root}/" in
    "${resolved}"/*) die "BENCH_TARGET_DIR must not be the repository root or one of its ancestors: ${target}" ;;
  esac
  case "${resolved}/" in
    "${repo_root}"/*) die "BENCH_TARGET_DIR must be outside the repository (not cli/target or another in-tree directory): ${target}" ;;
  esac
  if [ -e "${resolved}" ]; then
    [ -d "${resolved}" ] || die "BENCH_TARGET_DIR is not a directory: ${target}"
    [ -f "${resolved}/${target_marker}" ] \
      || die "BENCH_TARGET_DIR exists but was not created by this script (missing ${target_marker}): ${target}"
  fi
  target="${resolved}"
}

reset_target() {
  validate_target
  if [ -e "${target}" ]; then
    rm -rf "${target}"
  fi
  mkdir "${target}"
  touch "${target}/${target_marker}"
}

validate_target
if [ ! -e "${target}" ]; then
  mkdir "${target}"
  touch "${target}/${target_marker}"
fi

backup_dir="$(mktemp -d)"
cp -p "${impl_file}" "${backup_dir}/impl"
cp -p "${test_file}" "${backup_dir}/test"
restore_sources() {
  cmp -s "${backup_dir}/impl" "${impl_file}" || cp "${backup_dir}/impl" "${impl_file}"
  cmp -s "${backup_dir}/test" "${test_file}" || cp "${backup_dir}/test" "${test_file}"
}
on_exit() {
  restore_sources
  rm -rf "${backup_dir}"
}
trap on_exit EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

[ -f "${results}" ] || echo "config,phase,iteration,wall_s,user_s,sys_s,max_proc_rss_mb,cgroup_peak_mb,anon_peak_mb,writes_mb,exit" > "${results}"

measure() {
  local phase="$1" iteration="$2"
  shift 2
  local out log
  out="$(mktemp)"
  log="${results%.csv}-${config}-${phase}-${iteration}.log"
  # shellcheck disable=SC2016 # the inner script expands its own variables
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
      cat "$cg/memory.peak" > "$peak_file.peak" || true
      echo "$status" > "$peak_file.status"
    ' _ "${out}" "${gnu_time}" "$@" >"${out}.log" 2>&1 || true
  cp "${out}.log" "${log}"

  local status
  status="$(cat "${out}.status" 2>/dev/null || echo missing)"
  if [ "${status}" != 0 ]; then
    tail -40 "${log}" >&2
    rm -f "${out}" "${out}".*
    die "${phase} iteration ${iteration} failed (status ${status}); full log: ${log}"
  fi

  local time_line wall user sys rss oblk anon peak
  time_line="$(grep -E '^[0-9.]+,[0-9.]+,[0-9.]+,[0-9]+,[0-9]+$' "${out}.time" 2>/dev/null | tail -1 || true)"
  [ -n "${time_line}" ] || { rm -f "${out}" "${out}".*; die "${phase} iteration ${iteration}: GNU time output missing; log: ${log}"; }
  IFS=, read -r wall user sys rss oblk <<<"${time_line}"
  anon="$(cat "${out}.anon" 2>/dev/null || true)"
  peak="$(cat "${out}.peak" 2>/dev/null || true)"
  awk -v c="${config}" -v p="${phase}" -v i="${iteration}" -v w="${wall}" -v u="${user}" -v s="${sys}" \
    -v r="${rss}" -v pk="${peak}" -v a="${anon}" -v o="${oblk}" -v st="${status}" '
    function mb(v, div) { return v ~ /^[0-9]+$/ ? sprintf("%.0f", v / div) : "NA" }
    BEGIN { printf "%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n", c, p, i, w, u, s, mb(r, 1024), mb(pk, 1048576), mb(a, 1048576), mb(o, 2048), st }' \
    | tee -a "${results}"
  rm -f "${out}" "${out}".*
}

require_rebuilt() {
  local phase="$1" iteration="$2"
  grep -q 'Compiling shared-context-engineering' "${results%.csv}-${config}-${phase}-${iteration}.log" \
    || die "${phase} iteration ${iteration} did not recompile SCE; the source edit had no effect"
}

edit_source() {
  local file="$1" expression="$2" expected="$3"
  local before
  before="$(cksum < "${file}")"
  sed -i -E "${expression}" "${file}"
  grep -qF "${expected}" "${file}" || die "source edit did not apply to ${file}"
  [ "$(cksum < "${file}")" != "${before}" ] || die "source edit left ${file} unchanged"
}
bump_impl() {
  edit_source "${impl_file}" \
    "s/\"failed to serialize version report to JSON[^\"]*\"/\"failed to serialize version report to JSON (bench $1)\"/" \
    "\"failed to serialize version report to JSON (bench $1)\""
}
bump_test() {
  edit_source "${test_file}" \
    "s/error_text_with_color_policy\(\"boom[^\"]*\", false\), \"boom[^\"]*\"/error_text_with_color_policy(\"boom-bench-$1\", false), \"boom-bench-$1\"/" \
    "error_text_with_color_policy(\"boom-bench-$1\", false), \"boom-bench-$1\""
}

cd "${cli}"
cargo_cmd=(cargo)

for phase in "${phases[@]}"; do
  case "${phase}" in
    clean-build)
      reset_target
      measure clean-build 1 "${cargo_cmd[@]}" build ;;
    noop-build)
      measure noop-build 1 "${cargo_cmd[@]}" build ;;
    impl-build)
      for i in $(seq 1 "${iterations}"); do
        bump_impl "b${i}"; measure impl-build "${i}" "${cargo_cmd[@]}" build; require_rebuilt impl-build "${i}"
      done ;;
    test-nr-clean)
      reset_target
      measure test-nr-clean 1 "${cargo_cmd[@]}" test --no-run ;;
    test-edit)
      for i in $(seq 1 "${iterations}"); do
        bump_test "t${i}"; measure test-edit "${i}" "${cargo_cmd[@]}" test --no-run; require_rebuilt test-edit "${i}"
      done ;;
    impl-test-nr)
      for i in $(seq 1 "${iterations}"); do
        bump_impl "tn${i}"; measure impl-test-nr "${i}" "${cargo_cmd[@]}" test --no-run; require_rebuilt impl-test-nr "${i}"
      done ;;
    noop-test-nr)
      measure noop-test-nr 1 "${cargo_cmd[@]}" test --no-run ;;
    test-run)
      restore_sources
      measure test-run 1 "${cargo_cmd[@]}" test ;;
    clippy)
      measure clippy 1 "${cargo_cmd[@]}" clippy --all-targets ;;
    switch)
      reset_target
      measure switch-build 1 "${cargo_cmd[@]}" build
      measure switch-test-nr 1 "${cargo_cmd[@]}" test --no-run
      measure switch-rebuild 1 "${cargo_cmd[@]}" build
      echo "switch_target_mb=$(du -sm "${target}" | cut -f1)" | tee -a "${results%.csv}-sizes.txt" ;;
    sizes)
      {
        echo "## ${config}"
        echo "target_total_mb=$(du -sm "${target}" | cut -f1)"
        echo "debug_deps_mb=$(du -sm "${target}/debug/deps" | cut -f1)"
        echo "debug_incremental_mb=$(du -sm "${target}/debug/incremental" 2>/dev/null | cut -f1 || echo NA)"
        echo "debug_build_mb=$(du -sm "${target}/debug/build" | cut -f1)"
        echo "sce_bin_mb=$(du -m --apparent-size "${target}/debug/sce" | cut -f1)"
        echo "linked_executables:"
        find "${target}/debug/deps" -maxdepth 1 -type f \( -executable -o -name '*.so' \) ! -name '*.d' -printf '  %s %f\n' \
          | awk '{printf "  %.1fMB %s\n", $1/1048576, $2}' | sort -k2
        echo "incremental_dirs:"
        du -sm "${target}"/debug/incremental/* 2>/dev/null | sed 's/^/  /' || true
      } | tee -a "${results%.csv}-sizes.txt" ;;
    *) die "unknown phase ${phase}" ;;
  esac
done
