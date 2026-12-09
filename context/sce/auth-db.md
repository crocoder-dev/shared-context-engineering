# Auth DB

The encrypted auth DB foundation provides a thin Rust wrapper, path and migration assets, and is consumed by `cli/src/services/token_storage.rs` for runtime auth-token persistence.

## Implemented surface

- Canonical path resolver: `cli/src/services/default_paths.rs::auth_db_path()`.
- Database file path: `<state_root>/sce/auth.db`.
- Service wrapper: `cli/src/services/auth_db/mod.rs`.
- `AuthDbSpec` implements `DbSpec` with diagnostic name `auth DB`, `auth_db_path()`, and `generated_migrations::AUTH_MIGRATIONS`.
- `AuthDb` is a type alias for `EncryptedTursoDb<AuthDbSpec>`, inheriting retry-backed constructor and operation behavior and consumed by the lifecycle provider at `cli/src/services/auth_db/lifecycle.rs`.
- Migration directory: `cli/migrations/auth/`.
- Ordered migrations generated from filename stems:
  - `001_create_auth_tokens.sql`
  - `002_create_auth_credentials_updated_at_trigger.sql`
  - `003_create_telemetry_credentials.sql`
  - `004_bind_telemetry_credentials.sql`

## Schema baseline

`auth_credentials` is created idempotently with:

- `id INTEGER PRIMARY KEY NOT NULL`
- `access_token TEXT NOT NULL`
- `token_type TEXT NOT NULL`
- `expires_in INTEGER NOT NULL`
- `refresh_token TEXT NOT NULL`
- `scope TEXT` (nullable)
- `stored_at_unix_seconds INTEGER NOT NULL`
- `created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))`
- `updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))`

Current migration baseline:

- `001_create_auth_tokens.sql` creates `auth_credentials` without `user_id`, with `updated_at`.
- `002_create_auth_credentials_updated_at_trigger.sql` creates `auth_credentials_set_updated_at` trigger to auto-refresh `updated_at` on row updates.

## Unused telemetry tables

`003_create_telemetry_credentials.sql` and `004_bind_telemetry_credentials.sql` stay in the migration history, so every `auth.db` still contains the `telemetry_credentials` table (one fixed row, `CHECK (id = 1)`, with its `telemetry_credentials_set_updated_at` trigger) and the `telemetry_repository_bindings` table. No production path reads or writes these tables. Rows written by earlier SCE versions stay in place, and `sce auth logout` does not delete them. The migrations are kept so that existing databases keep a current schema and no destructive migration is needed.

## Stored session inspection

`token_storage::load_current_tokens()` reads only the WorkOS session row through
`open_existing_current_auth_db(NonInteractive)`. It distinguishes missing storage
or a missing row from an outdated schema, and preserves storage errors. Doctor
uses this path for login status. It creates no database or key and performs no migration or
network refresh. A stored refresh token keeps a session renewable after access
token expiry; remote revocation is not checked by this offline inspection.

## Concurrency and schema readiness

