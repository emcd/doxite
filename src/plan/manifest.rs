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
    locations::ProjectLocations,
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
                if meta.file_type().is_symlink() {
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
                if meta.file_type().is_symlink() {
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

pub(crate) fn copy_species_into_staging(
    locations: &ProjectLocations,
    staged_tree: &Path,
    version: &str,
    species: &SpeciesMap,
) -> DoxiteResult<Vec<String>> {
    let version_dir = staged_tree.join(version);
    fs::create_dir_all(&version_dir).map_err(|source| DoxiteError::Io {
        path: version_dir.clone(),
        source,
    })?;
    let mut copied = Vec::new();
    for (id, spec) in species {
        let Some(origin) = probe_species_source_dir(locations, spec)? else {
            continue;
        };
        let destination = version_dir.join(id);
        if destination.exists() {
            fs::remove_dir_all(&destination).map_err(|source| {
                DoxiteError::Io {
                    path: destination.clone(),
                    source,
                }
            })?;
        }
        copy_directory_tree(&origin, &destination)?;
        copied.push(id.clone());
    }
    Ok(copied)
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
        let src = staged_tree.join(selected_version);
        let dst = staged_tree.join(&canonical);
        if dst.exists() {
            fs::remove_dir_all(&dst).map_err(|source| DoxiteError::Io {
                path: dst.clone(),
                source,
            })?;
        }
        if src.is_dir() {
            copy_directory_tree(&src, &dst)?;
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
