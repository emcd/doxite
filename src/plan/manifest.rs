//! Manifest computation, species staging, provenance, and render contexts.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    archive::read_archive_member,
    error::{DoxiteError, DoxiteResult},
    inventory::MUTABLE_TOP_LEVEL,
    locations::ProjectLocations,
    namespace::{
        EntryKind, ExactChildStatus, FsDirHostOps, NamespacePreflight,
        ensure_exact_directory_with, inspect_exact_child_with,
        is_symlink_or_reparse_link, remove_exact_directory_with,
    },
    plan::commit::{copy_directory_tree, to_pretty_json_4},
    species::{
        SpeciesMap, SpeciesRole, SpeciesSpec, extract_species_coverage,
    },
    templates::{SpeciesLink, WebsiteRenderContext},
    tracks::{SiteConfiguration, TrackMap, select_latest, validate_alias},
    version::sort_versions_map,
};

/// Serializable `versions.json` manifest matching legacy `emcdproj` schema.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionsManifest {
    /// Descending map of version label to available species identifiers.
    pub versions: IndexMap<String, Vec<String>>,
    /// Newest-overall version (first key of `versions`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    /// Map of canonical track alias to selected version label.
    #[serde(default)]
    pub track_versions: IndexMap<String, String>,
    /// Legacy `stable (current)` / `development (current)` map.
    #[serde(default)]
    pub stable_dev_versions: IndexMap<String, Vec<String>>,
    /// Selected `stable` version label, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stable_version: Option<String>,
    /// Selected `development` version label, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub development_version: Option<String>,
}

/// One release entry recorded inside `provenance.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceRecord {
    /// Source Git commit SHA (empty when outside a Git repo in local mode).
    pub commit: String,
    /// UTC ISO-8601 publication timestamp.
    pub timestamp: String,
    /// Sorted unique track aliases active at publication time.
    pub aliases: Vec<String>,
}

/// Probes `.auxiliary/artifacts/<species.source>` using `symlink_metadata` on
/// every path component from `.auxiliary` through `<species.source>`.
///
/// Returns `Ok(None)` only on genuine absence; rejects any symlink (at
/// `.auxiliary`, `.auxiliary/artifacts`, intermediate custom-source segments,
/// or the species root itself) and any non-directory or unreadable component.
pub(crate) fn probe_species_source_dir(
    locations: &ProjectLocations,
    spec: &SpeciesSpec,
) -> DoxiteResult<Option<PathBuf>> {
    let mut current = locations.project.clone();
    let mut segments: Vec<&str> = vec![".auxiliary", "artifacts"];
    segments.extend(spec.source.split('/'));

    for segment in segments {
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(None);
            },
            Err(error) => {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: current.display().to_string(),
                    reason: format!("unreadable species source path: {error}"),
                });
            },
            Ok(meta) => {
                if is_symlink_or_reparse_link(&current, &meta) {
                    return Err(DoxiteError::PublicationSourceInvalidity {
                        target: current.display().to_string(),
                        reason: "symlink rejected in species source path"
                            .to_string(),
                    });
                }
                if !meta.is_dir() {
                    return Err(DoxiteError::PublicationSourceInvalidity {
                        target: current.display().to_string(),
                        reason: "non-directory in species source path"
                            .to_string(),
                    });
                }
            },
        }
    }
    Ok(Some(current))
}

/// Verifies no component of a relative file path beneath `root` is a symlink.
fn reject_symlinks_on_relative_file(
    root: &Path,
    relative: &str,
) -> DoxiteResult<()> {
    let segments: Vec<&str> = relative.split('/').collect();
    let mut current = root.to_path_buf();
    for (idx, segment) in segments.iter().enumerate() {
        current.push(segment);
        let is_last = idx + 1 == segments.len();
        match fs::symlink_metadata(&current) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: current.display().to_string(),
                    reason: format!("unreadable artifact entry: {error}"),
                });
            },
            Ok(meta) => {
                if is_symlink_or_reparse_link(&current, &meta) {
                    return Err(DoxiteError::PublicationSourceInvalidity {
                        target: current.display().to_string(),
                        reason: "symlink rejected in species artifact"
                            .to_string(),
                    });
                }
                if !is_last && !meta.is_dir() {
                    return Err(DoxiteError::PublicationSourceInvalidity {
                        target: current.display().to_string(),
                        reason: "non-directory component in species artifact"
                            .to_string(),
                    });
                }
            },
        }
    }
    Ok(())
}

