//! Pure Plan, locked Gate, staged Apply engine, and read-only `survey`.

mod commit;
mod manifest;

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
};

use indexmap::IndexMap;

use self::{
    commit::{
        APPLY_STAGING_ARCHIVE_PREFIX, APPLY_STAGING_DIR_PREFIX,
        ApplyTempGuard, check_live_archive_commit_eligibility,
        execute_local_checkpoint_commit, sweep_orphaned_apply_temporaries,
        to_pretty_json_4,
    },
    manifest::{
        build_render_context_for_plan, build_render_context_from_tree,
        collect_planned_species_roster, compute_versions_manifest,
        copy_planned_species_into_staging, detect_available_species,
        extract_first_coverage, extract_staged_coverage,
        preflight_staged_assembly, promote_track_aliases,
        read_versions_from_archive, read_versions_from_dir,
        roster_expects_coverage_badge, write_provenance_json,
    },
};
pub use self::{
    commit::{
        CheckpointClearanceAction, CheckpointMetadata, FsLocalCommitter,
        LocalCommitter, compute_windows_readonly_attributes,
        decide_checkpoint_clearance,
    },
    manifest::{ProvenanceRecord, VersionsManifest},
};
use crate::{
    archive::{
        ArchiveFormat, pack_deterministic_archive, read_archive_member,
        safe_extract_archive, sha256_file, snapshot_archive,
    },
    error::{DoxiteError, DoxiteResult},
    git::{
        FetchedPublication, RemoteBaseline, fetch_publication_baseline,
        generate_nonce, prepare_and_push_publication_commit_in_context,
        resolve_source_identity, validate_single_origin_destination,
    },
    inventory::{
        reject_alias_collisions, validate_legacy_inventory,
        validate_publication_tree, verify_retained_history,
    },
    locations::{
        ConfigSource, DiscoveryOverrides, ProjectLocations,
        discover_configuration, discover_template_layers,
    },
    namespace::is_symlink_or_reparse_point,
    templates::TemplateEngine,
    tracks::{
        SiteConfiguration, TrackMap, reject_ambiguous_known_tags,
        validate_track_configuration,
    },
    version::validate_version_label,
};

/// Request parameters for `doxite survey`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurveyRequest {
    /// Explicit project root directory overriding Git discovery.
    pub project_anchor: Option<PathBuf>,
    /// Fetch remote `origin/publication` read-only instead of reading local.
    pub use_extant: bool,
}

/// Read-only inspection report produced by [`survey`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurveyReport {
    /// True when inspected from remote `origin/publication` (`--use-extant`).
    pub is_remote: bool,
    /// True when a `versions.json` manifest was found.
    pub manifest_found: bool,
    /// Ordered versions map (`version -> species list`).
    pub versions: IndexMap<String, Vec<String>>,
    /// Newest-overall version recorded in `versions.json`, if any.
    pub latest_version: Option<String>,
}

impl SurveyReport {
    /// Formats human-readable output matching `emcdproj` survey conventions.
    #[must_use]
    pub fn format_display(&self) -> String {
        let context_lower = if self.is_remote { "published" } else { "local" };
        if !self.manifest_found {
            return format!(
                "No versions manifest found for {context_lower} website. \
                 Run 'doxite update' first."
            );
        }
        if self.versions.is_empty() {
            return format!("No versions found in {context_lower} manifest.");
        }
        let context_title = if self.is_remote { "Published" } else { "Local" };
        let mut lines = vec![format!("{context_title} versions:")];
        for (version, species) in &self.versions {
            let marker = if self.latest_version.as_deref() == Some(version) {
                " (latest)"
            } else {
                ""
            };
            let species_list = if species.is_empty() {
                "none".to_string()
            } else {
                species.join(", ")
            };
            lines.push(format!("  {version}{marker}: {species_list}"));
        }
        lines.join("\n")
    }
}

