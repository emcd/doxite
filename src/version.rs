//! Version scheme policy, strict validation, and deterministic ordering.

use std::{cmp::Ordering, str::FromStr};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::{
    error::{DoxiteError, DoxiteResult},
    namespace::validate_windows_safe_segment,
};

/// Explicit per-project version comparison scheme.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum VersionScheme {
    /// Python PEP 440 semantics (default for backwards compatibility).
    #[default]
    Pep440,
    /// Semantic Versioning 2.0.0 semantics (Rust crates and SemVer projects).
    SemVer,
}

impl VersionScheme {
    /// Parses a TOML `version-scheme` value strictly.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::TrackConfigurationInvalidity`] for any value
    /// other than `"pep440"` or `"semver"`.
    pub fn parse(value: &str) -> DoxiteResult<Self> {
        match value {
            "pep440" => Ok(Self::Pep440),
            "semver" => Ok(Self::SemVer),
            other => Err(DoxiteError::TrackConfigurationInvalidity {
                target: "version-scheme".to_string(),
                reason: format!(
                    "unknown version-scheme '{other}' \
                     (expected 'pep440' or 'semver')"
                ),
            }),
        }
    }

    /// Returns the canonical TOML string name for this scheme.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pep440 => "pep440",
            Self::SemVer => "semver",
        }
    }
}

/// A parsed package version under an explicit [`VersionScheme`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedVersion {
    /// PEP 440 parsed version.
    Pep440(pep440_rs::Version),
    /// SemVer 2.0.0 parsed version.
    SemVer(semver::Version),
}

impl ParsedVersion {
    /// Reports whether this version classifies as a prerelease.
    ///
    /// Under PEP 440, matches `packaging.version.Version.is_prerelease`
    /// (`pre` or `dev`, including `1.0.0.post1.dev0`, excluding `1.0.0-1`
    /// which is a post-release). Under SemVer 2.0.0, true iff the prerelease
    /// identifier list is non-empty.
    #[must_use]
    pub fn is_prerelease(&self) -> bool {
        match self {
            Self::Pep440(version) => version.any_prerelease(),
            Self::SemVer(version) => !version.pre.is_empty(),
        }
    }

    /// Compares precedence between two versions parsed under the same scheme.
    ///
    /// Under SemVer 2.0.0 (§10), build metadata (`+build`) is ignored for
    /// precedence so `1.0.0+a` and `1.0.0+b` compare [`Ordering::Equal`].
    /// Under PEP 440, local version segments order per PEP 440.
    #[must_use]
    pub fn cmp_precedence(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Pep440(left), Self::Pep440(right)) => left.cmp(right),
            (Self::SemVer(left), Self::SemVer(right)) => {
                left.cmp_precedence(right)
            },
            (Self::Pep440(_), Self::SemVer(_)) => Ordering::Less,
            (Self::SemVer(_), Self::Pep440(_)) => Ordering::Greater,
        }
    }
}

/// Parses `label` strictly under `scheme` after stripping one optional `v`.
///
/// Returns `None` when `label` contains surrounding whitespace or does not
/// conform to `scheme`. Never silently falls back to the other scheme.
#[must_use]
pub fn parse_package_version(
    label: &str,
    scheme: VersionScheme,
) -> Option<ParsedVersion> {
    if label.is_empty() || label.trim() != label {
        return None;
    }
    let stripped = label.strip_prefix('v').unwrap_or(label);
    if stripped.is_empty() || stripped.trim() != stripped {
        return None;
    }
    match scheme {
        VersionScheme::Pep440 => pep440_rs::Version::from_str(stripped)
            .ok()
            .map(ParsedVersion::Pep440),
        VersionScheme::SemVer => semver::Version::parse(stripped)
            .ok()
            .map(ParsedVersion::SemVer),
    }
}

/// Reports whether `label` parses as a package version under `scheme`.
#[must_use]
pub fn is_package_version(label: &str, scheme: VersionScheme) -> bool {
    parse_package_version(label, scheme).is_some()
}

/// Validates an incoming release version label before any destructive work.
///
/// Rejects empty labels, path separators, traversal segments, leading dots,
/// and any label that fails strict parsing under `scheme`.
///
/// # Errors
///
/// Returns [`DoxiteError::InvalidVersion`] if `version` is unsafe or invalid
/// under `scheme`.
pub fn validate_version_label(
    version: &str,
    scheme: VersionScheme,
) -> DoxiteResult<ParsedVersion> {
    if version.is_empty() {
        return Err(DoxiteError::InvalidVersion {
            version: version.to_string(),
            reason: "empty version".to_string(),
        });
    }
    if version.starts_with('/')
        || version.starts_with('\\')
        || version.contains('/')
        || version.contains('\\')
        || version == "."
        || version == ".."
        || version.starts_with('.')
        || version.contains('\0')
    {
        return Err(DoxiteError::InvalidVersion {
            version: version.to_string(),
            reason: "traversal rejected".to_string(),
        });
    }
    validate_windows_safe_segment(version).map_err(|reason| {
        DoxiteError::InvalidVersion {
            version: version.to_string(),
            reason,
        }
    })?;
    parse_package_version(version, scheme).ok_or_else(|| {
        DoxiteError::InvalidVersion {
            version: version.to_string(),
            reason: format!(
                "unparseable version under '{}' scheme",
                scheme.as_str()
            ),
        }
    })
}

/// Sorts version map entries for manifest display.
///
/// Scheme-valid package versions come first in descending active-scheme
/// precedence order, breaking equal-precedence ties deterministically by
/// descending raw label string. Retained non-scheme labels (such as legacy
/// `docs-1.9`) follow in ascending lexicographical order.
#[must_use]
pub fn sort_versions_map<V>(
    entries: IndexMap<String, V>,
    scheme: VersionScheme,
) -> IndexMap<String, V> {
    let mut package_entries: Vec<(String, ParsedVersion, V)> = Vec::new();
    let mut non_package_entries: Vec<(String, V)> = Vec::new();
    for (label, value) in entries {
        if let Some(parsed) = parse_package_version(&label, scheme) {
            package_entries.push((label, parsed, value));
        } else {
            non_package_entries.push((label, value));
        }
    }
    package_entries.sort_by(|left, right| {
        right
            .1
            .cmp_precedence(&left.1)
            .then_with(|| right.0.cmp(&left.0))
    });
    non_package_entries.sort_by(|left, right| left.0.cmp(&right.0));

    let mut sorted = IndexMap::with_capacity(
        package_entries.len() + non_package_entries.len(),
    );
    for (label, _, value) in package_entries {
        sorted.insert(label, value);
    }
    for (label, value) in non_package_entries {
        sorted.insert(label, value);
    }
    sorted
}
