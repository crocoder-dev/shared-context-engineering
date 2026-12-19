# Bash Tool Policy Enforcement Contract

## Scope

Task `bash-tool-policy-enforcement` `T01` defines the canonical contract for repo-configured bash-tool command blocking.
This document is the implementation target for `T02` through `T08`.

In scope for this contract:

- config keys and schema shape in `.sce/config.json`
- deterministic command normalization and prefix matching rules
- custom blocked-command entries and built-in preset activation
- fixed preset-owned denial messages and overlap/conflict rules
- operator-visible block behavior and cross-target parity expectations
- explicit matching limitations for later implementation tasks

Out of scope for this contract task:

- Rust config parser implementation
- generated OpenCode or Claude enforcement assets
- setup/install wiring for new enforcement files

## Config surface contract

The blocked-command policy surface is owned by a nested policy namespace so future policy domains can live beside bash enforcement under one stable root:

```json
{
  "policies": {
    "bash": {
      "presets": ["forbid-git-commit", "use-nix-flake-over-cargo"],
      "custom": [
        {
          "id": "prefer-jj-status",
          "match": {
            "argv_prefix": ["git", "status"]
          },
          "message": "Use `jj status` instead of `git status`."
        },
        {
          "id": "block-rm",
          "match": {
            "argv_prefix": ["rm"]
          },
          "message": "This repository does not allow `rm` via the bash tool."
        }
      ]
    }
  }
}
```

`policies` is the stable top-level policy namespace.
This task defines only one child policy domain:

- `bash`: bash-tool command blocking policy

`policies.bash` contains exactly two optional keys:

- `presets`: array of preset IDs
- `custom`: array of custom policy entries, each with required `id`/`match`/`message` plus optional `satisfied_by` (see "Wrapper Exemption Extension" below)

If `policies` is absent, `policies.bash` is absent, or both arrays are omitted/empty, no bash-tool command policy blocks are active. No other `policies.*` domains are defined by this task; downstream work may add sibling policy domains later without reshaping the `policies.bash` contract.

## Validation contract

- `policies` must be a JSON object when present.
- Unknown top-level config keys outside the repo's approved config schema still fail validation.
- Unknown keys under `policies` fail validation.
- `policies.bash` must be a JSON object when present.
- Unknown keys under `policies.bash` fail validation.
- `presets` must be an array of unique strings.
- Each preset ID must be one of the built-in IDs defined in this contract.
- `custom` must be an array of objects.
- Each custom policy must contain exactly `id`, `match`, and `message`, plus optional `satisfied_by`.
- Custom `id` values must be unique within `custom` and must not collide with preset IDs.
- `message` must be a non-empty string.
- `match` must be an object containing exactly `argv_prefix`.
- `argv_prefix` must be a non-empty array of non-empty strings.
- `satisfied_by`, when present, must be an array of non-empty string arrays (each inner array non-empty, only non-empty strings); an empty prefix is a validation error.
- Exact duplicate custom `argv_prefix` values are invalid (ambiguous denial messages).
- `use-pnpm-over-npm` and `use-bun-over-npm` are mutually exclusive and fail validation if both are enabled.
- `forbid-git-all` and `forbid-git-commit` may both be enabled; this is valid but redundant.

## Matching model

### Normalized command shape

Policy evaluation operates on one normalized argv token list resolved from `policies.bash`.

Normalization rules are deterministic and intentionally limited:

1. Start from the bash-tool command string before execution.
2. Parse Bash with Tree-sitter and extract each command’s words.
3. If parsing fails, report incomplete analysis for that input. Active policies allow unresolved input by default. Set `SCE_BASH_STRICT=1` to block it. Definite denials from other inputs still apply.
4. Drop leading environment assignments like `FOO=bar`.
5. Unwrap these leading wrapper binaries only:
   - `env`
   - `/usr/bin/env` or `/bin/env`
   - `command`
   - `nohup`
   - `sudo`
6. After wrapper removal, normalize the executable token to its basename, so `/usr/bin/git` matches `git`.
7. Leave all remaining argv tokens unchanged and compare them case-sensitively.

Example normalized argv results:

