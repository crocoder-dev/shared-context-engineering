use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::services::config;
use crate::services::default_paths::enclosing_repository_root;

use super::{
    repository_identity_from_explicit, repository_identity_from_remote_url, RepositoryIdentity,
    RepositoryIdentityError,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryIdentitySource {
    ExplicitConfig,
    RemoteUrl { remote_name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRepositoryIdentity {
    pub identity: RepositoryIdentity,
    pub source: RepositoryIdentitySource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryIdentityResolutionError {
    InvalidExplicitIdentity(RepositoryIdentityError),
    InvalidRemoteUrl {
        remote_name: String,
        error: RepositoryIdentityError,
    },
    MissingIdentity {
        remote_name: String,
    },
}

impl std::fmt::Display for RepositoryIdentityResolutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidExplicitIdentity(error) => write!(
                f,
                "configured agent_trace.repository_id is not usable ({error}); update agent_trace.repository_id in .sce/config.json"
            ),
            Self::InvalidRemoteUrl { remote_name, error } => write!(
                f,
                "remote '{remote_name}' URL cannot be used as a repository identity ({error}); set agent_trace.repository_id in .sce/config.json or point agent_trace.repository_remote at a remote with a supported URL"
            ),
            Self::MissingIdentity { remote_name } => write!(
                f,
                "no repository identity: agent_trace.repository_id is not configured and remote '{remote_name}' has no URL; set agent_trace.repository_id or agent_trace.repository_remote in .sce/config.json"
            ),
        }
    }
}

impl std::error::Error for RepositoryIdentityResolutionError {}

pub fn resolve_repository_identity(
    repository_root: &Path,
    explicit_identity: Option<&str>,
    remote_name: &str,
) -> Result<ResolvedRepositoryIdentity, RepositoryIdentityResolutionError> {
    resolve_repository_identity_with_lookup(explicit_identity, remote_name, |remote| {
        lookup_remote_url(repository_root, remote)
    })
}

pub fn resolve_repository_identity_with_lookup(
    explicit_identity: Option<&str>,
    remote_name: &str,
    lookup_remote_url: impl FnOnce(&str) -> Option<String>,
) -> Result<ResolvedRepositoryIdentity, RepositoryIdentityResolutionError> {
    if let Some(explicit) = explicit_identity {
        let identity = repository_identity_from_explicit(explicit)
            .map_err(RepositoryIdentityResolutionError::InvalidExplicitIdentity)?;
        return Ok(ResolvedRepositoryIdentity {
            identity,
            source: RepositoryIdentitySource::ExplicitConfig,
        });
    }

    let Some(remote_url) = lookup_remote_url(remote_name) else {
        return Err(RepositoryIdentityResolutionError::MissingIdentity {
            remote_name: remote_name.to_string(),
        });
    };

    let identity = repository_identity_from_remote_url(&remote_url).map_err(|error| {
        RepositoryIdentityResolutionError::InvalidRemoteUrl {
            remote_name: remote_name.to_string(),
            error,
        }
    })?;
    Ok(ResolvedRepositoryIdentity {
        identity,
        source: RepositoryIdentitySource::RemoteUrl {
            remote_name: remote_name.to_string(),
        },
    })
}

pub fn lookup_remote_url(repository_root: &Path, remote_name: &str) -> Option<String> {
    lookup_remote_url_strict(repository_root, remote_name)
        .ok()
        .flatten()
}

pub fn lookup_remote_url_strict(
    repository_root: &Path,
    remote_name: &str,
) -> Result<Option<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository_root)
        .args(["config", "--get", &format!("remote.{remote_name}.url")])
        .env("LC_ALL", "C")
        .output()
        .with_context(|| {
            format!(
                "Failed to look up Git remote '{remote_name}' URL in '{}'",
                repository_root.display()
            )
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if output.status.code() == Some(1) && stderr.is_empty() {
            return Ok(None);
        }

        let diagnostic = if stderr.is_empty() {
            String::from("git config exited with a non-zero status")
        } else {
            crate::services::security::redact_sensitive_text(&stderr)
        };
        bail!(
            "Failed to look up Git remote '{remote_name}' URL in '{}': {diagnostic}",
            repository_root.display()
        );
    }

    let url = String::from_utf8(output.stdout)
        .context("Git remote lookup output contained invalid UTF-8")?
        .trim()
        .to_string();
    if url.is_empty() {
        return Ok(None);
    }

    Ok(Some(url))
}

