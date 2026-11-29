#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/.." && pwd)"

if [ "$#" -eq 0 ]; then
  cat >&2 <<'EOF'
Usage: ./scripts/run-cli-cargo.sh <cargo-arguments...>

Examples:
  ./scripts/run-cli-cargo.sh build --manifest-path cli/Cargo.toml
  ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml setup
  ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings
  ./scripts/run-cli-cargo.sh install --path cli --locked
EOF
  exit 2
fi

if ! command -v cargo >/dev/null 2>&1; then
  printf 'cargo is required to run the CLI build.\n' >&2
  exit 1
fi

producer="${script_dir}/produce-cli-generated-input.sh"
if [ ! -x "${producer}" ]; then
  printf 'CLI generated-input producer is missing or not executable: %s\n' \
    "${producer}" >&2
  exit 1
fi

# Cargo fingerprints the handoff path and file mtimes through build.rs, so the
# handoff lives at a stable path and is only replaced when its content changes;
# a fresh path per run would recompile and relink the CLI on every invocation.
handoff_parent="${repo_root}/cli/target"
handoff_root="${handoff_parent}/sce-generated-input"
mkdir -p "${handoff_parent}"

# Concurrent invocations share the handoff, so one lock covers generation,
# comparison, replacement, and the Cargo run that consumes the handoff. The lock
# is a symlink whose target is the owner PID: creation is atomic on Linux and
# macOS, and a lock whose owner process no longer exists is stale.
lock_path="${handoff_parent}/sce-generated-input.lock"
lock_timeout_seconds=600
tmp_root=""
cleanup() {
  if [ -n "${tmp_root}" ]; then
    rm -rf "${tmp_root}"
  fi
  if [ "$(readlink "${lock_path}" 2>/dev/null)" = "$$" ]; then
    rm -f "${lock_path}"
  fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

waited_seconds=0
until ln -s "$$" "${lock_path}" 2>/dev/null; do
  owner="$(readlink "${lock_path}" 2>/dev/null)" || continue
  owner_alive=false
  case "${owner}" in
    ''|*[!0-9]*) ;;
    *) if kill -0 "${owner}" 2>/dev/null; then owner_alive=true; fi ;;
  esac
  if [ "${owner_alive}" = false ]; then
    if [ "$(readlink "${lock_path}" 2>/dev/null)" = "${owner}" ]; then
      printf 'Removing stale CLI generated-input lock from PID %s\n' "${owner}" >&2
      rm -f "${lock_path}"
    fi
    continue
  fi
  if [ "${waited_seconds}" -ge "${lock_timeout_seconds}" ]; then
    printf 'Timed out after %ss waiting for CLI generated-input lock %s held by PID %s.\n' \
      "${lock_timeout_seconds}" "${lock_path}" "${owner}" >&2
    printf 'Remove the lock only if that process is not a CLI Cargo wrapper invocation.\n' >&2
    exit 1
  fi
  if [ "${waited_seconds}" -eq 0 ]; then
    printf 'Waiting for CLI generated-input lock held by PID %s\n' "${owner}" >&2
  fi
  sleep 1
  waited_seconds=$((waited_seconds + 1))
done

tmp_root="$(mktemp -d "${handoff_parent}/.sce-generated-input.XXXXXX")"
generated_input_root="${tmp_root}/generated-input"
"${producer}" "${repo_root}" "${generated_input_root}"

handoff_status=1
if [ -e "${handoff_root}" ] || [ -L "${handoff_root}" ]; then
  handoff_status=0
  diff -r -q "${generated_input_root}" "${handoff_root}" >/dev/null || handoff_status=$?
fi
case "${handoff_status}" in
  0)
    printf 'Reusing unchanged CLI generated-input handoff at %s\n' "${handoff_root}"
    ;;
  1)
    rm -rf "${handoff_root}"
    mv "${generated_input_root}" "${handoff_root}"
    printf 'Prepared CLI generated-input handoff at %s\n' "${handoff_root}"
    ;;
  *)
    printf 'Failed to compare CLI generated-input handoff %s (diff exit %s).\n' \
      "${handoff_root}" "${handoff_status}" >&2
    exit 1
    ;;
esac
(
  cd "${repo_root}"
  SCE_CLI_GENERATED_INPUT_DIR="${handoff_root}" cargo "$@"
)
