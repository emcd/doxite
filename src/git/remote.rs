//! Remote destination validation and `--porcelain` push failure resolution.

use std::{fs, path::Path};

use crate::{
    error::{DoxiteError, DoxiteResult},
    git::{
        TransportContext, query_remote_publication_sha_in_transport, run_git,
    },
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
    ensure_url_not_rewritten_by_rules(project, destination, "origin")
}

/// Effective LFS endpoint settings validated for `origin` and `.lfsconfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OriginLfsConfig {
    /// Effective `remote.origin.lfsurl` carried to `remote.doxite-bound.lfsurl`.
    pub origin_lfs_url: Option<String>,
    /// Raw `git config --file .lfsconfig --list --null` bytes when present.
    pub lfsconfig_list_null: Option<Vec<u8>>,
}

/// Validates and resolves `origin`'s effective LFS endpoint configuration.
///
/// Inspects both Git configuration (`remote.origin.lfsurl`,
/// `remote.origin.lfspushurl`, `lfs.url`, `lfs.pushurl`) and any repo-root
/// `.lfsconfig` (lower priority beneath Git configuration, matching `git-lfs`),
/// refusing split fetch/push LFS endpoints, multi-valued per-origin LFS URLs,
/// broken `.lfsconfig` entries, and rewrite-conflicting LFS URLs.
pub(crate) fn resolve_origin_lfs_config(
    project: &Path,
) -> DoxiteResult<OriginLfsConfig> {
    let lfsconfig_list_null = read_project_lfsconfig_list(project)?;
    let lfsconfig_bytes = lfsconfig_list_null.as_deref().unwrap_or(&[]);

    let git_origin_lfs =
        read_git_config_values(project, "remote.origin.lfsurl")?;
    let file_origin_lfs =
        extract_null_config_values(lfsconfig_bytes, "remote.origin.lfsurl")?;
    let origin_lfs_url = resolve_single_per_origin_lfs_value(
        &git_origin_lfs,
        &file_origin_lfs,
        "remote.origin.lfsurl",
    )?;

    let git_origin_lfspush =
        read_git_config_values(project, "remote.origin.lfspushurl")?;
    let file_origin_lfspush = extract_null_config_values(
        lfsconfig_bytes,
        "remote.origin.lfspushurl",
    )?;
    let origin_lfspush_url = resolve_single_per_origin_lfs_value(
        &git_origin_lfspush,
        &file_origin_lfspush,
        "remote.origin.lfspushurl",
    )?;
    if let Some(push_url) = &origin_lfspush_url
        && origin_lfs_url.as_deref() != Some(push_url.as_str())
    {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "remote.origin.lfspushurl".to_string(),
            reason: format!(
                "unsupported split LFS layout: remote.origin.lfspushurl \
                 {push_url:?} differs from remote.origin.lfsurl \
                 {origin_lfs_url:?}"
            ),
        });
    }

    let git_lfs_url = read_git_config_values(project, "lfs.url")?;
    let file_lfs_url = extract_null_config_values(lfsconfig_bytes, "lfs.url")?;
    let effective_lfs_url = last_effective_url(&git_lfs_url, &file_lfs_url);

    let git_lfs_pushurl = read_git_config_values(project, "lfs.pushurl")?;
    let file_lfs_pushurl =
        extract_null_config_values(lfsconfig_bytes, "lfs.pushurl")?;
    let effective_lfs_pushurl =
        last_effective_url(&git_lfs_pushurl, &file_lfs_pushurl);
    if let Some(push_url) = &effective_lfs_pushurl
        && effective_lfs_url.as_deref() != Some(push_url.as_str())
    {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "lfs.pushurl".to_string(),
            reason: format!(
                "unsupported split LFS layout: lfs.pushurl {push_url:?} \
                 differs from lfs.url {effective_lfs_url:?}"
            ),
        });
    }

    if let Some(url) = &origin_lfs_url {
        ensure_url_not_rewritten_by_rules(
            project,
            url,
            "remote.origin.lfsurl",
        )?;
    }
    if let Some(url) = &effective_lfs_url {
        ensure_url_not_rewritten_by_rules(project, url, "lfs.url")?;
    }

    Ok(OriginLfsConfig {
        origin_lfs_url,
        lfsconfig_list_null,
    })
}

