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

tmp_root="$(mktemp -d "${handoff_parent}/.sce-generated-input.XXXXXX")"
cleanup() {
  rm -rf "${tmp_root}"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

generated_input_root="${tmp_root}/generated-input"
"${producer}" "${repo_root}" "${generated_input_root}"

if diff -r -q "${generated_input_root}" "${handoff_root}" >/dev/null 2>&1; then
  printf 'Reusing unchanged CLI generated-input handoff at %s\n' "${handoff_root}"
else
  rm -rf "${handoff_root}"
  mv "${generated_input_root}" "${handoff_root}"
  printf 'Prepared CLI generated-input handoff at %s\n' "${handoff_root}"
fi
(
  cd "${repo_root}"
  SCE_CLI_GENERATED_INPUT_DIR="${handoff_root}" cargo "$@"
)
