//! Per-session Claude telemetry accounting state.
//!
//! State lives at `<state_root>/sce/claude-telemetry/<session_id>/` with the
//! directory mode `0700` and file mode `0600`. Every read-modify-write runs
//! under an advisory file lock with a bounded wait, and writes replace the
//! state file atomically.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const STATE_SCHEMA_VERSION: u32 = 1;
pub const STATE_FILE_MAX_BYTES: u64 = 1024 * 1024;
pub const STATE_TTL_NANOS: u64 = 7 * 24 * 3600 * 1_000_000_000;
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_millis(1500);
pub const COUNTED_KEYS_CAP: usize = 4096;
pub const OPEN_TOOLS_CAP: usize = 256;
pub const OPEN_SUBAGENTS_CAP: usize = 64;
pub const STOPPED_SUBAGENT_DRAINS: u8 = 3;
pub const COVERED_INTERVALS_CAP: usize = 64;

const SESSION_ID_MAX_LEN: usize = 128;
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);
const STATE_FILE_NAME: &str = "state.json";
const STATE_TMP_FILE_NAME: &str = "state.json.tmp";
const LOCK_FILE_NAME: &str = "lock";
const NAMESPACE_DIR: [&str; 2] = ["sce", "claude-telemetry"];

#[derive(Debug)]
pub enum StateError {
    InvalidSessionId,
    LockTimedOut { path: PathBuf },
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSessionId => write!(f, "Claude session id is not a safe state key"),
            Self::LockTimedOut { path } => {
                write!(
                    f,
                    "timed out waiting for telemetry state lock '{}'",
                    path.display()
                )
            }
            Self::Io { path, source } => {
                write!(
                    f,
                    "telemetry state I/O failed for '{}': {source}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for StateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::InvalidSessionId | Self::LockTimedOut { .. } => None,
        }
    }
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> StateError + '_ {
    move |source| StateError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub offset: u64,
    pub last_ns: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OpenTurn {
    pub seq: u64,
    pub start_ns: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolEntry {
    pub tool_use_id: String,
    pub tool_name: String,
    pub agent_id: Option<String>,
    pub skill_name: Option<String>,
    pub start_ns: u64,
    pub end_ns: Option<u64>,
    pub failed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SubagentEntry {
    pub agent_type: String,
    pub start_ns: u64,
    pub trace_id: [u8; 16],
    pub parent_span_id: Option<[u8; 8]>,
    pub checkpoint: Checkpoint,
    pub counted_keys: Vec<String>,
    #[serde(default)]
    pub stopped_drains: Option<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    pub version: u32,
    pub fingerprint: String,
    pub baseline_ns: u64,
    pub updated_ns: u64,
    pub turn_seq: u64,
    pub main: Checkpoint,
    pub counted_keys: Vec<String>,
    pub open_turn: Option<OpenTurn>,
    pub tools: Vec<ToolEntry>,
    pub subagents: BTreeMap<String, SubagentEntry>,
    pub covered: Vec<(u64, u64)>,
}

impl SessionState {
    pub fn baseline(fingerprint: &str, now_ns: u64, main_offset: u64) -> Self {
        Self {
            version: STATE_SCHEMA_VERSION,
            fingerprint: fingerprint.to_string(),
            baseline_ns: now_ns,
            updated_ns: now_ns,
            turn_seq: 0,
            main: Checkpoint {
                offset: main_offset,
                last_ns: now_ns,
            },
            counted_keys: Vec::new(),
            open_turn: None,
            tools: Vec::new(),
            subagents: BTreeMap::new(),
            covered: Vec::new(),
        }
    }

    pub fn is_expired(&self, now_ns: u64) -> bool {
        now_ns.saturating_sub(self.updated_ns) > STATE_TTL_NANOS
    }

    pub fn remember_counted_keys(&mut self, keys: &[String]) {
        extend_bounded(&mut self.counted_keys, keys, COUNTED_KEYS_CAP);
    }

    /// Records a closed active interval and returns the nanoseconds it adds
    /// beyond the intervals already covered.
    pub fn cover_interval(&mut self, start_ns: u64, end_ns: u64) -> u64 {
        let end_ns = end_ns.max(start_ns);
        let overlap: u64 = self
            .covered
            .iter()
            .map(|&(covered_start, covered_end)| {
                covered_end
                    .min(end_ns)
                    .saturating_sub(covered_start.max(start_ns))
            })
            .sum();
        let added = (end_ns - start_ns).saturating_sub(overlap);

        self.covered.push((start_ns, end_ns));
        self.covered.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.covered.len());
        for &(start, end) in &self.covered {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        let excess = merged.len().saturating_sub(COVERED_INTERVALS_CAP);
        merged.drain(..excess);
        self.covered = merged;
        added
    }
}

pub fn extend_bounded(target: &mut Vec<String>, keys: &[String], cap: usize) {
    target.extend(keys.iter().cloned());
    let excess = target.len().saturating_sub(cap);
    target.drain(..excess);
}

pub fn is_safe_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= SESSION_ID_MAX_LEN
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[derive(Clone, Debug)]
pub struct StateStore {
    base: PathBuf,
    lock_timeout: Duration,
}

pub enum LoadedState {
    Missing,
    Valid(Box<SessionState>),
    Discarded,
}

impl StateStore {
    pub fn new(state_root: &Path) -> Self {
        let mut base = state_root.to_path_buf();
        base.extend(NAMESPACE_DIR);
        Self {
            base,
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
        }
    }

    #[must_use]
    pub fn with_lock_timeout(mut self, lock_timeout: Duration) -> Self {
        self.lock_timeout = lock_timeout;
        self
    }

    pub fn session_dir(&self, session_id: &str) -> Result<PathBuf, StateError> {
        if !is_safe_session_id(session_id) {
            return Err(StateError::InvalidSessionId);
        }
        Ok(self.base.join(session_id))
    }

    /// Locks one session. Returns `None` when the session directory does not
    /// exist and `create` is false, so events without state never create files.
    pub fn open_session(
        &self,
        session_id: &str,
        create: bool,
    ) -> Result<Option<SessionHandle>, StateError> {
        let dir = self.session_dir(session_id)?;
        if !dir.is_dir() {
            if !create {
                return Ok(None);
            }
            create_private_dir_all(&self.base)?;
            create_private_dir_all(&dir)?;
        }
        let lock_path = dir.join(LOCK_FILE_NAME);
        let lock = open_private_file(&lock_path, false)?;
        let deadline = Instant::now() + self.lock_timeout;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(StateError::LockTimedOut { path: lock_path });
                    }
                    std::thread::sleep(LOCK_POLL_INTERVAL.min(deadline - now));
                }
                Err(TryLockError::Error(source)) => {
                    return Err(StateError::Io {
                        path: lock_path,
                        source,
                    });
                }
            }
        }
        Ok(Some(SessionHandle { dir, lock }))
    }

    /// Removes session directories whose state has not been updated within
    /// the TTL. Directories without a readable state file are left alone.
    pub fn sweep_expired(&self, now_ns: u64) {
        let Ok(entries) = fs::read_dir(&self.base) else {
            return;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !is_safe_session_id(&name) || !dir.is_dir() {
                continue;
            }
            let Ok(Some(handle)) = self.open_session(&name, false) else {
                continue;
            };
            if let LoadedState::Valid(state) = handle.load() {
                if state.is_expired(now_ns) {
                    handle.delete();
                }
            }
        }
    }
}

