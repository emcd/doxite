//! Static releases page generator for documentation and coverage reports.
//!
//! Unaffiliated with any commercial product of the same name.

pub mod error;
pub mod glob;
pub mod locations;
pub mod species;
pub mod tracks;
pub mod version;

pub use error::{DoxiteError, DoxiteResult};
pub use glob::fnmatchcase;
pub use locations::{
    APPLICATION_NAME, CANONICAL_CONFIG_FILENAME, ConfigSource,
    DiscoveryOverrides, LEGACY_CONFIG_FILENAME, ProjectLocations,
    TEMPLATES_DIR_NAME, TemplateLayers, canonical_config_write_path,
    discover_configuration, discover_project_anchor, discover_template_layers,
    probe_template_file,
};
pub use species::{
    CoverageReportFormat, SpeciesMap, SpeciesRole, SpeciesSpec,
    default_species, extract_cobertura_coverage, extract_lcov_coverage,
    extract_species_coverage, parse_species_table, validate_species_id,
    validate_species_relative_path,
};
pub use tracks::{
    SiteConfiguration, TrackMap, TrackSelector, TrackSpec, default_tracks,
    matches_namespace, reject_ambiguous_known_tags, select_latest,
    validate_alias, validate_track_configuration,
};
pub use version::{
    ParsedVersion, VersionScheme, is_package_version, parse_package_version,
    sort_versions_map, validate_version_label,
};
