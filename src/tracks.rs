//! Publication track configuration, validation, and release selection.

use std::{collections::BTreeSet, fs, path::Path};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::{
    error::{DoxiteError, DoxiteResult},
    glob::fnmatchcase,
    namespace::is_reserved_dos_device_name,
    species::{SpeciesMap, default_species, parse_species_table},
    version::{VersionScheme, parse_package_version},
};

/// Selector policy governing which release version a track points to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrackSelector {
    /// Selects the newest non-prerelease version matching `tag-namespace`.
    LatestFinal,
    /// Selects the newest prerelease version matching `tag-namespace`.
    LatestPrerelease,
    /// Claims a single exact tag matching `tag-namespace`.
    ExactTag,
}

impl TrackSelector {
    /// Parses a TOML `selector` string.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::TrackConfigurationInvalidity`] on unknown values.
    pub fn parse(track: &str, value: &str) -> DoxiteResult<Self> {
        match value {
            "latest-final" => Ok(Self::LatestFinal),
            "latest-prerelease" => Ok(Self::LatestPrerelease),
            "exact-tag" => Ok(Self::ExactTag),
            other => Err(DoxiteError::TrackConfigurationInvalidity {
                target: track.to_string(),
                reason: format!("invalid selector '{other}'"),
            }),
        }
    }

    /// Returns the canonical kebab-case TOML string for this selector.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LatestFinal => "latest-final",
            Self::LatestPrerelease => "latest-prerelease",
            Self::ExactTag => "exact-tag",
        }
    }
}

/// Validated declaration for one publication track.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackSpec {
    /// Case-sensitive `fnmatchcase` pattern over tag or version labels.
    #[serde(rename = "tag-namespace")]
    pub tag_namespace: String,
    /// Release selection policy.
    pub selector: TrackSelector,
    /// Canonical single-component kebab-case alias directory name.
    pub alias: String,
}

/// Ordered map from track name to validated [`TrackSpec`].
pub type TrackMap = IndexMap<String, TrackSpec>;

/// Complete validated site publication configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteConfiguration {
    /// Explicit per-project version comparison scheme.
    pub version_scheme: VersionScheme,
    /// Validated track declarations.
    pub tracks: TrackMap,
    /// Validated artifact species declarations.
    pub species: SpeciesMap,
}

impl Default for SiteConfiguration {
    fn default() -> Self {
        Self {
            version_scheme: VersionScheme::Pep440,
            tracks: default_tracks(),
            species: default_species(),
        }
    }
}

impl SiteConfiguration {
    /// Loads and validates site configuration from a TOML file.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::TrackConfigurationInvalidity`] or
    /// [`DoxiteError::SpeciesInvalidity`] if the file is unreadable,
    /// unparseable, or violates configuration constraints.
    pub fn from_toml_file(path: &Path) -> DoxiteResult<Self> {
        let content = fs::read_to_string(path).map_err(|error| {
            DoxiteError::TrackConfigurationInvalidity {
                target: path.display().to_string(),
                reason: format!("unreadable configuration: {error}"),
            }
        })?;
        Self::from_toml_str(&content, &path.display().to_string())
    }

    /// Parses and validates site configuration from TOML text.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::TrackConfigurationInvalidity`] or
    /// [`DoxiteError::SpeciesInvalidity`] on invalid TOML, unknown top-level
    /// keys, missing configuration sections, or invalid tracks/species.
    pub fn from_toml_str(
        content: &str,
        source_label: &str,
    ) -> DoxiteResult<Self> {
        let table: toml::Table = content.parse().map_err(|error| {
            DoxiteError::TrackConfigurationInvalidity {
                target: source_label.to_string(),
                reason: format!("unparseable TOML: {error}"),
            }
        })?;
        for key in table.keys() {
            if !matches!(key.as_str(), "version-scheme" | "tracks" | "species")
            {
                return Err(DoxiteError::TrackConfigurationInvalidity {
                    target: source_label.to_string(),
                    reason: format!("unknown configuration key '{key}'"),
                });
            }
        }
        let has_tracks = table.contains_key("tracks");
        let has_scheme = table.contains_key("version-scheme");
        let has_species = table.contains_key("species");
        if !has_tracks && !has_scheme && !has_species {
            return Err(DoxiteError::TrackConfigurationInvalidity {
                target: source_label.to_string(),
                reason: "missing 'tracks' table".to_string(),
            });
        }

        let version_scheme = match table.get("version-scheme") {
            Some(value) => {
                let raw = value.as_str().ok_or_else(|| {
                    DoxiteError::TrackConfigurationInvalidity {
                        target: "version-scheme".to_string(),
                        reason: "'version-scheme' must be a string"
                            .to_string(),
                    }
                })?;
                VersionScheme::parse(raw)?
            },
            None => VersionScheme::Pep440,
        };

        let tracks = match table.get("tracks") {
            Some(value) => {
                let raw_tracks = value.as_table().ok_or_else(|| {
                    DoxiteError::TrackConfigurationInvalidity {
                        target: source_label.to_string(),
                        reason: "'tracks' must be a TOML table".to_string(),
                    }
                })?;
                let parsed = parse_tracks_table(raw_tracks)?;
                validate_track_configuration(&parsed, version_scheme, None)?
            },
            None => default_tracks(),
        };

        let species = match table.get("species") {
            Some(value) => {
                let raw_species = value.as_table().ok_or_else(|| {
                    DoxiteError::SpeciesInvalidity {
                        species: source_label.to_string(),
                        reason: "'species' must be a TOML table".to_string(),
                    }
                })?;
                parse_species_table(raw_species)?
            },
            None => default_species(),
        };

        Ok(Self {
            version_scheme,
            tracks,
            species,
        })
    }
}