- `git commit -m "msg"` -> `["git", "commit", "-m", "msg"]`
- `FOO=bar /usr/bin/git push` -> `["git", "push"]`
- `sudo npm install` -> `["npm", "install"]`

### Intentional limitations (original scope)

This contract does not require full shell parsing.
The enforcement layer only needs to reason about the single normalized argv produced by the rules above.

The following are intentionally out of scope for matching guarantees in this plan:

- alias expansion, functions, subshells, and process substitution
- parsing command intent from comments, heredocs, or multi-line scripts

## Tree-sitter command extraction

Inline requests and script checks use the same Bash grammar and Ascent policies. To inspect one file without executing it, run the following from the project whose policies should apply.

```bash
jq -Rs '{command: .}' < scripts/deploy.sh | sce policy bash --input normalized --output json
```

The normalized JSON adapter accepts multiline Bash in the existing `command` field. Its response includes the supplied source and can contain sensitive values. Inline and multiline requests use the same parse error handling.

Ascent resolves literal calls to the nearest function definition on each incoming branch, including definitions from sourced files. Function lookup precedes wrapper normalization. A branch without a matching definition still checks the external command. Shell functions and sourced files can change their caller’s working directory. Subshells, background jobs, pipeline stages, substitutions, nested shells and child scripts use separate scopes. Both branches of an if statement are inspected. The scanner retains possible directories after branches and conditional lists, up to 16. When branches define a function differently, the scanner retains the distinct bodies and checks each at a literal call. Each starts from the same caller scope. The scanner reports conditional bindings as uncertain because the branch actually taken is unknown. A later unconditional definition replaces the alternatives. Loops and case statements remain approximate.

### Local shell script calls

With active policies and a repository root, SCE reads literal file operands of `bash` and `sh`, direct paths such as `./deploy.sh` and `./deploy.bash`, and files referenced by `source` or `.`. It treats sh input as Bash syntax. It never executes a script. Claude and normalized requests can supply a `cwd` field. Otherwise the adapter uses the process directory. Codex passes its hook directory to the evaluator.

Examples include `bash -ex deploy.sh`, `bash -c -- 'git status'`, `env -i sh deploy.sh` and `cd -- scripts && ./deploy.sh`. A Bash syntax-only invocation such as `bash -n deploy.sh` or `bash -o noexec deploy.sh` does not inspect the file as an execution. The scanner treats `command -v` and `command -V` as lookups. The directory options `env -C`, `env --chdir` and `sudo -D` apply to the child only. Unsupported wrapper options and unresolved wrapper directories mark analysis incomplete. Option support is limited to common forms. The scanner does not reproduce shell expansion, PATH or CDPATH search, aliases, runtime-generated code, every wrapper option or full control-flow semantics. It may miss commands or report unreachable commands.

Canonical targets must be inside the repository. Linux uses a repository directory descriptor and openat2 with BENEATH and NO_SYMLINKS. Unix systems without that syscall walk components relative to directory descriptors with NOFOLLOW. Windows checks the final path of the open handle. The scanner checks regular-file status and size on the handle it reads. This cannot guarantee that files stay unchanged until execution.

### Incomplete analysis

Missing, dynamic, inaccessible, oversized or unparseable scripts, cycles and exhausted budgets produce an incomplete result. A hook emits a warning on stderr. Normalized JSON includes an optional `unresolved` array of reasons. OpenCode emits one console warning per incomplete response using these reasons. Known denials take precedence. With active policies, `SCE_BASH_STRICT=1` denies an otherwise allowed incomplete result with policy ID `incomplete-analysis`. The default permits the unresolved part. Strict mode covers detected uncertainty only.

The scanner caches parsed files per evaluation. Limits are 128 script references, 16 file levels, 48 nested evaluation levels, 256 KiB per file, 1 MiB cumulative file input including repeat visits, and 4096 nested statements. Set `SCE_BASH_MAX_DEPTH` or `SCE_BASH_MAX_FILE_BYTES` to lower the corresponding maximum. The parser limits syntax nesting to 128 levels.