pub struct SessionHandle {
    dir: PathBuf,
    lock: File,
}

impl SessionHandle {
    fn state_path(&self) -> PathBuf {
        self.dir.join(STATE_FILE_NAME)
    }

    /// Loads the state. Oversized, unreadable, malformed, or wrong-version
    /// state is deleted and reported as `Discarded`.
    pub fn load(&self) -> LoadedState {
        let path = self.state_path();
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return LoadedState::Missing,
            Err(_) => return self.discard(),
        };
        let mut bytes = Vec::new();
        if file
            .take(STATE_FILE_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > STATE_FILE_MAX_BYTES
        {
            return self.discard();
        }
        match serde_json::from_slice::<SessionState>(&bytes) {
            Ok(state) if state.version == STATE_SCHEMA_VERSION => {
                LoadedState::Valid(Box::new(state))
            }
            _ => self.discard(),
        }
    }

    fn discard(&self) -> LoadedState {
        let _ = fs::remove_file(self.state_path());
        LoadedState::Discarded
    }

    pub fn save(&self, state: &SessionState) -> Result<(), StateError> {
        let bytes = serde_json::to_vec(state).map_err(|error| StateError::Io {
            path: self.state_path(),
            source: io::Error::new(io::ErrorKind::InvalidData, error),
        })?;
        let tmp_path = self.dir.join(STATE_TMP_FILE_NAME);
        let mut tmp = open_private_file(&tmp_path, true)?;
        tmp.write_all(&bytes).map_err(io_error(&tmp_path))?;
        tmp.sync_all().map_err(io_error(&tmp_path))?;
        drop(tmp);
        let path = self.state_path();
        fs::rename(&tmp_path, &path).map_err(io_error(&path))
    }

    /// Deletes the state and the session directory, best effort.
    pub fn delete(&self) {
        let _ = fs::remove_file(self.state_path());
        let _ = fs::remove_file(self.dir.join(STATE_TMP_FILE_NAME));
        let _ = fs::remove_file(self.dir.join(LOCK_FILE_NAME));
        let _ = self.lock.unlock();
        let _ = fs::remove_dir(&self.dir);
    }
}

#[cfg(unix)]
fn create_private_dir_all(path: &Path) -> Result<(), StateError> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(io_error(path))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(io_error(path))
}

#[cfg(not(unix))]
fn create_private_dir_all(path: &Path) -> Result<(), StateError> {
    fs::create_dir_all(path).map_err(io_error(path))
}

fn open_private_file(path: &Path, truncate: bool) -> Result<File, StateError> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(truncate);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(io_error(path))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(io_error(path))?;
    }
    Ok(file)
}