pub(crate) fn detect_available_species(
    locations: &ProjectLocations,
    species: &SpeciesMap,
) -> DoxiteResult<Vec<String>> {
    let mut found = Vec::new();
    for (id, spec) in species {
        if probe_species_source_dir(locations, spec)?.is_some() {
            found.push(id.clone());
        }
    }
    Ok(found)
}

/// Single snapshot of an available species source captured once inside
/// `.doxite.lock` and shared across manifest computation, preflight
/// validation, and staging copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlannedSpeciesInput {
    pub(crate) id: String,
    pub(crate) origin: PathBuf,
    pub(crate) entries: Vec<(String, EntryKind)>,
}

/// Captures the single authoritative species input roster inside
/// `.doxite.lock`, validating source containment and enumerating each source's
/// exact relative entries once before manifest computation, preflight, and
/// staging copy.
pub(crate) fn collect_planned_species_roster(
    locations: &ProjectLocations,
    species: &SpeciesMap,
) -> DoxiteResult<Vec<PlannedSpeciesInput>> {
    let mut roster = Vec::new();
    for (id, spec) in species {
        let Some(origin) = probe_species_source_dir(locations, spec)? else {
            continue;
        };
        let entries = collect_relative_tree_entries(&origin)?;
        roster.push(PlannedSpeciesInput {
            id: id.clone(),
            origin,
            entries,
        });
    }
    Ok(roster)
}

/// Reports whether the rostered species will produce a coverage badge
/// (`coverage.svg` and `<version>/coverage.svg`) when staged coverage succeeds.
pub(crate) fn roster_expects_coverage_badge(
    species: &SpeciesMap,
    roster: &[PlannedSpeciesInput],
) -> bool {
    roster.iter().any(|item| {
        species.get(&item.id).is_some_and(|spec| {
            spec.role == SpeciesRole::Coverage
                && spec.report.is_some()
                && spec.report_format.is_some()
        })
    })
}