fn ensure_url_not_rewritten_by_rules(
    project: &Path,
    destination: &str,
    target_label: &str,
) -> DoxiteResult<()> {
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
            target: target_label.to_string(),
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
                target: target_label.to_string(),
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
                target: target_label.to_string(),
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

fn read_project_lfsconfig_list(
    project: &Path,
) -> DoxiteResult<Option<Vec<u8>>> {
    let path = project.join(".lfsconfig");
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            read_git_lfsconfig_blob_fallback(project)
        },
        Err(err) => Err(DoxiteError::PublicationSourceInvalidity {
            target: path.display().to_string(),
            reason: format!("cannot inspect .lfsconfig: {err}"),
        }),
        Ok(_) => {
            let meta = fs::metadata(&path).map_err(|err| {
                DoxiteError::PublicationSourceInvalidity {
                    target: path.display().to_string(),
                    reason: format!("unreadable or broken .lfsconfig: {err}"),
                }
            })?;
            if !meta.is_file() {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: path.display().to_string(),
                    reason: ".lfsconfig must be a regular file".to_string(),
                });
            }
            let path_str = path.to_str().ok_or_else(|| {
                DoxiteError::PublicationSourceInvalidity {
                    target: path.display().to_string(),
                    reason: "non-UTF-8 .lfsconfig path".to_string(),
                }
            })?;
            let out = run_git(
                project,
                &["config", "--file", path_str, "--list", "--null"],
                &[],
                None,
            )?;
            if !out.success {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: path.display().to_string(),
                    reason: format!("cannot parse .lfsconfig: {}", out.stderr),
                });
            }
            Ok(Some(out.stdout))
        },
    }
}

/// Matches `git-lfs-config(5)` when worktree `.lfsconfig` is absent: checks
/// the Git index (`:.lfsconfig`), then `HEAD` (`HEAD:.lfsconfig`), failing
/// closed on non-regular entries, unmerged conflicts, or malformed config.
fn read_git_lfsconfig_blob_fallback(
    project: &Path,
) -> DoxiteResult<Option<Vec<u8>>> {
    let ls_index = run_git(
        project,
        &["ls-files", "--stage", "--", ".lfsconfig"],
        &[],
        None,
    )?;
    if !ls_index.success {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: ":.lfsconfig".to_string(),
            reason: format!(
                "cannot inspect index for .lfsconfig: {}",
                ls_index.stderr
            ),
        });
    }
    let index_text = String::from_utf8_lossy(&ls_index.stdout);
    let index_lines: Vec<&str> =
        index_text.lines().filter(|line| !line.is_empty()).collect();
    if !index_lines.is_empty() {
        if index_lines.len() > 1 {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: ":.lfsconfig".to_string(),
                reason: "unmerged index entries for .lfsconfig".to_string(),
            });
        }
        let header = index_lines[0].split('\t').next().unwrap_or("");
        let mut parts = header.split_whitespace();
        let mode = parts.next().unwrap_or("");
        let _oid = parts.next().unwrap_or("");
        let stage = parts.next().unwrap_or("");
        if stage != "0" || (mode != "100644" && mode != "100755") {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: ":.lfsconfig".to_string(),
                reason: format!(
                    "unsupported index entry for .lfsconfig (mode={mode}, \
                     stage={stage})"
                ),
            });
        }
        return parse_git_config_blob(project, ":.lfsconfig").map(Some);
    }

    let head_ok = run_git(
        project,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        &[],
        None,
    )?;
    if !head_ok.success {
        return Ok(None);
    }
    let ls_head =
        run_git(project, &["ls-tree", "HEAD", "--", ".lfsconfig"], &[], None)?;
    if !ls_head.success {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "HEAD:.lfsconfig".to_string(),
            reason: format!(
                "cannot inspect HEAD for .lfsconfig: {}",
                ls_head.stderr
            ),
        });
    }
    let head_text = String::from_utf8_lossy(&ls_head.stdout);
    let Some(first_line) = head_text.lines().find(|line| !line.is_empty())
    else {
        return Ok(None);
    };
    let header = first_line.split('\t').next().unwrap_or("");
    let mut parts = header.split_whitespace();
    let mode = parts.next().unwrap_or("");
    let kind = parts.next().unwrap_or("");
    if kind != "blob" || (mode != "100644" && mode != "100755") {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "HEAD:.lfsconfig".to_string(),
            reason: format!(
                "unsupported HEAD entry for .lfsconfig (mode={mode}, \
                 type={kind})"
            ),
        });
    }
    parse_git_config_blob(project, "HEAD:.lfsconfig").map(Some)
}

fn parse_git_config_blob(
    project: &Path,
    blob_spec: &str,
) -> DoxiteResult<Vec<u8>> {
    let out = run_git(
        project,
        &["config", "--blob", blob_spec, "--list", "--null"],
        &[],
        None,
    )?;
    if !out.success {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: blob_spec.to_string(),
            reason: format!("cannot parse {blob_spec}: {}", out.stderr),
        });
    }
    Ok(out.stdout)
}

