//! Apply-scoped staging cleanup, filesystem copy, JSON formatting, and
//! two-step local checkpoint commit / rollback primitives.

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::{
    error::{DoxiteError, DoxiteResult},
    locations::ProjectLocations,
};

/// Prefix for Apply-scoped staged website directories.
pub(crate) const APPLY_STAGING_DIR_PREFIX: &str = ".website-staging-";
/// Prefix for Apply-scoped backup website directories.
pub(crate) const APPLY_PREV_DIR_PREFIX: &str = ".website-prev-";
/// Prefix for Apply-scoped staged archives.
pub(crate) const APPLY_STAGING_ARCHIVE_PREFIX: &str =
    ".website.tar.xz.staging-";
/// Prefix for Apply-scoped backup archives.
pub(crate) const APPLY_PREV_ARCHIVE_PREFIX: &str = ".website.tar.xz.prev-";

/// Strategy executing the two-step local checkpoint commit.
///
/// Separates durable checkpoint orchestration from raw filesystem rename calls
/// so integration tests can verify rollback and post-push failure recovery
/// deterministically without ambient permission hacks.
pub trait LocalCommitter {
    /// Atomically replaces `live_archive` with `staged_archive` (Step 1).
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::Io`] if renaming the archive fails.
    fn commit_archive(
        &self,
        staged_archive: &Path,
        live_archive: &Path,
    ) -> DoxiteResult<()>;

    /// Swaps `staged_tree` onto `live_tree` using `backup_tree` (Step 2).
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::Io`] if swapping the website tree fails.
    fn swap_website_tree(
        &self,
        staged_tree: &Path,
        live_tree: &Path,
        backup_tree: &Path,
    ) -> DoxiteResult<()>;
}

/// Default filesystem implementation of [`LocalCommitter`].
#[derive(Clone, Copy, Debug, Default)]
pub struct FsLocalCommitter;

impl LocalCommitter for FsLocalCommitter {
    fn commit_archive(
        &self,
        staged_archive: &Path,
        live_archive: &Path,
    ) -> DoxiteResult<()> {
        fs::rename(staged_archive, live_archive).map_err(|source| {
            DoxiteError::Io {
                path: live_archive.to_path_buf(),
                source,
            }
        })
    }

    fn swap_website_tree(
        &self,
        staged_tree: &Path,
        live_tree: &Path,
        backup_tree: &Path,
    ) -> DoxiteResult<()> {
        if live_tree.exists() {
            fs::rename(live_tree, backup_tree).map_err(|source| {
                DoxiteError::Io {
                    path: live_tree.to_path_buf(),
                    source,
                }
            })?;
        }
        fs::rename(staged_tree, live_tree).map_err(|source| DoxiteError::Io {
            path: live_tree.to_path_buf(),
            source,
        })
    }
}

/// Drop guard removing an Apply-scoped temporary file or directory if it
/// still exists on an early-return error path.
pub(crate) struct ApplyTempGuard {
    path: PathBuf,
    is_dir: bool,
    armed: bool,
}

impl ApplyTempGuard {
    pub(crate) fn file(path: PathBuf) -> Self {
        Self {
            path,
            is_dir: false,
            armed: true,
        }
    }

