//! Isolated, rewrite-free Git transport context bound to a single destination.
//!
//! Snapshots the project's effective non-routing Git configuration once at
//! bind time (stripping `remote.*`, `url.*.insteadOf`, `url.*.pushInsteadOf`,
//! `include.*`, and `includeIf.*`), initializes a private temporary bare
//! `GIT_DIR` with `objects/info/alternates` pointing to the project's object
//! store, and registers a single remote (`doxite-bound`) pointing at the
//! validated concrete URL. All baseline fetch, LFS transfer, CAS push, and
//! follow-up `ls-remote` observation run inside this frozen context so later
//! repository/global config edits cannot reinterpret or redirect the
//! destination.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use tempfile::TempDir;

use crate::{
    error::{DoxiteError, DoxiteResult},
    git::{
        GitOutput,
        remote::{
            OriginLfsConfig, resolve_origin_lfs_config,
            validate_single_origin_destination,
        },
        run_git,
    },
};

/// Name of the single concrete remote registered inside `transport.git`.
pub const BOUND_REMOTE_NAME: &str = "doxite-bound";

/// Environment variables stripped before invoking Git inside `TransportContext`.
const STRIPPED_TRANSPORT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// Frozen, rewrite-free Git transport context bound to one destination URL.
#[derive(Debug)]
pub struct TransportContext {
    bound_url: String,
    common_dir: PathBuf,
    git_dir: PathBuf,
    empty_config: PathBuf,
    global_config: PathBuf,
    _root: TempDir,
}

impl Drop for TransportContext {
    fn drop(&mut self) {
        let transport_lfs = self.git_dir.join("lfs");
        remove_lfs_cache_link(&transport_lfs);
    }
}

impl TransportContext {
    /// Validates `origin` and constructs a frozen transport context for it.
    ///
    /// Returns `Ok(None)` only when no `origin` remote is configured.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::PublicationSourceInvalidity`] when `origin` has
    /// an unsupported layout or active rewrite rule, or
    /// [`DoxiteError::GitCommandFailed`] / [`DoxiteError::Io`] if the isolated
    /// transport store cannot be initialized.
    pub fn bind_origin(project: &Path) -> DoxiteResult<Option<Self>> {
        let Some(bound_url) = validate_single_origin_destination(project)?
        else {
            return Ok(None);
        };
        let lfs_cfg = resolve_origin_lfs_config(project)?;
        Self::new_for_bound_url(project, bound_url, &lfs_cfg).map(Some)
    }

    /// Returns the validated concrete destination URL bound to this context.
    #[must_use]
    pub fn bound_url(&self) -> &str {
        &self.bound_url
    }

    /// Returns the path to the isolated temporary bare `GIT_DIR`.
    #[must_use]
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// Ensures the transport store shares the project's `.git/lfs` object cache
    /// before writing LFS objects during Apply.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::Io`] if the cache directory or symlink cannot be
    /// prepared.
    pub(crate) fn ensure_shared_lfs_cache(&self) -> DoxiteResult<()> {
        let project_lfs = self.common_dir.join("lfs");
        let transport_lfs = self.git_dir.join("lfs");
        if transport_lfs.symlink_metadata().is_ok() {
            return Ok(());
        }
        fs::create_dir_all(&project_lfs).map_err(|source| {
            DoxiteError::Io {
                path: project_lfs.clone(),
                source,
            }
        })?;
        link_lfs_cache_dir(&project_lfs, &transport_lfs).map_err(|source| {
            DoxiteError::Io {
                path: transport_lfs,
                source,
            }
        })
    }

