//! Static releases page generator for documentation and coverage reports.
//!
//! Unaffiliated with any commercial product of the same name.

pub mod error;
pub mod locations;

pub use error::{DoxiteError, DoxiteResult};
pub use locations::{
    APPLICATION_NAME, CANONICAL_CONFIG_FILENAME, ConfigSource,
    DiscoveryOverrides, LEGACY_CONFIG_FILENAME, ProjectLocations,
    TEMPLATES_DIR_NAME, TemplateLayers, canonical_config_write_path,
    discover_configuration, discover_project_anchor, discover_template_layers,
    probe_template_file,
};