Ascent propagates wrapper exemptions down invocation edges and denials back to the entry command. The first matching command in depth-first order wins. The response identifies the originating invocation and matched policy to avoid returning arguments from referenced files.

## Shell Operator Parsing Extension (2026-03)

The original contract intentionally excluded shell control operators (`|`, `&&`, `||`, `;`, `&`) from the matching model. A subsequent plan (`shell-operator-parsing`) extended the implementation to handle these operators:

**Extended behavior:**
- Commands are split into segments at shell control operators (`|`, `&&`, `||`, `;`, `&`)
- Each segment is normalized independently using the same normalization rules
- If ANY segment matches a blocking policy, the entire command is blocked
- This applies to both preset policies (e.g., `forbid-git-all`) and custom policies

**Implementation:** `cli/src/services/bash_policy.rs` owns the canonical Rust evaluator and the hidden `sce policy bash` command adapter for hook callers. The OpenCode plugin at `config/lib/bash-policy-plugin/opencode-bash-policy-plugin.ts` is a thin wrapper that delegates to `sce policy bash --input normalized --output json` via `spawnSync`, while generated Claude settings register a `PreToolUse` `Bash` command hook that calls `.claude/hooks/run-sce-or-show-install-guidance.sh` before `sce policy bash`; neither target contains independent policy logic. Both preserve original single-command behavior for commands without operators. Codex's `PreToolUse(Bash)` Codex-hook dispatch arm (`cli/src/services/hooks/codex/bash_policy.rs`) is a third caller, but reaches `evaluate_in_directory` through a direct in-process Rust call rather than the `sce policy bash` CLI adapter (it already runs inside the `sce` process as part of `sce hooks codex`), and returns Codex's own native `PreToolUse` deny response shape instead of Claude's. See [codex-integration-runtime.md](codex-integration-runtime.md).

**Examples:**
- `cat abc | git diff` with `forbid-git-all` -> blocked (segment "git diff" matches)
- `git status && npm install` with `forbid-git-all` -> blocked (segment "git status" matches)
- `ls; git push` with `forbid-git-commit` -> blocked (segment "git push" matches)
- `cat file | ls` with no git policies -> allowed (no segment matches git policies)

## Nested Shell Extension (2026-03)

The enforcement layer now also inspects a narrow set of nested command wrappers so repo policies still apply when commands are routed through shell entrypoints commonly used by Nix workflows.

**Extended behavior:**
- `nix ... -c <argv...>` and `nix ... --command <argv...>` unwrap to the nested argv after the `-c` or `--command` flag
- `sh -c "..."`, `bash -c "..."`, and combined short-option forms such as `bash -lc "..."` parse the nested command string into shell segments
- Nested parsing is recursive, so `nix develop -c sh -c 'cd cli && cargo fmt --check'` is evaluated against the inner `cargo fmt --check` argv
- Repo policy examples should distinguish verification from autofix: blocking `cargo test` or `cargo fmt --check` is compatible with still allowing direct `cargo fmt` when the repository keeps formatter autofix flows separate from verification
- If any nested segment matches a blocking policy, the full command is blocked

**Still out of scope:**
- shells or wrappers other than the explicit cases above
- arbitrary script files passed to shells without `-c`
- alias expansion and runtime generation of commands

## Wrapper Exemption Extension (2026-07)

A custom policy may declare an optional `satisfied_by` field: a list of wrapper argv prefixes that already satisfy the policy, so the policy does **not** fire when the matched command was unwrapped from one of those wrappers (e.g. a policy steering `rg` toward nix stays quiet for `nix shell nixpkgs#ripgrep -c rg ...` while still blocking a bare `rg`). Custom-policy-only; presets cannot declare satisfying wrappers. Full matching model, examples, and scope are documented in `context/sce/bash-policy-satisfied-by-wrapper-exemption.md`.

## Policy entry semantics

Every `policies.bash` entry matches by argv prefix.

- A full-binary block uses a one-token prefix such as `["git"]`.
- A narrower subcommand block uses a longer prefix such as `["git", "commit"]`.
- A policy matches when the normalized argv starts with the configured `argv_prefix` exactly.
- Matching is exact token equality only; no regex, glob, substring, or case-folding behavior is allowed.

