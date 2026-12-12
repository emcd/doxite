//! Shared helpers for integration tests.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use doxite::{
    DiscoveryOverrides, DoxiteError, DoxiteResult, LocalCommitter,
    TrackSelector, TrackSpec, UpdateRequest, default_tracks, run_git,
};
use indexmap::IndexMap;
use tempfile::TempDir;

/// Executes `git` in `cwd` with sanitized environment and asserts exit 0.
pub fn git_ok(cwd: &Path, args: &[&str]) -> String {
    let out = run_git(cwd, args, &[], None).expect("spawn git");
    assert!(out.success, "git {:?} failed: {}", args, out.stderr);
    out.stdout_trimmed()
}

/// Initializes a local Git repository with a bare `origin` remote.
pub fn init_repo_with_origin(temp: &TempDir) -> (PathBuf, PathBuf) {
    let bare = temp.path().join("origin.git");
    let work = temp.path().join("work");
    fs::create_dir_all(&bare).expect("mkdir bare");
    fs::create_dir_all(&work).expect("mkdir work");
    git_ok(&bare, &["init", "--bare"]);
    git_ok(&work, &["init"]);
    git_ok(&work, &["config", "user.name", "Doxite Test"]);
    git_ok(&work, &["config", "user.email", "test@example.com"]);
    git_ok(&work, &["config", "commit.gpgsign", "false"]);
    git_ok(&work, &["config", "tag.gpgsign", "false"]);
    git_ok(
        &work,
        &["remote", "add", "origin", bare.to_str().expect("utf8")],
    );
    (work, bare)
}

/// Initializes a standalone local Git repository (no `origin` remote).
pub fn init_standalone_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("mkdir repo");
    git_ok(dir, &["init"]);
    git_ok(dir, &["config", "user.name", "Doxite Test"]);
    git_ok(dir, &["config", "user.email", "test@example.com"]);
    git_ok(dir, &["config", "commit.gpgsign", "false"]);
    git_ok(dir, &["config", "tag.gpgsign", "false"]);
}

/// Creates a base [`UpdateRequest`] anchored at `project` with isolated user
/// platform overrides inside `temp`.
pub fn base_request(
    project: &Path,
    temp: &TempDir,
    version: &str,
) -> UpdateRequest {
    UpdateRequest {
        version: version.to_string(),
        project_anchor: Some(project.to_path_buf()),
        use_extant: false,
        production: false,
        configuration: None,
        tracks_override: None,
        legacy_inventory: None,
        templates: None,
        discovery_overrides: DiscoveryOverrides {
            user_configuration_root: Some(
                temp.path().join("isolated-user-config/doxite"),
            ),
            user_data_root: Some(
                temp.path().join("isolated-user-data/doxite"),
            ),
        },
    }
}

/// Builds a `stable` + `development` + floating `v1` track map.
pub fn tracks_with_v1() -> IndexMap<String, TrackSpec> {
    let mut tracks = default_tracks();
    tracks.insert(
        "v1".to_string(),
        TrackSpec {
            tag_namespace: "v1.*".to_string(),
            selector: TrackSelector::LatestFinal,
            alias: "v1".to_string(),
        },
    );
    tracks
}

/// Runs the compiled `doxite` binary with isolated XDG env variables.
pub fn run_doxite_cli(cwd: &Path, temp: &TempDir, args: &[&str]) -> Output {
    let bin = env!("CARGO_BIN_EXE_doxite");
    Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .env("XDG_CONFIG_HOME", temp.path().join("cli-xdg-config"))
        .env("XDG_DATA_HOME", temp.path().join("cli-xdg-data"))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_PREFIX")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .expect("execute doxite binary")
}

/// Lists sorted relative paths beneath `dir`, optionally excluding a filename.
pub fn list_relative_paths(
    dir: &Path,
    exclude_name: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    collect_rel(dir, dir, exclude_name, &mut out);
    out.sort();
    out
}

fn collect_rel(
    root: &Path,
    current: &Path,
    exclude_name: Option<&str>,
    out: &mut Vec<String>,
) {
    for entry in fs::read_dir(current).expect("read_dir") {
        let path = entry.expect("entry").path();
        if let Some(ex) = exclude_name
            && path.file_name().and_then(|n| n.to_str()) == Some(ex)
        {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .expect("strip")
            .to_string_lossy()
            .replace('\\', "/");
        out.push(rel);
        if path.is_dir() {
            collect_rel(root, &path, exclude_name, out);
        }
    }
}

/// Fault-injecting [`LocalCommitter`] failing either Step 1 or Step 2.
pub struct FailingCommitter {
    /// Fail Step 1 (`commit_archive`) when true; fail Step 2 (`swap_website_tree`) when false.
    pub fail_archive_step: bool,
}

impl LocalCommitter for FailingCommitter {
    fn commit_archive(
        &self,
        staged_archive: &Path,
        live_archive: &Path,
    ) -> DoxiteResult<()> {
        if self.fail_archive_step {
            return Err(DoxiteError::Io {
                path: live_archive.to_path_buf(),
                source: std::io::Error::other(
                    "injected Step 1 archive failure",
                ),
            });
        }
        fs::rename(staged_archive, live_archive).map_err(|source| {
            DoxiteError::Io {
                path: live_archive.to_path_buf(),
                source,
            }
        })
    }

    fn swap_website_tree(
        &self,
        _staged_tree: &Path,
        live_tree: &Path,
        backup_tree: &Path,
    ) -> DoxiteResult<()> {
        if live_tree.exists() {
            fs::rename(live_tree, backup_tree).map_err(|source| {
                DoxiteError::Io {
                    path: live_tree.to_path_buf(),
                    source,
                }
            })?;
        }
        Err(DoxiteError::Io {
            path: live_tree.to_path_buf(),
            source: std::io::Error::other("injected Step 2 tree-swap failure"),
        })
    }
}
