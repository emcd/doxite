//! Project path layout and `approots`-backed discovery.

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use approots::{
    DirectoryClass, LayeredRoots, LocalStructure, Provenance, ResolutionError,
    ResolvedRoot, VcsDiscoverer, VcsDiscovererGit, local_root, platform_root,
};

use crate::error::{DoxiteError, DoxiteResult};

/// Application token registered with `approots`.
pub const APPLICATION_NAME: &str = "doxite";

/// Canonical configuration filename under the `approots` configuration root.
pub const CANONICAL_CONFIG_FILENAME: &str = "general.toml";

/// Legacy configuration filename under `.auxiliary/configuration/`.
pub const LEGACY_CONFIG_FILENAME: &str = "website.toml";

/// Subdirectory segment for template overrides under the data root.
pub const TEMPLATES_DIR_NAME: &str = "templates";

/// Optional platform-root overrides for deterministic testing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveryOverrides {
    /// Overrides the user platform configuration directory (`doxite` root).
    pub user_configuration_root: Option<PathBuf>,
    /// Overrides the user platform data directory (`doxite` root).
    pub user_data_root: Option<PathBuf>,
}

/// Canonical filesystem locations within a project checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectLocations {
    /// Canonical project anchor directory.
    pub project: PathBuf,
    /// Project `.auxiliary` directory.
    pub auxiliary: PathBuf,
    /// Project `.auxiliary/artifacts` directory.
    pub artifacts: PathBuf,
    /// Live (or staged) website output directory.
    pub website: PathBuf,
    /// Project `.auxiliary/publications` directory.
    pub publications: PathBuf,
    /// Authoritative local archive `.auxiliary/publications/website.tar.xz`.
    pub archive: PathBuf,
    /// Exclusive advisory lock `.auxiliary/publications/.doxite.lock`.
    pub lock_file: PathBuf,
}

impl ProjectLocations {
    /// Builds standard project locations rooted at `project`.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::DiscoveryFailure`] if `project` does not exist
    /// or is not a readable directory.
    pub fn from_project_root(project: &Path) -> DoxiteResult<Self> {
        let canonical = canonicalize_directory(project)?;
        let auxiliary = canonical.join(".auxiliary");
        let artifacts = auxiliary.join("artifacts");
        let website = artifacts.join("website");
        let publications = auxiliary.join("publications");
        let archive = publications.join("website.tar.xz");
        let lock_file = publications.join(".doxite.lock");
        Ok(Self {
            project: canonical,
            auxiliary,
            artifacts,
            website,
            publications,
            archive,
            lock_file,
        })
    }

    /// Resolves project locations from an optional anchor and start directory.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::DiscoveryFailure`] when explicit anchor
    /// validation or `approots` VCS discovery fails.
    pub fn discover(
        explicit_anchor: Option<&Path>,
        start: Option<&Path>,
    ) -> DoxiteResult<Self> {
        let anchor = discover_project_anchor(explicit_anchor, start)?;
        Self::from_project_root(&anchor)
    }

    /// Returns a copy targeting an alternate website directory (e.g. staging).
    #[must_use]
    pub fn with_website(&self, website: PathBuf) -> Self {
        Self {
            website,
            ..self.clone()
        }
    }

    /// Returns the path to `index.html` inside `website`.
    #[must_use]
    pub fn index(&self) -> PathBuf {
        self.website.join("index.html")
    }

    /// Returns the path to `versions.json` inside `website`.
    #[must_use]
    pub fn versions(&self) -> PathBuf {
        self.website.join("versions.json")
    }

    /// Returns the path to `provenance.json` inside `website`.
    #[must_use]
    pub fn provenance(&self) -> PathBuf {
        self.website.join("provenance.json")
    }

    /// Returns the path to top-level `coverage.svg` inside `website`.
    #[must_use]
    pub fn coverage_badge(&self) -> PathBuf {
        self.website.join("coverage.svg")
    }

    /// Returns the path to `.nojekyll` inside `website`.
    #[must_use]
    pub fn nojekyll(&self) -> PathBuf {
        self.website.join(".nojekyll")
    }
}