    /// Executes `git` inside this isolated, rewrite-free transport context.
    ///
    /// Sets `GIT_DIR` to the private `transport.git`, `GIT_CONFIG_NOSYSTEM=1`,
    /// `GIT_CONFIG_SYSTEM` to an owned 0-byte empty config file, and
    /// `GIT_CONFIG_GLOBAL` to the frozen non-routing config snapshot, while
    /// stripping all ambient `GIT_CONFIG*` variables so neither `.git/config`,
    /// `~/.gitconfig`, `/etc/gitconfig`, nor `GIT_CONFIG` can reinterpret
    /// `doxite-bound`.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::GitCommandFailed`] if spawning or piping fails.
    pub fn run_git(
        &self,
        project: &Path,
        args: &[&str],
        extra_env: &[(&str, &str)],
        stdin_bytes: Option<&[u8]>,
    ) -> DoxiteResult<GitOutput> {
        let mut cmd = Command::new("git");
        cmd.current_dir(project).args(args);
        strip_transport_env(&mut cmd);
        cmd.env("GIT_DIR", &self.git_dir);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("GIT_CONFIG_SYSTEM", &self.empty_config);
        cmd.env("GIT_CONFIG_GLOBAL", &self.global_config);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        if stdin_bytes.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child =
            cmd.spawn().map_err(|err| DoxiteError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                status: None,
                stderr: err.to_string(),
            })?;
        if let Some(bytes) = stdin_bytes
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin.write_all(bytes).map_err(|err| {
                DoxiteError::GitCommandFailed {
                    command: format!("git {}", args.join(" ")),
                    status: None,
                    stderr: err.to_string(),
                }
            })?;
        }
        let output = child.wait_with_output().map_err(|err| {
            DoxiteError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                status: None,
                stderr: err.to_string(),
            }
        })?;
        Ok(GitOutput {
            status: output.status.code(),
            success: output.status.success(),
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        })
    }

    fn new_for_bound_url(
        project: &Path,
        bound_url: String,
        lfs_cfg: &OriginLfsConfig,
    ) -> DoxiteResult<Self> {
        let common_dir_out = run_git(
            project,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            &[],
            None,
        )?;
        if !common_dir_out.success {
            return Err(DoxiteError::GitCommandFailed {
                command: "git rev-parse --git-common-dir".to_string(),
                status: common_dir_out.status,
                stderr: common_dir_out.stderr,
            });
        }
        let common_dir = PathBuf::from(common_dir_out.stdout_trimmed());

        let fmt_out = run_git(
            project,
            &["rev-parse", "--show-object-format"],
            &[],
            None,
        )?;
        let object_format = if fmt_out.success {
            let trimmed = fmt_out.stdout_trimmed();
            if trimmed.is_empty() {
                "sha1".to_string()
            } else {
                trimmed
            }
        } else {
            "sha1".to_string()
        };

        let cfg_out =
            run_git(project, &["config", "--list", "--null"], &[], None)?;
        if !cfg_out.success {
            return Err(DoxiteError::PublicationSourceInvalidity {
                target: "origin".to_string(),
                reason: format!(
                    "cannot snapshot Git configuration: {}",
                    cfg_out.stderr
                ),
            });
        }

        let root = TempDir::new().map_err(|source| DoxiteError::Io {
            path: project.to_path_buf(),
            source,
        })?;
        let git_dir = root.path().join("transport.git");
        let empty_config = root.path().join("empty.gitconfig");
        let global_config = root.path().join("transport.gitconfig");

        fs::write(&empty_config, b"").map_err(|source| DoxiteError::Io {
            path: empty_config.clone(),
            source,
        })?;

        let mut filtered_cfg = Vec::new();
        if let Some(lfsconfig_raw) = &lfs_cfg.lfsconfig_list_null {
            filtered_cfg.extend_from_slice(&build_filtered_config(
                lfsconfig_raw,
                true,
            ));
        }
        filtered_cfg
            .extend_from_slice(&build_filtered_config(&cfg_out.stdout, false));
        fs::write(&global_config, filtered_cfg).map_err(|source| {
            DoxiteError::Io {
                path: global_config.clone(),
                source,
            }
        })?;

        let mut init_cmd = Command::new("git");
        init_cmd
            .current_dir(project)
            .args([
                "init",
                "--bare",
                "--quiet",
                "--template=",
                &format!("--object-format={object_format}"),
            ])
            .arg(&git_dir);
        strip_transport_env(&mut init_cmd);
        init_cmd
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", &empty_config)
            .env("GIT_CONFIG_GLOBAL", &empty_config);
        let init_status = init_cmd.output().map_err(|err| {
            DoxiteError::GitCommandFailed {
                command: "git init --bare".to_string(),
                status: None,
                stderr: err.to_string(),
            }
        })?;
        if !init_status.status.success() {
            return Err(DoxiteError::GitCommandFailed {
                command: "git init --bare".to_string(),
                status: init_status.status.code(),
                stderr: String::from_utf8_lossy(&init_status.stderr)
                    .trim()
                    .to_string(),
            });
        }

        let alternates = git_dir.join("objects/info/alternates");
        let objects_dir = common_dir.join("objects");
        let alt_bytes = format_alternates_entry(&objects_dir);
        fs::write(&alternates, alt_bytes).map_err(|source| {
            DoxiteError::Io {
                path: alternates,
                source,
            }
        })?;

        let repo_config = git_dir.join("config");
        let mut repo_cfg_bytes =
            fs::read(&repo_config).map_err(|source| DoxiteError::Io {
                path: repo_config.clone(),
                source,
            })?;
        repo_cfg_bytes.extend_from_slice(b"\n[remote \"");
        repo_cfg_bytes.extend_from_slice(BOUND_REMOTE_NAME.as_bytes());
        repo_cfg_bytes.extend_from_slice(b"\"]\n\turl = \"");
        escape_git_value(bound_url.as_bytes(), &mut repo_cfg_bytes);
        repo_cfg_bytes.extend_from_slice(b"\"\n");
        if let Some(origin_lfs_url) = &lfs_cfg.origin_lfs_url {
            repo_cfg_bytes.extend_from_slice(b"\tlfsurl = \"");
            escape_git_value(origin_lfs_url.as_bytes(), &mut repo_cfg_bytes);
            repo_cfg_bytes.extend_from_slice(b"\"\n");
        }
        fs::write(&repo_config, repo_cfg_bytes).map_err(|source| {
            DoxiteError::Io {
                path: repo_config,
                source,
            }
        })?;

        let project_lfs = common_dir.join("lfs");
        if project_lfs.is_dir() {
            let transport_lfs = git_dir.join("lfs");
            link_lfs_cache_dir(&project_lfs, &transport_lfs).map_err(
                |source| DoxiteError::Io {
                    path: transport_lfs,
                    source,
                },
            )?;
        }

        Ok(Self {
            bound_url,
            common_dir,
            git_dir,
            empty_config,
            global_config,
            _root: root,
        })
    }
}