/// Validates the complete intended staged destination namespace in memory
/// BEFORE any colliding create, copy, or delete runs on `staged_tree`.
///
/// Consumes the single pre-captured `roster` so preflight, manifest, and copy
/// agree on the exact same species set and relative entries. Excludes strictly
/// the actual planned exact-spelling replacements:
/// - exact `<version>/<species_id>` subtrees for species in `roster`
///   (never the entire `<version>` subtree, so surviving sibling entries under
///   `<version>` remain checked),
/// - exact managed track `<alias>` directories being refreshed,
/// - top-level mutable outputs (`MUTABLE_TOP_LEVEL`), and
/// - `<version>/coverage.svg` when `has_coverage_badge` is true.
pub(crate) fn preflight_staged_assembly(
    staged_tree: &Path,
    version: &str,
    roster: &[PlannedSpeciesInput],
    track_versions: &IndexMap<String, String>,
    has_coverage_badge: bool,
) -> DoxiteResult<()> {
    let replaced_species: BTreeSet<&str> =
        roster.iter().map(|item| item.id.as_str()).collect();
    let mut replaced_aliases: BTreeSet<String> = BTreeSet::new();
    let mut alias_pairs: Vec<(String, String)> = Vec::new();
    for (alias, selected_version) in track_versions {
        let canonical = validate_alias(alias)?;
        if canonical != *selected_version {
            replaced_aliases.insert(canonical.clone());
            alias_pairs.push((canonical, selected_version.clone()));
        }
    }

    let retained = collect_relative_tree_entries(staged_tree)?;

    let version_prefix = format!("{version}/");
    let version_coverage = format!("{version}/coverage.svg");
    let mut preflight = NamespacePreflight::new();

    for (rel, kind) in &retained {
        if is_exact_planned_replacement(
            rel,
            &version_prefix,
            &version_coverage,
            &replaced_species,
            &replaced_aliases,
            has_coverage_badge,
        ) {
            continue;
        }
        preflight.register(rel, *kind).map_err(|reason| {
            DoxiteError::PublicationSourceInvalidity {
                target: rel.clone(),
                reason,
            }
        })?;
    }

    preflight
        .register(version, EntryKind::Directory)
        .map_err(|reason| DoxiteError::PublicationSourceInvalidity {
            target: version.to_string(),
            reason,
        })?;
    for item in roster {
        let sp_root = format!("{version}/{}", item.id);
        preflight.register(&sp_root, EntryKind::Directory).map_err(
            |reason| DoxiteError::PublicationSourceInvalidity {
                target: sp_root.clone(),
                reason,
            },
        )?;
        for (entry_rel, kind) in &item.entries {
            let full_rel = format!("{sp_root}/{entry_rel}");
            preflight.register(&full_rel, *kind).map_err(|reason| {
                DoxiteError::PublicationSourceInvalidity {
                    target: full_rel,
                    reason,
                }
            })?;
        }
    }

    for top_file in [
        "versions.json",
        "index.html",
        "provenance.json",
        ".nojekyll",
    ] {
        preflight
            .register(top_file, EntryKind::File)
            .map_err(|reason| DoxiteError::PublicationSourceInvalidity {
                target: top_file.to_string(),
                reason,
            })?;
    }
    if has_coverage_badge {
        preflight
            .register("coverage.svg", EntryKind::File)
            .map_err(|reason| DoxiteError::PublicationSourceInvalidity {
                target: "coverage.svg".to_string(),
                reason,
            })?;
        preflight
            .register(&version_coverage, EntryKind::File)
            .map_err(|reason| DoxiteError::PublicationSourceInvalidity {
                target: version_coverage.clone(),
                reason,
            })?;
    }

    for (canonical_alias, selected_version) in &alias_pairs {
        preflight
            .register(canonical_alias, EntryKind::Directory)
            .map_err(|reason| DoxiteError::PublicationSourceInvalidity {
                target: canonical_alias.clone(),
                reason,
            })?;
        let sel_prefix = format!("{selected_version}/");
        for (rel, kind) in &retained {
            let Some(sub_rel) = rel.strip_prefix(&sel_prefix) else {
                continue;
            };
            if selected_version == version
                && is_replaced_species_subpath(sub_rel, &replaced_species)
            {
                continue;
            }
            let alias_rel = format!("{canonical_alias}/{sub_rel}");
            preflight.register(&alias_rel, *kind).map_err(|reason| {
                DoxiteError::PublicationSourceInvalidity {
                    target: alias_rel,
                    reason,
                }
            })?;
        }
        if selected_version == version {
            for item in roster {
                let alias_sp = format!("{canonical_alias}/{}", item.id);
                preflight
                    .register(&alias_sp, EntryKind::Directory)
                    .map_err(|reason| {
                        DoxiteError::PublicationSourceInvalidity {
                            target: alias_sp.clone(),
                            reason,
                        }
                    })?;
                for (entry_rel, kind) in &item.entries {
                    let alias_rel = format!("{alias_sp}/{entry_rel}");
                    preflight.register(&alias_rel, *kind).map_err(
                        |reason| DoxiteError::PublicationSourceInvalidity {
                            target: alias_rel,
                            reason,
                        },
                    )?;
                }
            }
        }
    }

    Ok(())
}

fn is_exact_planned_replacement(
    rel: &str,
    version_prefix: &str,
    version_coverage: &str,
    replaced_species: &BTreeSet<&str>,
    replaced_aliases: &BTreeSet<String>,
    has_coverage_badge: bool,
) -> bool {
    if !rel.contains('/') && MUTABLE_TOP_LEVEL.contains(&rel) {
        return true;
    }
    if has_coverage_badge && rel == version_coverage {
        return true;
    }
    let head = rel.split('/').next().unwrap_or(rel);
    if replaced_aliases.contains(head) {
        return true;
    }
    if let Some(sub_rel) = rel.strip_prefix(version_prefix)
        && is_replaced_species_subpath(sub_rel, replaced_species)
    {
        return true;
    }
    false
}

fn is_replaced_species_subpath(
    sub_rel: &str,
    replaced_species: &BTreeSet<&str>,
) -> bool {
    let sp = sub_rel.split('/').next().unwrap_or(sub_rel);
    replaced_species.contains(sp)
}

fn collect_relative_tree_entries(
    root: &Path,
) -> DoxiteResult<Vec<(String, EntryKind)>> {
    let mut entries = Vec::new();
    collect_relative_tree_entries_inner(root, "", &mut entries)?;
    Ok(entries)
}