/// Resolved configuration source produced by precedence discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigSource {
    /// Caller supplied `--configuration <PATH>` explicitly.
    Explicit(PathBuf),
    /// Canonical `<project>/.auxiliary/configuration/doxite/general.toml`.
    ProjectCanonical {
        /// Resolved canonical configuration file path.
        path: PathBuf,
        /// Present legacy `website.toml` path that was ignored with warning.
        ignored_legacy: Option<PathBuf>,
    },
    /// Legacy read-only `<project>/.auxiliary/configuration/website.toml`.
    ProjectLegacy(PathBuf),
    /// User platform `<user-config>/doxite/general.toml`.
    UserPlatform {
        /// Resolved user configuration file path.
        path: PathBuf,
        /// Stable provenance label from `approots`.
        provenance: &'static str,
    },
    /// All higher tiers confirmed genuinely absent; baked-in defaults apply.
    Defaults,
}

impl ConfigSource {
    /// Returns the resolved configuration file path, if any.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Explicit(path)
            | Self::ProjectCanonical { path, .. }
            | Self::ProjectLegacy(path)
            | Self::UserPlatform { path, .. } => Some(path.as_path()),
            Self::Defaults => None,
        }
    }

    /// Formats the deprecation warning when legacy `website.toml` is ignored.
    #[must_use]
    pub fn ignored_legacy_warning(&self) -> Option<String> {
        match self {
            Self::ProjectCanonical {
                path,
                ignored_legacy: Some(legacy),
            } => Some(format!(
                "warning: using canonical configuration '{}' and ignoring \
                 legacy configuration '{}'; remove '{}' to silence this \
                 warning.",
                path.display(),
                legacy.display(),
                legacy.display()
            )),
            _ => None,
        }
    }
}

/// Resolved ordered template override directories before embedded fallback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateLayers {
    /// Explicit `--templates <DIR>` short-circuiting layered discovery.
    Explicit(PathBuf),
    /// Ordered candidate directories from project-local then user-platform.
    Layered(Vec<PathBuf>),
}

/// Discovers the canonical project anchor directory.
///
/// Uses `explicit_anchor` directly when provided; otherwise runs
/// `approots::VcsDiscovererGit::discover` with `scope = "local"` and falls
/// back to canonicalized `start` (or current working directory) **only** on
/// confirmed absence (`Ok(None)`). Any discovery error fails closed.
///
/// # Errors
///
/// Returns [`DoxiteError::DiscoveryFailure`] if the explicit anchor, start
/// directory, or Git checkout discovery fails.
pub fn discover_project_anchor(
    explicit_anchor: Option<&Path>,
    start: Option<&Path>,
) -> DoxiteResult<PathBuf> {
    if let Some(anchor) = explicit_anchor {
        return canonicalize_directory(anchor);
    }
    let start_dir = match start {
        Some(path) => canonicalize_directory(path)?,
        None => {
            let cwd = std::env::current_dir().map_err(|error| {
                DoxiteError::DiscoveryFailure {
                    target: "<cwd>".to_string(),
                    reason: format!("cannot read current directory: {error}"),
                }
            })?;
            canonicalize_directory(&cwd)?
        },
    };
    let mut args = BTreeMap::new();
    args.insert(
        VcsDiscovererGit::SCOPE_KEY.to_string(),
        VcsDiscovererGit::SCOPE_LOCAL.to_string(),
    );
    match VcsDiscovererGit.discover(&start_dir, &args) {
        Ok(Some(base)) => canonicalize_directory(&base.path),
        Ok(None) => Ok(start_dir),
        Err(error) => Err(DoxiteError::DiscoveryFailure {
            target: start_dir.display().to_string(),
            reason: format!("git checkout discovery failed: {error}"),
        }),
    }
}

/// Returns the canonical `approots`-managed configuration path for writes.
///
/// Legacy `.auxiliary/configuration/website.toml` is strictly read-only;
/// `<project>/.auxiliary/configuration/doxite/general.toml` is the sole
/// target for configuration writes.
///
/// # Errors
///
/// Returns [`DoxiteError::DiscoveryFailure`] if `project` is not a valid
/// absolute base for `approots::local_root`.
pub fn canonical_config_write_path(project: &Path) -> DoxiteResult<PathBuf> {
    let root = project_class_root(project, DirectoryClass::Configuration)?;
    root.join(&[CANONICAL_CONFIG_FILENAME])
        .map(|resolved| resolved.path)
        .map_err(|error| DoxiteError::DiscoveryFailure {
            target: project.display().to_string(),
            reason: format!("cannot compose canonical config path: {error}"),
        })
}