/// Request parameters for `doxite update`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateRequest {
    /// Release version label to publish.
    pub version: String,
    /// Explicit project root directory overriding Git discovery.
    pub project_anchor: Option<PathBuf>,
    /// Fetch remote `origin/publication` archive as staging baseline.
    pub use_extant: bool,
    /// Push verified minimal commit to `origin/publication` (implies extant).
    pub production: bool,
    /// Explicit configuration TOML file path (`--configuration`).
    pub configuration: Option<PathBuf>,
    /// Explicit programmatic track override (beats ambient config files).
    pub tracks_override: Option<TrackMap>,
    /// Optional legacy-link TOML inventory (`--legacy-inventory`).
    pub legacy_inventory: Option<PathBuf>,
    /// Explicit template override directory (`--templates`).
    pub templates: Option<PathBuf>,
    /// Optional user-tier platform overrides for deterministic testing.
    pub discovery_overrides: DiscoveryOverrides,
}

/// Bound configuration selection verified against drift inside `.doxite.lock`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundConfigSelection {
    /// Resolved configuration source produced by precedence discovery.
    pub source: ConfigSource,
    /// SHA-256 digest of `source.path()` when a file was selected.
    pub digest: Option<String>,
}

/// Pure, pre-validated publication plan (zero live mutations performed).
#[derive(Debug)]
pub struct PublicationPlan {
    /// Original request parameters.
    pub request: UpdateRequest,
    /// Canonical project paths.
    pub locations: ProjectLocations,
    /// Validated site configuration (`version-scheme`, tracks, species).
    pub configuration: SiteConfiguration,
    /// Bound configuration selection and file digest for Gate re-validation.
    pub config_selection: BoundConfigSelection,
    /// Resolved template engine (already compiled and pre-render verified).
    pub template_engine: TemplateEngine,
    /// SHA-256 of live `.auxiliary/publications/website.tar.xz` at Plan start.
    pub local_checkpoint_baseline: Option<String>,
    /// Per-plan fetched remote publication (present when extant/production).
    pub fetched: Option<FetchedPublication>,
    /// Baseline archive member digests used for retained-history verification.
    pub baseline_member_manifest: BTreeMap<String, String>,
    /// Resolved Git `HEAD` commit SHA (verified against release tag in prod).
    pub source_sha: String,
    /// Bound single `origin` fetch/push URL validated for `--production`.
    pub bound_origin_url: Option<String>,
    /// Pre-computed `versions.json` payload (validated before any write).
    pub planned_manifest: VersionsManifest,
    /// Non-fatal warnings (e.g., ignored legacy `website.toml`).
    pub warnings: Vec<String>,
}

/// Post-commit outcome read back from authoritative disk and Git state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateOutcome {
    /// Committed authoritative archive path.
    pub archive_path: PathBuf,
    /// SHA-256 digest read back from committed `website.tar.xz`.
    pub archive_sha256: String,
    /// Committed live website directory.
    pub website_dir: PathBuf,
    /// Versions map read back from committed `versions.json`.
    pub versions: IndexMap<String, Vec<String>>,
    /// Newest-overall version read back from committed `versions.json`.
    pub latest_version: Option<String>,
    /// Resolved track alias map read back from committed `versions.json`.
    pub track_versions: IndexMap<String, String>,
    /// Exact commit SHA accepted by `origin/publication` when `--production`.
    pub pushed_commit: Option<String>,
    /// Non-fatal warnings collected during planning.
    pub warnings: Vec<String>,
}

