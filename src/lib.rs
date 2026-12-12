//! Static releases page generator for documentation and coverage reports.
//!
//! Unaffiliated with any commercial product of the same name.

pub mod archive;
pub mod error;
pub mod git;
pub mod glob;
pub mod inventory;
pub mod locations;
pub mod plan;
pub mod species;
pub mod templates;
pub mod tracks;
pub mod version;

pub use archive::{
    ArchiveFormat, inspect_archive_bytes, pack_deterministic_archive,
    read_archive_member, read_archive_member_from_bytes, safe_extract_archive,
    safe_extract_archive_bytes, sha256_bytes, sha256_file, snapshot_archive,
};
pub use error::{DoxiteError, DoxiteResult};
pub use git::{
    BOUND_REMOTE_NAME, FetchedPublication, GitOutput, LfsPointer,
    PUBLICATION_ARCHIVE_REPO_PATH, PublicationLfsPolicy,
    PushPorcelainClassification, RemoteBaseline, TransportContext,
    classify_porcelain_push_failure, ensure_bound_url_not_rewritten,
    fetch_publication_baseline, generate_nonce,
    inspect_publication_lfs_policy, parse_lfs_pointer,
    prepare_and_push_publication_commit,
    prepare_and_push_publication_commit_in_context,
    query_remote_publication_sha, query_remote_publication_sha_in_transport,
    remote_has_publication, resolve_push_failure,
    resolve_push_failure_in_transport, resolve_release_tag,
    resolve_source_identity, run_git, validate_single_origin_destination,
};
pub use glob::fnmatchcase;
pub use inventory::{
    MUTABLE_TOP_LEVEL, VOLATILE_VERSION_FILES, extract_element_ids,
    reject_alias_collisions, reject_symlinks_in_tree,
    validate_legacy_inventory, validate_publication_tree,
    verify_retained_history,
};
pub use locations::{
    APPLICATION_NAME, CANONICAL_CONFIG_FILENAME, ConfigSource,
    DiscoveryOverrides, LEGACY_CONFIG_FILENAME, ProjectLocations,
    TEMPLATES_DIR_NAME, TemplateLayers, canonical_config_write_path,
    discover_configuration, discover_project_anchor, discover_template_layers,
    probe_template_file,
};
pub use plan::{
    BoundConfigSelection, FsLocalCommitter, LocalCommitter, ProvenanceRecord,
    PublicationPlan, SurveyReport, SurveyRequest, UpdateOutcome,
    UpdateRequest, VersionsManifest, apply_update, apply_update_with,
    plan_update, survey, update,
};
pub use species::{
    CoverageReportFormat, SpeciesMap, SpeciesRole, SpeciesSpec,
    default_species, extract_cobertura_coverage, extract_lcov_coverage,
    extract_species_coverage, parse_species_table, validate_species_id,
    validate_species_relative_path,
};
pub use templates::{
    COVERAGE_TEMPLATE_NAME, SpeciesLink, TemplateEngine,
    WEBSITE_TEMPLATE_NAME, WebsiteRenderContext, coverage_badge_color,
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
