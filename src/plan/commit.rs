//! Apply-scoped staging cleanup, filesystem copy, JSON formatting, and
//! two-step local checkpoint commit / rollback primitives.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::{
    error::{DoxiteError, DoxiteResult},
    locations::ProjectLocations,
    namespace::{is_symlink_or_reparse_link, validate_windows_safe_segment},
};

/// Observed metadata of an existing live checkpoint archive before commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointMetadata {
    /// True when the entry is a symlink or any Windows reparse point.
    pub is_symlink_or_reparse: bool,
    /// True when the entry is a regular file.
    pub is_regular_file: bool,
    /// True when the entry is marked read-only.
    pub is_readonly: bool,
    /// Hard-link count of the underlying file (`>= 1`).
    pub link_count: u64,
}

/// Policy action governing live archive permission handling before Step-1
/// replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointClearanceAction {
    /// Replace directly without altering the existing checkpoint's permissions
    /// (always used on Unix, and on Windows when the checkpoint is writable).
    ReplaceWithoutClearance,
    /// Clear `readonly` on the verified sole-linked regular checkpoint before
    /// Windows Step-1 replacement, restoring `readonly = true` on failure.
    ClearReadonlyThenRestoreOnFailure,
}

/// Decides whether and how an existing live checkpoint archive may be replaced
/// without leaking metadata mutations to symlinks, reparse points, or
/// separately retained hard links.
///
/// # Errors
///
/// Returns a concise refusal reason when the live checkpoint is a symlink or
/// reparse point, is not a regular file, or would require in-place Windows
/// read-only clearance on a multi-linked file (`link_count != 1`).
pub fn decide_checkpoint_clearance(
    meta: CheckpointMetadata,
    requires_windows_clearance: bool,
) -> Result<CheckpointClearanceAction, String> {
    if meta.is_symlink_or_reparse {
        return Err(
            "symlink or reparse point rejected at live archive destination"
                .to_string(),
        );
    }
    if !meta.is_regular_file {
        return Err("non-regular file at live archive destination".to_string());
    }
    if !requires_windows_clearance || !meta.is_readonly {
        return Ok(CheckpointClearanceAction::ReplaceWithoutClearance);
    }
    if meta.link_count != 1 {
        return Err(format!(
            "refusing in-place readonly clearance on multi-linked live \
             archive (hard link count {})",
            meta.link_count
        ));
    }
    Ok(CheckpointClearanceAction::ClearReadonlyThenRestoreOnFailure)
}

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

    let (had_prior_archive, prior_readonly, clearance_action) =
        inspect_live_archive_before_commit(&locations.archive, pushed_commit)?;
    let mut cleared_in_place = false;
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
        // Ensure the private backup copy (link_count == 1) is writable so
        // cleanup succeeds on Windows without touching the live archive inode.
        let _ = set_regular_file_readonly(&prev_archive, false, true);
        if clearance_action
            == CheckpointClearanceAction::ClearReadonlyThenRestoreOnFailure
        {
            if let Err(clear_err) =
                set_regular_file_readonly(&locations.archive, false, true)
            {
                let _ = fs::remove_file(&prev_archive);
                return match pushed_commit {
                    Some(sha) => {
                        Err(DoxiteError::LocalFinalizationAfterRemotePush {
                            pushed_commit: sha.to_string(),
                            archive_committed: false,
                            cause: format!(
                                "cannot clear readonly on prior archive: \
                                 {clear_err}"
                            ),
                        })
                    },
                    None => Err(clear_err),
                };
            }
            cleared_in_place = true;
        }
    }

    // Step 1: atomically replace authoritative website.tar.xz.
    if let Err(step1_err) =
        committer.commit_archive(staged_archive, &locations.archive)
    {
        let _ = fs::remove_file(&prev_archive);
        let restore_err = if cleared_in_place {
            set_regular_file_readonly(&locations.archive, true, true).err()
        } else {
            None
        };
        return match (pushed_commit, restore_err) {
            (Some(sha), Some(r_err)) => {
                Err(DoxiteError::LocalFinalizationAfterRemotePush {
                    pushed_commit: sha.to_string(),
                    archive_committed: false,
                    cause: format!(
                        "{step1_err}; archive readonly restore failed: {r_err}"
                    ),
                })
            },
            (Some(sha), None) => {
                Err(DoxiteError::LocalFinalizationAfterRemotePush {
                    pushed_commit: sha.to_string(),
                    archive_committed: false,
                    cause: step1_err.to_string(),
                })
            },
            (None, Some(r_err)) => Err(DoxiteError::LocalCommitRollback {
                cause: step1_err.to_string(),
                rollback_error: Some(format!(
                    "archive readonly restore failed: {r_err}"
                )),
            }),
            (None, None) => Err(step1_err),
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

        // Local-only rollback: restore both live website tree and prior archive
        // (including prior read-only metadata on the restored private copy).
        let mut rollback_issues = Vec::new();
        if prev_website.exists()
            && !locations.website.exists()
            && let Err(err) = fs::rename(&prev_website, &locations.website)
        {
            rollback_issues.push(format!("website restore failed: {err}"));
        }
        if had_prior_archive {
            #[cfg(windows)]
            let _ = clear_readonly_if_regular_sole_link(&locations.archive);
            if let Err(err) = fs::rename(&prev_archive, &locations.archive) {
                rollback_issues.push(format!("archive restore failed: {err}"));
            } else if prior_readonly
                && let Err(err) =
                    set_regular_file_readonly(&locations.archive, true, false)
            {
                rollback_issues
                    .push(format!("archive readonly restore failed: {err}"));
            }
        } else {
            #[cfg(windows)]
            let _ = clear_readonly_if_regular_sole_link(&locations.archive);
            if let Err(err) = fs::remove_file(&locations.archive)
                && err.kind() != ErrorKind::NotFound
            {
                rollback_issues.push(format!("archive removal failed: {err}"));
            }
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

/// Windows `FILE_ATTRIBUTE_READONLY` flag (`0x0001`).
const WINDOWS_FILE_ATTRIBUTE_READONLY: u32 = 0x0001;
/// Windows `FILE_ATTRIBUTE_NORMAL` flag (`0x0080`).
const WINDOWS_FILE_ATTRIBUTE_NORMAL: u32 = 0x0080;

/// Computes the target Windows `dwFileAttributes` bitmask for toggling the
/// read-only flag on a regular file while preserving other attribute bits and
/// substituting `FILE_ATTRIBUTE_NORMAL` when clearing leaves zero bits set.
#[must_use]
pub const fn compute_windows_readonly_attributes(
    current_attrs: u32,
    readonly: bool,
) -> u32 {
    if readonly {
        (current_attrs & !WINDOWS_FILE_ATTRIBUTE_NORMAL)
            | WINDOWS_FILE_ATTRIBUTE_READONLY
    } else {
        let cleared = current_attrs & !WINDOWS_FILE_ATTRIBUTE_READONLY;
        if cleared == 0 {
            WINDOWS_FILE_ATTRIBUTE_NORMAL
        } else {
            cleared
        }
    }
}

/// Performs the non-mutating checkpoint eligibility check on `archive` under
/// `.doxite.lock` BEFORE any remote upload or Git push executes.
///
/// Permits an absent live archive; refuses symlinks, Windows reparse points,
/// non-regular files, and (on Windows) multi-linked read-only archives before
/// any remote side effect can happen.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] or [`DoxiteError::Io`]
/// if an existing live archive is ineligible for local checkpoint replacement.
pub(crate) fn check_live_archive_commit_eligibility(
    archive: &Path,
) -> DoxiteResult<()> {
    let _ = inspect_live_archive_before_commit(archive, None)?;
    Ok(())
}
fn inspect_live_archive_before_commit(
    archive: &Path,
    pushed_commit: Option<&str>,
) -> DoxiteResult<(bool, bool, CheckpointClearanceAction)> {
    let cp_meta = match read_checkpoint_metadata(archive) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok((
                false,
                false,
                CheckpointClearanceAction::ReplaceWithoutClearance,
            ));
        },
        Err(source) => {
            return Err(match pushed_commit {
                Some(sha) => DoxiteError::LocalFinalizationAfterRemotePush {
                    pushed_commit: sha.to_string(),
                    archive_committed: false,
                    cause: format!("cannot inspect prior archive: {source}"),
                },
                None => DoxiteError::Io {
                    path: archive.to_path_buf(),
                    source,
                },
            });
        },
        Ok(meta) => meta,
    };

    let action = decide_checkpoint_clearance(cp_meta, cfg!(windows)).map_err(
        |reason| match pushed_commit {
            Some(sha) => DoxiteError::LocalFinalizationAfterRemotePush {
                pushed_commit: sha.to_string(),
                archive_committed: false,
                cause: reason,
            },
            None => DoxiteError::PublicationSourceInvalidity {
                target: archive.display().to_string(),
                reason,
            },
        },
    )?;

    Ok((true, cp_meta.is_readonly, action))
}

fn read_checkpoint_metadata(path: &Path) -> io::Result<CheckpointMetadata> {
    #[cfg(unix)]
    {
        use crate::namespace::is_symlink_or_reparse_point;
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        Ok(CheckpointMetadata {
            is_symlink_or_reparse: is_symlink_or_reparse_point(&meta),
            is_regular_file: meta.is_file(),
            is_readonly: meta.permissions().readonly(),
            link_count: meta.nlink(),
        })
    }
    #[cfg(windows)]
    {
        inspect_windows_checkpoint_handle(path)
    }
}

#[cfg(windows)]
fn inspect_windows_handle_info(
    file: &File,
) -> io::Result<(CheckpointMetadata, u32)> {
    use std::os::windows::io::AsRawHandle;

    use crate::namespace::is_windows_reparse_attribute;

    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;

    #[repr(C)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    struct ByHandleFileInformation {
        dw_file_attributes: u32,
        ft_creation_time: FileTime,
        ft_last_access_time: FileTime,
        ft_last_write_time: FileTime,
        dw_volume_serial_number: u32,
        n_file_size_high: u32,
        n_file_size_low: u32,
        n_number_of_links: u32,
        n_file_index_high: u32,
        n_file_index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(
            h_file: *mut std::ffi::c_void,
            lp_file_information: *mut ByHandleFileInformation,
        ) -> i32;
    }

    let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
    // SAFETY: `file` holds a valid open Win32 handle for the duration of the
    // call, and `info` points to properly aligned writable memory matching
    // `BY_HANDLE_FILE_INFORMATION`.
    let ok = unsafe {
        GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr())
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `GetFileInformationByHandle` returned non-zero, initializing
    // `info`.
    let info = unsafe { info.assume_init() };
    let attrs = info.dw_file_attributes;
    let is_reparse = is_windows_reparse_attribute(attrs);
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
    let is_readonly = (attrs & WINDOWS_FILE_ATTRIBUTE_READONLY) != 0;
    Ok((
        CheckpointMetadata {
            is_symlink_or_reparse: is_reparse,
            is_regular_file: !is_reparse && !is_dir,
            is_readonly,
            link_count: u64::from(info.n_number_of_links),
        },
        attrs,
    ))
}