/// Returns the default `stable` and `development` publication tracks.
#[must_use]
pub fn default_tracks() -> TrackMap {
    let mut tracks = IndexMap::new();
    tracks.insert(
        "stable".to_string(),
        TrackSpec {
            tag_namespace: "v*".to_string(),
            selector: TrackSelector::LatestFinal,
            alias: "stable".to_string(),
        },
    );
    tracks.insert(
        "development".to_string(),
        TrackSpec {
            tag_namespace: "v*".to_string(),
            selector: TrackSelector::LatestPrerelease,
            alias: "development".to_string(),
        },
    );
    tracks
}

/// Checks whether `tag` matches `namespace` under `scheme`.
///
/// Tries direct `fnmatchcase(tag, namespace)` first. For bare labels without
/// a leading `v` that parse strictly as package versions under `scheme`,
/// falls back to matching `v<tag>` against `namespace`.
#[must_use]
pub fn matches_namespace(
    tag: &str,
    namespace: &str,
    scheme: VersionScheme,
) -> bool {
    if fnmatchcase(tag, namespace) {
        return true;
    }
    if tag.starts_with('v') {
        return false;
    }
    if !fnmatchcase(&format!("v{tag}"), namespace) {
        return false;
    }
    parse_package_version(tag, scheme).is_some()
}

/// Validates an alias and returns its canonical single-component form.
///
/// Trailing slashes on an otherwise valid alias are stripped. Rejects empty,
/// absolute, traversal, multi-component, hidden, and non-kebab-case aliases.
///
/// # Errors
///
/// Returns [`DoxiteError::TrackConfigurationInvalidity`] if `alias` is invalid.
pub fn validate_alias(alias: &str) -> DoxiteResult<String> {
    if alias.is_empty() {
        return Err(DoxiteError::TrackConfigurationInvalidity {
            target: alias.to_string(),
            reason: "empty alias".to_string(),
        });
    }
    if alias.starts_with('/') || alias.starts_with('\\') {
        return Err(DoxiteError::TrackConfigurationInvalidity {
            target: alias.to_string(),
            reason: "absolute path rejected".to_string(),
        });
    }
    let normalized = alias.trim_end_matches('/');
    if normalized.is_empty() {
        return Err(DoxiteError::TrackConfigurationInvalidity {
            target: alias.to_string(),
            reason: "empty alias".to_string(),
        });
    }
    if normalized.contains("..")
        || normalized.contains('/')
        || normalized.contains('\\')
        || normalized.starts_with('.')
    {
        return Err(DoxiteError::TrackConfigurationInvalidity {
            target: alias.to_string(),
            reason: "traversal rejected".to_string(),
        });
    }
    let mut chars = normalized.chars();
    let valid_first = chars
        .next()
        .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    let valid_rest = chars
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-');
    if !valid_first || !valid_rest {
        return Err(DoxiteError::TrackConfigurationInvalidity {
            target: alias.to_string(),
            reason: "must be kebab-case".to_string(),
        });
    }
    if is_reserved_dos_device_name(normalized) {
        return Err(DoxiteError::TrackConfigurationInvalidity {
            target: alias.to_string(),
            reason: format!(
                "reserved Windows device name '{normalized}' rejected"
            ),
        });
    }
    Ok(normalized.to_string())
}

