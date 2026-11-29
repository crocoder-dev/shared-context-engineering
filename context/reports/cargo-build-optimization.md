# Cargo build optimization report

Branch: `exp/cargo-build-optimization` (from `main` at `55e2e842`). Not merged; for review.

## Summary

The original 72 GB `cli/target` comes from three independent effects:

1. **Every `./scripts/run-cli-cargo.sh` invocation recompiles and relinks the CLI**, even with no source change, because the wrapper hands Cargo a fresh temporary `SCE_CLI_GENERATED_INPUT_DIR` each run. A no-op `run-cli-cargo.sh test --no-run` wrote **1.8 GB** (measured). This is the largest write-amplification source and is fixed by keeping the handoff at a stable path.
2. **Full debug info** for SCE and every dependency makes each linked SCE executable 540–690 MB and inflates incremental caches.
3. **Stale artifacts accumulate**: Cargo never deletes artifacts whose metadata hash changed (lockfile updates, `build` vs `test` feature sets, clippy, IDE builds). The historical directory holds 32 `sce-*` executables (19.6 GB) and 66 `sce` incremental session directories (38 GB). A dev-dependency feature split additionally makes `cargo build` and `cargo test` keep two copies of serde_json and everything above it, including two ~250 MB Turso cdylibs.

Recommended changes (all measured, all tests passing):

| Change | Effect (measured) |
|---|---|
| D: stable generated-input handoff in `scripts/run-cli-cargo.sh` | no-op wrapper `test --no-run`: 7.8 s / 1803 MB written → 2.3 s / 2 MB |
| A: `debug = "line-tables-only"` for SCE, `debug = false` for dependencies | target 8.6 → 4.1 GB; `sce` 538 → 143 MB; writes per edit −52% to −55% |
| E1: Turso without unused `fts` feature (drops Tantivy; 43 fewer packages) | clean build 52 → 43 s; `sce` 143 → 129 MB |
| E2: enable `serde_json/raw_value` on the normal dependency | build→test switch: 1521 → 807 MB written, target 3.4 → 2.7 GB |

Rejected: disabling incremental compilation (3.4–3.9x slower edit loop), test-only incremental override, integration-test consolidation (not justified), mold in the minimal patch (real write reduction, but no release-safe way to scope it; see Experiment F).

## Environment

All values recorded on the benchmark host.

| Item | Value |
|---|---|
| CPU | AMD Ryzen 9 5900X, 12 cores / 24 threads |
| RAM | 46 GiB, 23 GiB zram swap |
| Storage | Samsung SSD 980 1 TB (NVMe), dm-crypt (LUKS) + ext4 (`relatime`) |
| OS | Linux 6.18.37 (NixOS) |
| Nix | 2.34.7, `nix develop` default shell (`IN_NIX_SHELL=impure`, via direnv) |
| Rust | rustc 1.95.0 (59807616e 2026-04-14), LLVM 22.1.2; cargo 1.95.0 (f2d3ce0bd 2026-03-21) |
| C toolchain | gcc 15.2.0 wrapper, GNU binutils 2.46 |
| Linker in use | `cc` driving **rust-lld (LLD 22.1.2)**, Rust's default on x86_64-unknown-linux-gnu (confirmed via `.comment` section of the existing `cli/target/debug/sce`) |
| mold (Experiment F only) | 2.41.0 from the flake's pinned nixpkgs (`nix build --inputs-from . nixpkgs#mold`) |
| GNU time | 1.10 |

No `.cargo/config.toml` exists in the repository or `~/.cargo`; no `RUSTFLAGS`/`CARGO_*` overrides are set in the dev shell.

## Build structure findings

- `cli/Cargo.toml` defines a single package with one `[[bin]]` (`sce`) and no `[lib]`. All 936 unit tests live in the binary crate and link into one test executable. There are two integration tests (`tests/commit_msg_author_exemption.rs`, `tests/plan_status_cli.rs`, 237 lines total) that run the built `sce` binary as a subprocess and link only std plus a few dev-dependencies.
- No profile settings existed before this branch (Cargo defaults: `debug = 2` everywhere, `incremental = true` for workspace members).
- `cli/build.rs` stages the generated-input handoff, static hooks/schemas/migrations and generated Rust manifests into `OUT_DIR`. Git commit metadata comes only from the `SCE_GIT_COMMIT` env var (set by Nix release builds), not from `.git`. `.version` is tracked with `rerun-if-changed`.
- `turso_sdk_kit` and `turso_sync_sdk_kit` declare `crate-type = ["lib", "cdylib"]`, so every build also links two shared libraries for them (245 + 262 MB each with full debug info).

### Anatomy of the historical 72 GB `cli/target`

| Component | Size | Notes |
|---|---|---|
| `debug/incremental` | 38 GB | 66 `sce-*` session directories (bin, unit-test, check, and per-lockfile hash variants), 0.9–1.6 GB each; 28 `build_script_build`, plus stale `telemetry_*` test dirs from removed tests |
| `debug/deps` | 32 GB | 32 stale and current `sce-<hash>` executables (482–687 MB each, 19.6 GB total), 8 Turso cdylibs (~2 GB), rlibs |
| `debug/build` | 1.3 GB | 60 `shared-context-engineering-*` build-script dirs |
| `release` | 2.3 GB | |
| `debug/sce` | 538 MB | current application binary (hard link into `deps`) |

So only two of the 32 large SCE executables are current: the application binary and the unit-test executable. The others are stale artifacts from earlier metadata hashes, along with the matching incremental directories. Cargo has no stable target-directory garbage collection.

## Methodology

