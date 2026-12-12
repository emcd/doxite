//! Sanitized Git CLI and Git LFS operations for safe publication.

mod lfs;
mod remote;
mod transport;

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use tempfile::TempDir;

use self::lfs::{materialize_lfs_blob, run_lfs_clean_and_verify};
pub use self::{
    lfs::{
        LfsPointer, PublicationLfsPolicy, inspect_publication_lfs_policy,
        parse_lfs_pointer,
    },
    remote::{
        PushPorcelainClassification, classify_porcelain_push_failure,
        ensure_bound_url_not_rewritten, resolve_push_failure,
        resolve_push_failure_in_transport, validate_single_origin_destination,
    },
    transport::{BOUND_REMOTE_NAME, TransportContext},
};
use crate::{
    archive::{ArchiveFormat, inspect_archive_bytes, sha256_bytes},
    error::{DoxiteError, DoxiteResult},
};

/// Ambient Git redirection variables stripped from every subprocess call.
///
/// Includes `GIT_CONFIG` because `git config` honors it while transport and
/// `git remote` commands ignore it, which would otherwise split the effective
/// config view between validation and transport.
const STRIPPED_GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
];

/// Relative path of the published website archive inside Git trees.
pub const PUBLICATION_ARCHIVE_REPO_PATH: &str =
    ".auxiliary/publications/website.tar.xz";

static PLAN_NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Captured output from a sanitized `git` subprocess invocation.
#[derive(Clone, Debug)]
pub struct GitOutput {
    /// Exit status code (`None` if terminated by signal).
    pub status: Option<i32>,
    /// True when exit code is 0.
    pub success: bool,
    /// Raw standard output bytes.
    pub stdout: Vec<u8>,
    /// UTF-8 lossy standard error text.
    pub stderr: String,
}

impl GitOutput {
    /// Returns trimmed UTF-8 standard output.
    #[must_use]
    pub fn stdout_trimmed(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_string()
    }
}

/// Per-plan remote baseline state bound during Plan (zero live mutation).
#[derive(Debug)]
pub enum RemoteBaseline {
    /// Remote `origin/publication` existed and its archive was staged.
    Present {
        /// Exact commit SHA of fetched `origin/publication`.
        sha: String,
        /// Path to the materialized baseline archive inside plan `TempDir`.
        staged_archive_path: PathBuf,
        /// SHA-256 hex digest of `staged_archive_path`.
        archive_digest: String,
        /// Validated member SHA-256 manifest of the baseline archive.
        member_manifest: BTreeMap<String, String>,
    },
    /// Remote `origin/publication` (or `origin` itself) was confirmed absent.
    ConfirmedAbsent,
}

/// Owned handle to a fetched remote publication baseline and its resources.
///
/// Holds the isolated, rewrite-free [`TransportContext`] (`transport.git` +
/// frozen config snapshot) used to fetch the baseline so subsequent Apply
/// transfer, CAS push, and follow-up observation execute in the exact same
/// frozen routing context. Dropping this handle deletes the temporary
/// transport store (including `refs/doxite/fetch/<nonce>`) and plan `TempDir`,
/// leaving project `FETCH_HEAD`, `refs/remotes/origin/publication`, and
/// `refs/heads/publication` completely untouched.
#[derive(Debug)]
pub struct FetchedPublication {
    /// Bound remote baseline state.
    pub baseline: RemoteBaseline,
    /// Concrete destination URL bound for fetch, upload, push, and probe.
    pub bound_url: Option<String>,
    /// Name of the per-plan fetch ref inside the isolated transport store.
    pub plan_ref: String,
    transport: Option<TransportContext>,
    _plan_dir: Option<TempDir>,
}

impl FetchedPublication {
    /// Returns the path to the isolated temporary `GIT_DIR` holding `plan_ref`.
    #[must_use]
    pub fn transport_git_dir(&self) -> Option<&Path> {
        self.transport.as_ref().map(TransportContext::git_dir)
    }

    /// Returns the frozen transport context bound to this fetched baseline.
    #[must_use]
    pub(crate) fn transport_context(&self) -> Option<&TransportContext> {
        self.transport.as_ref()
    }
}

