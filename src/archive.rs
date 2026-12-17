//! Safe, deterministic archive inspection, extraction, and packing.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Cursor, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

use lzma_rust2::{XzOptions, XzReader, XzWriter};
use sha2::{Digest, Sha256};
use tar::{Archive, Builder, EntryType, Header};

use crate::{
    error::{DoxiteError, DoxiteResult},
    namespace::{
        EntryKind, ExclusiveTreeWriter, FsDirHostOps, NamespacePreflight,
        is_symlink_or_reparse_link, validate_windows_safe_relative_path,
    },
};

/// Archive container + compression format abstraction.
///
/// Initial v0.1 releases emit `.tar.xz` for seamless compatibility with
/// `emcdproj` `1.62.3`; this seam supports adding `.tar.zst` later without
/// changing callers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveFormat {
    /// Deterministic POSIX/GNU tar compressed with pure-Rust XZ.
    #[default]
    TarXz,
}

/// Computes lowercase hexadecimal SHA-256 of `bytes`.
#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Computes lowercase hexadecimal SHA-256 of a regular file on disk.
///
/// # Errors
///
/// Returns [`DoxiteError::Io`] if `path` cannot be read.
pub fn sha256_file(path: &Path) -> DoxiteResult<String> {
    let mut file = File::open(path).map_err(|source| DoxiteError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buf).map_err(|source| DoxiteError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Validates and snapshots all regular files in an archive byte buffer.
///
/// Inspects every member without extracting to disk, rejecting absolute paths,
/// traversal (`..`), symlinks, hardlinks, devices, FIFOs, and unknown entry
/// types. Returns a map of normalized relative path -> lowercase SHA-256 hex.
///
/// # Errors
///
/// Returns [`DoxiteError::ArchiveInvalidity`] on corrupt streams or unsafe
/// members.
pub fn inspect_archive_bytes(
    bytes: &[u8],
    format: ArchiveFormat,
    label: &str,
) -> DoxiteResult<BTreeMap<String, String>> {
    let mut tar_bytes = Vec::new();
    decompress_archive(bytes, format, label, &mut tar_bytes)?;

    let mut archive = Archive::new(Cursor::new(&tar_bytes));
    let entries =
        archive
            .entries()
            .map_err(|error| DoxiteError::ArchiveInvalidity {
                target: label.to_string(),
                reason: format!("unreadable archive: {error}"),
            })?;

    let mut preflight = NamespacePreflight::new();
    let mut manifest = BTreeMap::new();
    for entry_result in entries {
        let mut entry =
            entry_result.map_err(|error| DoxiteError::ArchiveInvalidity {
                target: label.to_string(),
                reason: format!("unreadable archive member: {error}"),
            })?;
        match validate_tar_member(&entry, label)? {
            None => {},
            Some(ValidatedMember::Directory(relative)) => {
                preflight
                    .register(&relative, EntryKind::Directory)
                    .map_err(|reason| DoxiteError::ArchiveInvalidity {
                        target: relative,
                        reason,
                    })?;
            },
            Some(ValidatedMember::File(relative)) => {
                preflight.register(&relative, EntryKind::File).map_err(
                    |reason| DoxiteError::ArchiveInvalidity {
                        target: relative.clone(),
                        reason,
                    },
                )?;
                let mut content = Vec::new();
                entry.read_to_end(&mut content).map_err(|error| {
                    DoxiteError::ArchiveInvalidity {
                        target: relative.clone(),
                        reason: format!("cannot read archive member: {error}"),
                    }
                })?;
                manifest.insert(relative, sha256_bytes(&content));
            },
        }
    }

    Ok(manifest)
}

/// Snapshots member SHA-256 digests from an archive on disk without extraction.
///
/// Returns an empty map only when `archive_path` is genuinely absent. A
/// dangling symlink, non-regular file, or corrupt archive fails closed.
///
/// # Errors
///
/// Returns [`DoxiteError::ArchiveInvalidity`] on broken, unreadable, or unsafe
/// archives.
pub fn snapshot_archive(
    archive_path: &Path,
) -> DoxiteResult<BTreeMap<String, String>> {
    match fs::symlink_metadata(archive_path) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(BTreeMap::new());
        },
        Err(error) => {
            return Err(DoxiteError::ArchiveInvalidity {
                target: archive_path.display().to_string(),
                reason: format!("unreadable archive: {error}"),
            });
        },
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                let target = fs::metadata(archive_path).map_err(|error| {
                    DoxiteError::ArchiveInvalidity {
                        target: archive_path.display().to_string(),
                        reason: format!("broken archive symlink: {error}"),
                    }
                })?;
                if !target.is_file() {
                    return Err(DoxiteError::ArchiveInvalidity {
                        target: archive_path.display().to_string(),
                        reason: "archive is not a regular file".to_string(),
                    });
                }
            } else if !meta.is_file() {
                return Err(DoxiteError::ArchiveInvalidity {
                    target: archive_path.display().to_string(),
                    reason: "archive is not a regular file".to_string(),
                });
            }
        },
    }
    let bytes = fs::read(archive_path).map_err(|error| {
        DoxiteError::ArchiveInvalidity {
            target: archive_path.display().to_string(),
            reason: format!("unreadable archive: {error}"),
        }
    })?;
    inspect_archive_bytes(
        &bytes,
        ArchiveFormat::TarXz,
        &archive_path.display().to_string(),
    )
}