pub fn repository_id_for(working_dir: &Path) -> Option<String> {
    let root = enclosing_repository_root(working_dir)?;
    let storage_config = config::resolve_agent_trace_storage_runtime_config(root).ok()?;
    resolve_repository_identity(
        root,
        storage_config.repository_id.as_deref(),
        &storage_config.repository_remote,
    )
    .ok()
    .map(|resolved| resolved.identity.repository_id)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after Unix epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "sce-repo-identity-{label}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn init_git_repo(repo_root: &Path) {
        let output = Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo_root)
            .output()
            .expect("git init");
        assert!(output.status.success(), "git init failed");
    }

    fn add_remote(repo_root: &Path, name: &str, url: &str) {
        let output = Command::new("git")
            .args(["remote", "add", name, url])
            .current_dir(repo_root)
            .output()
            .expect("git remote add");
        assert!(output.status.success(), "git remote add failed");
    }

    #[test]
    fn explicit_identity_overrides_remote_lookup() {
        let resolved =
            resolve_repository_identity_with_lookup(Some("my-monorepo"), "origin", |_| {
                panic!("remote lookup must not run when explicit identity is set")
            })
            .expect("explicit identity should resolve");
        assert_eq!(resolved.identity.canonical_identity, "my-monorepo");
        assert_eq!(resolved.source, RepositoryIdentitySource::ExplicitConfig);
    }

    #[test]
    fn invalid_explicit_identity_errors_without_remote_fallback() {
        let error = resolve_repository_identity_with_lookup(Some("   "), "origin", |_| {
            panic!("remote lookup must not run when explicit identity is set")
        })
        .expect_err("blank explicit identity should fail");
        assert_eq!(
            error,
            RepositoryIdentityResolutionError::InvalidExplicitIdentity(
                RepositoryIdentityError::EmptyExplicitIdentity
            )
        );
        assert!(error.to_string().contains(".sce/config.json"));
    }

    #[test]
    fn configured_remote_name_is_honored() {
        let resolved = resolve_repository_identity_with_lookup(None, "upstream", |remote| {
            assert_eq!(remote, "upstream");
            Some("git@github.com:acme/widgets.git".to_string())
        })
        .expect("remote identity should resolve");
        assert_eq!(
            resolved.identity.canonical_identity,
            "github.com/acme/widgets"
        );
        assert_eq!(
            resolved.source,
            RepositoryIdentitySource::RemoteUrl {
                remote_name: "upstream".to_string(),
            }
        );
    }

    #[test]
    fn missing_remote_errors_with_config_guidance() {
        let error = resolve_repository_identity_with_lookup(None, "origin", |_| None)
            .expect_err("missing remote should fail");
        assert_eq!(
            error,
            RepositoryIdentityResolutionError::MissingIdentity {
                remote_name: "origin".to_string(),
            }
        );
        let rendered = error.to_string();
        assert!(rendered.contains(".sce/config.json"));
        assert!(rendered.contains("agent_trace.repository_id"));
        assert!(rendered.contains("agent_trace.repository_remote"));
    }

    #[test]
    fn unusable_remote_url_errors_without_leaking_the_url() {
        let error = resolve_repository_identity_with_lookup(None, "origin", |_| {
            Some("/local/path/to/s3cr3t-repo".to_string())
        })
        .expect_err("local path remote should fail");
        assert_eq!(
            error,
            RepositoryIdentityResolutionError::InvalidRemoteUrl {
                remote_name: "origin".to_string(),
                error: RepositoryIdentityError::UnsupportedRemoteUrl,
            }
        );
        let rendered = error.to_string();
        assert!(!rendered.contains("s3cr3t"), "error leaked URL: {rendered}");
        assert!(rendered.contains(".sce/config.json"));
    }

    #[test]
    fn resolves_origin_remote_from_temp_git_repo() {
        let repo = unique_temp_dir("origin");
        init_git_repo(&repo);
        add_remote(&repo, "origin", "https://github.com/acme/widgets.git");

        let resolved = resolve_repository_identity(&repo, None, "origin")
            .expect("origin remote should resolve");
        assert_eq!(
            resolved.identity.canonical_identity,
            "github.com/acme/widgets"
        );
        assert_eq!(
            resolved.source,
            RepositoryIdentitySource::RemoteUrl {
                remote_name: "origin".to_string(),
            }
        );

        std::fs::remove_dir_all(&repo).expect("clean up temp repo");
    }

    #[test]
    fn resolves_configured_non_origin_remote_from_temp_git_repo() {
        let repo = unique_temp_dir("upstream");
        init_git_repo(&repo);
        add_remote(&repo, "origin", "git@github.com:acme/widgets.git");
        add_remote(&repo, "upstream", "git@github.com:acme/gadgets.git");

        let resolved = resolve_repository_identity(&repo, None, "upstream")
            .expect("upstream remote should resolve");
        assert_eq!(
            resolved.identity.canonical_identity,
            "github.com/acme/gadgets"
        );

        std::fs::remove_dir_all(&repo).expect("clean up temp repo");
    }

    #[test]
    fn repo_without_remotes_reports_missing_identity() {
        let repo = unique_temp_dir("no-remote");
        init_git_repo(&repo);

        let error = resolve_repository_identity(&repo, None, "origin")
            .expect_err("repo without remotes should fail");
        assert_eq!(
            error,
            RepositoryIdentityResolutionError::MissingIdentity {
                remote_name: "origin".to_string(),
            }
        );

        std::fs::remove_dir_all(&repo).expect("clean up temp repo");
    }

    #[test]
    fn explicit_identity_wins_over_real_remote() {
        let repo = unique_temp_dir("explicit-wins");
        init_git_repo(&repo);
        add_remote(&repo, "origin", "git@github.com:acme/widgets.git");

        let resolved = resolve_repository_identity(&repo, Some("acme-monorepo"), "origin")
            .expect("explicit identity should resolve");
        assert_eq!(resolved.identity.canonical_identity, "acme-monorepo");
        assert_eq!(resolved.source, RepositoryIdentitySource::ExplicitConfig);

        std::fs::remove_dir_all(&repo).expect("clean up temp repo");
    }

    #[test]
    fn non_repository_directory_reports_missing_identity() {
        let dir = unique_temp_dir("not-a-repo");

        let error = resolve_repository_identity(&dir, None, "origin")
            .expect_err("non-repository directory should fail");
        assert_eq!(
            error,
            RepositoryIdentityResolutionError::MissingIdentity {
                remote_name: "origin".to_string(),
            }
        );

        std::fs::remove_dir_all(&dir).expect("clean up temp dir");
    }

    #[test]
    fn repository_id_for_resolves_from_nested_launch_directory() {
        let dir = unique_temp_dir("repository-id-for");
        let first = dir.join("first");
        let second = dir.join("second");
        let without_remote = dir.join("no-remote");
        for repo in [&first, &second, &without_remote] {
            std::fs::create_dir_all(repo.join("src").join("module")).expect("create repo dirs");
            init_git_repo(repo);
        }
        add_remote(&first, "origin", "git@github.com:acme/first.git");
        add_remote(&second, "origin", "https://github.com/acme/second");

        let root_id = repository_id_for(&first).expect("repository identity");
        assert_eq!(
            repository_id_for(&first.join("src").join("module")),
            Some(root_id.clone())
        );
        assert_ne!(repository_id_for(&second), Some(root_id));
        assert_eq!(repository_id_for(&dir.join("not-a-repo")), None);
        assert_eq!(repository_id_for(&without_remote), None);

        std::fs::remove_dir_all(&dir).expect("clean up temp dir");
    }
}