/// Generates a process- and plan-unique nonce string.
#[must_use]
pub fn generate_nonce() -> String {
    let seq = PLAN_NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{pid}-{nanos}-{seq}")
}

/// Executes `git` in `cwd` with ambient repository redirection env stripped.
///
/// # Errors
///
/// Returns [`DoxiteError::GitCommandFailed`] only if spawning `git` itself
/// fails; non-zero exit codes are returned inside [`GitOutput`].
pub fn run_git(
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    stdin_bytes: Option<&[u8]>,
) -> DoxiteResult<GitOutput> {
    let mut command = Command::new("git");
    command.args(args).current_dir(cwd);
    for var in STRIPPED_GIT_ENV {
        command.env_remove(var);
    }
    for (key, value) in extra_env {
        command.env(key, value);
    }
    if stdin_bytes.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child =
        command
            .spawn()
            .map_err(|error| DoxiteError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                status: None,
                stderr: format!("cannot spawn git: {error}"),
            })?;

    if let Some(input) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(input);
    }

    let output = child.wait_with_output().map_err(|error| {
        DoxiteError::GitCommandFailed {
            command: format!("git {}", args.join(" ")),
            status: None,
            stderr: format!("cannot wait on git: {error}"),
        }
    })?;

    Ok(GitOutput {
        status: output.status.code(),
        success: output.status.success(),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
    })
}

/// Fetches `origin/publication` into an isolated per-plan ref with zero
/// mutation of live local state, `FETCH_HEAD`, or tracking refs.
///
/// Uses `git fetch --no-tags --no-write-fetch-head --refmap=` so configured
/// `+refs/heads/*:refs/remotes/origin/*` refspecs do not opportunistically
/// update `refs/remotes/origin/publication`.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`],
/// [`DoxiteError::LfsMaterializationFailed`], or
/// [`DoxiteError::ArchiveInvalidity`] on fetch, probe, LFS, or archive faults.
pub fn fetch_publication_baseline(
    project: &Path,
) -> DoxiteResult<FetchedPublication> {
    let nonce = generate_nonce();
    let plan_ref = format!("refs/doxite/fetch/{nonce}");

    let Some(transport) = TransportContext::bind_origin(project)? else {
        return Ok(FetchedPublication {
            baseline: RemoteBaseline::ConfirmedAbsent,
            bound_url: None,
            plan_ref,
            transport: None,
            _plan_dir: None,
        });
    };
    let bound_url = transport.bound_url().to_string();

    let refspec = format!("+refs/heads/publication:{plan_ref}");
    let fetch = transport.run_git(
        project,
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--refmap=",
            BOUND_REMOTE_NAME,
            &refspec,
        ],
        &[],
        None,
    )?;

    if !fetch.success {
        if query_remote_publication_sha_in_transport(project, &transport)?
            .is_some()
        {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: "publication".to_string(),
                reason: format!(
                    "fetch failed with remote branch present: {}",
                    fetch.stderr
                ),
            });
        }
        return Ok(FetchedPublication {
            baseline: RemoteBaseline::ConfirmedAbsent,
            bound_url: Some(bound_url),
            plan_ref,
            transport: Some(transport),
            _plan_dir: None,
        });
    }

    let rev = transport.run_git(
        project,
        &["rev-parse", "--verify", "--quiet", &plan_ref],
        &[],
        None,
    )?;
    let sha = rev.stdout_trimmed();
    if !rev.success || sha.is_empty() {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "publication".to_string(),
            reason: "unresolvable fetched destination SHA".to_string(),
        });
    }

    let blob_spec = format!("{sha}:{PUBLICATION_ARCHIVE_REPO_PATH}");
    let cat = transport.run_git(
        project,
        &["cat-file", "blob", &blob_spec],
        &[],
        None,
    )?;
    if !cat.success {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: PUBLICATION_ARCHIVE_REPO_PATH.to_string(),
            reason: format!(
                "archive unrestorable from destination '{sha}': {}",
                cat.stderr
            ),
        });
    }

    let plan_dir = TempDir::new().map_err(|source| DoxiteError::Io {
        path: project.to_path_buf(),
        source,
    })?;
    let staged_archive_path = plan_dir.path().join("website.tar.xz");

    let archive_bytes = if let Some(pointer) = parse_lfs_pointer(&cat.stdout) {
        materialize_lfs_blob(
            project,
            &transport,
            &plan_ref,
            &cat.stdout,
            &pointer,
        )?
    } else {
        cat.stdout
    };

    fs::write(&staged_archive_path, &archive_bytes).map_err(|source| {
        DoxiteError::Io {
            path: staged_archive_path.clone(),
            source,
        }
    })?;
    let archive_digest = sha256_bytes(&archive_bytes);
    let member_manifest = inspect_archive_bytes(
        &archive_bytes,
        ArchiveFormat::TarXz,
        &staged_archive_path.display().to_string(),
    )?;

    Ok(FetchedPublication {
        baseline: RemoteBaseline::Present {
            sha,
            staged_archive_path,
            archive_digest,
            member_manifest,
        },
        bound_url: Some(bound_url),
        plan_ref,
        transport: Some(transport),
        _plan_dir: Some(plan_dir),
    })
}

