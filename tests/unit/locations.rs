//! Unit tests for `doxite::locations` discovery and fail-closed policies.

use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

use doxite::{
    ConfigSource, DiscoveryOverrides, DoxiteError, TemplateLayers,
    canonical_config_write_path, discover_configuration,
    discover_project_anchor, discover_template_layers, probe_template_file,
};
use tempfile::TempDir;

fn run_git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_PREFIX")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .expect("git must execute");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn empty_overrides(temp: &TempDir) -> DiscoveryOverrides {
    DiscoveryOverrides {
        user_configuration_root: Some(temp.path().join("user-config/doxite")),
        user_data_root: Some(temp.path().join("user-data/doxite")),
    }
}

#[test]
fn discovers_git_root_from_nested_subdirectory() {
    let temp = TempDir::new().expect("tempdir");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).expect("create repo");
    run_git(&repo, &["init"]);
    let nested = repo.join("a/b/c");
    fs::create_dir_all(&nested).expect("create nested");

    let discovered =
        discover_project_anchor(None, Some(&nested)).expect("discover");
    assert_eq!(discovered, fs::canonicalize(&repo).expect("canonical"));
}

#[test]
fn falls_back_to_cwd_only_on_confirmed_git_absence() {
    let temp = TempDir::new().expect("tempdir");
    let non_repo = temp.path().join("plain");
    fs::create_dir_all(&non_repo).expect("create plain");

    let discovered =
        discover_project_anchor(None, Some(&non_repo)).expect("fallback");
    assert_eq!(discovered, fs::canonicalize(&non_repo).expect("canonical"));
}

#[test]
fn refuses_bare_repository_discovery_error() {
    let temp = TempDir::new().expect("tempdir");
    let bare = temp.path().join("bare.git");
    fs::create_dir_all(&bare).expect("create bare");
    run_git(&bare, &["init", "--bare"]);

    let err = discover_project_anchor(None, Some(&bare))
        .expect_err("bare repo must fail closed");
    assert!(matches!(err, DoxiteError::DiscoveryFailure { .. }));
}

#[test]
fn canonical_config_write_path_uses_approots_location() {
    let temp = TempDir::new().expect("tempdir");
    let path = canonical_config_write_path(temp.path()).expect("write path");
    assert_eq!(
        path,
        temp.path()
            .join(".auxiliary/configuration/doxite/general.toml")
    );
}

#[test]
fn config_precedence_defaults_when_all_tiers_absent() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    fs::create_dir_all(&project).expect("create project");
    let overrides = empty_overrides(&temp);

    let source =
        discover_configuration(&project, None, &overrides).expect("defaults");
    assert_eq!(source, ConfigSource::Defaults);
    assert!(source.ignored_legacy_warning().is_none());
}

#[test]
fn config_precedence_reads_legacy_website_toml_when_canonical_absent() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let legacy = project.join(".auxiliary/configuration/website.toml");
    fs::create_dir_all(legacy.parent().expect("parent")).expect("mkdir");
    fs::write(&legacy, "[tracks]\n").expect("write legacy");
    let overrides = empty_overrides(&temp);

    let source =
        discover_configuration(&project, None, &overrides).expect("legacy");
    assert_eq!(source, ConfigSource::ProjectLegacy(legacy));
}

#[test]
fn canonical_general_toml_wins_over_legacy_and_warns_with_both_paths() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let canonical =
        project.join(".auxiliary/configuration/doxite/general.toml");
    let legacy = project.join(".auxiliary/configuration/website.toml");
    fs::create_dir_all(canonical.parent().expect("parent")).expect("mkdir");
    fs::write(&canonical, "[tracks]\n").expect("write canonical");
    fs::write(&legacy, "[tracks]\n").expect("write legacy");
    let overrides = empty_overrides(&temp);

    let source =
        discover_configuration(&project, None, &overrides).expect("canonical");
    assert_eq!(
        source,
        ConfigSource::ProjectCanonical {
            path: canonical.clone(),
            ignored_legacy: Some(legacy.clone()),
        }
    );
    let warning = source
        .ignored_legacy_warning()
        .expect("warning must be present");
    assert!(
        warning.contains(&canonical.display().to_string()),
        "warning must name canonical path: {warning}"
    );
    assert!(
        warning.contains(&legacy.display().to_string()),
        "warning must name legacy path: {warning}"
    );
}

#[test]
fn canonical_general_toml_wins_even_if_ignored_legacy_is_broken_symlink() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let canonical =
        project.join(".auxiliary/configuration/doxite/general.toml");
    let legacy = project.join(".auxiliary/configuration/website.toml");
    fs::create_dir_all(canonical.parent().expect("parent")).expect("mkdir");
    fs::write(&canonical, "[tracks]\n").expect("write canonical");
    symlink(project.join("does-not-exist.toml"), &legacy)
        .expect("create dangling legacy symlink");
    let overrides = empty_overrides(&temp);

    let source =
        discover_configuration(&project, None, &overrides).expect("canonical");
    assert_eq!(
        source,
        ConfigSource::ProjectCanonical {
            path: canonical,
            ignored_legacy: Some(legacy),
        }
    );
}