/// Reads a single validated member purely in memory from archive bytes.
///
/// Validates all members in the archive before returning the requested file's
/// content, writing nothing to disk.
///
/// # Errors
///
/// Returns [`DoxiteError::ArchiveInvalidity`] on corrupt or unsafe archives.
pub fn read_archive_member_from_bytes(
    bytes: &[u8],
    format: ArchiveFormat,
    member_path: &str,
    label: &str,
) -> DoxiteResult<Option<Vec<u8>>> {
    let target_norm = normalize_relative_member(member_path);
    let mut tar_bytes = Vec::new();
    decompress_archive(bytes, format, label, &mut tar_bytes)?;

    let mut archive = Archive::new(Cursor::new(&tar_bytes));
    let entries =
        archive
            .entries()
            .map_err(|error| DoxiteError::ArchiveInvalidity {
                target: label.to_string(),
                reason: format!("unreadable archive: {error}"),
            })?;

    let mut preflight = NamespacePreflight::new();
    let mut found = None;
    for entry_result in entries {
        let mut entry =
            entry_result.map_err(|error| DoxiteError::ArchiveInvalidity {
                target: label.to_string(),
                reason: format!("unreadable archive member: {error}"),
            })?;
        match validate_tar_member(&entry, label)? {
            None => {},
            Some(ValidatedMember::Directory(relative)) => {
                preflight
                    .register(&relative, EntryKind::Directory)
                    .map_err(|reason| DoxiteError::ArchiveInvalidity {
                        target: relative,
                        reason,
                    })?;
            },
            Some(ValidatedMember::File(relative)) => {
                preflight.register(&relative, EntryKind::File).map_err(
                    |reason| DoxiteError::ArchiveInvalidity {
                        target: relative.clone(),
                        reason,
                    },
                )?;
                if relative == target_norm {
                    let mut content = Vec::new();
                    entry.read_to_end(&mut content).map_err(|error| {
                        DoxiteError::ArchiveInvalidity {
                            target: relative,
                            reason: format!(
                                "cannot read archive member: {error}"
                            ),
                        }
                    })?;
                    found = Some(content);
                }
            },
        }
    }

    Ok(found)
}

/// Reads a single member purely in memory from an archive file on disk.
///
/// # Errors
///
/// Returns [`DoxiteError::ArchiveInvalidity`] if the archive is unreadable,
/// corrupt, or contains unsafe members.
pub fn read_archive_member(
    archive_path: &Path,
    member_path: &str,
) -> DoxiteResult<Option<Vec<u8>>> {
    let bytes = fs::read(archive_path).map_err(|error| {
        DoxiteError::ArchiveInvalidity {
            target: archive_path.display().to_string(),
            reason: format!("unreadable archive: {error}"),
        }
    })?;
    read_archive_member_from_bytes(
        &bytes,
        ArchiveFormat::TarXz,
        member_path,
        &archive_path.display().to_string(),
    )
}

/// Extracts an archive safely into `destination` after full pre-validation.
///
/// Performs a complete validation pass over all members before creating or
/// writing any file in `destination`, so any malicious member (even last in
/// the archive) leaves `destination` untouched.
///
/// # Errors
///
/// Returns [`DoxiteError::ArchiveInvalidity`] or [`DoxiteError::Io`] on
/// unsafe members, corrupt streams, or filesystem errors.
pub fn safe_extract_archive(
    archive_path: &Path,
    destination: &Path,
) -> DoxiteResult<()> {
    let bytes = fs::read(archive_path).map_err(|error| {
        DoxiteError::ArchiveInvalidity {
            target: archive_path.display().to_string(),
            reason: format!("unreadable archive: {error}"),
        }
    })?;
    safe_extract_archive_bytes(
        &bytes,
        ArchiveFormat::TarXz,
        destination,
        &archive_path.display().to_string(),
    )
}