/// Checks whether remote `origin` currently advertises `refs/heads/publication`.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] if `origin` has an
/// unsupported layout or `ls-remote` fails.
pub fn remote_has_publication(project: &Path) -> DoxiteResult<bool> {
    let Some(transport) = TransportContext::bind_origin(project)? else {
        return Ok(false);
    };
    Ok(
        query_remote_publication_sha_in_transport(project, &transport)?
            .is_some(),
    )
}

/// Queries `git ls-remote --heads <origin> publication` and returns the SHA.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] if `origin` is
/// missing, ambiguous, or `ls-remote` fails.
pub fn query_remote_publication_sha(
    project: &Path,
) -> DoxiteResult<Option<String>> {
    let Some(transport) = TransportContext::bind_origin(project)? else {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: "origin remote is not configured".to_string(),
        });
    };
    query_remote_publication_sha_in_transport(project, &transport)
}

/// Queries `git ls-remote --heads doxite-bound publication` inside `transport`.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] if `ls-remote` fails.
pub fn query_remote_publication_sha_in_transport(
    project: &Path,
    transport: &TransportContext,
) -> DoxiteResult<Option<String>> {
    let probe = transport.run_git(
        project,
        &["ls-remote", "--heads", BOUND_REMOTE_NAME, "publication"],
        &[],
        None,
    )?;
    if !probe.success {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "publication".to_string(),
            reason: format!("remote probe failed: {}", probe.stderr),
        });
    }
    let trimmed = probe.stdout_trimmed();
    if trimmed.is_empty() {
        return Ok(None);
    }
    for line in trimmed.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(sha), Some(refname)) = (parts.next(), parts.next())
            && refname == "refs/heads/publication"
        {
            return Ok(Some(sha.to_string()));
        }
    }
    Ok(None)
}

/// Resolves source `HEAD` commit SHA, enforcing peeled tag equality in strict
/// (`--production`) mode.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] in strict mode when
/// `HEAD` cannot be resolved, no exact release tag exists, or the peeled tag
/// commit differs from `HEAD`.
pub fn resolve_source_identity(
    project: &Path,
    version: &str,
    strict: bool,
) -> DoxiteResult<String> {
    let head = run_git(
        project,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        &[],
        None,
    )?;
    let commit = if head.success {
        head.stdout_trimmed()
    } else {
        String::new()
    };
    if !strict {
        return Ok(commit);
    }
    if commit.is_empty() {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: version.to_string(),
            reason: "source identity unavailable".to_string(),
        });
    }
    let Some(tag_sha) = resolve_release_tag(project, version)? else {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: version.to_string(),
            reason: "unresolvable release tag".to_string(),
        });
    };
    if tag_sha != commit {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: version.to_string(),
            reason: "source identity mismatch".to_string(),
        });
    }
    Ok(commit)
}

