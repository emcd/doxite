//! Typed error hierarchy for `doxite`.

use std::path::PathBuf;

use thiserror::Error;

/// Unified error type returned by all fallible `doxite` operations.
#[derive(Debug, Error)]
pub enum DoxiteError {
    /// Rejects an empty, unsafe, or scheme-invalid version label.
    #[error("invalid version '{version}': {reason}")]
    InvalidVersion {
        /// Offending version string.
        version: String,
        /// Explanation of why the version was rejected.
        reason: String,
    },

    /// Rejects invalid, unreadable, or colliding track configuration.
    #[error("invalid track configuration for '{target}': {reason}")]
    TrackConfigurationInvalidity {
        /// Config file path, track name, alias, or tag.
        target: String,
        /// Explanation of the configuration failure.
        reason: String,
    },

    /// Refuses alias selection when distinct labels tie at top precedence.
    #[error(
        "ambiguous version tie on track '{track}': candidates [{}]",
        candidates.join(", ")
    )]
    AmbiguousVersionTie {
        /// Track name whose latest selector tied.
        track: String,
        /// Distinct version labels sharing maximum precedence.
        candidates: Vec<String>,
    },

    /// Rejects invalid artifact species declarations or paths.
    #[error("invalid artifact species '{species}': {reason}")]
    SpeciesInvalidity {
        /// Species identifier or config key.
        species: String,
        /// Explanation of the species validation failure.
        reason: String,
    },

    /// Reports missing, malformed, or out-of-range coverage reports.
    #[error("coverage extraction failed for '{}': {reason}", path.display())]
    CoverageExtraction {
        /// Path to the coverage report file.
        path: PathBuf,
        /// Explanation of why coverage could not be extracted.
        reason: String,
    },

    /// Reports broken, dangling, or unreadable template directories or files.
    #[error("template discovery failed for '{}': {reason}", path.display())]
    TemplateDiscovery {
        /// Offending template directory or file path.
        path: PathBuf,
        /// Explanation of the discovery failure.
        reason: String,
    },

    /// Wraps template compilation or rendering failures with template context.
    #[error("template rendering failed for '{template}': {source}")]
    TemplateRender {
        /// Template name (e.g., `website.html.jinja`).
        template: String,
        /// Underlying MiniJinja error.
        #[source]
        source: minijinja::Error,
    },

    /// Rejects corrupt, unreadable, or unsafe archive contents.
    #[error("archive invalidity for '{target}': {reason}")]
    ArchiveInvalidity {
        /// Archive path or offending member path.
        target: String,
        /// Explanation of the archive failure.
        reason: String,
    },

    /// Rejects invalid publication trees, history drift, or legacy inventory.
    #[error("publication source invalidity for '{target}': {reason}")]
    PublicationSourceInvalidity {
        /// Offending path, version, alias, or inventory entry.
        target: String,
        /// Explanation of the validation failure.
        reason: String,
    },

    /// Reports project-anchor or `approots` discovery failures.
    #[error("project discovery failed for '{target}': {reason}")]
    DiscoveryFailure {
        /// Directory or discoverer target.
        target: String,
        /// Explanation of the discovery failure.
        reason: String,
    },

    /// Refuses apply when observed local or remote baseline drifted.
    #[error("baseline drift detected for '{target}': {reason}")]
    BaselineDrift {
        /// Drifted resource (local archive, config selection, or baseline).
        target: String,
        /// Description of the drift.
        reason: String,
    },

    /// Reports failure acquiring the exclusive local publication lock.
    #[error("failed to acquire publication lock '{}': {reason}", path.display())]
    LockFailure {
        /// Lock file path.
        path: PathBuf,
        /// Explanation of the lock failure.
        reason: String,
    },

    /// Reports a non-zero exit or spawn error from a Git subprocess.
    #[error("git command '{command}' failed (status {status:?}): {stderr}")]
    GitCommandFailed {
        /// Subcommand summary (without secrets).
        command: String,
        /// Process exit code when available.
        status: Option<i32>,
        /// Captured standard error output.
        stderr: String,
    },

    /// Reports failure cleaning or verifying a Git LFS pointer before commit.
    #[error("git-lfs filter failed for '{target}': {reason}")]
    LfsFilterFailed {
        /// Target archive path.
        target: String,
        /// Explanation of the clean or pointer verification failure.
        reason: String,
    },

    /// Reports failure uploading a verified Git LFS payload before ref push.
    #[error("git-lfs upload failed for oid '{oid}': {reason}")]
    LfsUploadFailed {
        /// SHA-256 object identifier that failed to upload.
        oid: String,
        /// Explanation of the transfer failure.
        reason: String,
    },

    /// Reports failure materializing or verifying a fetched Git LFS pointer.
    #[error("git-lfs materialization failed for '{target}': {reason}")]
    LfsMaterializationFailed {
        /// Target blob or archive path.
        target: String,
        /// Explanation of the smudge or verification failure.
        reason: String,
    },

    /// Refuses out-of-tree Git attribute configurations that alter LFS policy.
    #[error("unsupported git attributes layout for '{target}': {reason}")]
    UnsupportedAttributesLayout {
        /// Inspected path or attribute source.
        target: String,
        /// Explanation of the attribute conflict.
        reason: String,
    },

    /// Reports confirmed remote compare-and-swap lease rejection on push.
    #[error(
        "remote compare-and-swap lease rejected for expected '{expected_sha}' \
         (prepared commit '{prepared_commit}'): {detail}"
    )]
    RemoteLeaseRejected {
        /// Expected remote SHA (empty string when absence was expected).
        expected_sha: String,
        /// Exact prepared commit SHA that was pushed.
        prepared_commit: String,
        /// Porcelain status detail reported by Git.
        detail: String,
    },

    /// Reports confirmed non-lease remote push rejection.
    #[error(
        "remote push rejected for prepared commit '{prepared_commit}': {detail}"
    )]
    RemotePushRejected {
        /// Exact prepared commit SHA that was pushed.
        prepared_commit: String,
        /// Porcelain status detail reported by Git.
        detail: String,
    },

    /// Reports an indeterminate remote push outcome after transport failure.
    #[error(
        "remote push outcome indeterminate for prepared commit \
         '{prepared_commit}' (observed remote SHA: {observed_remote_sha:?}): \
         {cause}"
    )]
    RemotePushIndeterminate {
        /// Exact prepared commit SHA that was pushed.
        prepared_commit: String,
        /// Remote SHA observed by follow-up `ls-remote`, if reachable.
        observed_remote_sha: Option<String>,
        /// Underlying failure or ambiguity description.
        cause: String,
    },

    /// Reports local commit failure after remote push already succeeded.
    #[error(
        "remote publication accepted commit '{pushed_commit}' but local \
         finalization failed (archive_committed={archive_committed}): \
         {cause}. Inspect authoritative remote state with \
         'doxite survey --use-extant' before manual recovery."
    )]
    LocalFinalizationAfterRemotePush {
        /// Exact commit SHA accepted by `origin/publication`.
        pushed_commit: String,
        /// Whether local `website.tar.xz` had already been replaced.
        archive_committed: bool,
        /// Description of the local finalization error.
        cause: String,
    },

    /// Reports local commit rollback after a tree-swap failure.
    #[error(
        "local commit failed and rolled back ({cause}){}",
        rollback_error
            .as_ref()
            .map(|err| format!("; rollback also failed: {err}"))
            .unwrap_or_default()
    )]
    LocalCommitRollback {
        /// Failure that triggered rollback.
        cause: String,
        /// Secondary error if rollback itself encountered a fault.
        rollback_error: Option<String>,
    },

    /// Wraps filesystem I/O errors with path context.
    #[error("I/O error at '{}': {source}", path.display())]
    Io {
        /// Path associated with the I/O operation.
        path: PathBuf,
        /// Underlying standard I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// Convenience result alias using [`DoxiteError`].
pub type DoxiteResult<T> = Result<T, DoxiteError>;