/// Extracts archive bytes safely into `destination` after full pre-validation.
///
/// # Errors
///
/// Returns [`DoxiteError::ArchiveInvalidity`] or [`DoxiteError::Io`] on
/// unsafe members, corrupt streams, or filesystem errors.
pub fn safe_extract_archive_bytes(
    bytes: &[u8],
    format: ArchiveFormat,
    destination: &Path,
    label: &str,
) -> DoxiteResult<()> {
    let mut tar_bytes = Vec::new();
    decompress_archive(bytes, format, label, &mut tar_bytes)?;

    // Pass 1: validate every member and implicit ancestor namespace in memory
    // before creating any directory or writing any file to disk.
    {
        let mut preflight = NamespacePreflight::new();
        let mut archive = Archive::new(Cursor::new(&tar_bytes));
        let entries = archive.entries().map_err(|error| {
            DoxiteError::ArchiveInvalidity {
                target: label.to_string(),
                reason: format!("unreadable archive: {error}"),
            }
        })?;
        for entry_result in entries {
            let entry = entry_result.map_err(|error| {
                DoxiteError::ArchiveInvalidity {
                    target: label.to_string(),
                    reason: format!("unreadable archive member: {error}"),
                }
            })?;
            match validate_tar_member(&entry, label)? {
                None => {},
                Some(ValidatedMember::Directory(relative)) => {
                    preflight
                        .register(&relative, EntryKind::Directory)
                        .map_err(|reason| DoxiteError::ArchiveInvalidity {
                            target: relative,
                            reason,
                        })?;
                },
                Some(ValidatedMember::File(relative)) => {
                    preflight.register(&relative, EntryKind::File).map_err(
                        |reason| DoxiteError::ArchiveInvalidity {
                            target: relative,
                            reason,
                        },
                    )?;
                },
            }
        }
    }

    // Pass 2: materialize validated entries with exclusive directory and file
    // creation guards so volume aliases can never silently merge or overwrite.
    fs::create_dir_all(destination).map_err(|source| DoxiteError::Io {
        path: destination.to_path_buf(),
        source,
    })?;
    let mut writer =
        ExclusiveTreeWriter::new(destination.to_path_buf(), &FsDirHostOps);
    let mut archive = Archive::new(Cursor::new(&tar_bytes));
    let entries =
        archive
            .entries()
            .map_err(|error| DoxiteError::ArchiveInvalidity {
                target: label.to_string(),
                reason: format!("unreadable archive: {error}"),
            })?;
    for entry_result in entries {
        let mut entry =
            entry_result.map_err(|error| DoxiteError::ArchiveInvalidity {
                target: label.to_string(),
                reason: format!("unreadable archive member: {error}"),
            })?;
        match validate_tar_member(&entry, label)? {
            None => {},
            Some(ValidatedMember::Directory(relative)) => {
                writer.ensure_fresh_dir(&relative, true)?;
            },
            Some(ValidatedMember::File(relative)) => {
                let mut content = Vec::new();
                entry.read_to_end(&mut content).map_err(|error| {
                    DoxiteError::ArchiveInvalidity {
                        target: relative.clone(),
                        reason: format!("cannot read archive member: {error}"),
                    }
                })?;
                writer.write_fresh_file(&relative, &content, true)?;
            },
        }
    }

    Ok(())
}