/// Discovers the active configuration file according to strict precedence.
///
/// Precedence order:
/// 1. Explicit `--configuration <PATH>` (short-circuits all discovery).
/// 2. Project canonical `.auxiliary/configuration/doxite/general.toml`
///    (if valid and legacy `.auxiliary/configuration/website.toml` also
///    exists, returns `ProjectCanonical` with `ignored_legacy = Some(...)`).
/// 3. Isolated read-only legacy `.auxiliary/configuration/website.toml`
///    (probed only when canonical `doxite/general.toml` is genuinely absent).
/// 4. User platform `<user-config>/doxite/general.toml`.
/// 5. Baked-in defaults (`ConfigSource::Defaults`).
///
/// Present broken, dangling, non-regular, or unreadable entries fail closed
/// at their tier and never fall through.
///
/// # Errors
///
/// Returns [`DoxiteError::TrackConfigurationInvalidity`] when a selected or
/// encountered configuration entry is missing (explicit), broken, dangling,
/// non-regular, or unreadable, or [`DoxiteError::DiscoveryFailure`] on root
/// composition errors.
pub fn discover_configuration(
    project: &Path,
    explicit: Option<&Path>,
    overrides: &DiscoveryOverrides,
) -> DoxiteResult<ConfigSource> {
    if let Some(path) = explicit {
        validate_explicit_config_file(path)?;
        return Ok(ConfigSource::Explicit(path.to_path_buf()));
    }

    let canonical_path = canonical_config_write_path(project)?;
    let canonical_probe = probe_project_relative_file(
        project,
        &[
            ".auxiliary",
            "configuration",
            APPLICATION_NAME,
            CANONICAL_CONFIG_FILENAME,
        ],
    )
    .map_err(|reason| DoxiteError::TrackConfigurationInvalidity {
        target: canonical_path.display().to_string(),
        reason,
    })?;

    if canonical_probe.is_some() {
        let ignored_legacy = detect_present_legacy_entry(project);
        return Ok(ConfigSource::ProjectCanonical {
            path: canonical_path,
            ignored_legacy,
        });
    }

    if let Some(legacy_path) = probe_legacy_website_toml(project)? {
        return Ok(ConfigSource::ProjectLegacy(legacy_path));
    }

    if let Some((user_root, provenance)) =
        resolve_user_class_root(DirectoryClass::Configuration, overrides)?
    {
        let candidate =
            user_root
                .join(&[CANONICAL_CONFIG_FILENAME])
                .map_err(|error| DoxiteError::DiscoveryFailure {
                    target: user_root.path.display().to_string(),
                    reason: format!(
                        "cannot compose user config path: {error}"
                    ),
                })?;
        let found =
            probe_rooted_file(&user_root.path, &[CANONICAL_CONFIG_FILENAME])
                .map_err(|reason| DoxiteError::TrackConfigurationInvalidity {
                target: candidate.path.display().to_string(),
                reason,
            })?;
        if found.is_some() {
            return Ok(ConfigSource::UserPlatform {
                path: candidate.path,
                provenance,
            });
        }
    }

    Ok(ConfigSource::Defaults)
}

