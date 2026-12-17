//! Shared cross-platform helpers for integration tests.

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

/// Formats a local filesystem path as an RFC 8089 `file://` URL valid on both
/// POSIX (`/tmp/...` -> `file:///tmp/...`) and Windows (`C:\...` ->
/// `file:///C:/...`).
#[cfg(feature = "live-lfs")]
pub fn local_file_url(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

/// Formats a local repository path with forward slashes for Git remote/config
/// entries so Windows Git and Git LFS consume it without backslash ambiguity.
pub fn git_local_path_arg(path: &Path) -> String {
    #[cfg(windows)]
    {
        path.to_string_lossy().replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        path.to_str().expect("utf8").to_string()
    }
}

/// Joins path segments individually so `Path::display()` uses native platform
/// separators on Windows and Unix alike.
pub fn join_segments(root: &Path, segments: &[&str]) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in segments {
        path.push(segment);
    }
    path
}

/// Applies cross-platform user-directory and Git-env isolation to `cmd`.
pub fn isolate_platform_env(cmd: &mut Command, root: &Path) {
    cmd.env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("XDG_DATA_HOME", root.join("xdg-data"))
        .env("APPDATA", root.join("appdata"))
        .env("LOCALAPPDATA", root.join("localappdata"))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_PREFIX")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_CONFIG");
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
    let bare_arg = git_local_path_arg(&bare);
    git_ok(&work, &["remote", "add", "origin", &bare_arg]);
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

/// Runs the compiled `doxite` binary with isolated platform env variables.
pub fn run_doxite_cli(cwd: &Path, temp: &TempDir, args: &[&str]) -> Output {
    let bin = env!("CARGO_BIN_EXE_doxite");
    let mut cmd = Command::new(bin);
    cmd.args(args).current_dir(cwd);
    isolate_platform_env(&mut cmd, &temp.path().join("cli-env"));
    cmd.output().expect("execute doxite binary")
}

/// Creates a directory symlink (falling back to an unprivileged NTFS junction
/// on Windows when `target` exists and `ERROR_PRIVILEGE_NOT_HELD` occurs).
///
/// Returns `false` only on unprivileged Windows when a dangling directory
/// symlink cannot be created.
pub fn create_dir_link(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("create dir symlink");
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => true,
            Err(err) if err.raw_os_error() == Some(1314) => {
                if target.is_dir() {
                    junction::create(target, link)
                        .expect("create NTFS directory junction");
                    true
                } else {
                    false
                }
            },
            Err(err) => panic!("create dir symlink failed: {err}"),
        }
    }
}

/// Creates a file symlink; returns `false` on unprivileged Windows if
/// `ERROR_PRIVILEGE_NOT_HELD` (1314) prevents creating a file symlink.
pub fn create_file_symlink(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("create file symlink");
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(err) if err.raw_os_error() == Some(1314) => false,
            Err(err) => panic!("create file symlink failed: {err}"),
        }
    }
}

/// Removes a directory symlink or Windows NTFS junction without touching its
/// target contents.
pub fn remove_dir_link(link: &Path) {
    #[cfg(unix)]
    fs::remove_file(link).expect("remove dir symlink");
    #[cfg(windows)]
    fs::remove_dir(link).expect("remove dir symlink or junction");
}

/// Locates the real `git` executable on the current `PATH` without shelling
/// out to `which`.
pub fn find_real_git() -> PathBuf {
    let exe_name = if cfg!(windows) { "git.exe" } else { "git" };
    let path_var = std::env::var_os("PATH").expect("PATH must be set");
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("could not locate '{exe_name}' on PATH");
}

/// Prepends `dir` to the current `PATH` using the platform path-list separator.
pub fn prepend_to_path(dir: &Path) -> std::ffi::OsString {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).expect("join PATH")
}

