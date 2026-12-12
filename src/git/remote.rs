//! Remote destination validation and `--porcelain` push failure resolution.

use std::path::Path;

use crate::{
    error::{DoxiteError, DoxiteResult},
    git::{query_remote_publication_sha_at, run_git},
};

/// Classification of a non-zero `git push --porcelain` invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushPorcelainClassification {
    /// Confirmed compare-and-swap lease rejection (`[rejected] (stale info)`).
    LeaseRejected {
        /// Porcelain status detail.
        detail: String,
    },
    /// Confirmed non-lease rejection (`[rejected]` or `[remote rejected]`).
    Rejected {
        /// Porcelain status detail.
        detail: String,
    },
    /// `[remote failure]`, missing, or unrecognized status requiring probe.
    NeedsObservation {
        /// Summary of the observed porcelain or transport failure.
        reason: String,
    },
}

/// Validates that `origin` resolves losslessly to a single fetch URL matching
/// a single push URL, does not collide with a configured remote name, and is a
/// fixed point under active `url.*.insteadOf` and `url.*.pushInsteadOf` rules
/// so baseline fetch, LFS transfer, Git push, and follow-up observation target
/// the exact same concrete destination.
///
/// Compares raw UTF-8 URL lines without stripping leading or trailing
/// whitespace (so distinct paths such as `origin.git` and `origin.git ` never
/// alias) and refuses control characters or option-like URLs starting with `-`.
///
/// Returns `Ok(None)` only when no `origin` remote is configured.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] when `origin` has
/// multiple fetch URLs, multiple push URLs, a push URL that differs from its
/// fetch URL, non-UTF-8 output, an ambiguous URL, a remote-name collision, or
/// an active `insteadOf`/`pushInsteadOf` rule that would reinterpret the bound
/// destination on use.
pub fn validate_single_origin_destination(
    project: &Path,
) -> DoxiteResult<Option<String>> {
    let fetch_out = run_git(
        project,
        &["remote", "get-url", "--all", "origin"],
        &[],
        None,
    )?;
    if !fetch_out.success {
        let remotes = run_git(project, &["remote"], &[], None)?;
        let listed = remotes.success
            && String::from_utf8_lossy(&remotes.stdout)
                .lines()
                .any(|line| line.trim_end_matches('\r') == "origin");
        if !listed {
            return Ok(None);
        }
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: format!(
                "cannot resolve origin fetch URL: {}",
                fetch_out.stderr
            ),
        });
    }
    let push_out = run_git(
        project,
        &["remote", "get-url", "--push", "--all", "origin"],
        &[],
        None,
    )?;
    if !push_out.success {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: format!(
                "cannot resolve origin push URL: {}",
                push_out.stderr
            ),
        });
    }
    let fetch_urls = parse_lossless_url_lines(&fetch_out.stdout, "fetch")?;
    let push_urls = parse_lossless_url_lines(&push_out.stdout, "push")?;
    if fetch_urls.len() != 1 || push_urls.len() != 1 {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: format!(
                "unsupported remote layout: origin has {} fetch URL(s) and {} \
                 push URL(s); production requires one single bound destination",
                fetch_urls.len(),
                push_urls.len()
            ),
        });
    }
    if fetch_urls[0] != push_urls[0] {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: format!(
                "unsupported remote layout: origin push URL {:?} differs from \
                 fetch URL {:?}",
                push_urls[0], fetch_urls[0]
            ),
        });
    }
    let url = &fetch_urls[0];
    if url.is_empty()
        || url.starts_with('-')
        || url.contains('\0')
        || url.contains('\r')
    {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: format!("unsupported or ambiguous origin URL {url:?}"),
        });
    }
    ensure_bound_url_not_rewritten(project, url)?;
    Ok(Some(url.clone()))
}