/// Peels exact `refs/tags/<version>^{commit}` (or `v<version>` for bare
/// versions) to its commit SHA, never matching branches.
///
/// # Errors
///
/// Returns [`DoxiteError::GitCommandFailed`] only if `git` cannot be spawned.
pub fn resolve_release_tag(
    project: &Path,
    version: &str,
) -> DoxiteResult<Option<String>> {
    let mut candidates = vec![version.to_string()];
    if !version.starts_with('v') {
        candidates.push(format!("v{version}"));
    }
    for candidate in candidates {
        let spec = format!("refs/tags/{candidate}^{{commit}}");
        let probe = run_git(
            project,
            &["rev-parse", "--verify", "--quiet", &spec],
            &[],
            None,
        )?;
        let sha = probe.stdout_trimmed();
        if probe.success && !sha.is_empty() {
            return Ok(Some(sha));
        }
    }
    Ok(None)
}

/// Builds a minimal publication commit in an isolated temporary index,
/// uploads verified LFS payloads before ref advance, and pushes directly with
/// compare-and-swap `--force-with-lease`.
///
/// Never mutates local `refs/heads/publication` or shared `FETCH_HEAD`.
///
/// # Errors
///
/// Returns [`DoxiteError::LfsFilterFailed`], [`DoxiteError::LfsUploadFailed`],
/// [`DoxiteError::RemoteLeaseRejected`], [`DoxiteError::RemotePushRejected`],
/// [`DoxiteError::RemotePushIndeterminate`], or
/// [`DoxiteError::UnsupportedAttributesLayout`].
pub fn prepare_and_push_publication_commit(
    project: &Path,
    staged_archive: &Path,
    version: &str,
    source_sha: &str,
    expected_remote_sha: Option<&str>,
) -> DoxiteResult<String> {
    let Some(transport) = TransportContext::bind_origin(project)? else {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: "origin remote is not configured".to_string(),
        });
    };
    if let Some(parent_sha) = expected_remote_sha {
        let obj = format!("{parent_sha}^{{commit}}");
        let has_parent = transport
            .run_git(project, &["cat-file", "-e", &obj], &[], None)?
            .success;
        if !has_parent {
            let _ = transport.run_git(
                project,
                &[
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--refmap=",
                    BOUND_REMOTE_NAME,
                    "+refs/heads/publication:refs/doxite/parent-probe",
                ],
                &[],
                None,
            )?;
        }
    }
    prepare_and_push_publication_commit_in_context(
        project,
        &transport,
        staged_archive,
        version,
        source_sha,
        expected_remote_sha,
    )
}