/// Discovers ordered template override directories.
///
/// Precedence order:
/// 1. Explicit `--templates <DIR>` (must exist and be a readable directory).
/// 2. `approots::LayeredRoots` ordering project-local
///    `<project>/.auxiliary/data/doxite/templates` then user platform
///    `<user-data>/doxite/templates`.
///
/// Every candidate layer directory is inspected with `symlink_metadata` so
/// dangling symlinks or non-directory entries fail closed rather than
/// falling through.
///
/// # Errors
///
/// Returns [`DoxiteError::TemplateDiscovery`] if an explicit directory or
/// any candidate override layer is broken, dangling, non-directory,
/// unreadable, or ambiguous.
pub fn discover_template_layers(
    project: &Path,
    explicit: Option<&Path>,
    overrides: &DiscoveryOverrides,
) -> DoxiteResult<TemplateLayers> {
    if let Some(dir) = explicit {
        validate_explicit_template_dir(dir)?;
        return Ok(TemplateLayers::Explicit(dir.to_path_buf()));
    }

    let project_data = project_class_root(project, DirectoryClass::Data)?;
    let project_templates =
        project_data.join(&[TEMPLATES_DIR_NAME]).map_err(|error| {
            DoxiteError::TemplateDiscovery {
                path: project_data.path.clone(),
                reason: format!(
                    "cannot compose project template path: {error}"
                ),
            }
        })?;

    probe_project_relative_dir(
        project,
        &[".auxiliary", "data", APPLICATION_NAME, TEMPLATES_DIR_NAME],
    )
    .map_err(|reason| DoxiteError::TemplateDiscovery {
        path: project_templates.path.clone(),
        reason,
    })?;

    let mut raw_layers = vec![project_templates.path];
    if let Some((user_data, _)) =
        resolve_user_class_root(DirectoryClass::Data, overrides)?
    {
        let user_templates =
            user_data.join(&[TEMPLATES_DIR_NAME]).map_err(|error| {
                DoxiteError::TemplateDiscovery {
                    path: user_data.path.clone(),
                    reason: format!(
                        "cannot compose user template path: {error}"
                    ),
                }
            })?;
        probe_rooted_dir(&user_data.path, &[TEMPLATES_DIR_NAME]).map_err(
            |reason| DoxiteError::TemplateDiscovery {
                path: user_templates.path.clone(),
                reason,
            },
        )?;
        raw_layers.push(user_templates.path);
    }

    let layered = LayeredRoots::new(raw_layers).map_err(|error| {
        DoxiteError::TemplateDiscovery {
            path: project.to_path_buf(),
            reason: format!("invalid template layers: {error}"),
        }
    })?;
    let resolved = layered.resolve_roots().map_err(|error| {
        DoxiteError::TemplateDiscovery {
            path: project.to_path_buf(),
            reason: format!("cannot resolve template layers: {error}"),
        }
    })?;

    Ok(TemplateLayers::Layered(
        resolved.into_iter().map(|root| root.path).collect(),
    ))
}

/// Probes a single template file inside a layer directory using `lstat`.
///
/// Returns `Ok(Some(path))` when the file exists and resolves to a readable
/// regular file, `Ok(None)` only when the directory or file is genuinely
/// absent, and `Err(...)` when either is a dangling symlink, non-regular
/// entry, or unreadable.
///
/// # Errors
///
/// Returns [`DoxiteError::TemplateDiscovery`] on any broken, dangling,
/// non-regular, or unreadable entry.
pub fn probe_template_file(
    layer_dir: &Path,
    template_name: &str,
) -> DoxiteResult<Option<PathBuf>> {
    let candidate = layer_dir.join(template_name);
    probe_rooted_file(layer_dir, &[template_name]).map_err(|reason| {
        DoxiteError::TemplateDiscovery {
            path: candidate,
            reason,
        }
    })
}

/// Isolated backwards-compatibility read-only shim for legacy `website.toml`.
///
/// Probed solely when canonical `.auxiliary/configuration/doxite/general.toml`
/// is genuinely absent. Delete this function and its single call site once
/// legacy `website.toml` support is retired.
fn probe_legacy_website_toml(project: &Path) -> DoxiteResult<Option<PathBuf>> {
    let legacy = legacy_website_toml_path(project);
    probe_project_relative_file(
        project,
        &[".auxiliary", "configuration", LEGACY_CONFIG_FILENAME],
    )
    .map_err(|reason| DoxiteError::TrackConfigurationInvalidity {
        target: legacy.display().to_string(),
        reason,
    })
}

/// Checks whether a legacy `website.toml` directory entry exists at all.
///
/// Used only after valid canonical `doxite/general.toml` has already won so
/// that even a broken or dangling ignored legacy entry triggers the warning
/// without failing publication.
fn detect_present_legacy_entry(project: &Path) -> Option<PathBuf> {
    let legacy = legacy_website_toml_path(project);
    match fs::symlink_metadata(&legacy) {
        Ok(_) => Some(legacy),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(_) => Some(legacy),
    }
}

fn legacy_website_toml_path(project: &Path) -> PathBuf {
    project
        .join(".auxiliary")
        .join("configuration")
        .join(LEGACY_CONFIG_FILENAME)
}