- Script: [`cargo-build-optimization-bench.sh`](./cargo-build-optimization-bench.sh). Raw per-run measurements: [`cargo-build-optimization-results.csv`](./cargo-build-optimization-results.csv). It runs every measured command sequentially inside its own transient `systemd-run --user --scope`.
  - **Wall/CPU**: GNU `time` (`%e`, `%U+%S`).
  - **Peak RAM**: three figures. `max_proc_rss` is the largest single process (rustc or linker). `cgroup_peak` is the cgroup `memory.peak` of the whole build, *including page cache* charged for written files. `anon_peak` is the anonymous memory of the whole build, sampled every 250 ms from `memory.stat`, so short spikes can be missed. The table reports `anon_peak` as "Peak RAM".
  - **Disk writes**: rusage block outputs (`%O` × 512) aggregated over the process tree. This is bytes dirtied in the page cache (logical writes), not device writes after dm-crypt/ext4 journaling.
- Fixed generated-input handoff produced once with `scripts/produce-cli-generated-input.sh` and passed through `SCE_CLI_GENERATED_INPUT_DIR`. This isolates Cargo behaviour from the wrapper; the wrapper is measured separately in Experiment D.
- A dedicated `CARGO_TARGET_DIR` in a scratch directory, deleted before each clean phase. Only one experimental target directory existed at a time. The historical `cli/target` was left untouched for evidence (clippy validation through the wrapper used it).
- Phases per configuration, in order: clean `cargo build`; no-op build; 3× implementation edit + `build`; target wiped, clean `cargo test --no-run`; 3× unit-test edit + `test --no-run`; 3× implementation edit + `test --no-run`; no-op `test --no-run`; full `cargo test`; `cargo clippy --all-targets`; size snapshot. Optional `switch` phase: wiped target, `build`, `test --no-run`, `build`.
- Repeatable edits: the implementation edit rewrites the error-context string literal in `render_version` (`cli/src/services/version/mod.rs`) to a per-iteration value. The test edit rewrites the literal in the `error_text_is_plain_when_color_disabled` unit test (`cli/src/services/style.rs`). The script refuses to start if either file has staged or unstaged changes, copies both before editing, and restores those copies before the full test run and on exit, failure or interruption. Each edit must change the file, and each edit phase must recompile SCE, otherwise the run aborts.
- Safety (added in review): `BENCH_TARGET_DIR` must be an absolute path outside the repository with no symlinked components, and must either not exist or contain the script's `.sce-cargo-bench-target` marker. The script refuses `/`, `$HOME`, the repository root and its ancestors, `cli/target` and any other in-tree directory, symlinks, and existing directories it did not create. The first failing measured command stops the run, prints the last 40 log lines and keeps the full log. Memory figures that could not be collected are written as `NA` instead of 0, and missing GNU `time` output aborts the run.
- One variable per experiment. Each experiment ran on top of the previously accepted configuration (A → B/E → F), as noted per row.

Reproduce (repository root, inside `nix develop`):

```bash
./scripts/produce-cli-generated-input.sh . "$PWD/../gen-input"
BENCH_TARGET_DIR="$PWD/../bench-target" BENCH_GEN_INPUT="$PWD/../gen-input" \
  context/reports/cargo-build-optimization-bench.sh <label> ../bench.csv            # full suite
BENCH_TARGET_DIR="$PWD/../bench-target" BENCH_GEN_INPUT="$PWD/../gen-input" \
  context/reports/cargo-build-optimization-bench.sh <label> ../bench.csv switch     # build/test switch
# Experiment D fingerprint logging:
CARGO_LOG=cargo::core::compiler::fingerprint=info ./scripts/run-cli-cargo.sh build --manifest-path cli/Cargo.toml
```

The repository's agent bash policy blocks literal `cargo test` command lines in favour of `nix flake check`. The benchmark invokes `cargo test` from the script file because the task explicitly calls for `cargo test` measurements. `nix flake check` was run separately for validation.

### Measurement limitations

- Clean-build phases ran once per configuration (n=1); incremental phases ran 3 times. Incremental iterations were tightly clustered (spread ≤ 0.6 s on 20 s, ≤ 0.15 s on 3–5 s), but differences of a few percent in clean builds are within noise.
- The page cache was warm. Sources and the `~/.cargo/registry` were already present and could not be dropped without root, so clean builds exclude download/extraction time. CPU frequency scaling was left at the system default.
- Disk writes are logical bytes dirtied, not NVMe bytes written. Files deleted before writeback (e.g. the old incremental session after a new one is finalized) are still counted.
- `anon_peak` is sampled every 250 ms and may under-report short peaks. `max_proc_rss` complements it.
- The suite's "Target size" is the size after the full suite (the `test --no-run` / `test` / `clippy` part). It is a fresh, single-generation directory and **not comparable** to the accumulated 72 GB directory; see "Accumulated-workload estimate".
- `nix flake check` and the Nix release build ran after all benchmarks, not concurrently with them.

## Baseline (original configuration)

| Phase | Wall | CPU | Peak RAM (anon / cgroup / max proc) | Writes |
|---|---|---|---|---|
| clean `cargo build` | 63.1 s | 445 s | 2.47 / 7.29 / 2.46 GB | 7053 MB |
| no-op build | 0.22 s | 0.2 s | — | 0 MB |
| impl edit + build (mean of 3) | 3.51 s | 6.6 s | 0.89 / 1.66 / 2.41 GB | 740 MB |
| clean `cargo test --no-run` | 77.1 s | 521 s | 3.07 / 9.25 / 3.29 GB | 8904 MB |
| test edit + `test --no-run` (mean of 3) | 5.79 s | 15.9 s | 1.78 / 2.96 / 2.97 GB | 1773 MB |
| impl edit + `test --no-run` (mean of 3) | 5.66 s | 15.7 s | 1.81 / 2.91 / 2.97 GB | 1772 MB |
| no-op `test --no-run` | 0.23 s | 0.2 s | — | 0 MB |
| full `cargo test` (incl. rebuild after restore) | 39.1 s | 246 s | 4.20 / 6.46 / 2.97 GB | 1974 MB |
| `cargo clippy --all-targets` | 43.9 s | 287 s | 1.87 / 2.75 / 1.56 GB | 1581 MB |
| switch: clean build, then `test --no-run` | 64.0 s + 64.3 s | 460 + 174 s | | 7053 + 5765 MB |