/// Builds a minimal publication commit and pushes it inside a frozen,
/// rewrite-free [`TransportContext`], ensuring baseline fetch, LFS transfer,
/// CAS push, and follow-up observation share one immutable routing boundary.
///
/// # Errors
///
/// Returns [`DoxiteError::LfsFilterFailed`], [`DoxiteError::LfsUploadFailed`],
/// [`DoxiteError::RemoteLeaseRejected`], [`DoxiteError::RemotePushRejected`],
/// [`DoxiteError::RemotePushIndeterminate`], or
/// [`DoxiteError::UnsupportedAttributesLayout`].
pub fn prepare_and_push_publication_commit_in_context(
    project: &Path,
    transport: &TransportContext,
    staged_archive: &Path,
    version: &str,
    source_sha: &str,
    expected_remote_sha: Option<&str>,
) -> DoxiteResult<String> {
    let staged_bytes =
        fs::read(staged_archive).map_err(|source| DoxiteError::Io {
            path: staged_archive.to_path_buf(),
            source,
        })?;
    let policy = inspect_publication_lfs_policy(project, source_sha)?;

    let (blob_bytes, lfs_oid) = if policy.uses_lfs {
        transport.ensure_shared_lfs_cache()?;
        let expected_oid = sha256_bytes(&staged_bytes);
        let expected_size = staged_bytes.len() as u64;
        let pointer_bytes = run_lfs_clean_and_verify(
            project,
            transport,
            &staged_bytes,
            &expected_oid,
            expected_size,
        )?;
        (pointer_bytes, Some(expected_oid))
    } else {
        (staged_bytes, None)
    };

    let hash_out = transport.run_git(
        project,
        &["hash-object", "-w", "--no-filters", "--stdin"],
        &[],
        Some(&blob_bytes),
    )?;
    if !hash_out.success {
        return Err(DoxiteError::GitCommandFailed {
            command: "git hash-object -w --no-filters --stdin".to_string(),
            status: hash_out.status,
            stderr: hash_out.stderr,
        });
    }
    let archive_blob_sha = hash_out.stdout_trimmed();

    let index_dir = TempDir::new().map_err(|source| DoxiteError::Io {
        path: project.to_path_buf(),
        source,
    })?;
    let temp_index = index_dir.path().join("index");
    let temp_index_str = temp_index.to_string_lossy().into_owned();
    let index_env = [("GIT_INDEX_FILE", temp_index_str.as_str())];

    let archive_cacheinfo =
        format!("100644,{archive_blob_sha},{PUBLICATION_ARCHIVE_REPO_PATH}");
    let add_archive = transport.run_git(
        project,
        &["update-index", "--add", "--cacheinfo", &archive_cacheinfo],
        &index_env,
        None,
    )?;
    if !add_archive.success {
        return Err(DoxiteError::GitCommandFailed {
            command: "git update-index (archive)".to_string(),
            status: add_archive.status,
            stderr: add_archive.stderr,
        });
    }

    for (attr_path, attr_blob_sha) in &policy.ancestor_attributes {
        let cacheinfo = format!("100644,{attr_blob_sha},{attr_path}");
        let add_attr = transport.run_git(
            project,
            &["update-index", "--add", "--cacheinfo", &cacheinfo],
            &index_env,
            None,
        )?;
        if !add_attr.success {
            return Err(DoxiteError::GitCommandFailed {
                command: format!("git update-index ({attr_path})"),
                status: add_attr.status,
                stderr: add_attr.stderr,
            });
        }
    }

    let tree_out =
        transport.run_git(project, &["write-tree"], &index_env, None)?;
    if !tree_out.success {
        return Err(DoxiteError::GitCommandFailed {
            command: "git write-tree".to_string(),
            status: tree_out.status,
            stderr: tree_out.stderr,
        });
    }
    let tree_sha = tree_out.stdout_trimmed();

    let message = format!("Update documents for publication. ({version})");
    let mut commit_args = vec!["commit-tree", tree_sha.as_str()];
    if let Some(parent_sha) = expected_remote_sha {
        commit_args.push("-p");
        commit_args.push(parent_sha);
    }
    commit_args.push("-m");
    commit_args.push(message.as_str());

    let commit_out = transport.run_git(project, &commit_args, &[], None)?;
    if !commit_out.success {
        return Err(DoxiteError::GitCommandFailed {
            command: "git commit-tree".to_string(),
            status: commit_out.status,
            stderr: commit_out.stderr,
        });
    }
    let prepared_commit_sha = commit_out.stdout_trimmed();

    // Explicit fail-closed LFS payload transfer BEFORE advancing the Git ref.
    if let Some(oid) = lfs_oid {
        let lfs_push = transport.run_git(
            project,
            &["lfs", "push", "--object-id", BOUND_REMOTE_NAME, &oid],
            &[],
            None,
        )?;
        if !lfs_push.success {
            return Err(DoxiteError::LfsUploadFailed {
                oid,
                reason: format!(
                    "git lfs push failed (status {:?}): {}",
                    lfs_push.status, lfs_push.stderr
                ),
            });
        }
    }

    let lease_arg = format!(
        "--force-with-lease=publication:{}",
        expected_remote_sha.unwrap_or("")
    );
    let refspec = format!("{prepared_commit_sha}:refs/heads/publication");
    let push_out = transport.run_git(
        project,
        &[
            "push",
            "--porcelain",
            &lease_arg,
            BOUND_REMOTE_NAME,
            &refspec,
        ],
        &[],
        None,
    )?;
    if push_out.success {
        return Ok(prepared_commit_sha);
    }

    let porcelain_stdout = String::from_utf8_lossy(&push_out.stdout);
    resolve_push_failure_in_transport(
        project,
        transport,
        &porcelain_stdout,
        &push_out.stderr,
        &prepared_commit_sha,
        expected_remote_sha,
    )
}