- Several short-lived `sce` processes can open `auth.db` at once (for example `sce doctor`, post-commit `sce sync`, and an interactive `sce auth` command). `EncryptedTursoDb::new()` therefore opens with Turso multiprocess WAL, alongside encryption, so concurrent readers share the file. Multiprocess WAL creates `auth.db-wal` and the `auth.db-tshm` coordination file next to the database. SCE also creates `auth.db-open.lock` once `auth.db` exists, to serialize Turso cold opens (see [Serialized cold opens](#serialized-cold-opens-after-a-legacy-write)).
- A current schema is opened read-only: no `CREATE TABLE IF NOT EXISTS __sce_migrations` or other DDL runs when every embedded migration ID is already recorded. A missing or outdated DB is migrated in one `BEGIN IMMEDIATE` transaction, with a retry only for genuine `Busy`. A partially migrated schema fails with the failing migration ID rather than being treated as current. Details: [shared-turso-db.md](shared-turso-db.md).
- The doctor login check is an existing-DB read path. `token_storage::load_current_tokens` goes through `token_storage::open_existing_current_auth_db`. That helper reuses the process `AuthDb` singleton when it is already open. Otherwise it calls `EncryptedTursoDb::open_existing_current_at`, which opens the database file without `O_CREAT` before resolving the encryption key. An absent file returns no session, with no DB file, `-wal`/`-tshm` file, encryption key, or migration created. This path never migrates: an outdated, schemaless, or partially migrated `auth.db` is reported as `SchemaNotCurrent`, and the connection is dropped and not cached. A later interactive open in the same process (for example `sce auth login`) still migrates it. The existence check is the `open()` itself, not a separate `Path::exists()`. Path-resolution errors stay `TokenStorageError::PathResolution`. Only `sce auth login` and other writers create the DB.
- The auth DB busy timeout is 1000 ms. The doctor login lookup stays bounded by its private 2s `CREDENTIAL_LOOKUP_DEADLINE` (`cli/src/services/doctor/access.rs`), which aborts the lookup regardless of busy waits or retries.
- No multiprocess regression suite for `auth.db` is kept in the tree. The concurrency and mixed-version behavior below is enforced by `cli/src/services/db/open_lock.rs` and was verified with separate-process probes when the locks were introduced.

### Upstream Turso multiprocess race

Under heavy load, Turso 0.8.1 multiprocess WAL has an internal race on concurrent cold opens that involve writes. Stress runs (6 parallel copies of the suite, with 32 processes creating or migrating the same DB) occasionally failed: `short read on page 3`, a `turso_assert` panic `reader slot released by non-owner` in `shared_wal_coordination.rs`, or, in the Nix sandbox, a writer that stayed `database is locked` through all 10 migration attempts (about 49 s). The read-only paths never failed across about 3,800 cold-opening reader processes. None of those runs followed a legacy-mode write; that case did fail, as described under [Serialized cold opens](#serialized-cold-opens-after-a-legacy-write). With 4 concurrent migrators, 48 parallel stress runs had 0 failures. Concurrent creation and migration by many writers is left as a documented upstream limitation. That migration limitation affects first-time initialization, and the Agent Trace DB already runs in the same Turso mode.

### Serialized cold opens after a legacy write

A legacy-mode process (any SCE release through `v0.4.0-pre-alpha-v11`) writes `auth.db-wal` without updating the multiprocess coordination authority in `auth.db-tshm`. The next new-mode open finds that its WAL disk scan disagrees with the persisted authority. Turso 0.8.1 then takes the rebuild branch of `WalFile::repair_or_reseed_authority_from_local_disk_scan` (`storage/wal.rs`, reached from `seed_or_sync_authority` during `turso::Builder::build`). That branch discards the durable shared frame index and republishes it from the local scan. It treats the open as exclusive, but its only guard is `!writer_or_checkpoint_lock_active()`. The publish mutex in `SharedWalCoordination::record_frame` is process-local. When several new processes cold-open at once, each runs the rebuild concurrently against the same shared index. This is an upstream Turso defect, not an SCE ordering bug or a test orchestration issue. The compatibility lock keeps legacy and new processes from holding the DB at the same time, but it cannot help here because the legacy process has already exited.

Observed outcomes, all on read-only cold-opening children against a seeded, current-schema DB:

- A `turso_assert` panic: `shared WAL frame index length changed while publishing an entry` (`wal.rs:1605`), seen when 2 new writers cold-opened together after a legacy writer.
- A successful open that read a stale snapshot. Some processes found no stored row, and others found an outdated schema (`failed to run auth DB migrations`). That is a silent wrong read, not only a crash.

Probe (20 rounds: 1 legacy write, then 8 concurrent new readers): 7–14 failed opens out of 160 per run across 6 runs after a legacy write. In the control, with a new-mode write instead of the legacy write, 0 of 160 failed. With an authority that is current, Turso syncs from it and never rebuilds, so this needs a preceding legacy write (or another out-of-band WAL change).

Mitigation (`open_lock::lock_cold_open`): every `EncryptedTursoDb` connection attempt takes an exclusive `std::fs::File::lock` (`flock` on Unix, `LockFileEx` on Windows) on the sidecar `auth.db-open.lock`. It is held only around `turso::Builder::build()` and `connect()`, after the compatibility lock succeeds, so a legacy holder is still rejected immediately. The wait runs on a blocking thread, so the doctor lookup deadline still bounds it. Queries, writes, and migrations are not serialized. Rationale: with the compatibility lock, a stale authority can exist only while no new process holds the DB. The first serialized opener therefore rebuilds alone, and later openers sync from the rebuilt authority. The sidecar is a separate file, so the Linux `F_OFD_SETLK` lock and the macOS `flock` lock on `auth.db` are unchanged. Cost: a burst of 32 simultaneous cold opens takes about 160 ms wall time instead of about 55 ms (roughly 3 ms per serialized open), well under the 2 s doctor lookup deadline.

Residual risks: a process stuck inside `turso::Builder::build()` delays other cold opens until it exits; deadline-bounded lookups still give up, and the kernel releases the lock when the process dies. The Agent Trace DB (`TursoDb`, also multiprocess WAL) does not take this lock. The upstream defect remains in Turso 0.8.1, and SCE only avoids triggering it.

### Mixed-version compatibility lock

SCE binaries from before multiprocess WAL (every release through `v0.4.0-pre-alpha-v11`, on Turso 0.8.1 or 0.7.0) open `auth.db` in legacy WAL mode. In that mode, Turso's `UnixFile::lock_file` takes a non-blocking classic POSIX record lock, `fcntl(F_SETLK, F_WRLCK)` over the whole file (`l_start = 0`, `l_len = 0`). It holds that lock while the database is open. Turso's own mixed-mode guards (`reject_live_*` in `turso_core::Database::resolve_default_storage`) never run for `turso::Builder`. `turso_sdk_kit` opens the file itself and calls `Database::open_async`, which skips them. Multiprocess mode opens the DB file with `NoLock`, so nothing stopped the two modes from overlapping. Without a guard, when an old and a new process both held the DB and both wrote, one process's committed rows were silently lost while `PRAGMA integrity_check` still reported `ok`. The regression test reproduced this: with the guard disabled, 24 of 72 committed rows were lost.

Every `EncryptedTursoDb` open now takes a shared compatibility lock (`cli/src/services/db/open_lock.rs`) on the `auth.db` file. It is acquired inside the connection-open retry loop, before Turso opens the file, and held for the life of the `EncryptedTursoDb` value:

- Linux: `fcntl(F_OFD_SETLK, F_RDLCK)`, an open-file-description lock on the whole file, on a descriptor the `EncryptedTursoDb` owns. Linux reports conflicts between OFD locks and classic POSIX record locks. So the new read lock and the legacy write lock exclude each other in both directions, while any number of new processes share the read lock. The lock belongs to SCE's own descriptor, so Turso opening or closing its descriptors for `auth.db` cannot release it. It is released when the `EncryptedTursoDb` is dropped or the process exits.
- macOS: `flock(LOCK_SH | LOCK_NB)` on the same SCE-owned `auth.db` descriptor. macOS has no public OFD lock, and a classic `F_SETLK` record lock is process-scoped: closing *any* descriptor for `auth.db` in the process released it, so the earlier `F_SETLK` `F_RDLCK` implementation could silently drop the guard while the `EncryptedTursoDb` was still open. A `flock` lock belongs to the open file description, so unrelated opens and closes of `auth.db` in the same process leave it in place. On macOS, `flock` and `fcntl` locks share one lock table and conflict across owners: the shared `flock` and the legacy whole-file `F_SETLK` `F_WRLCK` exclude each other in both directions (`EAGAIN`/`EWOULDBLOCK`), while any number of new processes share the `flock`. Turso's multiprocess open uses `NoLock` on the DB file and skips its legacy-WAL probe on the `turso::Builder` path, so it never requests a conflicting lock in the same process. Verified on macOS 15.4.1 (Darwin 24.4.0, arm64) with separate processes.
- Other Unix (not Linux or macOS): `fcntl(F_SETLK, F_RDLCK)`, a classic process-scoped record lock. It conflicts with the legacy lock in the same way, but POSIX releases it when the process closes any descriptor for `auth.db`. Not built or tested on those platforms.
- Windows: no compatibility lock. Mixed versions on Windows remain unprotected.

Resulting coexistence on Linux (and on macOS through separate-process probes, without the real pre-fix binary), verified with separate processes, isolated encrypted databases, a legacy child that opens with the exact pre-fix builder configuration on the pinned Turso 0.8.1, and the real pre-fix `sce` binary:

| First holder | Second process | Result |
| --- | --- | --- |
| legacy | new read or write (`AuthDb::new`) | Rejected after the connection-open retries (under 1 s): `auth DB database at <path> is open in an older SCE process that does not support shared access`. Commands surface the stable `Authentication storage is unavailable` error. |
| new | legacy read or write | Rejected immediately by Turso: `Failed locking file '<path>'. File is locked by another process` |
| new | new read or write | Shared. Writes stay serialized by Turso multiprocess WAL and the 1000 ms busy timeout. |
| legacy and new, started together | concurrent writes | Whichever opens first proceeds. The other is rejected or opens after the first exits. No committed row is lost. |
| none (all new processes exited) | legacy | Opens, decrypts, reads, and writes normally |

`/proc/locks` shows the legacy holder as `POSIX ADVISORY WRITE <pid> … 0 EOF` and a new holder as `OFDLCK ADVISORY READ -1 … 0 EOF`. Released binaries need no change. Unsafe combinations fail explicitly instead of losing data.

Remaining limits: a mixed old/new deployment is still not usable at the same time, because one side fails while the other holds the DB. Upgrade by replacing every `sce` binary used by the account. Old processes still in flight during the switch make new processes fail until they exit; they no longer lose data. Turso reopens `auth.db` by path after the lock is taken, so a file that something outside SCE deletes in that window would be recreated empty. SCE never deletes `auth.db`.

## Lifecycle integration

`AuthDbLifecycle` is registered in `cli/src/services/auth_db/lifecycle.rs` following the existing DB lifecycle pattern:
- `diagnose` collects auth DB path health problems.
- `fix` bootstraps missing auth DB parent directory.
- `setup` only creates the auth DB parent directory. It never creates, opens, or migrates `auth.db` and never resolves an encryption key, so `sce setup` works offline, needs no login, and leaves an existing `auth.db` byte-for-byte unchanged. A missing `auth.db` is the normal unauthenticated state; only `sce auth login` creates it.
- `LifecycleProviderId::AuthDb` is the provider identifier.
- The lifecycle provider is registered in deterministic order: config → local_db → auth_db → agent_trace_db → hooks.

## Token storage integration

- `cli/src/services/token_storage.rs` uses `AuthDb` through async `save_tokens`, `load_tokens`, and `delete_tokens` operations and a `tokio::sync::OnceCell<AuthDb>`. Only a successful open is cached, so a failed non-interactive open never blocks a later interactive one in the same process.
- Open paths: `open_or_create_auth_db()` (`AuthDb::new()`, interactive key access) is used only to persist a new session during `sce auth login`. Every other path uses `open_existing_auth_db(access)` (`EncryptedTursoDb::open_existing_at(path, access)`), which returns `None` for a missing `auth.db`, never creates the file or a key, and migrates an existing outdated DB. The doctor login lookup (`load_current_tokens`) instead uses `open_existing_current_auth_db(access)`, which returns `ExistingDbOpen::{Missing, SchemaNotCurrent, Open}` and caches only a current-schema handle. `load_tokens(access)` and `save_tokens(token, access)` take the caller's `CredentialAccess`; `delete_tokens` is interactive and returns `false` for a missing DB.
- Auth commands and the generic async control-plane credential store directly await token persistence on the application runtime. Database operations do not cross a `spawn_blocking` boundary; the OS keyring adapter retains its platform-specific synchronous behavior where required.
- `token_file_path()` returns the auth DB path from `auth_db_path()` instead of a JSON file path.
- `TokenStorageError` exposes `PathResolution`, `Database`, `DatabaseLocked`, and `CredentialAccessUnavailable` variants. `CredentialAccessUnavailable` is mapped from the typed `encryption_key::CredentialAccessUnavailable` (non-interactive) or `encryption_key::CredentialAccessDenied` (interactive) errors and carries no secret. `DatabaseLocked` is mapped from the typed `db::DatabaseLocked` error. `TokenStorageError::failure()` returns the `AuthStorageFailure` cause used for user guidance. Former `Io`, `Serialization`, `CorruptedTokenFile`, and `Permission` variants have been removed.
- No JSON file I/O remains in `token_storage.rs`.
- The `auth_credentials` row uses constant integer ID `1` for single-row token storage.
- Encryption is required: `encryption_key::get_or_create_encryption_key()` first honors `SCE_AUTH_DB_ENCRYPTION_KEY` by deriving a deterministic 64-character hex Turso key from the non-empty env-secret text, then falls back to the OS credential store when the env var is absent. No plaintext auth DB fallback exists.
- Credential access is explicit (`encryption_key::CredentialAccess`):
  - `Interactive`: used only by `sce auth login`, `logout`, and `whoami`. `login` and `whoami` reach it only after the effective access policy allows auth, so under `auth.mode: disabled` they never open `auth.db` or touch the credential store; `logout` is never policy-gated. It may show the macOS Keychain authorization dialog. It generates and stores a new key only when the keyring reports `NoEntry` and `auth.db` does not exist. Any other read error is returned and never overwrites the stored key. A read or write failure is tagged with the typed `CredentialAccessDenied` marker only when the keyring reports `NoStorageAccess`, or, on macOS, a `PlatformFailure` whose `OSStatus` is `errSecUserCanceled`, `errSecNoAccessForItem`, `errSecAuthFailed`, `errSecInteractionNotAllowed`, or `errSecInteractionRequired`. Classification uses these codes, never error text.
  - `NonInteractive`: used by the `sce doctor` login check (which also saves refreshed WorkOS tokens into an existing current `auth.db` under `auth.mode: mandatory`), and `sce sync` (including post-commit auto-sync). Under `auth.mode: disabled`, `sce sync` is rejected before it builds a credential-reading client and post-commit never launches it. It only reads, never creates. On macOS it wraps the read in `SecKeychain::disable_user_interaction()` (`SecKeychainSetUserInteractionAllowed(false)`, the UI switch for the legacy file-based keychain API that `apple-native-keyring-store`'s `keychain` feature uses through `SecKeychainFindGenericPassword`). An item the binary is not authorized for, or a locked keychain, fails with `errSecInteractionNotAllowed` instead of prompting. Every failure becomes `CredentialAccessUnavailable`. `kSecUseAuthenticationUIFail` and `LAContext.interactionNotAllowed` do not apply, because they belong to the `SecItem`/data-protection keychain and LocalAuthentication-protected items, which this adapter does not use.
  - The interaction switch is process-wide, so all credential-store reads and writes in one process are serialized by a mutex. Interaction is turned back on before the next caller runs.
  - Linux Secret Service and Windows have no equivalent switch in the adapter. `NonInteractive` there only guarantees no key creation. Missing/unavailable credential-store failures surface as `TokenStorageError::Database` and include platform-specific remediation for Linux system keyring/Secret Service, macOS Keychain, Windows Credential Store, or unsupported platforms, always mentioning `SCE_AUTH_DB_ENCRYPTION_KEY` for headless/CI use without printing the secret value.

## User-facing storage guidance

Storage failures from auth commands and `sce sync` render the `UserError` catalog entry for `auth.storage_unavailable` (runtime class, `SCE-ERR-RUNTIME`, exit code 4). Two variants in `cli/src/services/error.rs` share that key, class, and exit code. Each carries a typed `AuthStorageFailure` cause:

- `AuthStorageUnavailable(cause)`: logout, whoami, and sync.
- `LoginAuthStorageUnavailable(cause)`: storage failures inside `sce auth login` (stored-session load, renewal save, session replacement, device-flow storage and I/O errors).

The cause comes from typed errors only: `TokenStorageError::failure()`, and `ControlPlaneError::Storage(cause, _)` through `storage_failure()` on the sync error types. It never comes from matching message text.

| Cause | Typed source | Guidance |
| --- | --- | --- |
| `CredentialAccess` | `CredentialAccessUnavailable` / `CredentialAccessDenied` | Platform-specific credential-store steps (below). |
| `DatabaseLocked` | `db::DatabaseLocked`: the last encrypted-open attempt failed on the compatibility-lock conflict or a Turso `Busy`/`BusySnapshot` | Another SCE process holds the auth database. Wait for other `sce` processes, including Claude Code hooks, make every installed `sce` the same version, then retry. |
| `Database` | Any other DB, path, or I/O failure | SCE could not open or read its local authentication database. Run `sce doctor`, retry, then check the log files. |

`DatabaseLocked` and `Database` guidance is the same on every platform and for login. It never mentions the encryption key, Keychain, "Always Allow", or `sce auth login`, so it is never circular.

`CredentialAccess` guidance is platform-specific:

- Command, macOS: run `sce auth login` in an interactive terminal, choose "Always Allow" when macOS asks to access the SCE Keychain item, then retry the original command or run `sce doctor` to verify authentication storage access. If no prompt appears, the user should check that the login Keychain is unlocked and use the same installed executable.
- Login, macOS: running login again does not help until access is allowed. Unlock the login Keychain, rerun `sce auth login`, and choose "Always Allow" to authorize this executable.
- Linux names Secret Service, Windows names Credential Manager, and other platforms name the OS credential store. None of them mention macOS or "Always Allow".

The text never says that "Always Allow" survives a binary upgrade. Unsigned and ad-hoc-signed builds can lose Keychain trust when the executable changes. It never suggests deleting `auth.db`, regenerating the key, or resetting the Keychain. The `anyhow` source stays attached for logs. Only the fixed catalog text reaches stderr, after `redact_sensitive_text`. Typed markers are placed inside the `anyhow` chain, so rendered diagnostics, including the compatibility-lock rejection text, are unchanged.

See also: [shared-turso-db.md](shared-turso-db.md), [../cli/default-path-catalog.md](../cli/default-path-catalog.md), [../context-map.md](../context-map.md)
