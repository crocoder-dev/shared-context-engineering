# edict

From `cli/`, run `cargo build -p edict --locked` or `cargo test -p edict --locked`.
These commands skip the SCE build script and generated configuration.

The private workspace member points at `cli/src/edict/mod.rs`. SCE compiles
the same files as a module so its Cargo package remains self-contained.
Keep the engine dependencies in sync with `cli/Cargo.toml`.

SCE resolves configuration, expands presets, reads environment variables
and renders hook responses. The engine analyzes Bash commands and scripts
using the supplied rules, working directory, repository root and limits.