fn collect_relative_tree_entries_inner(
    dir: &Path,
    rel_prefix: &str,
    out: &mut Vec<(String, EntryKind)>,
) -> DoxiteResult<()> {
    let mut children: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(dir).map_err(|source| DoxiteError::Io {
        path: dir.to_path_buf(),
        source,
    })? {
        let entry = entry.map_err(|source| DoxiteError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        children.push(entry.path());
    }
    children.sort();
    for child in children {
        let Some(name_str) = child.file_name().and_then(|n| n.to_str()) else {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: child.display().to_string(),
                reason: "non-UTF-8 entry name rejected".to_string(),
            });
        };
        let rel = if rel_prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{rel_prefix}/{name_str}")
        };
        let meta = fs::symlink_metadata(&child).map_err(|source| {
            DoxiteError::Io {
                path: child.clone(),
                source,
            }
        })?;
        if is_symlink_or_reparse_link(&child, &meta) {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: child.display().to_string(),
                reason: "symlink rejected".to_string(),
            });
        }
        if meta.is_dir() {
            out.push((rel.clone(), EntryKind::Directory));
            collect_relative_tree_entries_inner(&child, &rel, out)?;
        } else if meta.is_file() {
            out.push((rel, EntryKind::File));
        } else {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: child.display().to_string(),
                reason: "non-regular file rejected".to_string(),
            });
        }
    }
    Ok(())
}

/// Copies strictly the pre-validated `roster` into `staged_tree/<version>/`,
/// refusing with [`DoxiteError::BaselineDrift`] if any rostered source
/// disappears or its relative entries change between preflight and copy.
pub(crate) fn copy_planned_species_into_staging(
    locations: &ProjectLocations,
    staged_tree: &Path,
    version: &str,
    species: &SpeciesMap,
    roster: &[PlannedSpeciesInput],
) -> DoxiteResult<()> {
    let version_dir =
        ensure_exact_directory_with(&FsDirHostOps, staged_tree, version)?;
    for item in roster {
        let Some(spec) = species.get(&item.id) else {
            return Err(DoxiteError::BaselineDrift {
                target: item.id.clone(),
                reason: "planned species missing from configuration"
                    .to_string(),
            });
        };
        let Some(origin) = probe_species_source_dir(locations, spec)? else {
            return Err(DoxiteError::BaselineDrift {
                target: item.id.clone(),
                reason: "planned species source disappeared before staging \
                         copy"
                    .to_string(),
            });
        };
        if origin != item.origin {
            return Err(DoxiteError::BaselineDrift {
                target: item.id.clone(),
                reason: "planned species source path changed before staging \
                         copy"
                    .to_string(),
            });
        }
        remove_exact_directory_with(&FsDirHostOps, &version_dir, &item.id)?;
        let destination = version_dir.join(&item.id);
        copy_directory_tree(&origin, &destination)?;
        let actual_entries = collect_relative_tree_entries(&destination)?;
        if actual_entries != item.entries {
            return Err(DoxiteError::BaselineDrift {
                target: item.id.clone(),
                reason:
                    "species source entries changed between preflight and \
                         staging copy"
                        .to_string(),
            });
        }
    }
    Ok(())
}

pub(crate) fn extract_first_coverage(
    locations: &ProjectLocations,
    species: &SpeciesMap,
    available: &[String],
) -> DoxiteResult<Option<u8>> {
    for id in available {
        if let Some(spec) = species.get(id)
            && let Some(source_dir) =
                probe_species_source_dir(locations, spec)?
        {
            if let Some(report) = &spec.report {
                reject_symlinks_on_relative_file(&source_dir, report)?;
            }
            if let Some(pct) =
                extract_species_coverage(&locations.artifacts, spec)?
            {
                return Ok(Some(pct));
            }
        }
    }
    Ok(None)
}

pub(crate) fn extract_staged_coverage(
    staged_tree: &Path,
    version: &str,
    species: &SpeciesMap,
    available: &[String],
) -> DoxiteResult<Option<u8>> {
    let version_dir = staged_tree.join(version);
    for id in available {
        if let Some(spec) = species.get(id) {
            let mut staged_spec = spec.clone();
            staged_spec.source = id.clone();
            if let Some(pct) =
                extract_species_coverage(&version_dir, &staged_spec)?
            {
                return Ok(Some(pct));
            }
        }
    }
    Ok(None)
}