/// Installs a portable `git` wrapper executable in `wrapper_dir` that
/// intercepts invocations where argv[1] == `trigger_subcommand`, executes
/// `mutation_actions`, writes `marker`, and delegates transparently to
/// `real_git`.
///
/// On Unix, writes a `0755` POSIX shell wrapper; on Windows, compiles a tiny
/// dependency-free Rust executable (`git.exe`) via `rustc` so native Win32
/// `Command::new("git")` resolves it directly.
pub fn install_git_wrapper(
    wrapper_dir: &Path,
    real_git: &Path,
    trigger_subcommand: &str,
    work_repo: &Path,
    git_config_args: &[String],
    extra_gitconfig_write: Option<(&Path, &str)>,
    marker: &Path,
) {
    fs::create_dir_all(wrapper_dir).expect("mkdir wrapper_dir");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let real_git_s = real_git.to_str().expect("utf8");
        let work_s = work_repo.to_str().expect("utf8");
        let marker_s = marker.to_str().expect("utf8");
        let mut quoted_args = String::new();
        for arg in git_config_args {
            quoted_args.push_str(" '");
            quoted_args.push_str(&arg.replace('\'', "'\\''"));
            quoted_args.push('\'');
        }
        let extra_line = if let Some((path, content)) = extra_gitconfig_write {
            format!(
                "printf '%s' '{}' > '{}' || exit 1\n",
                content.replace('\'', "'\\''"),
                path.to_str().expect("utf8").replace('\'', "'\\''"),
            )
        } else {
            String::new()
        };
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"{trigger_subcommand}\" ]; then\n\
               env -u GIT_DIR -u GIT_CONFIG_GLOBAL -u GIT_CONFIG_SYSTEM \
                   -u GIT_CONFIG_NOSYSTEM \"{real_git_s}\" -C \"{work_s}\"\
                   {quoted_args} || exit 1\n\
               {extra_line}\
               echo triggered > \"{marker_s}\"\n\
             fi\n\
             exec \"{real_git_s}\" \"$@\"\n"
        );
        let wrapper = wrapper_dir.join("git");
        fs::write(&wrapper, script).expect("write git wrapper");
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
            .expect("chmod git wrapper");
    }

    #[cfg(windows)]
    {
        let src_path = wrapper_dir.join("git_wrapper.rs");
        let exe_path = wrapper_dir.join("git.exe");
        let real_git_lit = format!("{:?}", real_git.to_string_lossy());
        let trigger_lit = format!("{:?}", trigger_subcommand);
        let work_lit = format!("{:?}", work_repo.to_string_lossy());
        let marker_lit = format!("{:?}", marker.to_string_lossy());
        let args_lit: Vec<String> =
            git_config_args.iter().map(|a| format!("{a:?}")).collect();
        let args_array = args_lit.join(", ");
        let extra_stmt = if let Some((path, content)) = extra_gitconfig_write {
            format!(
                "std::fs::write({:?}, {:?}).expect(\"write extra gitconfig\");",
                path.to_string_lossy(),
                content,
            )
        } else {
            String::new()
        };
        let rust_src = format!(
            r#"use std::process::{{Command, ExitCode}};
fn main() -> ExitCode {{
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some({trigger_lit}) {{
        let mut mut_cmd = Command::new({real_git_lit});
        mut_cmd.arg("-C").arg({work_lit}).args(&[{args_array}]);
        for k in ["GIT_DIR", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "GIT_CONFIG_NOSYSTEM"] {{
            mut_cmd.env_remove(k);
        }}
        let st = mut_cmd.status().expect("run mutation git");
        if !st.success() {{
            return ExitCode::from(1);
        }}
        {extra_stmt}
        std::fs::write({marker_lit}, "triggered\n").expect("write marker");
    }}
    let status = Command::new({real_git_lit})
        .args(&args)
        .status()
        .expect("exec real git");
    ExitCode::from(status.code().unwrap_or(1) as u8)
}}
"#
        );
        fs::write(&src_path, rust_src).expect("write wrapper rs");
        let compile = Command::new("rustc")
            .args([
                "--edition=2024",
                "-O",
                "-o",
                exe_path.to_str().expect("utf8"),
                src_path.to_str().expect("utf8"),
            ])
            .output()
            .expect("invoke rustc for git wrapper");
        assert!(
            compile.status.success(),
            "failed compiling Windows git wrapper: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let _ = fs::remove_file(&src_path);
    }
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