/// Verifies that `destination` will not be reinterpreted as a remote name or
/// rewritten by any active `url.*.insteadOf` or `url.*.pushInsteadOf` rule.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] when `destination`
/// collides with a configured remote name, when Git rewrite configuration
/// cannot be read cleanly, or when any active `insteadOf`/`pushInsteadOf`
/// prefix matches or extends `destination`.
pub fn ensure_bound_url_not_rewritten(
    project: &Path,
    destination: &str,
) -> DoxiteResult<()> {
    let remotes = run_git(project, &["remote"], &[], None)?;
    if !remotes.success {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: format!(
                "cannot enumerate git remotes: {}",
                remotes.stderr
            ),
        });
    }
    let remote_names = parse_lossless_url_lines(&remotes.stdout, "remote")?;
    if remote_names.iter().any(|name| name == destination) {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: format!(
                "unsupported remote layout: bound URL {destination:?} \
                 collides with a configured remote name"
            ),
        });
    }

    let cfg = run_git(
        project,
        &[
            "config",
            "--get-regexp",
            "--null",
            "^url\\..*\\.(insteadof|pushinsteadof)$",
        ],
        &[],
        None,
    )?;
    if !cfg.success {
        if cfg.status == Some(1)
            && cfg.stdout.is_empty()
            && cfg.stderr.is_empty()
        {
            return Ok(());
        }
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: format!(
                "cannot inspect Git URL rewrite configuration: {}",
                cfg.stderr
            ),
        });
    }

    let dest_bytes = destination.as_bytes();
    for record in cfg.stdout.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(nl_pos) = record.iter().position(|b| *b == b'\n') else {
            let key = String::from_utf8_lossy(record);
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: "origin".to_string(),
                reason: format!(
                    "unsupported valueless Git URL rewrite rule '{key}'"
                ),
            });
        };
        let key_bytes = &record[..nl_pos];
        let prefix_bytes = &record[nl_pos + 1..];
        if dest_bytes.starts_with(prefix_bytes)
            || prefix_bytes.starts_with(dest_bytes)
        {
            let key = String::from_utf8_lossy(key_bytes);
            let prefix = String::from_utf8_lossy(prefix_bytes);
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: "origin".to_string(),
                reason: format!(
                    "unsupported rewrite configuration: '{key}' (prefix \
                     {prefix:?}) would reinterpret bound destination \
                     {destination:?} on transport"
                ),
            });
        }
    }
    Ok(())
}

/// Parses `git remote get-url` stdout losslessly (never trimming spaces or
/// carriage returns).
fn parse_lossless_url_lines(
    stdout: &[u8],
    kind: &str,
) -> DoxiteResult<Vec<String>> {
    let text = std::str::from_utf8(stdout).map_err(|_| {
        DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: format!("non-UTF-8 {kind} URL in git remote output"),
        }
    })?;
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body.is_empty() {
        return Ok(Vec::new());
    }
    Ok(body.split('\n').map(str::to_string).collect())
}

/// Resolves a non-zero `git push --porcelain` outcome against `origin`.
///
/// # Errors
///
/// Returns [`DoxiteError::RemoteLeaseRejected`],
/// [`DoxiteError::RemotePushRejected`], or
/// [`DoxiteError::RemotePushIndeterminate`].
pub fn resolve_push_failure(
    project: &Path,
    porcelain_stdout: &str,
    stderr: &str,
    prepared_commit_sha: &str,
    expected_remote_sha: Option<&str>,
) -> DoxiteResult<String> {
    let destination = validate_single_origin_destination(project)?
        .unwrap_or_else(|| "origin".to_string());
    resolve_push_failure_at(
        project,
        &destination,
        porcelain_stdout,
        stderr,
        prepared_commit_sha,
        expected_remote_sha,
    )
}