/// Packs `source_dir` deterministically into `destination` and returns SHA-256.
///
/// Walks `source_dir` in sorted UTF-8 lexical order (rejecting symlinks and
/// non-regular files), normalizes tar metadata (`mtime = 0`, `uid = 0`,
/// `gid = 0`, empty user/group names, `0o755` dirs, `0o644` files), syncs the
/// written file to disk, and returns its lowercase hex SHA-256 digest.
///
/// # Errors
///
/// Returns [`DoxiteError::ArchiveInvalidity`] or [`DoxiteError::Io`] if
/// `source_dir` contains unsafe entries or archive writing fails.
pub fn pack_deterministic_archive(
    source_dir: &Path,
    destination: &Path,
    format: ArchiveFormat,
) -> DoxiteResult<String> {
    let mut entries: Vec<(String, PathBuf, bool)> = Vec::new();
    collect_directory_entries(source_dir, source_dir, &mut entries)?;
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let mut preflight = NamespacePreflight::new();
    for (relative, _, is_dir) in &entries {
        let kind = if *is_dir {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        preflight.register(relative, kind).map_err(|reason| {
            DoxiteError::ArchiveInvalidity {
                target: relative.clone(),
                reason,
            }
        })?;
    }

    let mut tar_buffer = Vec::new();
    {
        let mut builder = Builder::new(&mut tar_buffer);
        for (relative, full_path, is_dir) in &entries {
            let mut header = Header::new_gnu();
            header.set_mtime(0);
            header.set_uid(0);
            header.set_gid(0);
            header.set_device_major(0).map_err(|error| {
                DoxiteError::ArchiveInvalidity {
                    target: relative.clone(),
                    reason: format!("cannot set tar device major: {error}"),
                }
            })?;
            header.set_device_minor(0).map_err(|error| {
                DoxiteError::ArchiveInvalidity {
                    target: relative.clone(),
                    reason: format!("cannot set tar device minor: {error}"),
                }
            })?;
            let _ = header.set_username("");
            let _ = header.set_groupname("");

            if *is_dir {
                header.set_entry_type(EntryType::Directory);
                header.set_mode(0o755);
                header.set_size(0);
                header.set_cksum();
                let dir_name = format!("{relative}/");
                builder
                    .append_data(&mut header, &dir_name, std::io::empty())
                    .map_err(|error| DoxiteError::ArchiveInvalidity {
                        target: relative.clone(),
                        reason: format!("cannot append dir to tar: {error}"),
                    })?;
            } else {
                let bytes =
                    fs::read(full_path).map_err(|source| DoxiteError::Io {
                        path: full_path.clone(),
                        source,
                    })?;
                header.set_entry_type(EntryType::Regular);
                header.set_mode(0o644);
                header.set_size(bytes.len() as u64);
                header.set_cksum();
                builder
                    .append_data(&mut header, relative, Cursor::new(&bytes))
                    .map_err(|error| DoxiteError::ArchiveInvalidity {
                        target: relative.clone(),
                        reason: format!("cannot append file to tar: {error}"),
                    })?;
            }
        }
        builder
            .finish()
            .map_err(|error| DoxiteError::ArchiveInvalidity {
                target: destination.display().to_string(),
                reason: format!("cannot finish tar stream: {error}"),
            })?;
    }

    let compressed = compress_archive(&tar_buffer, format, destination)?;
    let digest = sha256_bytes(&compressed);

    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|source| DoxiteError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let mut out =
        File::create(destination).map_err(|source| DoxiteError::Io {
            path: destination.to_path_buf(),
            source,
        })?;
    out.write_all(&compressed)
        .map_err(|source| DoxiteError::Io {
            path: destination.to_path_buf(),
            source,
        })?;
    out.sync_all().map_err(|source| DoxiteError::Io {
        path: destination.to_path_buf(),
        source,
    })?;

    Ok(digest)
}

enum ValidatedMember {
    Directory(String),
    File(String),
}

fn validate_tar_member<R: Read>(
    entry: &tar::Entry<'_, R>,
    label: &str,
) -> DoxiteResult<Option<ValidatedMember>> {
    let raw_bytes = entry.path_bytes();
    let raw_name = std::str::from_utf8(&raw_bytes).map_err(|_| {
        DoxiteError::ArchiveInvalidity {
            target: label.to_string(),
            reason: "non-UTF-8 archive member path rejected".to_string(),
        }
    })?;
    if raw_name.starts_with('/')
        || raw_name.starts_with('\\')
        || raw_name.contains('\0')
    {
        return Err(DoxiteError::ArchiveInvalidity {
            target: raw_name.to_string(),
            reason: "absolute path rejected".to_string(),
        });
    }
    let slash_normalized = raw_name.replace('\\', "/");
    if slash_normalized.split('/').any(|part| part == "..") {
        return Err(DoxiteError::ArchiveInvalidity {
            target: raw_name.to_string(),
            reason: "traversal rejected".to_string(),
        });
    }

    let entry_type = entry.header().entry_type();
    if entry_type.is_symlink() || entry_type.is_hard_link() {
        return Err(DoxiteError::ArchiveInvalidity {
            target: raw_name.to_string(),
            reason: "link rejected".to_string(),
        });
    }
    if entry_type.is_character_special()
        || entry_type.is_block_special()
        || entry_type.is_fifo()
    {
        return Err(DoxiteError::ArchiveInvalidity {
            target: raw_name.to_string(),
            reason: "special file rejected".to_string(),
        });
    }
    if !(entry_type.is_file() || entry_type.is_dir()) {
        return Err(DoxiteError::ArchiveInvalidity {
            target: raw_name.to_string(),
            reason: "non-regular rejected".to_string(),
        });
    }

    let cleaned = normalize_relative_member(&slash_normalized);
    if cleaned.is_empty() || cleaned == "." {
        return Ok(None);
    }
    validate_windows_safe_relative_path(&cleaned).map_err(|reason| {
        DoxiteError::ArchiveInvalidity {
            target: raw_name.to_string(),
            reason,
        }
    })?;
    if entry_type.is_dir() {
        Ok(Some(ValidatedMember::Directory(cleaned)))
    } else {
        Ok(Some(ValidatedMember::File(cleaned)))
    }
}

fn normalize_relative_member(name: &str) -> String {
    let mut current = name.replace('\\', "/");
    while let Some(rest) = current.strip_prefix("./") {
        current = rest.to_string();
    }
    current.trim_end_matches('/').to_string()
}

fn collect_directory_entries(
    root: &Path,
    current: &Path,
    out: &mut Vec<(String, PathBuf, bool)>,
) -> DoxiteResult<()> {
    let mut children: Vec<PathBuf> = Vec::new();
    let entries = fs::read_dir(current).map_err(|source| DoxiteError::Io {
        path: current.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| DoxiteError::Io {
            path: current.to_path_buf(),
            source,
        })?;
        children.push(entry.path());
    }
    children.sort();

    for path in children {
        let meta =
            fs::symlink_metadata(&path).map_err(|source| DoxiteError::Io {
                path: path.clone(),
                source,
            })?;
        if is_symlink_or_reparse_link(&path, &meta) {
            return Err(DoxiteError::ArchiveInvalidity {
                target: path.display().to_string(),
                reason: "symlink rejected while packing archive".to_string(),
            });
        }
        let rel = path.strip_prefix(root).map_err(|_| {
            DoxiteError::ArchiveInvalidity {
                target: path.display().to_string(),
                reason: "path escapes archive root".to_string(),
            }
        })?;
        let rel_str = rel
            .components()
            .map(|comp| comp.as_os_str().to_str())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| DoxiteError::ArchiveInvalidity {
                target: path.display().to_string(),
                reason: "non-UTF-8 path rejected while packing archive"
                    .to_string(),
            })?
            .join("/");
        if meta.is_dir() {
            out.push((rel_str, path.clone(), true));
            collect_directory_entries(root, &path, out)?;
        } else if meta.is_file() {
            out.push((rel_str, path, false));
        } else {
            return Err(DoxiteError::ArchiveInvalidity {
                target: path.display().to_string(),
                reason: "non-regular file rejected while packing archive"
                    .to_string(),
            });
        }
    }
    Ok(())
}