#[cfg(windows)]
fn inspect_windows_checkpoint_handle(
    path: &Path,
) -> io::Result<CheckpointMetadata> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
        )
        .open(path)?;
    let (cp_meta, _) = inspect_windows_handle_info(&file)?;
    Ok(cp_meta)
}

#[cfg(windows)]
fn set_windows_handle_readonly(
    path: &Path,
    readonly: bool,
    require_sole_link: bool,
) -> DoxiteResult<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};

    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_BASIC_INFO_CLASS: i32 = 0;

    #[repr(C)]
    struct FileBasicInfo {
        creation_time: i64,
        last_access_time: i64,
        last_write_time: i64,
        change_time: i64,
        file_attributes: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileInformationByHandle(
            h_file: *mut std::ffi::c_void,
            file_information_class: i32,
            lp_file_information: *const std::ffi::c_void,
            dw_buffer_size: u32,
        ) -> i32;
    }

    // Open the entry once without following reparse points so inspection and
    // attribute update operate on the exact same kernel file object.
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .custom_flags(
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
        )
        .open(path)
        .map_err(|source| DoxiteError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    let (cp_meta, current_attrs) = inspect_windows_handle_info(&file)
        .map_err(|source| DoxiteError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    validate_handle_for_readonly_change(path, cp_meta, require_sole_link)?;
    if cp_meta.is_readonly == readonly {
        return Ok(());
    }
    let next_attrs =
        compute_windows_readonly_attributes(current_attrs, readonly);
    let basic = FileBasicInfo {
        creation_time: 0,
        last_access_time: 0,
        last_write_time: 0,
        change_time: 0,
        file_attributes: next_attrs,
    };
    // SAFETY: `file` holds an open handle with FILE_WRITE_ATTRIBUTES, and
    // `basic` is a valid, properly aligned `FILE_BASIC_INFO` struct for class
    // `FileBasicInfo` (0) with exact byte length `size_of::<FileBasicInfo>()`.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FILE_BASIC_INFO_CLASS,
            (&raw const basic).cast::<std::ffi::c_void>(),
            u32::try_from(std::mem::size_of::<FileBasicInfo>())
                .unwrap_or(u32::MAX),
        )
    };
    if ok == 0 {
        return Err(DoxiteError::Io {
            path: path.to_path_buf(),
            source: io::Error::last_os_error(),
        });
    }
    Ok(())
}