/// Performs strictly read-only inspection of local or remote versions.
///
/// Never acquires `.doxite.lock`, never performs recovery writes, and never
/// mutates `.auxiliary/artifacts/website`, `.auxiliary/publications/website.tar.xz`,
/// `refs/heads/publication`, `refs/remotes/origin/publication`, or `FETCH_HEAD`.
/// Local `survey` reads `versions.json` directly in memory from authoritative
/// `website.tar.xz` whenever that archive exists (ensuring authoritative reads
/// even during a split window), falling back to
/// `.auxiliary/artifacts/website/versions.json` only when no archive exists.
///
/// # Errors
///
/// Returns [`DoxiteError`] if project discovery, remote fetch, archive
/// validation, or manifest JSON parsing fails.
pub fn survey(request: &SurveyRequest) -> DoxiteResult<SurveyReport> {
    let locations =
        ProjectLocations::discover(request.project_anchor.as_deref(), None)?;

    let raw_manifest = if request.use_extant {
        let fetched = fetch_publication_baseline(&locations.project)?;
        match &fetched.baseline {
            RemoteBaseline::ConfirmedAbsent => None,
            RemoteBaseline::Present {
                staged_archive_path,
                ..
            } => read_archive_member(staged_archive_path, "versions.json")?,
        }
    } else {
        match probe_live_archive_state(&locations.archive)? {
            Some(_) => {
                read_archive_member(&locations.archive, "versions.json")?
            },
            None if locations.versions().is_file() => {
                Some(fs::read(locations.versions()).map_err(|source| {
                    DoxiteError::Io {
                        path: locations.versions(),
                        source,
                    }
                })?)
            },
            None => None,
        }
    };

    let Some(bytes) = raw_manifest else {
        return Ok(SurveyReport {
            is_remote: request.use_extant,
            manifest_found: false,
            versions: IndexMap::new(),
            latest_version: None,
        });
    };

    let parsed: VersionsManifest =
        serde_json::from_slice(&bytes).map_err(|error| {
            DoxiteError::PublicationSourceInvalidity {
                target: "versions.json".to_string(),
                reason: format!("unparseable versions manifest: {error}"),
            }
        })?;

    Ok(SurveyReport {
        is_remote: request.use_extant,
        manifest_found: true,
        versions: parsed.versions,
        latest_version: parsed.latest_version,
    })
}

/// Phase 1 (Plan): validates all inputs, binds local/remote/config baselines,
/// and pre-renders templates with zero mutations to live state.
///
/// # Errors
///
/// Returns [`DoxiteError`] on invalid versions, bad configuration, discovery
/// faults, fetch/LFS errors, coverage/template errors, or alias collisions.
pub fn plan_update(request: &UpdateRequest) -> DoxiteResult<PublicationPlan> {
    let locations =
        ProjectLocations::discover(request.project_anchor.as_deref(), None)?;

    let (configuration, config_selection, warnings) = resolve_bound_config(
        &locations.project,
        request.configuration.as_deref(),
        request.tracks_override.as_ref(),
        &request.discovery_overrides,
    )?;

    validate_version_label(&request.version, configuration.version_scheme)?;
    let source_sha = resolve_source_identity(
        &locations.project,
        &request.version,
        request.production,
    )?;

    let local_checkpoint_baseline =
        probe_live_archive_state(&locations.archive)?;

    let (fetched, bound_origin_url, baseline_member_manifest, prior_manifest) =
        if request.use_extant || request.production {
            let fetched = fetch_publication_baseline(&locations.project)?;
            let bound = fetched.bound_url.clone();
            if request.production && bound.is_none() {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: "origin".to_string(),
                    reason: "origin remote is not configured".to_string(),
                });
            }
            let (members, prior) = match &fetched.baseline {
                RemoteBaseline::ConfirmedAbsent => (BTreeMap::new(), None),
                RemoteBaseline::Present {
                    staged_archive_path,
                    member_manifest,
                    ..
                } => {
                    let prior =
                        read_versions_from_archive(staged_archive_path)?;
                    (member_manifest.clone(), prior)
                },
            };
            (Some(fetched), bound, members, prior)
        } else if local_checkpoint_baseline.is_some() {
            let members = snapshot_archive(&locations.archive)?;
            let prior = read_versions_from_archive(&locations.archive)?;
            (None, None, members, prior)
        } else {
            (None, None, BTreeMap::new(), None)
        };

    let available_species =
        detect_available_species(&locations, &configuration.species)?;
    let planned_coverage = extract_first_coverage(
        &locations,
        &configuration.species,
        &available_species,
    )?;

    let planned_manifest = compute_versions_manifest(
        prior_manifest,
        &request.version,
        available_species,
        &configuration,
    )?;
    let known_tags: Vec<String> =
        planned_manifest.versions.keys().cloned().collect();
    reject_ambiguous_known_tags(
        &configuration.tracks,
        &known_tags,
        configuration.version_scheme,
    )?;
    reject_alias_collisions(
        &planned_manifest.versions,
        &planned_manifest.track_versions,
        &request.version,
    )?;

    let template_layers = discover_template_layers(
        &locations.project,
        request.templates.as_deref(),
        &request.discovery_overrides,
    )?;
    let template_engine = TemplateEngine::load(&template_layers)?;

    let render_ctx = build_render_context_for_plan(
        &planned_manifest,
        &configuration.species,
        &baseline_member_manifest,
        &locations.artifacts,
        &request.version,
    );
    let _ = template_engine.render_index(&render_ctx)?;
    if let Some(pct) = planned_coverage {
        let _ = template_engine.render_coverage_badge(pct)?;
    }

    Ok(PublicationPlan {
        request: request.clone(),
        locations,
        configuration,
        config_selection,
        template_engine,
        local_checkpoint_baseline,
        fetched,
        baseline_member_manifest,
        source_sha,
        bound_origin_url,
        planned_manifest,
        warnings,
    })
}