fn project_class_root(
    project: &Path,
    class: DirectoryClass,
) -> DoxiteResult<ResolvedRoot> {
    let base = ResolvedRoot {
        path: project.to_path_buf(),
        provenance: Provenance::Discovery,
    };
    local_root(&base, class, APPLICATION_NAME, &LocalStructure::default())
        .map_err(|error| DoxiteError::DiscoveryFailure {
            target: project.display().to_string(),
            reason: format!("approots local_root failed: {error}"),
        })
}

fn resolve_user_class_root(
    class: DirectoryClass,
    overrides: &DiscoveryOverrides,
) -> DoxiteResult<Option<(ResolvedRoot, &'static str)>> {
    let overridden = match class {
        DirectoryClass::Configuration => {
            overrides.user_configuration_root.as_ref()
        },
        DirectoryClass::Data => overrides.user_data_root.as_ref(),
        _ => None,
    };
    if let Some(path) = overridden {
        let root = ResolvedRoot {
            path: path.clone(),
            provenance: Provenance::ExplicitDirectory,
        };
        return Ok(Some((
            root,
            provenance_label(Provenance::ExplicitDirectory),
        )));
    }
    match platform_root(APPLICATION_NAME, class) {
        Ok(root) => {
            let label = provenance_label(root.provenance);
            Ok(Some((root, label)))
        },
        Err(ResolutionError::Unavailable(_)) => Ok(None),
        Err(error) => Err(DoxiteError::DiscoveryFailure {
            target: APPLICATION_NAME.to_string(),
            reason: format!("approots platform_root failed: {error}"),
        }),
    }
}

/// Maps `approots::Provenance` defensively with a wildcard fallback.
#[allow(unreachable_patterns)]
fn provenance_label(provenance: Provenance) -> &'static str {
    // Defensive wildcard for pre-1.0 approots::Provenance stability.
    match provenance {
        Provenance::ExplicitDirectory => "explicit-directory",
        Provenance::ExplicitBase => "explicit-base",
        Provenance::Discovery => "discovery",
        Provenance::SysvarUserDirectory => "sysvar-user-directory",
        Provenance::DefaultUserDirectory => "default-user-directory",
        Provenance::AppvarDirectory => "appvar-directory",
        Provenance::AppvarBase => "appvar-base",
        _ => "other",
    }
}

fn canonicalize_directory(path: &Path) -> DoxiteResult<PathBuf> {
    let meta =
        fs::metadata(path).map_err(|error| DoxiteError::DiscoveryFailure {
            target: path.display().to_string(),
            reason: format!("directory unavailable: {error}"),
        })?;
    if !meta.is_dir() {
        return Err(DoxiteError::DiscoveryFailure {
            target: path.display().to_string(),
            reason: "path is not a directory".to_string(),
        });
    }
    let canonical = fs::canonicalize(path).map_err(|error| {
        DoxiteError::DiscoveryFailure {
            target: path.display().to_string(),
            reason: format!("cannot canonicalize directory: {error}"),
        }
    })?;
    Ok(crate::namespace::normalize_canonical_path(canonical))
}

fn validate_explicit_config_file(path: &Path) -> DoxiteResult<()> {
    let lstat = fs::symlink_metadata(path).map_err(|error| {
        DoxiteError::TrackConfigurationInvalidity {
            target: path.display().to_string(),
            reason: format!("unreadable configuration: {error}"),
        }
    })?;
    if lstat.file_type().is_symlink() {
        let target_meta = fs::metadata(path).map_err(|error| {
            DoxiteError::TrackConfigurationInvalidity {
                target: path.display().to_string(),
                reason: format!(
                    "broken or dangling configuration symlink: {error}"
                ),
            }
        })?;
        if !target_meta.is_file() {
            return Err(DoxiteError::TrackConfigurationInvalidity {
                target: path.display().to_string(),
                reason: "non-regular configuration".to_string(),
            });
        }
    } else if !lstat.is_file() {
        return Err(DoxiteError::TrackConfigurationInvalidity {
            target: path.display().to_string(),
            reason: "non-regular configuration".to_string(),
        });
    }
    fs::File::open(path).map_err(|error| {
        DoxiteError::TrackConfigurationInvalidity {
            target: path.display().to_string(),
            reason: format!("unreadable configuration: {error}"),
        }
    })?;
    Ok(())
}