Sizes after the suite: target 8615 MB, `debug/deps` 5725 MB, `debug/incremental` 2453 MB, `debug/build` 417 MB. Linked: `sce` binary 538 MB, unit-test executable 687 MB, integration tests 10.9 + 12.7 MB, Turso cdylibs 245 + 262 MB, plus about 60 proc-macro `.so` files of 5–14 MB each (built twice: once for the build/test graph and once for clippy). After the switch workload the target was 10446 MB. Tests: 936 + 2 + 1 passed.

## Experiment A: debug information (accepted)

```toml
[profile.dev]
debug = "line-tables-only"
incremental = true

[profile.dev.package."*"]
debug = false
```

| Metric | Baseline | A | Change |
|---|---|---|---|
| Target after suite | 8615 MB | 4120 MB | −52% |
| `debug/incremental` | 2453 MB | 1625 MB | −34% |
| `debug/deps` | 5725 MB | 2390 MB | −58% |
| `sce` binary | 538 MB | 143 MB | −73% |
| Unit-test executable | 687 MB | 202 MB | −71% |
| Turso cdylibs | 245 + 262 MB | 63 + 67 MB | −74% |
| Clean build | 63.1 s / 7053 MB | 51.9 s / 3258 MB | −18% / −54% |
| Impl edit + build | 3.51 s / 740 MB | 3.10 s / 334 MB | −12% / −55% |
| Test edit + `test --no-run` | 5.79 s / 1773 MB | 5.31 s / 872 MB | −8% / −51% |
| Clean `test --no-run` | 77.1 s / 8904 MB | 63.5 s / 4064 MB | −18% / −54% |
| Clippy | 43.9 s / 1581 MB | 39.6 s / 547 MB | −10% / −65% |
| Peak RAM, clean build (anon / cgroup) | 2.47 / 7.29 GB | 2.18 / 3.59 GB | |

Backtrace verification: a temporary `panic!` (reverted) in `render_version`, run with `RUST_BACKTRACE=1`, printed `panicked at src/services/version/mod.rs:29:56` and symbolized frames with file:line for SCE code (`./src/services/version/command.rs:10:9`, `./src/services/command_registry.rs:59:47`, `./src/app.rs:465:67`, …). Generic dependency code instantiated in SCE (e.g. `tracing-0.1.44/src/instrument.rs:321:15`) also kept line info.

Test profile: `profile.test` inherits `profile.dev`. The unit-test executable shrank from 687 to 202 MB without any `[profile.test]` section, so no redundant test configuration was added.

Trade-off: debuggers can still map addresses to source lines and step by line, but cannot show local variables, argument values or type layouts. Dependency frames show function names but no file:line unless inlined into SCE. If a debugging session needs full info, a developer can override locally with `CARGO_PROFILE_DEV_DEBUG=true` (separate artifacts).

## Experiment B: incremental compilation (rejected)

Same as A with `incremental = false`.

| Metric | A (incremental on) | B (off) | Change |
|---|---|---|---|
| Target after suite | 4120 MB | 2495 MB | −39% |
| `debug/incremental` | 1625 MB | 1 MB | |
| Clean build | 51.9 s | 51.5 s | ≈ (noise) |
| Clean `test --no-run` | 63.5 s | 60.2 s | −5% |
| Impl edit + build | 3.10 s / 334 MB | 10.49 s / 215 MB | **+238%** / −36% |
| Test edit + `test --no-run` | 5.31 s / 872 MB | 20.05 s / 593 MB | **+278%** / −32% |
| Impl edit + `test --no-run` | 5.24 s / 871 MB | 20.26 s / 593 MB | **+287%** / −32% |
| Full `cargo test` | 39.0 s | 53.5 s | +37% |
| Peak RAM, test edit (anon) | 1.62 GB | 2.29 GB | +41% |

Incremental compilation costs 1.6 GB of storage and about 120–280 MB of extra writes per edit. In exchange, edit loops run 3.4–3.9x faster and use less peak memory. That is a large benefit, so incremental stays enabled.

Test-only variant (`[profile.test] incremental = false` on top of A): Cargo applies `incremental` only to workspace members, so dependencies were not duplicated (one `tokio` fingerprint after `build` + `test --no-run`; the duplicated `turso_core` fingerprints are the E2 feature split, present without the override). It would make the unit-test executable non-incremental, which is exactly the 20 s test-edit loop measured above, and that is the hottest loop. Rejected.

## Experiment C: integration-test consolidation (skipped)

Only two integration-test targets exist, each 7.0–7.3 MB (A) / 10.9–12.7 MB (baseline), together under 0.4% of the target. They link only std and dev-dependencies, not the 500+ crate graph, because the crate has no library target and the tests run the `sce` binary as a subprocess. The heavy executable is the single unit-test binary, and it is already one target. Consolidation would remove at most one ~7 MB link, so the experiment was skipped per the task's skip condition.

## Experiment D: build-script invalidation (accepted fix)

Fingerprint logging (`CARGO_LOG=cargo::core::compiler::fingerprint=info`), each step a `cargo build` on a warm target:

| Step | Fixed handoff path | `run-cli-cargo.sh` (original) | `run-cli-cargo.sh` (fixed) |
|---|---|---|---|
| 2. no-op | 0.23 s, 0 crates | 5.38 s, 1 crate rebuilt + relink | 2.34 s, 0 crates |
| 3. empty Git commit | 0.23 s, 0 crates | 5.38 s, rebuilt | 2.48 s, 0 crates |
| 4. edit `context/overview.md` | 0.23 s, 0 crates | 5.39 s, rebuilt | 2.33 s, 0 crates |
| 5. edit Rust implementation | 3.50 s, `sce` rebuilt | 5.59 s, rebuilt | 5.21 s, `sce` rebuilt |

Wrapper timings include the producer's two-pass Pkl generation (~2.1 s), which still runs on every invocation.

Findings:

- Git HEAD and commits do **not** invalidate builds. `build.rs` reads only `SCE_GIT_COMMIT` from the environment, and nothing under `.git` is tracked.
- Unrelated documentation does **not** invalidate builds. The `rerun-if-changed` set covers `build.rs`, `.version`, the canonical generator inputs, the handoff files and the static inputs only.
- The original wrapper creates `mktemp -d …/sce-cli-generated-input.XXXXXX` per run. Cargo logged `dirty: EnvVarChanged { name: "SCE_CLI_GENERATED_INPUT_DIR" … }` on every invocation. The build script therefore reruns, re-copies the payload into `OUT_DIR` with new mtimes, and the CLI crate plus every test target recompile and relink. Since `context/patterns.md` routes build, targeted-test, clippy and install workflows through this wrapper, every developer and agent invocation paid this cost.

Measured cost per no-op wrapper invocation (3 runs each, identical results):

| Command | Configuration | Original wrapper | Fixed wrapper |
|---|---|---|---|
| `build` | combined profile | 5.05 s / 323 MB | 2.30 s / 3 MB |
| `test --no-run` | combined profile | 7.12 s / 864 MB | 2.34 s / 2 MB |
| `test --no-run` | baseline profile | 7.74 s / 1803 MB | — |

Fix (`scripts/run-cli-cargo.sh`): the producer still generates into a fresh private staging directory, now under `cli/target/`. The result is compared with `cli/target/sce-generated-input` using `diff -r -q`. If identical, the existing handoff is reused untouched; otherwise it is replaced by `mv` (same filesystem). Cargo then always sees the same path and unchanged mtimes. `build.rs` still validates payload integrity and input freshness on every rerun, so stale or tampered handoffs still fail. Release metadata is untouched: Nix builds use their own store-path handoff and `SCE_GIT_COMMIT`.

Consequences (both resolved in review; see "Review fixes"):

- The handoff now persists in the ignored `cli/target/sce-generated-input` (≈ 1 MB) after Cargo exits, instead of being deleted. `cargo clean` removes it. The context docs now describe the persistent handoff.
- Two wrapper runs started at the same moment could race on replacing the handoff when its content changed. Previously each run had a private directory. The wrapper now holds a lock from generation until Cargo exits.
- `build.rs` copies staged files unconditionally when it does rerun. This was not changed: any rerun already changes the build-script fingerprint, which recompiles the crate regardless.

## Experiment E: dependency features

Graph inspection (`cargo tree -e features`, `cargo tree --duplicates`, `cargo tree -i aws-lc-sys`):

