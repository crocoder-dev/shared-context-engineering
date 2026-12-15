# Generated OpenCode Plugin Registration

The generated-config pipeline has one canonical Pkl-authored source for OpenCode plugin registration used by SCE-managed plugins. The target is the OpenCode 2.x plugin loader (verified against OpenCode 2.5.1); OpenCode 1.x is not supported.

## OpenCode 2.x loading rules (verified)

- A plugin module must `export default { id, setup(ctx) }` (or `{ id, effect }`). A named-export module (the 1.x `Plugin` function shape) is rejected with `Plugin must export a default definition with an id and an effect or setup function`.
- A path entry in the config `plugins` array must be a **directory**; a file path is skipped with `configured plugin path must be a directory`. A directory without `package.json` loads its `index.ts`.
- Loose `.ts`/`.js` files and package directories directly under `.opencode/plugins/` are auto-discovered and load in alphabetical order, **before** configured entries. Configured entries load in array order.
- The legacy `plugin` key is still read and migrated by OpenCode, but `plugins` is the documented key.
- All load failures are WARN log lines only (no TUI/CLI error, `sce doctor` cannot observe them at runtime).
- Normal usage runs plugins inside the OpenCode background service (`opencode service status`); plugin changes take effect after `opencode service restart` or with `--standalone`.

## Source of truth

- `config/pkl/base/opencode.pkl` defines canonical `CanonicalOpenCodePluginRegistration` entries: `sce_bash_policy_plugin` (`./sce-plugins/sce-bash-policy`), `sce_agent_trace_plugin` (`./sce-plugins/sce-agent-trace`), and `sce_mutation_scope_plugin` (`./sce-plugins/sce-mutation-scope`).
- The registration scope is limited to SCE-generated OpenCode plugins emitted by this repository.

## Plugin order is load-bearing

- OpenCode runs tool hooks sequentially in plugin load order. A throw in `execute.before` skips every later plugin's `execute.before` **and** every `execute.after` for that call, so a scope Start opened by an earlier plugin would be orphaned by a later rejection.
- SCE plugins live in `.opencode/sce-plugins/`, outside the auto-discovered `.opencode/plugins/`, so they load as configured entries after every auto-discovered user plugin and in array order. `sceGeneratedOpenCodePlugins` lists `sce-mutation-scope` **last**, and the config merge (`cli/src/services/setup/config_merge.rs`) appends the SCE entries after every surviving user entry, so the installed order is `[<auto-discovered user plugins…>, <configured user plugins…>, sce-bash-policy, sce-agent-trace, sce-mutation-scope]`.
- `sce doctor` reports an installed `opencode.json` whose `plugins` array lists `./sce-plugins/sce-mutation-scope` anywhere other than last (`inspect_opencode_plugin_ordering_health`). See [../cli/opencode-mutation-scope-integration.md](../cli/opencode-mutation-scope-integration.md).

## Config merge and upgrade

- The merge folds a legacy `plugin` array into `plugins` (user entries first, legacy before current), drops SCE-owned entries (`./sce-plugins/sce-*` and the retired `./plugins/sce-*` file entries), removes the `plugin` key, and appends the generated SCE entries.
- Setup removes the retired file plugins `.opencode/plugins/sce-{bash-policy,agent-trace,mutation-scope}.ts` (`opencode_asset::RETIRED_PLUGIN_FILES`), which OpenCode 2.x would otherwise keep auto-discovering and rejecting.

## Renderer handoff

- `config/pkl/renderers/common.pkl` re-exports the canonical plugin list as `sceGeneratedOpenCodePlugins` and `sceGeneratedOpenCodePluginPathsJson`; OpenCode renderers consume these instead of hardcoding paths.
- `config/pkl/renderers/opencode-content.pkl` renders `opencodeConfig` with `plugins: ["./sce-plugins/sce-bash-policy", "./sce-plugins/sce-agent-trace", "./sce-plugins/sce-mutation-scope"]`.
- `config/pkl/generate.pkl` writes `config/.opencode/opencode.json` and copies each `config/lib/*-plugin/` source verbatim to `config/.opencode/sce-plugins/<name>/index.ts` beneath the temporary/`OUT_DIR` root.

## Claude boundary

- Claude does not consume the OpenCode plugin manifest surface. Claude agent-trace and bash-policy enforcement are generated `.claude/settings.json` command hooks that call `.claude/hooks/run-sce-or-show-install-guidance.sh` before `sce hooks` / `sce policy bash`, passing raw hook JSON on STDIN.
- OpenCode bash-policy enforcement delegates to the same Rust `sce policy bash` command through a thin generated plugin that runs it in the OpenCode location directory.

## Ownership and edit policy

- Treat `config/.opencode/opencode.json` and `config/.opencode/sce-plugins/` as ephemeral payload layouts. The repository must not contain those generated paths.
- When OpenCode plugin registration changes, edit canonical sources under `config/pkl/` and `config/lib/`, then inspect a temporary generation or Cargo `OUT_DIR` rather than patching generated manifests.
- Do not broaden this contract to third-party or user-supplied plugins without an explicit plan/task that defines new ownership and scope rules.

## Verification

- Run `nix run .#pkl-check-generated` and inspect an explicit temporary generation root when field-level review is needed.
- Runtime evidence for the loading rules: [../reports/harness-capabilities/opencode.md](../reports/harness-capabilities/opencode.md).

See also: [../overview.md](../overview.md), [../architecture.md](../architecture.md), [../glossary.md](../glossary.md)