pub(crate) fn compute_versions_manifest(
    prior: Option<VersionsManifest>,
    version: &str,
    species: Vec<String>,
    config: &SiteConfiguration,
) -> DoxiteResult<VersionsManifest> {
    let mut versions = prior.map(|m| m.versions).unwrap_or_default();
    versions.insert(version.to_string(), species);
    let versions = sort_versions_map(versions, config.version_scheme);
    let latest_version = versions.keys().next().cloned();
    let all_labels: Vec<String> = versions.keys().cloned().collect();

    let mut track_versions = IndexMap::new();
    for (track_name, spec) in &config.tracks {
        if let Some(selected) = select_latest(
            &all_labels,
            track_name,
            spec,
            config.version_scheme,
        )? {
            track_versions.insert(spec.alias.clone(), selected);
        }
    }

    let stable_version = track_versions.get("stable").cloned();
    let development_version = track_versions.get("development").cloned();
    let mut stable_dev_versions = IndexMap::new();
    if let Some(ref stable) = stable_version
        && let Some(list) = versions.get(stable)
    {
        stable_dev_versions
            .insert("stable (current)".to_string(), list.clone());
    }
    if let Some(ref dev) = development_version
        && let Some(list) = versions.get(dev)
    {
        stable_dev_versions
            .insert("development (current)".to_string(), list.clone());
    }

    Ok(VersionsManifest {
        versions,
        latest_version,
        track_versions,
        stable_dev_versions,
        stable_version,
        development_version,
    })
}

pub(crate) fn promote_track_aliases(
    staged_tree: &Path,
    track_versions: &IndexMap<String, String>,
) -> DoxiteResult<()> {
    for (alias, selected_version) in track_versions {
        let canonical = validate_alias(alias)?;
        if canonical == *selected_version {
            continue;
        }
        remove_exact_directory_with(&FsDirHostOps, staged_tree, &canonical)?;
        let src = staged_tree.join(selected_version);
        let dst = staged_tree.join(&canonical);
        match inspect_exact_child_with(
            &FsDirHostOps,
            staged_tree,
            selected_version,
        )? {
            ExactChildStatus::ExactMatch if src.is_dir() => {
                copy_directory_tree(&src, &dst)?;
            },
            ExactChildStatus::Aliased => {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: selected_version.clone(),
                    reason: format!(
                        "unexpected host directory alias for selected version \
                         '{selected_version}' rejected"
                    ),
                });
            },
            _ => {},
        }
    }
    Ok(())
}

pub(crate) fn write_provenance_json(
    staged_tree: &Path,
    version: &str,
    commit: &str,
    tracks: &TrackMap,
) -> DoxiteResult<()> {
    let prov_path = staged_tree.join("provenance.json");
    let mut records: IndexMap<String, serde_json::Value> = if prov_path
        .is_file()
    {
        let content = fs::read_to_string(&prov_path).map_err(|source| {
            DoxiteError::Io {
                path: prov_path.clone(),
                source,
            }
        })?;
        let parsed: serde_json::Value = serde_json::from_str(&content)
            .map_err(|error| DoxiteError::PublicationSourceInvalidity {
                target: "provenance".to_string(),
                reason: format!("unparseable record: {error}"),
            })?;
        let Some(obj) = parsed.as_object() else {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: "provenance".to_string(),
                reason: "malformed record".to_string(),
            });
        };
        obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    } else {
        IndexMap::new()
    };

    let aliases: Vec<String> = tracks
        .values()
        .map(|track| track.alias.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let timestamp = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string());
    let record = ProvenanceRecord {
        commit: commit.to_string(),
        timestamp,
        aliases,
    };
    let serialized_record =
        serde_json::to_value(&record).map_err(|error| {
            DoxiteError::PublicationSourceInvalidity {
                target: "provenance".to_string(),
                reason: format!("cannot serialize provenance record: {error}"),
            }
        })?;
    records.insert(version.to_string(), serialized_record);

    let json = to_pretty_json_4(&records)?;
    fs::write(&prov_path, json).map_err(|source| DoxiteError::Io {
        path: prov_path,
        source,
    })
}