/// Validates a track map and returns its canonicalized form.
///
/// Rejects empty namespaces, invalid or duplicate aliases, colliding
/// `exact-tag` namespaces, and known tags claimed by multiple `exact-tag`
/// tracks.
///
/// # Errors
///
/// Returns [`DoxiteError::TrackConfigurationInvalidity`] on any validation
/// failure.
pub fn validate_track_configuration(
    tracks: &TrackMap,
    scheme: VersionScheme,
    known_tags: Option<&[String]>,
) -> DoxiteResult<TrackMap> {
    let mut normalized = IndexMap::with_capacity(tracks.len());
    let mut aliases = BTreeSet::new();
    let mut namespaces: Vec<(String, String, TrackSelector)> =
        Vec::with_capacity(tracks.len());

    for (name, track) in tracks {
        if track.tag_namespace.is_empty() {
            return Err(DoxiteError::TrackConfigurationInvalidity {
                target: name.clone(),
                reason: "empty 'tag-namespace'".to_string(),
            });
        }
        let canonical_alias = validate_alias(&track.alias)?;
        if !aliases.insert(canonical_alias.clone()) {
            return Err(DoxiteError::TrackConfigurationInvalidity {
                target: canonical_alias,
                reason: "duplicate alias".to_string(),
            });
        }
        namespaces.push((
            name.clone(),
            track.tag_namespace.clone(),
            track.selector,
        ));
        normalized.insert(
            name.clone(),
            TrackSpec {
                tag_namespace: track.tag_namespace.clone(),
                selector: track.selector,
                alias: canonical_alias,
            },
        );
    }

    for (idx, (name_a, ns_a, sel_a)) in namespaces.iter().enumerate() {
        for (name_b, ns_b, sel_b) in &namespaces[(idx + 1)..] {
            if namespaces_collide(ns_a, *sel_a, ns_b, *sel_b, scheme) {
                return Err(DoxiteError::TrackConfigurationInvalidity {
                    target: name_a.clone(),
                    reason: format!("collides with '{name_b}'"),
                });
            }
        }
    }

    if let Some(tags) = known_tags {
        reject_ambiguous_known_tags(&normalized, tags, scheme)?;
    }

    Ok(normalized)
}

/// Rejects any known tag claimed by more than one `exact-tag` track.
///
/// Overlapping `latest-final` / `latest-prerelease` aliases remain valid
/// shared pointers (e.g., `stable` and `v1` both resolving to `v1.1.0`).
///
/// # Errors
///
/// Returns [`DoxiteError::TrackConfigurationInvalidity`] when a tag matches
/// multiple `exact-tag` tracks.
pub fn reject_ambiguous_known_tags(
    tracks: &TrackMap,
    known_tags: &[String],
    scheme: VersionScheme,
) -> DoxiteResult<()> {
    for tag in known_tags {
        let claimants: usize = tracks
            .values()
            .filter(|track| {
                track.selector == TrackSelector::ExactTag
                    && matches_namespace(tag, &track.tag_namespace, scheme)
            })
            .count();
        if claimants > 1 {
            return Err(DoxiteError::TrackConfigurationInvalidity {
                target: tag.clone(),
                reason: "claimed by multiple tracks".to_string(),
            });
        }
    }
    Ok(())
}

/// Selects the active version for a single track from `versions`.
///
/// # Errors
///
/// Returns [`DoxiteError::TrackConfigurationInvalidity`] if an `exact-tag`
/// track matches multiple versions, or [`DoxiteError::AmbiguousVersionTie`]
/// if a `latest-final` or `latest-prerelease` track has two or more distinct
/// labels tied at maximum precedence.
pub fn select_latest(
    versions: &[String],
    track_name: &str,
    spec: &TrackSpec,
    scheme: VersionScheme,
) -> DoxiteResult<Option<String>> {
    let matched: Vec<&String> = versions
        .iter()
        .filter(|version| {
            matches_namespace(version, &spec.tag_namespace, scheme)
        })
        .collect();

    if spec.selector == TrackSelector::ExactTag {
        return match matched.as_slice() {
            [] => Ok(None),
            [only] => Ok(Some((*only).clone())),
            _ => Err(DoxiteError::TrackConfigurationInvalidity {
                target: track_name.to_string(),
                reason: "ambiguous exact-tag matches".to_string(),
            }),
        };
    }

    let mut candidates = Vec::new();
    for label in matched {
        let Some(parsed) = parse_package_version(label, scheme) else {
            continue;
        };
        let is_pre = parsed.is_prerelease();
        if spec.selector == TrackSelector::LatestFinal && is_pre {
            continue;
        }
        if spec.selector == TrackSelector::LatestPrerelease && !is_pre {
            continue;
        }
        candidates.push((label.clone(), parsed));
    }
    if candidates.is_empty() {
        return Ok(None);
    }

    let mut best_labels: Vec<String> = Vec::new();
    let mut best_parsed = candidates[0].1.clone();
    for (label, parsed) in candidates {
        match parsed.cmp_precedence(&best_parsed) {
            std::cmp::Ordering::Greater => {
                best_parsed = parsed;
                best_labels.clear();
                best_labels.push(label);
            },
            std::cmp::Ordering::Equal => {
                if !best_labels.contains(&label) {
                    best_labels.push(label);
                }
            },
            std::cmp::Ordering::Less => {},
        }
    }

    if best_labels.len() > 1 {
        best_labels.sort();
        return Err(DoxiteError::AmbiguousVersionTie {
            track: track_name.to_string(),
            candidates: best_labels,
        });
    }

    Ok(best_labels.into_iter().next())
}

