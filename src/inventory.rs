//! Publication validation: alias collisions, retained history, symlinks,
//! and legacy-link HTML anchor inventories.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use html5gum::{DefaultEmitter, Token, Tokenizer};
use indexmap::IndexMap;

use crate::{
    archive::sha256_file,
    error::{DoxiteError, DoxiteResult},
    namespace::{
        is_symlink_or_reparse_link, join_validated_relative,
        validate_windows_safe_relative_path,
    },
    tracks::TrackMap,
};

/// Top-level website files regenerated on every publication.
pub const MUTABLE_TOP_LEVEL: &[&str] = &[
    "index.html",
    "versions.json",
    "provenance.json",
    "coverage.svg",
    ".nojekyll",
];

/// Per-version volatile build files allowed to change on idempotent republish.
pub const VOLATILE_VERSION_FILES: &[&str] =
    &["coverage.xml", "lcov.info", ".buildinfo"];

/// Rejects aliases colliding with retained releases and versions colliding
/// with different aliases.
///
/// Permits only deliberate identity where an alias equals its own selected
/// version.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] on any collision.
pub fn reject_alias_collisions(
    versions: &IndexMap<String, Vec<String>>,
    track_versions: &IndexMap<String, String>,
    current_version: &str,
) -> DoxiteResult<()> {
    let retained: BTreeSet<&str> = versions
        .keys()
        .map(String::as_str)
        .filter(|label| *label != current_version)
        .collect();

    for (alias, selected) in track_versions {
        if alias != selected && retained.contains(alias.as_str()) {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: alias.clone(),
                reason: "alias collides with retained release".to_string(),
            });
        }
    }

    if let Some(selected) = track_versions.get(current_version)
        && selected != current_version
    {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: current_version.to_string(),
            reason: "version collides with alias".to_string(),
        });
    }

    Ok(())
}

/// Verifies retained history in `website_dir` against the pre-build snapshot.
///
/// Every snapshotted file outside configured track aliases (other than the
/// currently published version) and top-level mutable outputs must exist with
/// an identical SHA-256 digest. Same-version republishes must reproduce all
/// retained files identically except [`VOLATILE_VERSION_FILES`].
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] when a retained file
/// is missing or drifted.
pub fn verify_retained_history(
    website_dir: &Path,
    snapshot: &BTreeMap<String, String>,
    version: &str,
    tracks: &TrackMap,
) -> DoxiteResult<()> {
    let aliases: BTreeSet<&str> =
        tracks.values().map(|track| track.alias.as_str()).collect();

    for (relative, expected_digest) in snapshot {
        let head = relative.split('/').next().unwrap_or(relative);
        if aliases.contains(head) && head != version {
            continue;
        }
        if !relative.contains('/')
            && MUTABLE_TOP_LEVEL.contains(&relative.as_str())
        {
            continue;
        }
        if head == version {
            let base = relative.rsplit('/').next().unwrap_or(relative);
            if VOLATILE_VERSION_FILES.contains(&base) {
                continue;
            }
        }
        let candidate = join_validated_relative(website_dir, relative)
            .map_err(|reason| DoxiteError::PublicationSourceInvalidity {
                target: relative.clone(),
                reason,
            })?;
        let meta = fs::symlink_metadata(&candidate).ok();
        if !meta.as_ref().is_some_and(|m| {
            !is_symlink_or_reparse_link(&candidate, m) && m.is_file()
        }) {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: relative.clone(),
                reason: "history lost".to_string(),
            });
        }
        let actual = sha256_file(&candidate)?;
        if actual != *expected_digest {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: relative.clone(),
                reason: "history drift".to_string(),
            });
        }
    }
    Ok(())
}

/// Recursively rejects any symlink anywhere under `root`.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] on the first symlink
/// encountered, or [`DoxiteError::Io`] on directory read failures.
pub fn reject_symlinks_in_tree(root: &Path) -> DoxiteResult<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|source| DoxiteError::Io {
            path: dir.clone(),
            source,
        })? {
            let entry = entry.map_err(|source| DoxiteError::Io {
                path: dir.clone(),
                source,
            })?;
            children.push(entry.path());
        }
        children.sort();
        for path in children {
            let meta = fs::symlink_metadata(&path).map_err(|source| {
                DoxiteError::Io {
                    path: path.clone(),
                    source,
                }
            })?;
            if is_symlink_or_reparse_link(&path, &meta) {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: path.display().to_string(),
                    reason: "symlink rejected".to_string(),
                });
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

/// Validates required files, alias directories, and symlink confinement.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] if the version
/// directory, `index.html`, `versions.json`, or any resolved alias directory
/// is missing, or if any symlink exists beneath `website_dir`.
pub fn validate_publication_tree(
    website_dir: &Path,
    version: &str,
    track_versions: &IndexMap<String, String>,
) -> DoxiteResult<()> {
    if !website_dir.join(version).is_dir() {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: version.to_string(),
            reason: "version tree absent".to_string(),
        });
    }
    for requisite in [
        website_dir.join("index.html"),
        website_dir.join("versions.json"),
    ] {
        if !requisite.is_file() {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: requisite.display().to_string(),
                reason: "requisite absent".to_string(),
            });
        }
    }
    for alias in track_versions.keys() {
        if !website_dir.join(alias).is_dir() {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: alias.clone(),
                reason: "alias tree absent".to_string(),
            });
        }
    }
    reject_symlinks_in_tree(website_dir)
}