Custom policy entries are repo-configured and own their own `message` text.

Built-in presets expand to one or more internal argv-prefix policy entries with repo-owned fixed messages.
Config does not support overriding a preset message while keeping the preset ID.

## Active-policy precedence

If multiple active policies match one normalized argv, the chosen denial is deterministic:

1. longest matching `argv_prefix`
2. custom policy over preset when prefix lengths tie
3. earlier custom entry order in config when multiple custom prefixes tie
4. preset catalog order defined in this contract when multiple preset prefixes tie

This allows a repository to add a narrower custom rule without redefining or mutating a built-in preset.

The embedded Ascent program in `cli/src/services/bash_policy.rs` evaluates all normalized segments together using command IDs, invocation edges and facts for its argv, enclosing wrappers, and active policy prefixes. It derives wrapper satisfaction, candidate denials, and a single selected denial using the precedence above (with active-entry index as the final stable tie-breaker). Rust owns syntax extraction, normalization, preset expansion, config validation, and hook responses. Segments are evaluated in encounter order and the first denial wins, regardless of the specificity of policies matching later segments. The `policies.bash` schema is unchanged. Tree-sitter is the sole parser for shell structure.

## Preset catalog

The initial preset catalog is fixed to these IDs and behaviors.

The canonical authored preset source lives at `config/pkl/base/bash-policy-presets.pkl` and is rendered to JSON by `config/pkl/generate.pkl` into generated target runtime assets at `lib/bash-policy-presets.json` so CLI validation and OpenCode enforcement share the same preset IDs, argv-prefix matchers, fixed messages, and conflict metadata.

### `forbid-git-all`

- Match prefixes: `["git"]`
- Denial message: `This repository blocks \`git\` via SCE bash-tool policy. Use \`jj\` or the repo-approved alternative instead.`

### `forbid-git-commit`

- Match prefixes:
  - `["git", "add"]`
  - `["git", "commit"]`
  - `["git", "push"]`
- Denial message: `This repository blocks direct \`git add\`, \`git commit\`, and \`git push\`. Use \`jj\` instead.`

### `use-pnpm-over-npm`

- Match prefixes: `["npm"]`
- Denial message: `This repository prefers \`pnpm\` over \`npm\`. Use \`pnpm\` instead.`

### `use-bun-over-npm`

- Match prefixes: `["npm"]`
- Denial message: `This repository prefers \`bun\` over \`npm\`. Use \`bun\` instead.`

### `use-nix-flake-over-cargo`

- Match prefixes: `["cargo"]`
- Denial message: `This repository prefers Nix flake entrypoints over direct \`cargo\` commands. Run Cargo through the documented \`nix develop\` / flake workflows instead.`

## Block behavior contract

Policy enforcement runs before the bash tool launches the command.

For a blocked command, the enforcement layer must:

- stop execution before any subprocess starts
- report that the command was blocked by policy
- identify the chosen policy ID
- surface the chosen policy message text exactly

For a non-matching command, enforcement must allow the bash tool to continue normally and must not inject unrelated warning text.

## Config reporting contract for downstream tasks

`T02` must treat `policies.bash` as a first-class validated config domain.
`sce config show` and `sce config validate` should expose:

- enabled preset IDs
- custom policy IDs, match prefixes, `satisfied_by` wrappers (when declared), and messages
- validation failures for unknown preset IDs, invalid custom entries, conflicting preset combinations, duplicate custom prefixes, and empty `satisfied_by` prefixes
- redundancy reporting for `forbid-git-all` plus `forbid-git-commit` without treating that pair as invalid

## Related files
- `context/sce/bash-policy-satisfied-by-wrapper-exemption.md` (full `satisfied_by` matching model)
- `context/plans/claude-bash-policy-rust-hook.md`
- `context/cli/config-precedence-contract.md`
- `config/pkl/base/bash-policy-presets.pkl`, `config/pkl/generate.pkl`
- `config/lib/bash-policy-plugin/opencode-bash-policy-plugin.ts`
- `cli/src/services/bash_policy.rs`, `cli/src/services/config/policy.rs`