fn decompress_archive(
    bytes: &[u8],
    format: ArchiveFormat,
    label: &str,
    out: &mut Vec<u8>,
) -> DoxiteResult<()> {
    match format {
        ArchiveFormat::TarXz => {
            let mut reader = XzReader::new(Cursor::new(bytes), true);
            reader.read_to_end(out).map_err(|error| {
                DoxiteError::ArchiveInvalidity {
                    target: label.to_string(),
                    reason: format!("unreadable xz archive: {error}"),
                }
            })?;
            Ok(())
        },
    }
}

fn compress_archive(
    tar_bytes: &[u8],
    format: ArchiveFormat,
    destination: &Path,
) -> DoxiteResult<Vec<u8>> {
    match format {
        ArchiveFormat::TarXz => {
            let mut compressed = Vec::new();
            let options = XzOptions::with_preset(6);
            let mut writer =
                XzWriter::new(&mut compressed, options).map_err(|error| {
                    DoxiteError::ArchiveInvalidity {
                        target: destination.display().to_string(),
                        reason: format!(
                            "cannot initialize xz encoder: {error}"
                        ),
                    }
                })?;
            writer.write_all(tar_bytes).map_err(|error| {
                DoxiteError::ArchiveInvalidity {
                    target: destination.display().to_string(),
                    reason: format!("cannot compress tar stream: {error}"),
                }
            })?;
            writer.finish().map_err(|error| {
                DoxiteError::ArchiveInvalidity {
                    target: destination.display().to_string(),
                    reason: format!("cannot finalize xz stream: {error}"),
                }
            })?;
            Ok(compressed)
        },
    }
}