/// Extracts all non-empty HTML element `id` attribute values using `html5gum`.
///
/// Automatically ignores HTML comments, `<script>`/`<style>` raw text, and
/// decodes HTML character references per WHATWG HTML5 tokenization rules.
#[must_use]
pub fn extract_element_ids(html: &str) -> BTreeSet<String> {
    let mut identifiers = BTreeSet::new();
    let mut emitter = DefaultEmitter::default();
    emitter.naively_switch_states(true);
    for token in Tokenizer::new_with_emitter(html, emitter).flatten() {
        if let Token::StartTag(tag) = token
            && let Some(raw_id) = tag.attributes.get(b"id".as_slice())
        {
            let value = String::from_utf8_lossy(raw_id);
            if !value.is_empty() {
                identifiers.insert(value.into_owned());
            }
        }
    }
    identifiers
}

/// Validates a TOML legacy-link inventory against a staged website directory.
///
/// Rejects missing, unreadable, unparseable, malformed, or empty inventories;
/// rejects absolute or traversal paths; verifies every entry file exists;
/// enforces SHA-256 digests on `frozen` entries (requiring a digest) and any
/// entry with `sha256`; rejects unknown semantics; and checks every listed
/// fragment against HTML5 element `id` attributes.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] on any inventory or
/// validation failure.
pub fn validate_legacy_inventory(
    website_dir: &Path,
    inventory_path: &Path,
) -> DoxiteResult<()> {
    let content = fs::read_to_string(inventory_path).map_err(|error| {
        DoxiteError::PublicationSourceInvalidity {
            target: inventory_path.display().to_string(),
            reason: format!("unreadable inventory: {error}"),
        }
    })?;
    let data: toml::Table = content.parse().map_err(|error| {
        DoxiteError::PublicationSourceInvalidity {
            target: inventory_path.display().to_string(),
            reason: format!("unparseable inventory: {error}"),
        }
    })?;
    let Some(entries_val) = data.get("entries") else {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: inventory_path.display().to_string(),
            reason: "empty inventory".to_string(),
        });
    };
    let Some(entries) = entries_val.as_array() else {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: inventory_path.display().to_string(),
            reason: "malformed inventory".to_string(),
        });
    };
    if entries.is_empty() {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: inventory_path.display().to_string(),
            reason: "empty inventory".to_string(),
        });
    }
    for entry in entries {
        validate_inventory_entry(website_dir, entry)?;
    }
    Ok(())
}

fn validate_inventory_entry(
    website_dir: &Path,
    raw_entry: &toml::Value,
) -> DoxiteResult<()> {
    let Some(table) = raw_entry.as_table() else {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: "entry".to_string(),
            reason: "malformed entry".to_string(),
        });
    };
    let relative = match table.get("path") {
        None => "",
        Some(value) => value.as_str().ok_or_else(|| {
            DoxiteError::PublicationSourceInvalidity {
                target: "entry".to_string(),
                reason: "malformed entry".to_string(),
            }
        })?,
    };
    let semantics = match table.get("semantics") {
        None => "frozen",
        Some(value) => value.as_str().ok_or_else(|| {
            DoxiteError::PublicationSourceInvalidity {
                target: "entry".to_string(),
                reason: "malformed entry".to_string(),
            }
        })?,
    };
    if semantics != "frozen" && semantics != "follow" {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: relative.to_string(),
            reason: "unknown semantics".to_string(),
        });
    }

    let target = validate_inventory_path(website_dir, relative)?;
    if !target.is_file() {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: relative.to_string(),
            reason: "entry absent".to_string(),
        });
    }

    let digest = match table.get("sha256") {
        None => "",
        Some(value) => value.as_str().ok_or_else(|| {
            DoxiteError::PublicationSourceInvalidity {
                target: relative.to_string(),
                reason: "malformed sha256".to_string(),
            }
        })?,
    };
    if !digest.is_empty() || semantics == "frozen" {
        if digest.is_empty() {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: relative.to_string(),
                reason: "frozen entry without digest".to_string(),
            });
        }
        let actual = sha256_file(&target)?;
        if actual != digest {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: relative.to_string(),
                reason: "content drift detected".to_string(),
            });
        }
    }

    if let Some(fragments_value) = table.get("fragments") {
        let Some(fragments) = fragments_value.as_array() else {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: relative.to_string(),
                reason: "malformed fragments".to_string(),
            });
        };
        let bytes = fs::read(&target).map_err(|source| DoxiteError::Io {
            path: target.clone(),
            source,
        })?;
        let html = String::from_utf8_lossy(&bytes);
        let ids = extract_element_ids(&html);
        for fragment_val in fragments {
            let Some(fragment) = fragment_val.as_str() else {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: relative.to_string(),
                    reason: "fragment absent".to_string(),
                });
            };
            if !ids.contains(fragment) {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: relative.to_string(),
                    reason: "fragment absent".to_string(),
                });
            }
        }
    }

    Ok(())
}

fn validate_inventory_path(root: &Path, entry: &str) -> DoxiteResult<PathBuf> {
    if entry.starts_with('/') || entry.starts_with('\\') {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: entry.to_string(),
            reason: "absolute path rejected".to_string(),
        });
    }
    let normalized = entry.replace('\\', "/");
    if entry.is_empty() || normalized.split('/').any(|part| part == "..") {
        return Err(DoxiteError::PublicationSourceInvalidity {
            target: entry.to_string(),
            reason: "traversal rejected".to_string(),
        });
    }
    validate_windows_safe_relative_path(&normalized).map_err(|reason| {
        DoxiteError::PublicationSourceInvalidity {
            target: entry.to_string(),
            reason,
        }
    })?;
    join_validated_relative(root, &normalized).map_err(|reason| {
        DoxiteError::PublicationSourceInvalidity {
            target: entry.to_string(),
            reason,
        }
    })
}