pub(crate) fn read_versions_from_archive(
    archive: &Path,
) -> DoxiteResult<Option<VersionsManifest>> {
    let Some(bytes) = read_archive_member(archive, "versions.json")? else {
        return Ok(None);
    };
    let parsed = serde_json::from_slice(&bytes).map_err(|error| {
        DoxiteError::PublicationSourceInvalidity {
            target: "versions.json".to_string(),
            reason: format!("unparseable versions manifest: {error}"),
        }
    })?;
    Ok(Some(parsed))
}

pub(crate) fn read_versions_from_dir(
    dir: &Path,
) -> DoxiteResult<Option<VersionsManifest>> {
    let path = dir.join("versions.json");
    if !path.is_file() {
        return Ok(None);
    }
    let bytes =
        fs::read(&path).map_err(|source| DoxiteError::Io { path, source })?;
    let parsed = serde_json::from_slice(&bytes).map_err(|error| {
        DoxiteError::PublicationSourceInvalidity {
            target: "versions.json".to_string(),
            reason: format!("unparseable versions manifest: {error}"),
        }
    })?;
    Ok(Some(parsed))
}

pub(crate) fn build_render_context_for_plan(
    manifest: &VersionsManifest,
    species: &SpeciesMap,
    baseline_members: &BTreeMap<String, String>,
    artifacts_dir: &Path,
    current_version: &str,
) -> WebsiteRenderContext {
    let mut documentation_links = BTreeMap::new();
    let mut coverage_links = BTreeMap::new();

    for (ver, present_ids) in &manifest.versions {
        let mut docs = Vec::new();
        let mut covs = Vec::new();
        for id in present_ids {
            let Some(spec) = species.get(id) else {
                continue;
            };
            let entry_present = if ver == current_version {
                artifacts_dir.join(&spec.source).join(&spec.entry).is_file()
            } else {
                let member = format!("{ver}/{id}/{}", spec.entry);
                baseline_members.contains_key(&member)
            };
            if spec.role == SpeciesRole::Documentation {
                docs.push(SpeciesLink {
                    path: format!("{id}/{}", spec.entry),
                    label: spec.label.clone(),
                });
            } else if entry_present {
                covs.push(SpeciesLink {
                    path: format!("{id}/{}", spec.entry),
                    label: spec.label.clone(),
                });
            }
        }
        documentation_links.insert(ver.clone(), docs);
        coverage_links.insert(ver.clone(), covs);
    }

    WebsiteRenderContext {
        versions: manifest.versions.clone(),
        latest_version: manifest.latest_version.clone(),
        track_versions: manifest.track_versions.clone(),
        stable_dev_versions: manifest.stable_dev_versions.clone(),
        stable_version: manifest.stable_version.clone(),
        development_version: manifest.development_version.clone(),
        documentation_links,
        coverage_links,
    }
}

pub(crate) fn build_render_context_from_tree(
    manifest: &VersionsManifest,
    species: &SpeciesMap,
    staged_tree: &Path,
) -> WebsiteRenderContext {
    let mut documentation_links = BTreeMap::new();
    let mut coverage_links = BTreeMap::new();

    for (ver, present_ids) in &manifest.versions {
        let mut docs = Vec::new();
        let mut covs = Vec::new();
        for id in present_ids {
            let Some(spec) = species.get(id) else {
                continue;
            };
            let entry_file = staged_tree.join(ver).join(id).join(&spec.entry);
            if spec.role == SpeciesRole::Documentation {
                docs.push(SpeciesLink {
                    path: format!("{id}/{}", spec.entry),
                    label: spec.label.clone(),
                });
            } else if entry_file.is_file() {
                covs.push(SpeciesLink {
                    path: format!("{id}/{}", spec.entry),
                    label: spec.label.clone(),
                });
            }
        }
        documentation_links.insert(ver.clone(), docs);
        coverage_links.insert(ver.clone(), covs);
    }

    WebsiteRenderContext {
        versions: manifest.versions.clone(),
        latest_version: manifest.latest_version.clone(),
        track_versions: manifest.track_versions.clone(),
        stable_dev_versions: manifest.stable_dev_versions.clone(),
        stable_version: manifest.stable_version.clone(),
        development_version: manifest.development_version.clone(),
        documentation_links,
        coverage_links,
    }
}
