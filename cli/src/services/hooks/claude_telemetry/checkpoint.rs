//! Per-session collection state: the authorization binding, the time before
//! which nothing is collected, and one read offset per transcript.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::error::CheckpointError;

pub(super) const LOCK_TIMEOUT: Duration = Duration::from_secs(1);
pub(super) const MAX_SUBAGENTS: usize = 128;
const STATE_MAX_BYTES: u64 = 64 * 1024;
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);
const SESSION_ID_MAX_LEN: usize = 128;
const NAMESPACE: [&str; 2] = ["sce", "claude-telemetry"];

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Binding {
    pub(crate) repository: String,
    pub(crate) workspace: String,
    pub(crate) user: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct CollectionState {
    pub(super) binding: Binding,
    pub(super) not_before_unix_ms: i64,
    pub(super) main_offset: u64,
    pub(super) subagent_offsets: BTreeMap<String, u64>,
}

impl CollectionState {
    pub(super) fn track_subagent(&mut self, agent_id: &str) {
        if self.subagent_offsets.len() < MAX_SUBAGENTS {
            self.subagent_offsets
                .entry(agent_id.to_string())
                .or_insert(0);
        }
    }
}

pub(super) struct SessionFiles {
    dir: PathBuf,
    state: PathBuf,
    lock: PathBuf,
}

impl SessionFiles {
    pub(super) fn new(state_root: &Path, session_id: &str) -> Result<Self, CheckpointError> {
        if !is_safe_session_id(session_id) {
            return Err(CheckpointError::InvalidSessionId);
        }
        let mut dir = state_root.to_path_buf();
        dir.extend(NAMESPACE);
        Ok(Self {
            state: dir.join(format!("{session_id}.json")),
            lock: dir.join(format!("{session_id}.lock")),
            dir,
        })
    }

    /// Removes the session's state so the next authorized hook starts a new
    /// baseline.
    pub(super) fn forget(&self) {
        let _ = fs::remove_file(&self.state);
        let _ = fs::remove_file(&self.lock);
    }

    pub(super) fn lock(&self, timeout: Duration) -> Result<SessionLock<'_>, CheckpointError> {
        create_private_dir(&self.dir)?;
        let file = open_private(&self.lock, false)?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => {
                    return Ok(SessionLock {
                        files: self,
                        _file: file,
                    })
                }
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(LOCK_POLL_INTERVAL);
                }
                Err(TryLockError::WouldBlock) => return Err(CheckpointError::LockTimedOut),
                Err(TryLockError::Error(source)) => {
                    return Err(CheckpointError::Io {
                        path: self.lock.clone(),
                        source,
                    })
                }
            }
        }
    }
}

pub(super) struct SessionLock<'a> {
    files: &'a SessionFiles,
    _file: File,
}

impl SessionLock<'_> {
    /// Returns `None` for missing, oversized, or unreadable state; the caller
    /// then starts a new baseline.
    pub(super) fn load(&self) -> Option<CollectionState> {
        let file = File::open(&self.files.state).ok()?;
        let mut bytes = Vec::new();
        file.take(STATE_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > STATE_MAX_BYTES {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    }

    pub(super) fn save(&self, state: &CollectionState) -> Result<(), CheckpointError> {
        let bytes = serde_json::to_vec(state).map_err(|source| CheckpointError::Io {
            path: self.files.state.clone(),
            source: io::Error::new(io::ErrorKind::InvalidData, source),
        })?;
        let tmp = self.files.state.with_extension("json.tmp");
        let mut file = open_private(&tmp, true)?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|source| CheckpointError::Io {
                path: tmp.clone(),
                source,
            })?;
        fs::rename(&tmp, &self.files.state).map_err(|source| CheckpointError::Io {
            path: self.files.state.clone(),
            source,
        })
    }
}

fn is_safe_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= SESSION_ID_MAX_LEN
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn create_private_dir(path: &Path) -> Result<(), CheckpointError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|source| CheckpointError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn open_private(path: &Path, truncate: bool) -> Result<File, CheckpointError> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(truncate);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|source| CheckpointError::Io {
        path: path.to_path_buf(),
        source,
    })
}