/// Phases 2 & 3 (Gate + Apply) using the default filesystem committer.
///
/// # Errors
///
/// Returns [`DoxiteError`] on lock, baseline-drift, staging, validation,
/// remote push, or local commit failures.
pub fn apply_update(plan: PublicationPlan) -> DoxiteResult<UpdateOutcome> {
    apply_update_with(plan, &FsLocalCommitter)
}

/// Phases 2 & 3 (Gate + Apply) with an injectable [`LocalCommitter`].
///
/// # Errors
///
/// Returns [`DoxiteError`] on lock, baseline-drift, staging, validation,
/// remote push, or local commit failures.
pub fn apply_update_with(
    plan: PublicationPlan,
    committer: &dyn LocalCommitter,
) -> DoxiteResult<UpdateOutcome> {
    fs::create_dir_all(&plan.locations.publications).map_err(|source| {
        DoxiteError::Io {
            path: plan.locations.publications.clone(),
            source,
        }
    })?;
    fs::create_dir_all(&plan.locations.artifacts).map_err(|source| {
        DoxiteError::Io {
            path: plan.locations.artifacts.clone(),
            source,
        }
    })?;

    let lock_handle = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&plan.locations.lock_file)
        .map_err(|error| DoxiteError::LockFailure {
            path: plan.locations.lock_file.clone(),
            reason: format!("cannot open lock file: {error}"),
        })?;
    lock_handle
        .lock()
        .map_err(|error| DoxiteError::LockFailure {
            path: plan.locations.lock_file.clone(),
            reason: format!("cannot acquire exclusive lock: {error}"),
        })?;

    sweep_orphaned_apply_temporaries(&plan.locations)?;
    revalidate_bound_baselines(&plan)?;
    check_live_archive_commit_eligibility(&plan.locations.archive)?;

    let nonce = generate_nonce();
    let staged_tree = plan
        .locations
        .artifacts
        .join(format!("{APPLY_STAGING_DIR_PREFIX}{nonce}"));
    let staged_archive = plan
        .locations
        .publications
        .join(format!("{APPLY_STAGING_ARCHIVE_PREFIX}{nonce}"));
    let mut staged_tree_guard = ApplyTempGuard::dir(staged_tree.clone());
    let mut staged_archive_guard =
        ApplyTempGuard::file(staged_archive.clone());

    fs::create_dir_all(&staged_tree).map_err(|source| DoxiteError::Io {
        path: staged_tree.clone(),
        source,
    })?;

    let expected_remote_sha =
        extract_baseline_into_staging(&plan, &staged_tree)?;

    let roster = collect_planned_species_roster(
        &plan.locations,
        &plan.configuration.species,
    )?;
    let roster_ids: Vec<String> =
        roster.iter().map(|item| item.id.clone()).collect();
    let prior_staged_manifest = read_versions_from_dir(&staged_tree)?;
    let manifest = compute_versions_manifest(
        prior_staged_manifest,
        &plan.request.version,
        roster_ids.clone(),
        &plan.configuration,
    )?;
    let known_tags: Vec<String> = manifest.versions.keys().cloned().collect();
    reject_ambiguous_known_tags(
        &plan.configuration.tracks,
        &known_tags,
        plan.configuration.version_scheme,
    )?;
    reject_alias_collisions(
        &manifest.versions,
        &manifest.track_versions,
        &plan.request.version,
    )?;
    let planned_coverage_badge =
        roster_expects_coverage_badge(&plan.configuration.species, &roster);
    preflight_staged_assembly(
        &staged_tree,
        &plan.request.version,
        &roster,
        &manifest.track_versions,
        planned_coverage_badge,
    )?;

    copy_planned_species_into_staging(
        &plan.locations,
        &staged_tree,
        &plan.request.version,
        &plan.configuration.species,
        &roster,
    )?;
    promote_track_aliases(&staged_tree, &manifest.track_versions)?;

    let coverage_pct = extract_staged_coverage(
        &staged_tree,
        &plan.request.version,
        &plan.configuration.species,
        &roster_ids,
    )?;
    if coverage_pct.is_some() != planned_coverage_badge {
        return Err(DoxiteError::BaselineDrift {
            target: "coverage.svg".to_string(),
            reason: "staged coverage badge decision diverged from preflight \
                     namespace plan"
                .to_string(),
        });
    }
    write_staged_outputs(&plan, &staged_tree, &manifest, coverage_pct)?;

    validate_publication_tree(
        &staged_tree,
        &plan.request.version,
        &manifest.track_versions,
    )?;
    verify_retained_history(
        &staged_tree,
        &plan.baseline_member_manifest,
        &plan.request.version,
        &plan.configuration.tracks,
    )?;
    if let Some(inv_path) = &plan.request.legacy_inventory {
        validate_legacy_inventory(&staged_tree, inv_path)?;
    }

    pack_deterministic_archive(
        &staged_tree,
        &staged_archive,
        ArchiveFormat::TarXz,
    )?;

    let pushed_commit = if plan.request.production {
        check_live_archive_commit_eligibility(&plan.locations.archive)?;
        let transport = plan
            .fetched
            .as_ref()
            .and_then(FetchedPublication::transport_context)
            .ok_or_else(|| DoxiteError::PublicationSourceInvalidity {
                target: "origin".to_string(),
                reason: "origin remote is not configured".to_string(),
            })?;
        let sha = prepare_and_push_publication_commit_in_context(
            &plan.locations.project,
            transport,
            &staged_archive,
            &plan.request.version,
            &plan.source_sha,
            expected_remote_sha.as_deref(),
        )?;
        Some(sha)
    } else {
        None
    };

    execute_local_checkpoint_commit(
        &plan.locations,
        &staged_archive,
        &staged_tree,
        &nonce,
        pushed_commit.as_deref(),
        committer,
    )?;
    staged_archive_guard.disarm();
    staged_tree_guard.disarm();

    let archive_sha256 = sha256_file(&plan.locations.archive)?;
    let committed_manifest = read_versions_from_dir(&plan.locations.website)?
        .ok_or_else(|| DoxiteError::PublicationSourceInvalidity {
            target: plan.locations.versions().display().to_string(),
            reason: "committed versions.json missing on read-back".to_string(),
        })?;

    drop(lock_handle);
    Ok(UpdateOutcome {
        archive_path: plan.locations.archive,
        archive_sha256,
        website_dir: plan.locations.website,
        versions: committed_manifest.versions,
        latest_version: committed_manifest.latest_version,
        track_versions: committed_manifest.track_versions,
        pushed_commit,
        warnings: plan.warnings,
    })
}