fn parse_tracks_table(table: &toml::Table) -> DoxiteResult<TrackMap> {
    let mut result = IndexMap::with_capacity(table.len());
    for (name, value) in table {
        let Some(entry) = value.as_table() else {
            return Err(DoxiteError::TrackConfigurationInvalidity {
                target: name.clone(),
                reason: "track entry must be a TOML table".to_string(),
            });
        };
        for key in entry.keys() {
            if !matches!(key.as_str(), "tag-namespace" | "selector" | "alias")
            {
                return Err(DoxiteError::TrackConfigurationInvalidity {
                    target: name.clone(),
                    reason: format!("unknown track key '{key}'"),
                });
            }
        }
        let namespace = required_track_str(entry, name, "tag-namespace")?;
        let selector_str = required_track_str(entry, name, "selector")?;
        let alias = required_track_str(entry, name, "alias")?;
        let selector = TrackSelector::parse(name, selector_str)?;
        result.insert(
            name.clone(),
            TrackSpec {
                tag_namespace: namespace.to_string(),
                selector,
                alias: alias.to_string(),
            },
        );
    }
    Ok(result)
}

fn required_track_str<'a>(
    table: &'a toml::Table,
    track: &str,
    key: &str,
) -> DoxiteResult<&'a str> {
    let Some(value) = table.get(key) else {
        return Err(DoxiteError::TrackConfigurationInvalidity {
            target: track.to_string(),
            reason: format!("missing '{key}'"),
        });
    };
    value
        .as_str()
        .ok_or_else(|| DoxiteError::TrackConfigurationInvalidity {
            target: track.to_string(),
            reason: format!("'{key}' must be a string"),
        })
}

fn namespaces_collide(
    namespace_a: &str,
    selector_a: TrackSelector,
    namespace_b: &str,
    selector_b: TrackSelector,
    scheme: VersionScheme,
) -> bool {
    if selector_a != TrackSelector::ExactTag
        && selector_b != TrackSelector::ExactTag
    {
        return false;
    }
    if namespace_a == "*" || namespace_b == "*" {
        return true;
    }
    if namespace_a == namespace_b && selector_a == selector_b {
        return true;
    }
    if matches!(
        (selector_a, selector_b),
        (TrackSelector::LatestFinal, TrackSelector::LatestPrerelease)
            | (TrackSelector::LatestPrerelease, TrackSelector::LatestFinal)
    ) {
        return false;
    }
    const PROBES: &[&str] = &[
        "v1.0",
        "v1.0.0",
        "v1.0a1",
        "v1.0.0-alpha.1",
        "v2.0rc1",
        "v2.0.0-rc.1",
        "v10.0",
        "v10.0.0",
        "1.0",
        "1.0.0",
        "1.0a1",
        "2.0",
        "docs-1",
        "docs-2",
        "docs-3",
        "docs-1.9",
        "docs-3.1",
        "release-1.0",
        "stable",
        "development",
        "nightly",
        "latest",
    ];
    for probe in PROBES {
        if matches_namespace(probe, namespace_a, scheme)
            && matches_namespace(probe, namespace_b, scheme)
            && selector_claims(probe, selector_a, scheme)
            && selector_claims(probe, selector_b, scheme)
        {
            return true;
        }
    }
    false
}

fn selector_claims(
    tag: &str,
    selector: TrackSelector,
    scheme: VersionScheme,
) -> bool {
    if selector == TrackSelector::ExactTag {
        return true;
    }
    match parse_package_version(tag, scheme) {
        None => selector == TrackSelector::LatestFinal,
        Some(parsed) => match selector {
            TrackSelector::LatestFinal => !parsed.is_prerelease(),
            TrackSelector::LatestPrerelease => parsed.is_prerelease(),
            TrackSelector::ExactTag => true,
        },
    }
}