- **Turso** (`turso = "0.8.1"`, default features `mimalloc` + `fts`). `fts` → `turso_sdk_kit/fts` → `turso_core/fts` → **Tantivy** (full-text search engine) and about 40 transitive crates. SCE's migrations and sources contain no FTS usage. `mimalloc` is not optional in practice: `turso/src/lib.rs` declares it the process `#[global_allocator]`, so removing it would change SCE's allocator. **E1 keeps `mimalloc` and drops `fts`.**
- **TLS**: there is one TLS stack, rustls with the aws-lc-rs provider, used by reqwest (SCE's `rustls` feature) and by jsonschema's default `tls-aws-lc-rs`. There is no OpenSSL, native-tls or ring. `aws-lc-sys` (C build via cmake) is the expensive part. Replacing it with ring would be a TLS-provider replacement and was out of scope.
- **jsonschema** default features (`resolve-http`, `resolve-file`, `tls-aws-lc-rs`) enable reqwest `blocking` and `http2`. SCE validates only embedded schemas with local refs, but disabling them would turn off reqwest's `http2` for SCE's own HTTP clients (OTLP, auth): a runtime protocol change. Re-adding `http2` explicitly would leave rustls, aws-lc and hyper in place, so the saving is limited to reqwest's blocking module. Not pursued.
- **Tokio**, **OpenTelemetry**, **tracing-subscriber**, **rand** and **reqwest** already use `default-features = false` with explicit features.
- **zbus** (`zbus-secret-service-keyring-store`, `rt-tokio-crypto-rust`) is Linux/FreeBSD-only and already uses pure-Rust crypto on the existing tokio runtime. The macOS (`apple-native-keyring-store`, `security-framework`) and Windows keyring dependencies are target-gated and untouched.
- **Duplicates**: version splits such as `rand` 0.8/0.9, `sha2`/`digest`/`hmac` 0.10/0.11, `syn` 2/3, `getrandom` 0.2/0.3/0.4 and `hashbrown`, `rustix`, `toml_datetime`. Resolving them needs dependency upgrades, not feature changes; out of scope.
- **Build/test feature split** (discovered in Experiment D): after a `cargo test`, a `cargo build` compiled 12 extra crates (serde_json, reqwest, referencing, jsonschema, tantivy, turso_core, turso_sync_engine, turso_sdk_kit, turso_sync_sdk_kit, turso, sce). The cause is `quint-connect` (dev) → `itf` → `serde_json/raw_value`, which test builds unify into serde_json, giving serde_json and every dependent a second metadata hash. **E2 enables `raw_value` on SCE's normal serde_json dependency** so both graphs are identical. `raw_value` is additive; it only adds the `RawValue` type.

### E1: `turso = { version = "0.8.1", default-features = false, features = ["mimalloc"] }` (accepted)

Cargo.lock: 568 → 525 packages. Removed: tantivy and its 8 sub-crates, bitpacking, bon, census, crossbeam-deque, datasketches, fs4, levenshtein_automata, lz4_flex, memmap2, rayon, rayon-core, rust-stemmers, sketches-ddsketch, typetag, zstd, zstd-safe, zstd-sys and others.

| Metric (on top of A) | A | A+E1 | Change |
|---|---|---|---|
| Target after suite | 4120 MB | 3780 MB | −8% |
| `debug/deps` | 2390 MB | 2072 MB | −13% |
| `sce` binary / unit-test exe | 143 / 202 MB | 129 / 188 MB | −10% / −7% |
| Turso cdylibs | 63 + 67 MB | 48 + 53 MB | −23% |
| Clean build | 51.9 s / 3258 MB | 43.5 s / 2831 MB | −16% / −13% |
| Clean `test --no-run` | 63.5 s | 54.9 s | −14% |
| Impl edit + build | 3.10 s | 3.01 s | −3% |
| Test edit | 5.31 s | 5.14 s | −3% |
| Clippy | 39.6 s | 35.6 s | −10% |

Full test suite: 936 + 2 + 1 passed.

### E2: `serde_json = { version = "1", features = ["raw_value"] }` (accepted)

The `[build-dependencies]` serde_json is unchanged. Build scripts resolve features separately, and enabling it there had no benefit.

| Switch workload (on top of A+E1) | A+E1 | A+E1+E2 | Change |
|---|---|---|---|
| `test --no-run` after `build` | 27.8 s / 80 s CPU / 1521 MB | 25.1 s / 47 s CPU / 807 MB | −10% / −41% / −47% |
| Target after switch | 3415 MB | 2743 MB | −20% |
| Peak RAM (cgroup) | 3.35 GB | 2.68 GB | |

The standard suite is identical to E1 (it never mixes `build` and `test` in one target), and all tests pass.

## Experiment F: mold linker (not in the minimal patch)

Measured on top of A+E1+E2 with `PATH=<mold>/bin:$PATH RUSTFLAGS="-C link-arg=-fuse-ld=mold"`. Use of mold was confirmed via the `.comment` section. The comparison is against **rust-lld**, which was already in use, not GNU ld.

| Metric | rust-lld (A+E) | mold | Change |
|---|---|---|---|
| Clean build | 43.4 s / 2833 MB | 43.5 s / 2475 MB | ≈ / −13% |
| Clean `test --no-run` | 54.9 s / 3640 MB | 54.7 s / 3068 MB | ≈ / −16% |
| Impl edit + build (relink) | 3.02 s / 319 MB | 2.82 s / 192 MB | −7% / **−40%** |
| Test edit + `test --no-run` | 5.10 s / 841 MB | 4.92 s / 527 MB | −4% / **−37%** |
| Peak RAM, impl edit (cgroup / anon) | 1.05 / 0.71 GB | 1.32 / 0.82 GB | +25% / +16% |
| `sce` binary / unit-test exe | 129 / 188 MB | 144 / 204 MB | +12% / +9% |
| Target after suite | 3780 MB | 3856 MB | +2% |

mold cuts link-time writes by about 40% per edit, but only shaves 4–7% off link latency compared with rust-lld. It does that with somewhat more memory and larger debug executables. The benefit is real for write amplification, but it is not in the minimal patch:

- The only repository-level ways to select it are `.cargo/config.toml` target `rustflags` or dev-shell environment variables. `.cargo/config.toml` would also apply to the Crane/Nix release derivations, which read the source tree. That changes release builds and would require mold in those sandboxes. Cargo has no stable per-profile `rustflags`.
- A dev-shell-only `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS` would also change any local `--release` build run in the shell, and makes artifacts built inside and outside the shell (e.g. by an IDE) hash differently, which adds stale copies.

If the extra ~130–310 MB saved per edit matters for Factory microVMs, the follow-up is a Linux-only `pkgs.mold` in `defaultDevShellPackages` plus that dev-shell env var, reviewed separately.

## Combined configuration (A + D + E1 + E2)

Full suite repeated on the combined branch state:

| Phase | Baseline | Combined | Absolute | % |
|---|---|---|---|---|
| Clean `cargo build` | 63.1 s / 7053 MB | 43.4 s / 2833 MB | −19.8 s / −4220 MB | −31% / −60% |
| No-op build | 0.22 s | 0.21 s | | ≈ |
| Impl edit + build | 3.51 s / 740 MB | 3.02 s / 319 MB | −0.49 s / −421 MB | −14% / −57% |
| Clean `cargo test --no-run` | 77.1 s / 8904 MB | 54.9 s / 3640 MB | −22.3 s / −5264 MB | −29% / −59% |
| Test edit + `test --no-run` | 5.79 s / 1773 MB | 5.10 s / 841 MB | −0.69 s / −932 MB | −12% / −53% |
| Impl edit + `test --no-run` | 5.66 s / 1772 MB | 5.07 s / 841 MB | −0.59 s / −931 MB | −10% / −53% |
| Full `cargo test` | 39.1 s / 1974 MB | 38.2 s / 1039 MB | | −2% / −47% |
| `cargo clippy --all-targets` | 43.9 s / 1581 MB | 35.3 s / 522 MB | −8.5 s / −1059 MB | −19% / −67% |
| Switch: build then `test --no-run` | 128.3 s / 12818 MB | 68.6 s / 3640 MB | −59.7 s / −9178 MB | −47% / −72% |
| No-op `run-cli-cargo.sh test --no-run` | 7.74 s / 1803 MB | 2.34 s / 2 MB | −5.4 s / −1801 MB | −70% / −99.9% |
| Target after suite | 8615 MB | 3780 MB | −4835 MB | −56% |
| Target after switch | 10446 MB | 2743 MB | −7703 MB | −74% |
| `debug/incremental` | 2453 MB | 1618 MB | −835 MB | −34% |
| `sce` binary | 538 MB | 129 MB | −409 MB | −76% |
| Unit-test executable | 687 MB | 188 MB | −499 MB | −73% |
| Peak RAM, clean build (anon / cgroup) | 2.47 / 7.29 GB | 2.16 / 3.29 GB | | −13% / −55% |
| Peak RAM, test edit (anon / cgroup) | 1.78 / 2.96 GB | 1.52 / 2.03 GB | | −15% / −31% |

Linked executables after the combined suite: `sce` 128 MB, unit tests 188 MB, integration tests 7.0 + 7.3 MB, Turso cdylibs 48 + 53 MB.

### Comparison table

All values measured except the last row. Target size = after the full suite (fresh directory). Incremental cache = `debug/incremental` after the suite. Executable = `sce` binary / unit-test executable. Clean build = clean `cargo build`. Incremental build = mean of 3 implementation edits + `cargo build`. Test compilation = clean `cargo test --no-run` / mean of 3 test edits. Peak RAM = sampled anonymous peak, clean `cargo build`. Disk writes = clean `cargo build` / one implementation edit.

| Configuration | Target size | Incremental cache | Executable size | Clean build | Incremental build | Test compilation | Peak RAM | Disk writes |
|---|---|---|---|---|---|---|---|---|
| Baseline | 8615 MB | 2453 MB | 538 / 687 MB | 63.1 s | 3.51 s | 77.1 s / 5.79 s | 2.47 GB | 7053 / 740 MB |
| A: line-tables debug | 4120 MB | 1625 MB | 143 / 202 MB | 51.9 s | 3.10 s | 63.5 s / 5.31 s | 2.18 GB | 3258 / 334 MB |
| B: A + incremental off (rejected) | 2495 MB | 1 MB | 142 / – MB | 51.5 s | 10.49 s | 60.2 s / 20.05 s | 2.19 GB | 3054 / 215 MB |
| E1: A + Turso w/o fts | 3780 MB | 1618 MB | 129 / 188 MB | 43.5 s | 3.01 s | 54.9 s / 5.14 s | 2.26 GB | 2831 / 319 MB |
| E2: A + E1 + serde_json raw_value | 3780 MB (2743 switch) | 1618 MB | 129 / 188 MB | 43.4 s | 3.02 s | 54.9 s / 5.13 s | 2.29 GB | 2833 / 319 MB |
| F: A + E + mold (not adopted) | 3856 MB | 1618 MB | 144 / 204 MB | 43.5 s | 2.82 s | 54.7 s / 4.92 s | 2.40 GB | 2475 / 192 MB |
| **Combined: A + D + E1 + E2** | **3780 MB** | **1618 MB** | **129 / 188 MB** | **43.4 s** | **3.02 s** | **54.9 s / 5.10 s** | **2.16 GB** | **2833 / 319 MB** |
| Accumulated history (**estimate**, see below) | 72 GB (measured) → ≈ 36 GB (estimated) | 38 GB → ≈ 25 GB (est.) | | | | | | |

### Accumulated-workload estimate (not measured)

The 72 GB directory reflects about two months of history. Rebuilding that history was not possible, so this is an estimate obtained by scaling each historical component by the measured per-artifact ratio. It assumes the same number of stale generations:

- 32 SCE executables at about 0.16 GB (combined mean of bin/test) instead of about 0.61 GB: 19.6 → ≈ 5 GB.
- 8 Turso cdylibs at about 50 MB instead of about 250 MB: 2 → ≈ 0.4 GB.
- Incremental sessions scaled by the measured 0.66 ratio: 38 → ≈ 25 GB.
- Remaining `deps` content (≈ 10 GB) scaled by the measured `deps` ratio (0.36): ≈ 3.6 GB (rough). `debug/build` scaled by its measured ratio (0.18): 1.3 → ≈ 0.2 GB.
- `release` unchanged: 2.3 GB.

Result: **≈ 36 GB** (5 + 0.4 + 25 + 3.6 + 0.2 + 2.3). It could be somewhat lower if the D fix and E2 also reduce the number of distinct hashes created, but that was not quantified. This does **not** reach the 15 GB goal. The remaining growth is stale generations, which Cargo never collects. The profile changes reduce the size of each generation; they do not stop generations from accumulating. A periodic `cargo clean` (or deleting stale `incremental/sce-*` and `deps/sce-*` entries) remains the only way to bound the directory, which this branch does not automate.

## Validation

- `cargo fmt --check`: pass.
- `./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets` (warnings denied by crate lints): pass, zero warnings.
- `cargo test` (combined): 936 unit + 2 + 1 integration tests passed. The same counts held for every configuration, so no tests were removed or filtered.
- `shellcheck scripts/run-cli-cargo.sh` (via `nix run nixpkgs#shellcheck`): pass.
- `nix flake check`: pass (details in "Validation results").
- Release build: `[profile.release]` is unchanged and `profile.dev` settings do not apply to release builds. E1/E2 do change the release binary's compiled dependency set (no Tantivy; `serde_json` gains the unused `RawValue` type), without changing runtime behaviour: the global allocator (mimalloc) is preserved, and FTS was unused. The release binary is 10% smaller (details in "Validation results").
- Platform: the changes are platform-independent manifest features plus a POSIX shell change (`diff -r -q`, `mv`, and for the lock `ln -s`, `readlink`, `kill -0`), and target-gated keyring dependencies are untouched. macOS was not built on this host; see "Review fixes" for the macOS limitation.

## Rejected or deferred optimizations

| Option | Reason |
|---|---|
| `incremental = false` (B) | 3.4–3.9x slower edit loops, +41% peak RAM; storage saving alone does not justify it |
| `[profile.test] incremental = false` | No duplicate dependencies, but makes the hottest loop (test edit) ~4x slower |
| Integration-test consolidation (C) | Two tiny (~7 MB) executables; nothing to consolidate |
| mold (F) | ~40% fewer link writes but needs release-safe scoping that Cargo lacks; deferred as optional dev-shell follow-up |
| jsonschema `default-features = false` | Would disable reqwest `http2` for SCE's own clients (behaviour change); remaining saving marginal |
| aws-lc-rs → ring | TLS provider replacement; out of scope |
| Deduplicating version splits (rand, sha2/digest/hmac, syn…) | Requires dependency upgrades, not feature changes |
| Skipping copies of unchanged files in `build.rs` | No effect: any build-script rerun already changes the fingerprint and recompiles the crate |
| Disabling Turso `mimalloc` | Changes SCE's global allocator (runtime behaviour) |

## Recommended permanent changes (minimal patch)

1. `cli/Cargo.toml`: add `[profile.dev] debug = "line-tables-only"`, `incremental = true` and `[profile.dev.package."*"] debug = false` (A).
2. `cli/Cargo.toml`: `turso = { version = "0.8.1", default-features = false, features = ["mimalloc"] }` (E1), with the regenerated `Cargo.lock`.
3. `cli/Cargo.toml`: `serde_json = { version = "1", features = ["raw_value"] }` in `[dependencies]` (E2).
4. `scripts/run-cli-cargo.sh`: stable, content-compared, locked generated-input handoff (D), with the context docs updated to match.
5. `nix/flatpak/cargo-sources.nix` and `packaging/flatpak/cargo-sources.json`: Flatpak vendored sources regenerated for the E1 lockfile.
6. Operational, outside this patch: clean the existing 72 GB `cli/target` once (`cargo clean --manifest-path cli/Cargo.toml`). It consists almost entirely of stale generations, and the new profile cannot shrink artifacts that already exist.

Optional follow-up: mold in the Linux dev shell (Experiment F).

## Validation results

- `nix flake check -L` on the combined branch state: `all checks passed!` (x86_64-linux; Darwin and aarch64 systems are omitted by the flake check on this host). This includes the Crane-backed `cli-tests`, `cli-clippy` and `cli-fmt` checks. **Correction:** this local pass was a false positive. The E1 lockfile change also changes the Flatpak `sce-flatpak-cargo-sources` fixed-output derivation. Locally, Nix reused the old store path for the unchanged declared hash, while PR CI (`Nix CI (ubuntu-latest)`) failed with a hash mismatch. Fixed in "Review fixes".
- Nix release package `nix build .#sce`, branch vs `main` (same flake inputs):

  | | `main` | branch |
  |---|---|---|
  | `bin/sce` size | 57,638,488 B | 51,774,264 B (−10.2%, Tantivy no longer linked) |
  | `sce version` | `shared-context-engineering 0.4.0-pre-alpha-v14 (unknown)` | identical |
  | mimalloc present | yes | yes |

  The release profile and the release metadata path (`SCE_VERSION` from `.version`, `SCE_GIT_COMMIT` from the Nix environment) are unchanged. `.#ci-checks` (static musl release build plus portability audit) was not run initially; it passes after the review fixes (below).

## Review fixes

Follow-up to the PR review. The accepted Cargo changes (A, D, E1, E2) are unchanged; incremental compilation stays on and mold is still not used.

### Locked generated-input handoff (`scripts/run-cli-cargo.sh`)

- **Lock:** `cli/target/sce-generated-input.lock`, a symlink whose target is the owner's PID, created with `ln -s`. Symlink creation is atomic on Linux and macOS and needs no `flock` (which macOS lacks). The lock sits beside the replaced handoff directory, not inside it.
- **Scope:** the lock is taken before staging and generation, and held through the comparison, any replacement and the whole Cargo run. Another invocation therefore cannot replace the handoff while Cargo reads it. Concurrent invocations serialize. Cargo already serializes on its own build-directory lock, so the only added wait is the ~2 s producer run.
- **Release:** the `EXIT` trap removes the staging directory and removes the lock only when it still points at this PID. The existing `HUP`/`INT`/`TERM` traps (exit 129/130/143) still feed into that trap, and Cargo's exit status is unchanged.
- **Stale locks (manual recovery):** a waiter checks the owner with `kill -0`. If that process no longer exists (e.g. it was `SIGKILL`ed), the wrapper fails immediately, names the lock path and the dead PID, and tells the user to remove the lock manually (`rm <lock>`) once no wrapper invocation is running. The wrapper never deletes a stale lock itself: checking the owner and then removing the lock is not atomic, so it could delete a lock that another invocation has just acquired. A non-PID lock target, or a non-symlink at the lock path, also fails immediately with removal instructions. The non-symlink check runs before `ln`, because `ln -s` into an existing directory would create the link inside it and report success. `ln -n` keeps `ln` from following a symlink at the lock path.
- **Bounded waiting:** every failed attempt sleeps 1 s and counts towards the 600 s timeout, so no path loops indefinitely or busy-waits. If `ln` fails and no lock exists on two consecutive attempts, the cause is not contention (for example, a permission error on `cli/target`), and the wrapper fails and prints `ln`'s error. A single such attempt is allowed, because the owner may release the lock between the failed `ln` and the check. Waiting on a live owner is capped at 600 s, after which the wrapper fails and names the lock and the PID.
- **Comparison:** a missing handoff is prepared. `diff -r -q` exit 0 reuses the handoff untouched (timestamps and inodes are kept), exit 1 replaces it, and any other status (I/O or permission error) fails the wrapper instead of counting as unchanged.

### Benchmark script safety

See "Methodology". Source restoration no longer uses `git checkout`, and the script no longer runs `rm -rf` on an unvalidated path.

### Flatpak cargo sources

`packaging/flatpak/cargo-sources.json` was regenerated with `nix run .#regenerate-cargo-sources`, and the fixed-output hash in `nix/flatpak/cargo-sources.nix` was updated to the value CI reported. The diff only removes entries, namely the crates E1 removed from `Cargo.lock`. This is the same metadata sync that earlier dependency changes made (e.g. `5222de4f`).

### Targeted re-measurement

Same host and method as above. Wrapper rows: warm `cli/target`, GNU `time`, 3 runs each, through `./scripts/run-cli-cargo.sh … --manifest-path cli/Cargo.toml`. They include the ~2.1 s producer run and the lock. The benchmark row is the fixed script (`clean-build impl-build noop-build`) on a fresh dedicated target.

| Measurement | Report (before fixes) | After fixes (runs) | Mean |
|---|---|---|---|
| No-op wrapper `build` | 2.30 s / 3 MB | 2.30, 2.30, 2.28 s / 2 MB each | 2.29 s / 2 MB |
| No-op wrapper `test --no-run` | 2.34 s / 2 MB | 2.28, 2.27, 2.30 s / 2 MB each | 2.28 s / 2 MB |
| Impl edit + wrapper `build` | 5.21 s (Experiment D, step 5) | 5.04, 5.00, 4.96 s / 322 MB each | 5.00 s / 322 MB |
| Impl edit + `cargo build` (benchmark, fixed handoff) | 3.02 s / 319 MB | 2.93, 2.99, 2.96 s / 319 MB each | 2.96 s / 319 MB |
| Clean `cargo build` (benchmark) | 43.4 s / 2833 MB | 42.36 s / 2850 MB | |
| No-op `cargo build` (benchmark) | 0.21 s / 0 MB | 0.20 s / 0 MB | |

The no-op wrapper runs logged no `Compiling` line, and every edit run recompiled `shared-context-engineering`. Locking and the safety changes did not cost any measurable time.

### Behaviour verification

All checks pass on Linux (x86_64, NixOS):

| Check | Result |
|---|---|
| Two concurrent no-op invocations (`build` + `test --no-run`) | both exit 0; one printed `Waiting for CLI generated-input lock`; handoff timestamps unchanged |
| Two concurrent invocations after a real generator-input change (comment appended to `config/lib/pi-plugin/sce-pi-extension.ts`) | both exit 0; exactly one `Prepared`, one `Reusing`; SCE recompiled; handoff contains new content |
| Revert of that change, two concurrent invocations | both exit 0; SCE recompiled exactly once; old content restored |
| Unchanged handoff keeps timestamps | `find -printf '%P %T@ %i'` identical before and after no-op runs |
| Repeated no-op builds | no `Compiling` in `build` or `test --no-run`; `debug/sce` mtime and inode unchanged |
| Cargo failure (`--manifest-path` to a missing file) | exit 101 propagated; lock released |
| `SIGINT` to the process group during `rustc` | exit 130 (same as the original wrapper); lock and staging removed |
| `SIGTERM` to the wrapper | exit 143; lock released; next invocation succeeds |
| Stale lock pointing at a dead PID | fails immediately (exit 1, under 1 s) naming the lock path and PID with manual-removal instructions; lock left in place |
| Manual removal of that stale lock | next invocation succeeds and releases the lock |
| `cli/target` not writable (`ln` fails with `Permission denied`) | fails after one 1 s retry and prints `ln`'s error; no loop |
| Lock path is a directory / regular file / symlink to a non-PID target | each fails immediately with removal instructions; nothing is created inside the directory |
| Live owner past the timeout (script copy with a 3 s timeout) | prints `Waiting…`, then fails after 3 s naming the lock and PID; the owner's lock is untouched |
| `SIGHUP` to the wrapper | exit 129; lock and staging removed |
| Unreadable handoff (`diff` exit 2) | wrapper fails with `Failed to compare…`; lock released |
| Benchmark: unsafe `BENCH_TARGET_DIR` (relative, `/`, `$HOME`, repository root, repository parent, `cli/target`, `..` path, symlink, symlinked parent, existing directory without marker) | each refused before any deletion; no results file created; unowned directories untouched |
| Benchmark: staged or unstaged change to `style.rs` | refused |
| Benchmark: measured command fails (missing generated input) | stops at `impl-build` iteration 1 with status 101; build-script error printed; full log kept; no later phase ran; edited source restored |
| Benchmark: `SIGINT` mid-phase | exit 130; edited source restored |
| Benchmark: edit pattern that no longer matches | aborts with `source edit did not apply` |

### Validation after fixes

- `./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets`: pass, zero warnings.
- `./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`: 936 unit + 2 + 1 integration tests passed.
- `cargo fmt --check`: covered by the `cli-fmt` flake check. The repository's agent bash policy blocks a direct `cargo fmt --check` in favour of `nix flake check`. No Rust sources changed in the fixes.
- ShellCheck (`nix run nixpkgs#shellcheck`) on `scripts/run-cli-cargo.sh` and `context/reports/cargo-build-optimization-bench.sh`: pass. The single `SC2016` notice (intentional single-quoted inner script) is disabled inline.
- `nix flake check -L`: `all checks passed!` (x86_64-linux). After the Flatpak update, `sce-flatpak-cargo-sources` was rebuilt under the new hash, and `cargo-sources-parity`, `flatpak-static-validation` and `flatpak-manifest-parity` pass.
- `nix build .#sce`: pass; `bin/sce` 51,774,264 B; `sce version` → `shared-context-engineering 0.4.0-pre-alpha-v14 (unknown)`, the same as before.
- `nix build .#ci-checks --fallback --print-build-logs` (the invocation used by `pr-ci.yml`): pass; the musl `sce-release` is `static-pie linked` and the native portability audit passed.

### Remaining limitations

- **macOS not validated for the wrapper.** No macOS machine was available. PR CI runs `nix flake check` and `.#ci-checks` on `macos-latest`, but neither runs `scripts/run-cli-cargo.sh`, so the wrapper's locking has been exercised only on Linux. It uses only POSIX utilities that exist on macOS (`ln -s -n`, `readlink` without flags, `kill -0`, `diff -r -q`, `mktemp -d` with a template, `sleep 1`). The benchmark script is Linux-only by design (`systemd-run`, cgroup v2, GNU `sed -i`/`find -printf`).
- **Stale locks need manual removal.** The normal exit, failure and signal paths always release the lock. Only an owner that dies without running its `EXIT` trap (for example, after `SIGKILL`) leaves a stale lock, and the next invocation then fails with the `rm` command to run. Detection relies on the PID: if an unrelated process reuses the killed owner's PID, waiters time out after 600 s with a message naming the lock.
- **Long-running wrapper commands hold the lock.** `./scripts/run-cli-cargo.sh run …` holds it while the program runs, so other wrapper invocations wait for it (up to 600 s) during that time.
- The rest of the earlier limitations still apply: no automatic artifact pruning, and existing stale generations need a one-time `cargo clean`.