/// Convenience entrypoint executing Plan, Gate, and Apply end-to-end.
///
/// # Errors
///
/// Returns any [`DoxiteError`] produced by [`plan_update`] or [`apply_update`].
pub fn update(request: &UpdateRequest) -> DoxiteResult<UpdateOutcome> {
    let plan = plan_update(request)?;
    apply_update(plan)
}

fn extract_baseline_into_staging(
    plan: &PublicationPlan,
    staged_tree: &Path,
) -> DoxiteResult<Option<String>> {
    match &plan.fetched {
        Some(fetched) => match &fetched.baseline {
            RemoteBaseline::ConfirmedAbsent => Ok(None),
            RemoteBaseline::Present {
                sha,
                staged_archive_path,
                ..
            } => {
                safe_extract_archive(staged_archive_path, staged_tree)?;
                Ok(Some(sha.clone()))
            },
        },
        None => {
            if plan.local_checkpoint_baseline.is_some() {
                safe_extract_archive(&plan.locations.archive, staged_tree)?;
            }
            Ok(None)
        },
    }
}

fn write_staged_outputs(
    plan: &PublicationPlan,
    staged_tree: &Path,
    manifest: &VersionsManifest,
    coverage_pct: Option<u8>,
) -> DoxiteResult<()> {
    let render_ctx = build_render_context_from_tree(
        manifest,
        &plan.configuration.species,
        staged_tree,
    );
    let rendered_index = plan.template_engine.render_index(&render_ctx)?;
    let versions_json = to_pretty_json_4(manifest)?;

    fs::write(staged_tree.join("versions.json"), versions_json).map_err(
        |source| DoxiteError::Io {
            path: staged_tree.join("versions.json"),
            source,
        },
    )?;
    fs::write(staged_tree.join("index.html"), rendered_index).map_err(
        |source| DoxiteError::Io {
            path: staged_tree.join("index.html"),
            source,
        },
    )?;
    if let Some(pct) = coverage_pct {
        let svg = plan.template_engine.render_coverage_badge(pct)?;
        fs::write(staged_tree.join("coverage.svg"), &svg).map_err(
            |source| DoxiteError::Io {
                path: staged_tree.join("coverage.svg"),
                source,
            },
        )?;
        let ver_svg =
            staged_tree.join(&plan.request.version).join("coverage.svg");
        fs::write(&ver_svg, &svg).map_err(|source| DoxiteError::Io {
            path: ver_svg,
            source,
        })?;
    }
    fs::write(staged_tree.join(".nojekyll"), b"").map_err(|source| {
        DoxiteError::Io {
            path: staged_tree.join(".nojekyll"),
            source,
        }
    })?;
    write_provenance_json(
        staged_tree,
        &plan.request.version,
        &plan.source_sha,
        &plan.configuration.tracks,
    )
}

