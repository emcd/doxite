//! Git LFS pointer parsing, source-bound attribute checks, clean, and smudge.

use std::{
    fs,
    path::{Path, PathBuf},
};

use tempfile::TempDir;

use crate::{
    archive::sha256_bytes,
    error::{DoxiteError, DoxiteResult},
    git::{
        BOUND_REMOTE_NAME, PUBLICATION_ARCHIVE_REPO_PATH, TransportContext,
        run_git,
    },
};

/// Ancestor-chain `.gitattributes` paths checked at `<source_sha>`.
const ATTRIBUTES_ANCESTOR_PATHS: &[&str] = &[
    ".gitattributes",
    ".auxiliary/.gitattributes",
    ".auxiliary/publications/.gitattributes",
];

/// Git LFS pointer specification header line.
const LFS_SPEC_VERSION: &str = "https://git-lfs.github.com/spec/v1";

/// Parsed Git LFS v1 pointer metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsPointer {
    /// 64-character lowercase SHA-256 hex object identifier.
    pub oid: String,
    /// Expected payload size in bytes.
    pub size: u64,
}

/// Effective LFS policy and preserved ancestor `.gitattributes` blobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicationLfsPolicy {
    /// True when `filter=lfs` applies to the publication archive.
    pub uses_lfs: bool,
    /// Ancestor `.gitattributes` `(repo_path, blob_sha)` entries from source.
    pub ancestor_attributes: Vec<(String, String)>,
}

/// Parses a Git LFS v1 pointer payload if `bytes` strictly matches the spec.
#[must_use]
pub fn parse_lfs_pointer(bytes: &[u8]) -> Option<LfsPointer> {
    if bytes.len() > 1024 {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut has_version = false;
    let mut oid: Option<String> = None;
    let mut size: Option<u64> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some(version) = line.strip_prefix("version ") {
            if version == LFS_SPEC_VERSION {
                has_version = true;
            } else {
                return None;
            }
        } else if let Some(hash) = line.strip_prefix("oid sha256:") {
            if hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                oid = Some(hash.to_string());
            } else {
                return None;
            }
        } else if let Some(raw_size) = line.strip_prefix("size ") {
            size = Some(raw_size.parse::<u64>().ok()?);
        }
    }

    if has_version {
        Some(LfsPointer {
            oid: oid?,
            size: size?,
        })
    } else {
        None
    }
}

/// Inspects source-bound LFS filter attributes and ancestor `.gitattributes`.
///
/// Evaluates `git check-attr --source <source_sha> filter` against
/// `.auxiliary/publications/website.tar.xz` and compares it against the pure
/// in-tree ancestor `.gitattributes` from `<source_sha>` so out-of-tree
/// `.git/info/attributes` or `core.attributesFile` rules that alter LFS policy
/// fail closed with [`DoxiteError::UnsupportedAttributesLayout`].
///
/// # Errors
///
/// Returns [`DoxiteError::UnsupportedAttributesLayout`] or
/// [`DoxiteError::GitCommandFailed`] on attribute conflicts or Git errors.
pub fn inspect_publication_lfs_policy(
    project: &Path,
    source_sha: &str,
) -> DoxiteResult<PublicationLfsPolicy> {
    let effective = check_filter_attr_at_source(project, source_sha, false)?;
    let no_global = check_filter_attr_at_source(project, source_sha, true)?;
    if effective != no_global {
        return Err(DoxiteError::UnsupportedAttributesLayout {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: "external core.attributesFile alters publication archive \
                     filter attribute relative to source commit"
                .to_string(),
        });
    }

    let mut ancestor_attributes = Vec::new();
    let mut ancestor_contents = Vec::new();
    for attr_path in ATTRIBUTES_ANCESTOR_PATHS {
        let obj_spec = format!("{source_sha}:{attr_path}");
        let rev = run_git(
            project,
            &["rev-parse", "--verify", "--quiet", &obj_spec],
            &[],
            None,
        )?;
        let blob_sha = rev.stdout_trimmed();
        if rev.success && !blob_sha.is_empty() {
            let cat =
                run_git(project, &["cat-file", "blob", &blob_sha], &[], None)?;
            if !cat.success {
                return Err(DoxiteError::GitCommandFailed {
                    command: format!("git cat-file blob {blob_sha}"),
                    status: cat.status,
                    stderr: cat.stderr,
                });
            }
            ancestor_attributes.push(((*attr_path).to_string(), blob_sha));
            ancestor_contents.push(((*attr_path).to_string(), cat.stdout));
        }
    }

    let in_tree = evaluate_in_tree_filter_attr(&ancestor_contents)?;
    if effective != in_tree {
        return Err(DoxiteError::UnsupportedAttributesLayout {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: format!(
                "out-of-tree attributes (e.g., .git/info/attributes) alter \
                 effective filter ('{effective}') relative to in-tree \
                 <source_sha> attributes ('{in_tree}')"
            ),
        });
    }

    Ok(PublicationLfsPolicy {
        uses_lfs: effective == "lfs",
        ancestor_attributes,
    })
}