#[test]
fn broken_canonical_general_toml_fails_closed_without_legacy_fallback() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let canonical =
        project.join(".auxiliary/configuration/doxite/general.toml");
    let legacy = project.join(".auxiliary/configuration/website.toml");
    fs::create_dir_all(canonical.parent().expect("parent")).expect("mkdir");
    symlink(project.join("missing.toml"), &canonical)
        .expect("create dangling canonical symlink");
    fs::write(&legacy, "[tracks]\n").expect("write valid legacy");
    let overrides = empty_overrides(&temp);

    let err = discover_configuration(&project, None, &overrides)
        .expect_err("dangling canonical must fail closed");
    assert!(matches!(
        err,
        DoxiteError::TrackConfigurationInvalidity { .. }
    ));
}

#[test]
fn broken_doxite_parent_symlink_fails_closed_without_legacy_fallback() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let config_dir = project.join(".auxiliary/configuration");
    fs::create_dir_all(&config_dir).expect("mkdir");
    symlink(project.join("missing-dir"), config_dir.join("doxite"))
        .expect("dangling doxite dir symlink");
    fs::write(config_dir.join("website.toml"), "[tracks]\n")
        .expect("write valid legacy");
    let overrides = empty_overrides(&temp);

    let err = discover_configuration(&project, None, &overrides)
        .expect_err("dangling doxite dir must fail closed");
    assert!(matches!(
        err,
        DoxiteError::TrackConfigurationInvalidity { .. }
    ));
}

#[test]
fn broken_legacy_website_toml_fails_closed_without_user_fallback() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let legacy = project.join(".auxiliary/configuration/website.toml");
    fs::create_dir_all(legacy.parent().expect("parent")).expect("mkdir");
    symlink(project.join("missing.toml"), &legacy)
        .expect("dangling legacy symlink");

    let overrides = empty_overrides(&temp);
    let user_cfg = overrides
        .user_configuration_root
        .as_ref()
        .expect("user root")
        .join("general.toml");
    fs::create_dir_all(user_cfg.parent().expect("parent")).expect("mkdir");
    fs::write(&user_cfg, "[tracks]\n").expect("write user config");

    let err = discover_configuration(&project, None, &overrides)
        .expect_err("dangling legacy must fail closed");
    assert!(matches!(
        err,
        DoxiteError::TrackConfigurationInvalidity { .. }
    ));
}

#[test]
fn explicit_configuration_short_circuits_broken_project_configs() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let canonical =
        project.join(".auxiliary/configuration/doxite/general.toml");
    fs::create_dir_all(canonical.parent().expect("parent")).expect("mkdir");
    symlink(project.join("missing.toml"), &canonical)
        .expect("dangling canonical");

    let explicit = temp.path().join("explicit.toml");
    fs::write(&explicit, "[tracks]\n").expect("write explicit");
    let overrides = empty_overrides(&temp);

    let source = discover_configuration(&project, Some(&explicit), &overrides)
        .expect("explicit wins");
    assert_eq!(source, ConfigSource::Explicit(explicit));
}

#[test]
fn user_platform_config_loads_when_project_configs_absent_and_fails_on_broken()
{
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    fs::create_dir_all(&project).expect("mkdir");
    let overrides = empty_overrides(&temp);
    let user_cfg = overrides
        .user_configuration_root
        .as_ref()
        .expect("user root")
        .join("general.toml");
    fs::create_dir_all(user_cfg.parent().expect("parent")).expect("mkdir");
    fs::write(&user_cfg, "[tracks]\n").expect("write user config");

    let source =
        discover_configuration(&project, None, &overrides).expect("user");
    assert!(matches!(
        source,
        ConfigSource::UserPlatform { path, .. } if path == user_cfg
    ));

    fs::remove_file(&user_cfg).expect("remove");
    symlink(temp.path().join("nowhere.toml"), &user_cfg)
        .expect("dangling user config");
    let err = discover_configuration(&project, None, &overrides)
        .expect_err("dangling user config must fail closed");
    assert!(matches!(
        err,
        DoxiteError::TrackConfigurationInvalidity { .. }
    ));
}

#[test]
fn template_layers_order_project_then_user_and_fail_on_dangling_entries() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let proj_tpl = project.join(".auxiliary/data/doxite/templates");
    fs::create_dir_all(&proj_tpl).expect("mkdir");
    let overrides = empty_overrides(&temp);
    let user_tpl = overrides
        .user_data_root
        .as_ref()
        .expect("user data")
        .join("templates");
    fs::create_dir_all(&user_tpl).expect("mkdir");

    let layers =
        discover_template_layers(&project, None, &overrides).expect("layered");
    assert_eq!(
        layers,
        TemplateLayers::Layered(vec![proj_tpl.clone(), user_tpl.clone()])
    );

    let broken_file = proj_tpl.join("website.html.jinja");
    symlink(temp.path().join("missing.jinja"), &broken_file)
        .expect("dangling template symlink");
    let err = probe_template_file(&proj_tpl, "website.html.jinja")
        .expect_err("dangling template file must fail closed");
    assert!(matches!(err, DoxiteError::TemplateDiscovery { .. }));

    fs::remove_dir_all(&proj_tpl).expect("rm dir");
    symlink(temp.path().join("missing-dir"), &proj_tpl)
        .expect("dangling layer dir");
    let err = discover_template_layers(&project, None, &overrides)
        .expect_err("dangling layer dir must fail closed");
    assert!(matches!(err, DoxiteError::TemplateDiscovery { .. }));
}