fn resolve_bound_config(
    project: &Path,
    explicit: Option<&Path>,
    tracks_override: Option<&TrackMap>,
    overrides: &DiscoveryOverrides,
) -> DoxiteResult<(SiteConfiguration, BoundConfigSelection, Vec<String>)> {
    let source = discover_configuration(project, explicit, overrides)?;
    let mut warnings = Vec::new();
    if let Some(warning) = source.ignored_legacy_warning() {
        warnings.push(warning);
    }
    let (mut cfg, digest) = match source.path() {
        Some(path) => {
            let digest = sha256_file(path)?;
            let cfg = SiteConfiguration::from_toml_file(path)?;
            (cfg, Some(digest))
        },
        None => (SiteConfiguration::default(), None),
    };
    if let Some(custom_tracks) = tracks_override {
        cfg.tracks = validate_track_configuration(
            custom_tracks,
            cfg.version_scheme,
            None,
        )?;
    }
    Ok((cfg, BoundConfigSelection { source, digest }, warnings))
}

fn revalidate_bound_baselines(plan: &PublicationPlan) -> DoxiteResult<()> {
    let current_local = probe_live_archive_state(&plan.locations.archive)?;
    if current_local != plan.local_checkpoint_baseline {
        return Err(DoxiteError::BaselineDrift {
            target: plan.locations.archive.display().to_string(),
            reason: "live local website.tar.xz changed between plan and gate"
                .to_string(),
        });
    }

    let current_source = discover_configuration(
        &plan.locations.project,
        plan.request.configuration.as_deref(),
        &plan.request.discovery_overrides,
    )?;
    let current_digest = match current_source.path() {
        Some(path) => Some(sha256_file(path)?),
        None => None,
    };
    if current_source != plan.config_selection.source
        || current_digest != plan.config_selection.digest
    {
        return Err(DoxiteError::BaselineDrift {
            target: "configuration".to_string(),
            reason: "resolved configuration selection or content changed \
                     between plan and gate"
                .to_string(),
        });
    }

    if let Some(fetched) = &plan.fetched
        && let RemoteBaseline::Present {
            staged_archive_path,
            archive_digest,
            ..
        } = &fetched.baseline
    {
        let actual = sha256_file(staged_archive_path)?;
        if actual != *archive_digest {
            return Err(DoxiteError::BaselineDrift {
                target: staged_archive_path.display().to_string(),
                reason: "staged remote baseline archive drifted".to_string(),
            });
        }
    }

    if plan.request.production {
        let current_source = resolve_source_identity(
            &plan.locations.project,
            &plan.request.version,
            true,
        )
        .map_err(|error| DoxiteError::BaselineDrift {
            target: "source-identity".to_string(),
            reason: format!(
                "release HEAD/tag identity drifted between plan and gate: \
                 {error}"
            ),
        })?;
        if current_source != plan.source_sha {
            return Err(DoxiteError::BaselineDrift {
                target: "source-identity".to_string(),
                reason: format!(
                    "release HEAD/tag moved from '{}' to '{}' between plan \
                     and gate",
                    plan.source_sha, current_source
                ),
            });
        }
        let current_origin =
            validate_single_origin_destination(&plan.locations.project)?;
        if current_origin != plan.bound_origin_url {
            return Err(DoxiteError::BaselineDrift {
                target: "origin".to_string(),
                reason: "origin remote destination URL changed between plan \
                         and gate"
                    .to_string(),
            });
        }
    }

    Ok(())
}

fn probe_live_archive_state(archive: &Path) -> DoxiteResult<Option<String>> {
    match fs::symlink_metadata(archive) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(DoxiteError::ArchiveInvalidity {
            target: archive.display().to_string(),
            reason: format!("unreadable live archive: {error}"),
        }),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                let target = fs::metadata(archive).map_err(|error| {
                    DoxiteError::ArchiveInvalidity {
                        target: archive.display().to_string(),
                        reason: format!("broken archive symlink: {error}"),
                    }
                })?;
                if !target.is_file() {
                    return Err(DoxiteError::ArchiveInvalidity {
                        target: archive.display().to_string(),
                        reason: "live archive is not a regular file"
                            .to_string(),
                    });
                }
            } else if is_symlink_or_reparse_point(&meta) {
                return Err(DoxiteError::ArchiveInvalidity {
                    target: archive.display().to_string(),
                    reason: "reparse point rejected at live archive"
                        .to_string(),
                });
            } else if !meta.is_file() {
                return Err(DoxiteError::ArchiveInvalidity {
                    target: archive.display().to_string(),
                    reason: "live archive is not a regular file".to_string(),
                });
            }
            Ok(Some(sha256_file(archive)?))
        },
    }
}