/// Resolves a non-zero `git push --porcelain` outcome against `destination`.
///
/// Confirmed `[rejected]` / `[remote rejected]` records for
/// `<prepared_commit_sha>:refs/heads/publication` map directly to
/// [`DoxiteError::RemoteLeaseRejected`] or [`DoxiteError::RemotePushRejected`].
/// `[remote failure]`, missing, or unrecognized statuses query
/// `git ls-remote --heads <destination> publication`: observing exact
/// `prepared_commit_sha` proves acceptance (`Ok`), while probe failure or any
/// other SHA returns [`DoxiteError::RemotePushIndeterminate`].
///
/// # Errors
///
/// Returns [`DoxiteError::RemoteLeaseRejected`],
/// [`DoxiteError::RemotePushRejected`], or
/// [`DoxiteError::RemotePushIndeterminate`].
pub fn resolve_push_failure_at(
    project: &Path,
    destination: &str,
    porcelain_stdout: &str,
    stderr: &str,
    prepared_commit_sha: &str,
    expected_remote_sha: Option<&str>,
) -> DoxiteResult<String> {
    match classify_porcelain_push_failure(
        porcelain_stdout,
        prepared_commit_sha,
    ) {
        PushPorcelainClassification::LeaseRejected { detail } => {
            Err(DoxiteError::RemoteLeaseRejected {
                expected_sha: expected_remote_sha.unwrap_or("").to_string(),
                prepared_commit: prepared_commit_sha.to_string(),
                detail,
            })
        },
        PushPorcelainClassification::Rejected { detail } => {
            Err(DoxiteError::RemotePushRejected {
                prepared_commit: prepared_commit_sha.to_string(),
                detail,
            })
        },
        PushPorcelainClassification::NeedsObservation { reason } => {
            observe_uncertain_push(
                project,
                destination,
                prepared_commit_sha,
                &format!("{reason}; stderr: {stderr}"),
            )
        },
    }
}

/// Classifies non-zero `git push --porcelain` stdout for `<prepared_commit>`.
///
/// Only explicit destination-specific `!` records with `[rejected]` or
/// `[remote rejected]` are confirmed rejections. `[remote failure]`, missing
/// destination records, and unrecognized statuses return
/// [`PushPorcelainClassification::NeedsObservation`].
#[must_use]
pub fn classify_porcelain_push_failure(
    porcelain_stdout: &str,
    prepared_commit_sha: &str,
) -> PushPorcelainClassification {
    let expected_ref_pair =
        format!("{prepared_commit_sha}:refs/heads/publication");
    for line in porcelain_stdout.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(flag), Some(refs_pair), Some(summary)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if flag != "!" {
            continue;
        }
        let matches_target = refs_pair == expected_ref_pair
            || refs_pair.ends_with(":refs/heads/publication")
                && refs_pair.split(':').next().is_some_and(|src| {
                    !src.is_empty() && prepared_commit_sha.starts_with(src)
                });
        if !matches_target {
            continue;
        }
        if summary.starts_with("[rejected]") {
            if summary.contains("stale info")
                || summary.contains("fetch first")
            {
                return PushPorcelainClassification::LeaseRejected {
                    detail: summary.to_string(),
                };
            }
            return PushPorcelainClassification::Rejected {
                detail: summary.to_string(),
            };
        }
        if summary.starts_with("[remote rejected]") {
            return PushPorcelainClassification::Rejected {
                detail: summary.to_string(),
            };
        }
        return PushPorcelainClassification::NeedsObservation {
            reason: format!("unconfirmed porcelain status: {summary}"),
        };
    }

    PushPorcelainClassification::NeedsObservation {
        reason: "no destination rejection record in git push --porcelain"
            .to_string(),
    }
}

fn observe_uncertain_push(
    project: &Path,
    destination: &str,
    prepared_commit_sha: &str,
    cause: &str,
) -> DoxiteResult<String> {
    match query_remote_publication_sha_at(project, destination) {
        Ok(Some(observed)) if observed == prepared_commit_sha => {
            Ok(prepared_commit_sha.to_string())
        },
        Ok(observed) => Err(DoxiteError::RemotePushIndeterminate {
            prepared_commit: prepared_commit_sha.to_string(),
            observed_remote_sha: observed,
            cause: cause.to_string(),
        }),
        Err(probe_err) => Err(DoxiteError::RemotePushIndeterminate {
            prepared_commit: prepared_commit_sha.to_string(),
            observed_remote_sha: None,
            cause: format!("{cause}; follow-up ls-remote failed: {probe_err}"),
        }),
    }
}