fn link_lfs_cache_dir(
    project_lfs: &Path,
    transport_lfs: &Path,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(project_lfs, transport_lfs)
    }
    #[cfg(windows)]
    {
        junction::create(project_lfs, transport_lfs)
    }
}

fn remove_lfs_cache_link(transport_lfs: &Path) {
    if fs::symlink_metadata(transport_lfs).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        let _ = fs::remove_file(transport_lfs);
    }
    #[cfg(windows)]
    {
        // Removing a directory junction via `remove_dir` deletes only the
        // junction entry itself without recursing into `<common_dir>/lfs`.
        let _ = fs::remove_dir(transport_lfs);
    }
}

fn format_alternates_entry(objects_dir: &Path) -> Vec<u8> {
    #[cfg(windows)]
    {
        let normalized = objects_dir.to_string_lossy().replace('\\', "/");
        let mut bytes = normalized.into_bytes();
        bytes.push(b'\n');
        bytes
    }
    #[cfg(not(windows))]
    {
        let mut bytes = objects_dir.as_os_str().as_encoded_bytes().to_vec();
        bytes.push(b'\n');
        bytes
    }
}

fn strip_transport_env(cmd: &mut Command) {
    for var in STRIPPED_TRANSPORT_ENV {
        cmd.env_remove(var);
    }
    for (key, _) in std::env::vars_os() {
        if let Some(name) = key.to_str()
            && (name.starts_with("GIT_CONFIG_KEY_")
                || name.starts_with("GIT_CONFIG_VALUE_"))
        {
            cmd.env_remove(name);
        }
    }
}

/// Filters `git config --list --null` output into a standalone INI file
/// excluding routing, include, and repo-structural keys.
///
/// When `lfs_section_only` is true (used for repo-root `.lfsconfig`), only
/// `lfs.*` entries are retained.
fn build_filtered_config(
    raw_list_null: &[u8],
    lfs_section_only: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    for record in raw_list_null.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let (key, value) = match record.iter().position(|b| *b == b'\n') {
            Some(pos) => (&record[..pos], Some(&record[pos + 1..])),
            None => (record, None),
        };
        let Some(first_dot) = key.iter().position(|b| *b == b'.') else {
            continue;
        };
        let Some(last_dot) = key.iter().rposition(|b| *b == b'.') else {
            continue;
        };
        let section = &key[..first_dot];
        let variable = &key[last_dot + 1..];
        let subsection = if first_dot == last_dot {
            None
        } else {
            Some(&key[first_dot + 1..last_dot])
        };

        if lfs_section_only && !section.eq_ignore_ascii_case(b"lfs") {
            continue;
        }
        if should_exclude_config_key(section, variable) {
            continue;
        }
        if section.is_empty() || variable.is_empty() {
            continue;
        }

        out.push(b'[');
        out.extend_from_slice(section);
        if let Some(sub) = subsection {
            out.extend_from_slice(b" \"");
            escape_git_subsection(sub, &mut out);
            out.push(b'"');
        }
        out.extend_from_slice(b"]\n\t");
        out.extend_from_slice(variable);
        if let Some(val) = value {
            out.extend_from_slice(b" = \"");
            escape_git_value(val, &mut out);
            out.push(b'"');
        }
        out.push(b'\n');
    }
    out
}

fn should_exclude_config_key(section: &[u8], variable: &[u8]) -> bool {
    let sec = section.to_ascii_lowercase();
    let var = variable.to_ascii_lowercase();
    if matches!(
        sec.as_slice(),
        b"remote" | b"include" | b"includeif" | b"extensions"
    ) {
        return true;
    }
    if sec == b"url" && (var == b"insteadof" || var == b"pushinsteadof") {
        return true;
    }
    if sec == b"lfs" && var == b"pushurl" {
        return true;
    }
    if sec == b"core"
        && matches!(
            var.as_slice(),
            b"bare"
                | b"worktree"
                | b"repositoryformatversion"
                | b"filemode"
                | b"logallrefupdates"
                | b"ignorecase"
                | b"precomposeunicode"
                | b"hookspath"
                | b"sharedrepository"
                | b"attributesfile"
        )
    {
        return true;
    }
    false
}

fn escape_git_subsection(bytes: &[u8], out: &mut Vec<u8>) {
    for &b in bytes {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'"' => out.extend_from_slice(b"\\\""),
            other => out.push(other),
        }
    }
}

fn escape_git_value(bytes: &[u8], out: &mut Vec<u8>) {
    for &b in bytes {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'"' => out.extend_from_slice(b"\\\""),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x08 => out.extend_from_slice(b"\\b"),
            other => out.push(other),
        }
    }
}