/// Fetches and smudges an LFS pointer blob into verified archive bytes inside
/// the frozen [`TransportContext`].
pub(crate) fn materialize_lfs_blob(
    project: &Path,
    transport: &TransportContext,
    plan_ref: &str,
    pointer_bytes: &[u8],
    pointer: &LfsPointer,
) -> DoxiteResult<Vec<u8>> {
    let fetch = transport.run_git(
        project,
        &["lfs", "fetch", BOUND_REMOTE_NAME, plan_ref],
        &[],
        None,
    )?;
    if !fetch.success {
        return Err(DoxiteError::LfsMaterializationFailed {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: format!(
                "git lfs fetch failed (status {:?}): {}",
                fetch.status, fetch.stderr
            ),
        });
    }
    let smudge = transport.run_git(
        project,
        &["lfs", "smudge"],
        &[],
        Some(pointer_bytes),
    )?;
    if !smudge.success {
        return Err(DoxiteError::LfsMaterializationFailed {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: format!(
                "git lfs smudge failed (status {:?}): {}",
                smudge.status, smudge.stderr
            ),
        });
    }
    if parse_lfs_pointer(&smudge.stdout).is_some() {
        return Err(DoxiteError::LfsMaterializationFailed {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: "unmaterialized LFS pointer remained after smudge"
                .to_string(),
        });
    }
    let actual_size = smudge.stdout.len() as u64;
    let actual_oid = sha256_bytes(&smudge.stdout);
    if actual_size != pointer.size || actual_oid != pointer.oid {
        return Err(DoxiteError::LfsMaterializationFailed {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: format!(
                "materialized payload mismatch: expected oid={} size={}, \
                 got oid={} size={}",
                pointer.oid, pointer.size, actual_oid, actual_size
            ),
        });
    }
    Ok(smudge.stdout)
}

/// Cleans staged archive bytes through `git lfs clean` inside `transport`
/// and verifies the emitted LFS v1 pointer.
pub(crate) fn run_lfs_clean_and_verify(
    project: &Path,
    transport: &TransportContext,
    staged_bytes: &[u8],
    expected_oid: &str,
    expected_size: u64,
) -> DoxiteResult<Vec<u8>> {
    let clean = transport.run_git(
        project,
        &["lfs", "clean"],
        &[],
        Some(staged_bytes),
    )?;
    if !clean.success {
        return Err(DoxiteError::LfsFilterFailed {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: format!(
                "git lfs clean failed (status {:?}): {}",
                clean.status, clean.stderr
            ),
        });
    }
    let Some(pointer) = parse_lfs_pointer(&clean.stdout) else {
        return Err(DoxiteError::LfsFilterFailed {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: "git lfs clean did not produce a valid LFS v1 pointer"
                .to_string(),
        });
    };
    if pointer.oid != expected_oid || pointer.size != expected_size {
        return Err(DoxiteError::LfsFilterFailed {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: format!(
                "git lfs clean pointer mismatch: expected oid={expected_oid} \
                 size={expected_size}, got oid={} size={}",
                pointer.oid, pointer.size
            ),
        });
    }
    Ok(clean.stdout)
}

fn check_filter_attr_at_source(
    project: &Path,
    source_sha: &str,
    disable_global_attributes: bool,
) -> DoxiteResult<String> {
    let _empty_attr_dir;
    let empty_attr_override;
    let mut args = Vec::new();
    if disable_global_attributes {
        let dir = TempDir::new().map_err(|source| DoxiteError::Io {
            path: project.to_path_buf(),
            source,
        })?;
        let empty_file = dir.path().join("empty.gitattributes");
        fs::write(&empty_file, b"").map_err(|source| DoxiteError::Io {
            path: empty_file.clone(),
            source,
        })?;
        empty_attr_override = format_attributes_file_override(&empty_file);
        _empty_attr_dir = Some(dir);
        args.push("-c");
        args.push(empty_attr_override.as_str());
    }
    args.extend_from_slice(&[
        "check-attr",
        "--source",
        source_sha,
        "filter",
        "--",
        PUBLICATION_ARCHIVE_REPO_PATH,
    ]);
    let out = run_git(project, &args, &[], None)?;
    if !out.success {
        return Err(DoxiteError::GitCommandFailed {
            command: format!("git {}", args.join(" ")),
            status: out.status,
            stderr: out.stderr,
        });
    }
    Ok(parse_check_attr_value(&out.stdout_trimmed()))
}

fn evaluate_in_tree_filter_attr(
    ancestor_contents: &[(String, Vec<u8>)],
) -> DoxiteResult<String> {
    let scratch = TempDir::new().map_err(|source| DoxiteError::Io {
        path: PathBuf::from("<in-tree-attr-scratch>"),
        source,
    })?;
    let init = run_git(scratch.path(), &["init", "--quiet"], &[], None)?;
    if !init.success {
        return Err(DoxiteError::GitCommandFailed {
            command: "git init (attr probe)".to_string(),
            status: init.status,
            stderr: init.stderr,
        });
    }
    let empty_attrs = scratch.path().join(".git").join("doxite-empty-attrs");
    fs::write(&empty_attrs, b"").map_err(|source| DoxiteError::Io {
        path: empty_attrs.clone(),
        source,
    })?;
    let empty_override = format_attributes_file_override(&empty_attrs);
    for (rel_path, content) in ancestor_contents {
        let dest = scratch.path().join(rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|source| DoxiteError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        fs::write(&dest, content)
            .map_err(|source| DoxiteError::Io { path: dest, source })?;
    }
    let out = run_git(
        scratch.path(),
        &[
            "-c",
            empty_override.as_str(),
            "check-attr",
            "filter",
            "--",
            PUBLICATION_ARCHIVE_REPO_PATH,
        ],
        &[],
        None,
    )?;
    if !out.success {
        return Err(DoxiteError::GitCommandFailed {
            command: "git check-attr (attr probe)".to_string(),
            status: out.status,
            stderr: out.stderr,
        });
    }
    Ok(parse_check_attr_value(&out.stdout_trimmed()))
}

fn format_attributes_file_override(path: &Path) -> String {
    let rendered = path.to_string_lossy();
    #[cfg(windows)]
    let rendered = rendered.replace('\\', "/");
    format!("core.attributesFile={rendered}")
}

fn parse_check_attr_value(line: &str) -> String {
    line.rsplit(": ")
        .next()
        .map(str::trim)
        .unwrap_or("unspecified")
        .to_string()
}