fn validate_handle_for_readonly_change(
    path: &Path,
    cp_meta: CheckpointMetadata,
    require_sole_link: bool,
) -> DoxiteResult<()> {
    if cp_meta.is_symlink_or_reparse {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: path.display().to_string(),
            reason: "refusing to modify permissions of symlink or reparse \
                     point"
                .to_string(),
        });
    }
    if !cp_meta.is_regular_file {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: path.display().to_string(),
            reason: "refusing to modify permissions of non-regular file"
                .to_string(),
        });
    }
    if require_sole_link && cp_meta.link_count != 1 {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: path.display().to_string(),
            reason: format!(
                "refusing to modify permissions of multi-linked file (hard \
                 link count {})",
                cp_meta.link_count
            ),
        });
    }
    Ok(())
}

fn set_regular_file_readonly(
    path: &Path,
    readonly: bool,
    require_sole_link: bool,
) -> DoxiteResult<()> {
    #[cfg(windows)]
    {
        set_windows_handle_readonly(path, readonly, require_sole_link)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let lstat =
            fs::symlink_metadata(path).map_err(|source| DoxiteError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        let cp_lstat = CheckpointMetadata {
            is_symlink_or_reparse: lstat.file_type().is_symlink(),
            is_regular_file: lstat.is_file(),
            is_readonly: lstat.permissions().readonly(),
            link_count: lstat.nlink(),
        };
        validate_handle_for_readonly_change(
            path,
            cp_lstat,
            require_sole_link,
        )?;

        let file = File::open(path).map_err(|source| DoxiteError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let fstat = file.metadata().map_err(|source| DoxiteError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if fstat.dev() != lstat.dev() || fstat.ino() != lstat.ino() {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: path.display().to_string(),
                reason: "checkpoint file identity changed before permission \
                         update"
                    .to_string(),
            });
        }
        let cp_fstat = CheckpointMetadata {
            is_symlink_or_reparse: false,
            is_regular_file: fstat.is_file(),
            is_readonly: fstat.permissions().readonly(),
            link_count: fstat.nlink(),
        };
        validate_handle_for_readonly_change(
            path,
            cp_fstat,
            require_sole_link,
        )?;
        let mut perms = fstat.permissions();
        if perms.readonly() != readonly {
            let mode = perms.mode();
            let next = if readonly {
                mode & !0o222
            } else {
                mode | 0o200
            };
            perms.set_mode(next);
            file.set_permissions(perms)
                .map_err(|source| DoxiteError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
        }
        Ok(())
    }
}

#[cfg(windows)]
fn clear_readonly_if_regular_sole_link(path: &Path) -> DoxiteResult<()> {
    match read_checkpoint_metadata(path) {
        Ok(meta)
            if !meta.is_symlink_or_reparse
                && meta.is_regular_file
                && meta.is_readonly
                && meta.link_count == 1 =>
        {
            set_regular_file_readonly(path, false, true)
        },
        _ => Ok(()),
    }
}

/// Copies a directory tree recursively into a fresh exclusive destination,
/// rejecting symlinks/reparse links and failing closed on any host directory or
/// file alias collision (`AlreadyExists`).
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
    if is_symlink_or_reparse_link(source, &root_meta) {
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
    fs::create_dir(destination).map_err(|source_err| {
        if source_err.kind() == ErrorKind::AlreadyExists {
            DoxiteError::PublicationSourceInvalidity {
                target: destination.display().to_string(),
                reason: "host directory alias or collision rejected during \
                         staging copy"
                    .to_string(),
            }
        } else {
            DoxiteError::Io {
                path: destination.to_path_buf(),
                source: source_err,
            }
        }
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
        let Some(name_str) = name.to_str() else {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: child.display().to_string(),
                reason: "non-UTF-8 filename in source artifacts".to_string(),
            });
        };
        validate_windows_safe_segment(name_str).map_err(|reason| {
            DoxiteError::PublicationSourceInvalidity {
                target: child.display().to_string(),
                reason,
            }
        })?;
        let target = destination.join(name);
        let meta = fs::symlink_metadata(&child).map_err(|source_err| {
            DoxiteError::Io {
                path: child.clone(),
                source: source_err,
            }
        })?;
        if is_symlink_or_reparse_link(&child, &meta) {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: child.display().to_string(),
                reason: "symlink rejected".to_string(),
            });
        } else if meta.is_dir() {
            copy_directory_tree(&child, &target)?;
        } else if meta.is_file() {
            let mut src_file =
                File::open(&child).map_err(|source_err| DoxiteError::Io {
                    path: child.clone(),
                    source: source_err,
                })?;
            let mut dst_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|source_err| {
                    if source_err.kind() == ErrorKind::AlreadyExists {
                        DoxiteError::PublicationSourceInvalidity {
                            target: target.display().to_string(),
                            reason: "host file alias or duplicate file \
                                     rejected during staging copy"
                                .to_string(),
                        }
                    } else {
                        DoxiteError::Io {
                            path: target.clone(),
                            source: source_err,
                        }
                    }
                })?;
            io::copy(&mut src_file, &mut dst_file).map_err(|source_err| {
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