fn read_git_config_values(
    project: &Path,
    key: &str,
) -> DoxiteResult<Vec<String>> {
    let out =
        run_git(project, &["config", "--get-all", "--null", key], &[], None)?;
    if !out.success {
        if out.status == Some(1)
            && out.stdout.is_empty()
            && out.stderr.is_empty()
        {
            return Ok(Vec::new());
        }
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: key.to_string(),
            reason: format!("cannot read {key}: {}", out.stderr),
        });
    }
    let mut values = Vec::new();
    for raw in out.stdout.split(|b| *b == 0) {
        if raw.is_empty() {
            continue;
        }
        values.push(validate_lfs_url_bytes(raw, key)?);
    }
    Ok(values)
}

fn extract_null_config_values(
    list_null: &[u8],
    wanted_key: &str,
) -> DoxiteResult<Vec<String>> {
    let mut values = Vec::new();
    for rec in list_null.split(|b| *b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(nl_pos) = rec.iter().position(|b| *b == b'\n') else {
            let key = String::from_utf8_lossy(rec);
            if key.eq_ignore_ascii_case(wanted_key) {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: wanted_key.to_string(),
                    reason: format!("valueless {wanted_key} in .lfsconfig"),
                });
            }
            continue;
        };
        let key = String::from_utf8_lossy(&rec[..nl_pos]);
        if key.eq_ignore_ascii_case(wanted_key) {
            values
                .push(validate_lfs_url_bytes(&rec[nl_pos + 1..], wanted_key)?);
        }
    }
    Ok(values)
}

fn validate_lfs_url_bytes(raw: &[u8], key: &str) -> DoxiteResult<String> {
    let text = std::str::from_utf8(raw).map_err(|_| {
        DoxiteError::PublicationSourceInvalidity {
            target: key.to_string(),
            reason: format!("non-UTF-8 value for {key}"),
        }
    })?;
    if text.is_empty()
        || text.starts_with('-')
        || text.contains('\0')
        || text.contains('\r')
        || text.contains('\n')
    {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: key.to_string(),
            reason: format!("unsupported or ambiguous {key} value {text:?}"),
        });
    }
    Ok(text.to_string())
}

fn resolve_single_per_origin_lfs_value(
    git_vals: &[String],
    file_vals: &[String],
    key: &str,
) -> DoxiteResult<Option<String>> {
    let chosen = if !git_vals.is_empty() {
        git_vals
    } else {
        file_vals
    };
    if chosen.len() > 1 {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: key.to_string(),
            reason: format!(
                "unsupported multi-valued {key} ({} entries)",
                chosen.len()
            ),
        });
    }
    Ok(chosen.first().cloned())
}

fn last_effective_url(
    git_vals: &[String],
    file_vals: &[String],
) -> Option<String> {
    git_vals.last().or_else(|| file_vals.last()).cloned()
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
    let Some(transport) = TransportContext::bind_origin(project)? else {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "origin".to_string(),
            reason: "origin remote is not configured".to_string(),
        });
    };
    resolve_push_failure_in_transport(
        project,
        &transport,
        porcelain_stdout,
        stderr,
        prepared_commit_sha,
        expected_remote_sha,
    )
}

/// Resolves a non-zero `git push --porcelain` outcome inside `transport`.
///
/// Confirmed `[rejected]` / `[remote rejected]` records for
/// `<prepared_commit_sha>:refs/heads/publication` map directly to
/// [`DoxiteError::RemoteLeaseRejected`] or [`DoxiteError::RemotePushRejected`].
/// `[remote failure]`, missing, or unrecognized statuses query
/// `git ls-remote --heads doxite-bound publication` inside the same frozen
/// [`TransportContext`]: observing exact `prepared_commit_sha` proves
/// acceptance (`Ok`), while probe failure or any other SHA returns
/// [`DoxiteError::RemotePushIndeterminate`].
///
/// # Errors
///
/// Returns [`DoxiteError::RemoteLeaseRejected`],
/// [`DoxiteError::RemotePushRejected`], or
/// [`DoxiteError::RemotePushIndeterminate`].
pub fn resolve_push_failure_in_transport(
    project: &Path,
    transport: &TransportContext,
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
                transport,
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
    transport: &TransportContext,
    prepared_commit_sha: &str,
    cause: &str,
) -> DoxiteResult<String> {
    match query_remote_publication_sha_in_transport(project, transport) {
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
