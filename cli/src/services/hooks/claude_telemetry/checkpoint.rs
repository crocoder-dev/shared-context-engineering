use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::error::CheckpointError;

pub(super) const LOCK_TIMEOUT: Duration = Duration::from_millis(100);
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
    pub(super) generation: u64,
    pub(super) not_before_unix_ms: i64,
    pub(super) main: Cursor,
    pub(super) subagents: BTreeMap<String, Cursor>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Cursor {
    pub(super) offset: u64,
    pub(super) tail: u64,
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

    pub(super) fn has_lock(&self) -> bool {
        self.lock.exists()
    }

    pub(super) fn lock(&self, timeout: Duration) -> Result<SessionLock<'_>, CheckpointError> {
        create_private_dir(&self.dir)?;
        let file = open_private(&self.lock, false)?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => {
                    let generation = length(&file, &self.lock)?;
                    return Ok(SessionLock {
                        files: self,
                        file,
                        generation,
                    });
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

    pub(super) fn generation(&self) -> Result<u64, CheckpointError> {
        fs::metadata(&self.lock)
            .map(|metadata| metadata.len())
            .map_err(|source| CheckpointError::Io {
                path: self.lock.clone(),
                source,
            })
    }

    pub(super) fn snapshot(&self, generation: u64) -> Option<CollectionState> {
        read_state(&self.state).filter(|state| {
            state.generation == generation && self.generation().ok() == Some(generation)
        })
    }

    pub(super) fn invalidate(&self) -> Result<(), CheckpointError> {
        let io_error = |source| CheckpointError::Io {
            path: self.lock.clone(),
            source,
        };
        match OpenOptions::new().append(true).open(&self.lock) {
            Ok(mut file) => file.write_all(b"\n").map_err(io_error),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(io_error(source)),
        }
    }
}

pub(super) struct SessionLock<'a> {
    files: &'a SessionFiles,
    file: File,
    pub(super) generation: u64,
}

impl SessionLock<'_> {
    pub(super) fn load(&self) -> Option<CollectionState> {
        read_state(&self.files.state).filter(|state| {
            state.generation == self.generation
                && length(&self.file, &self.files.lock).ok() == Some(self.generation)
        })
    }

    pub(super) fn invalidate(&mut self) -> Result<(), CheckpointError> {
        self.files.invalidate()?;
        self.remove()?;
        self.generation = length(&self.file, &self.files.lock)?;
        Ok(())
    }

    pub(super) fn is_current(&self) -> Result<bool, CheckpointError> {
        Ok(length(&self.file, &self.files.lock)? == self.generation)
    }

    pub(super) fn save(&self, state: &CollectionState) -> Result<(), CheckpointError> {
        if length(&self.file, &self.files.lock)? != state.generation {
            return self.remove();
        }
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

    pub(super) fn remove(&self) -> Result<(), CheckpointError> {
        match fs::remove_file(&self.files.state) {
            Err(source) if source.kind() != io::ErrorKind::NotFound => Err(CheckpointError::Io {
                path: self.files.state.clone(),
                source,
            }),
            _ => Ok(()),
        }
    }
}

fn read_state(path: &Path) -> Option<CollectionState> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(STATE_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > STATE_MAX_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn length(file: &File, path: &Path) -> Result<u64, CheckpointError> {
    file.metadata()
        .map(|metadata| metadata.len())
        .map_err(|source| CheckpointError::Io {
            path: path.to_path_buf(),
            source,
        })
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