fn validate_explicit_template_dir(dir: &Path) -> DoxiteResult<()> {
    let lstat = fs::symlink_metadata(dir).map_err(|error| {
        DoxiteError::TemplateDiscovery {
            path: dir.to_path_buf(),
            reason: format!("template directory unavailable: {error}"),
        }
    })?;
    if lstat.file_type().is_symlink() {
        let target = fs::metadata(dir).map_err(|error| {
            DoxiteError::TemplateDiscovery {
                path: dir.to_path_buf(),
                reason: format!("broken template directory symlink: {error}"),
            }
        })?;
        if !target.is_dir() {
            return Err(DoxiteError::TemplateDiscovery {
                path: dir.to_path_buf(),
                reason: "template path is not a directory".to_string(),
            });
        }
    } else if !lstat.is_dir() {
        return Err(DoxiteError::TemplateDiscovery {
            path: dir.to_path_buf(),
            reason: "template path is not a directory".to_string(),
        });
    }
    fs::read_dir(dir).map_err(|error| DoxiteError::TemplateDiscovery {
        path: dir.to_path_buf(),
        reason: format!("template directory unreadable: {error}"),
    })?;
    Ok(())
}

fn probe_project_relative_file(
    root: &Path,
    segments: &[&str],
) -> Result<Option<PathBuf>, String> {
    let Some((file_segment, dir_segments)) = segments.split_last() else {
        return Err("empty path segments".to_string());
    };
    let mut current = root.to_path_buf();
    for segment in dir_segments {
        current.push(segment);
        if !probe_dir_entry(&current)? {
            return Ok(None);
        }
    }
    current.push(file_segment);
    probe_file_entry(&current)
}

fn probe_project_relative_dir(
    root: &Path,
    segments: &[&str],
) -> Result<Option<PathBuf>, String> {
    let mut current = root.to_path_buf();
    for segment in segments {
        current.push(segment);
        if !probe_dir_entry(&current)? {
            return Ok(None);
        }
    }
    Ok(Some(current))
}

fn probe_rooted_file(
    root: &Path,
    segments: &[&str],
) -> Result<Option<PathBuf>, String> {
    if !probe_dir_entry(root)? {
        return Ok(None);
    }
    probe_project_relative_file(root, segments)
}

fn probe_rooted_dir(
    root: &Path,
    segments: &[&str],
) -> Result<Option<PathBuf>, String> {
    if !probe_dir_entry(root)? {
        return Ok(None);
    }
    probe_project_relative_dir(root, segments)
}

/// Probes a directory entry via `symlink_metadata`.
///
/// Returns `Ok(true)` if the directory exists and is readable, `Ok(false)`
/// only on genuine `NotFound`, and `Err(...)` on dangling symlinks,
/// non-directories, or permission errors.
fn probe_dir_entry(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("unreadable directory component: {error}")),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                let target = fs::metadata(path).map_err(|error| {
                    format!(
                        "broken or dangling directory symlink '{}': {error}",
                        path.display()
                    )
                })?;
                if !target.is_dir() {
                    return Err(format!(
                        "directory symlink '{}' does not point to a directory",
                        path.display()
                    ));
                }
            } else if !meta.is_dir() {
                return Err(format!(
                    "expected directory at '{}', found non-directory",
                    path.display()
                ));
            }
            fs::read_dir(path).map_err(|error| {
                format!(
                    "directory '{}' is unreadable: {error}",
                    path.display()
                )
            })?;
            Ok(true)
        },
    }
}

/// Probes a regular file entry via `symlink_metadata`.
///
/// Returns `Ok(Some(path))` if present and readable regular file, `Ok(None)`
/// only on genuine `NotFound`, and `Err(...)` on dangling symlinks,
/// non-regular files, or unreadable files.
fn probe_file_entry(path: &Path) -> Result<Option<PathBuf>, String> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("unreadable file: {error}")),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                let target = fs::metadata(path).map_err(|error| {
                    format!("broken or dangling symlink: {error}")
                })?;
                if !target.is_file() {
                    return Err(
                        "non-regular file target behind symlink".to_string()
                    );
                }
            } else if !meta.is_file() {
                return Err("non-regular configuration or file".to_string());
            }
            fs::File::open(path)
                .map_err(|error| format!("unreadable file: {error}"))?;
            Ok(Some(path.to_path_buf()))
        },
    }
}