    pub(crate) fn dir(path: PathBuf) -> Self {
        Self {
            path,
            is_dir: true,
            armed: true,
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ApplyTempGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.is_dir {
            let _ = fs::remove_dir_all(&self.path);
        } else {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Sweeps ONLY Apply-scoped orphaned temporaries while holding `.doxite.lock`.
///
/// Plan-scoped resources (`refs/doxite/fetch/*` and plan `TempDir`s) are never
/// touched here.
pub(crate) fn sweep_orphaned_apply_temporaries(
    locations: &ProjectLocations,
) -> DoxiteResult<()> {
    sweep_matching_entries(
        &locations.artifacts,
        &[APPLY_STAGING_DIR_PREFIX, APPLY_PREV_DIR_PREFIX],
    )?;
    sweep_matching_entries(
        &locations.publications,
        &[APPLY_STAGING_ARCHIVE_PREFIX, APPLY_PREV_ARCHIVE_PREFIX],
    )?;
    Ok(())
}

fn sweep_matching_entries(dir: &Path, prefixes: &[&str]) -> DoxiteResult<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(DoxiteError::Io {
                path: dir.to_path_buf(),
                source,
            });
        },
    };
    for entry in entries {
        let entry = entry.map_err(|source| DoxiteError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !prefixes.iter().any(|prefix| name_str.starts_with(prefix)) {
            continue;
        }
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        if meta.is_dir() {
            let _ = fs::remove_dir_all(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

/// Executes the two-step local checkpoint commit with rollback handling.
pub(crate) fn execute_local_checkpoint_commit(
    locations: &ProjectLocations,
    staged_archive: &Path,
    staged_tree: &Path,
    nonce: &str,
    pushed_commit: Option<&str>,
    committer: &dyn LocalCommitter,
) -> DoxiteResult<()> {
    let prev_archive = locations
        .publications
        .join(format!("{APPLY_PREV_ARCHIVE_PREFIX}{nonce}"));
    let prev_website = locations
        .artifacts
        .join(format!("{APPLY_PREV_DIR_PREFIX}{nonce}"));

    let had_prior_archive = locations.archive.is_file();
    if had_prior_archive {
        fs::copy(&locations.archive, &prev_archive).map_err(|source| {
            let cause = format!("cannot back up prior archive: {source}");
            match pushed_commit {
                Some(sha) => DoxiteError::LocalFinalizationAfterRemotePush {
                    pushed_commit: sha.to_string(),
                    archive_committed: false,
                    cause,
                },
                None => DoxiteError::Io {
                    path: prev_archive.clone(),
                    source,
                },
            }
        })?;
    }

    // Step 1: atomically replace authoritative website.tar.xz.
    if let Err(step1_err) =
        committer.commit_archive(staged_archive, &locations.archive)
    {
        let _ = fs::remove_file(&prev_archive);
        return match pushed_commit {
            Some(sha) => Err(DoxiteError::LocalFinalizationAfterRemotePush {
                pushed_commit: sha.to_string(),
                archive_committed: false,
                cause: step1_err.to_string(),
            }),
            None => Err(step1_err),
        };
    }

    // Step 2: swap staged website directory onto live website tree.
    if let Err(step2_err) = committer.swap_website_tree(
        staged_tree,
        &locations.website,
        &prev_website,
    ) {
        if let Some(sha) = pushed_commit {
            if prev_website.exists() && !locations.website.exists() {
                let _ = fs::rename(&prev_website, &locations.website);
            }
            let _ = fs::remove_file(&prev_archive);
            return Err(DoxiteError::LocalFinalizationAfterRemotePush {
                pushed_commit: sha.to_string(),
                archive_committed: true,
                cause: step2_err.to_string(),
            });
        }

        // Local-only rollback: restore both live website tree and prior archive.
        let mut rollback_issues = Vec::new();
        if prev_website.exists()
            && !locations.website.exists()
            && let Err(err) = fs::rename(&prev_website, &locations.website)
        {
            rollback_issues.push(format!("website restore failed: {err}"));
        }
        if had_prior_archive {
            if let Err(err) = fs::rename(&prev_archive, &locations.archive) {
                rollback_issues.push(format!("archive restore failed: {err}"));
            }
        } else if let Err(err) = fs::remove_file(&locations.archive)
            && err.kind() != ErrorKind::NotFound
        {
            rollback_issues.push(format!("archive removal failed: {err}"));
        }
        let rollback_error = if rollback_issues.is_empty() {
            None
        } else {
            Some(rollback_issues.join("; "))
        };
        return Err(DoxiteError::LocalCommitRollback {
            cause: step2_err.to_string(),
            rollback_error,
        });
    }

    let _ = fs::remove_file(&prev_archive);
    if prev_website.exists() {
        let _ = fs::remove_dir_all(&prev_website);
    }
    Ok(())
}

/// Copies a directory tree recursively, preserving symlinks verbatim so
/// downstream `reject_symlinks_in_tree` catches and refuses them cleanly.
pub(crate) fn copy_directory_tree(
    source: &Path,
    destination: &Path,
) -> DoxiteResult<()> {
    let root_meta = fs::symlink_metadata(source).map_err(|source_err| {
        DoxiteError::Io {
            path: source.to_path_buf(),
            source: source_err,
        }
    })?;
    if root_meta.file_type().is_symlink() {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: source.display().to_string(),
            reason: "symlink rejected at source directory root".to_string(),
        });
    }
    if !root_meta.is_dir() {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: source.display().to_string(),
            reason: "non-directory at source root".to_string(),
        });
    }
    fs::create_dir_all(destination).map_err(|source_err| DoxiteError::Io {
        path: destination.to_path_buf(),
        source: source_err,
    })?;
    let mut children: Vec<PathBuf> = Vec::new();
    for entry in
        fs::read_dir(source).map_err(|source_err| DoxiteError::Io {
            path: source.to_path_buf(),
            source: source_err,
        })?
    {
        let entry = entry.map_err(|source_err| DoxiteError::Io {
            path: source.to_path_buf(),
            source: source_err,
        })?;
        children.push(entry.path());
    }
    children.sort();

    for child in children {
        let Some(name) = child.file_name() else {
            continue;
        };
        let target = destination.join(name);
        let meta = fs::symlink_metadata(&child).map_err(|source_err| {
            DoxiteError::Io {
                path: child.clone(),
                source: source_err,
            }
        })?;
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            {
                let link_target =
                    fs::read_link(&child).map_err(|source_err| {
                        DoxiteError::Io {
                            path: child.clone(),
                            source: source_err,
                        }
                    })?;
                std::os::unix::fs::symlink(&link_target, &target).map_err(
                    |source_err| DoxiteError::Io {
                        path: target,
                        source: source_err,
                    },
                )?;
            }
            #[cfg(not(unix))]
            {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: child.display().to_string(),
                    reason: "symlink rejected".to_string(),
                });
            }
        } else if meta.is_dir() {
            copy_directory_tree(&child, &target)?;
        } else if meta.is_file() {
            fs::copy(&child, &target).map_err(|source_err| {
                DoxiteError::Io {
                    path: target,
                    source: source_err,
                }
            })?;
        } else {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: child.display().to_string(),
                reason: "non-regular file in source artifacts".to_string(),
            });
        }
    }
    Ok(())
}

/// Serializes `value` as 4-space indented JSON matching Python `json.dump`.
pub(crate) fn to_pretty_json_4<T: Serialize>(
    value: &T,
) -> DoxiteResult<String> {
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut serializer =
        serde_json::Serializer::with_formatter(&mut buf, formatter);
    value.serialize(&mut serializer).map_err(|error| {
        DoxiteError::PublicationSourceInvalidity {
            target: "json".to_string(),
            reason: format!("cannot serialize JSON manifest: {error}"),
        }
    })?;
    String::from_utf8(buf).map_err(|error| {
        DoxiteError::PublicationSourceInvalidity {
            target: "json".to_string(),
            reason: format!("non-UTF-8 JSON output: {error}"),
        }
    })
}
