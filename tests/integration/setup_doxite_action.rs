//! Hermetic integration tests for `.github/actions/setup-doxite`.

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};

use sha2::{Digest, Sha256};
use tempfile::TempDir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn install_script() -> PathBuf {
    repo_root().join(".github/actions/setup-doxite/install.sh")
}

fn action_yaml() -> PathBuf {
    repo_root().join(".github/actions/setup-doxite/action.yaml")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn make_executable(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .expect("chmod 0755");
}

fn valid_stub_binary_bytes() -> Vec<u8> {
    b"#!/usr/bin/env bash\n\
      if [[ \"${1:-}\" == \"update\" && \"${2:-}\" == \"--help\" ]]; then\n\
        echo 'Usage: doxite update [OPTIONS] <VERSION>'\n\
        echo '  --configuration <PATH>'\n\
        echo '  --legacy-inventory <PATH>'\n\
        exit 0\n\
      fi\n\
      exit 2\n"
        .to_vec()
}

struct StubFixture {
    temp: TempDir,
    stub_bin_dir: PathBuf,
    payload_dir: PathBuf,
    log_file: PathBuf,
    tool_cache: PathBuf,
    runner_temp: PathBuf,
    github_path: PathBuf,
    github_output: PathBuf,
}

impl StubFixture {
    fn new(target_triple: &str, binary_bytes: &[u8]) -> Self {
        let temp = TempDir::new().expect("tempdir");
        let stub_bin_dir = temp.path().join("stub-bin");
        let payload_dir = temp.path().join("payloads");
        let tool_cache = temp.path().join("tool-cache");
        let runner_temp = temp.path().join("runner-temp");
        let log_file = temp.path().join("gh-calls.log");
        let github_path = temp.path().join("github-path");
        let github_output = temp.path().join("github-output");
        for dir in [&stub_bin_dir, &payload_dir, &tool_cache, &runner_temp] {
            fs::create_dir_all(dir).expect("mkdir");
        }
        fs::write(&github_path, "").expect("init github_path");
        fs::write(&github_output, "").expect("init github_output");

        let asset_name = format!("doxite-{target_triple}");
        let digest = sha256_hex(binary_bytes);
        fs::write(payload_dir.join(&asset_name), binary_bytes)
            .expect("write binary payload");
        fs::write(
            payload_dir.join("SHA256SUMS.txt"),
            format!("{digest}  {asset_name}\n"),
        )
        .expect("write checksums");
        fs::write(
            payload_dir.join("doxite-provenance.sigstore.json"),
            "{\"mediaType\":\"application/vnd.dev.sigstore.bundle.v0.3+json\"}\n",
        )
        .expect("write bundle");

        let gh_stub = stub_bin_dir.join("gh");
        let script = r#"#!/usr/bin/env bash
set -euo pipefail
{
  printf 'CALL:'
  for arg in "$@"; do
    printf '\t%s' "${arg}"
  done
  printf '\n'
} >> "${GH_STUB_LOG}"

if [[ "${1:-}" == "release" && "${2:-}" == "download" ]]; then
  dir=''
  declare -a patterns=()
  shift 2
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --dir) dir="$2"; shift 2 ;;
      --pattern) patterns+=("$2"); shift 2 ;;
      --repo) shift 2 ;;
      --) shift; break ;;
      *) shift ;;
    esac
  done
  for pat in "${patterns[@]}"; do
    src="${GH_STUB_PAYLOAD_DIR}/${pat}"
    if [[ -n "${GH_STUB_SYMLINK_ASSET:-}" && "${pat}" == "${GH_STUB_SYMLINK_ASSET}" ]]; then
      ln -s "${src}" "${dir}/${pat}"
    elif [[ -e "${src}" ]]; then
      cp "${src}" "${dir}/${pat}"
    fi
  done
  exit 0
fi

if [[ "${1:-}" == "attestation" && "${2:-}" == "verify" ]]; then
  subject="${3:-}"
  base="$(basename "${subject}")"
  if [[ -n "${GH_STUB_FAIL_ATTEST:-}" && "${base}" == "${GH_STUB_FAIL_ATTEST}" ]]; then
    echo "stubbed attestation failure for ${base}" >&2
    exit 1
  fi
  exit 0
fi

echo "unexpected gh invocation: $*" >&2
exit 99
"#;
        fs::write(&gh_stub, script).expect("write gh stub");
        make_executable(&gh_stub);

        Self {
            temp,
            stub_bin_dir,
            payload_dir,
            log_file,
            tool_cache,
            runner_temp,
            github_path,
            github_output,
        }
    }

    fn base_command(&self, version: &str, os: &str, arch: &str) -> Command {
        let orig_path = std::env::var("PATH").unwrap_or_default();
        let path_env = format!("{}:{orig_path}", self.stub_bin_dir.display());
        let mut cmd = Command::new(install_script());
        cmd.env("PATH", path_env)
            .env("DOXITE_VERSION", version)
            .env("RUNNER_OS", os)
            .env("RUNNER_ARCH", arch)
            .env("RUNNER_TOOL_CACHE", &self.tool_cache)
            .env("RUNNER_TEMP", &self.runner_temp)
            .env("GITHUB_PATH", &self.github_path)
            .env("GITHUB_OUTPUT", &self.github_output)
            .env("GH_TOKEN", "stub-token")
            .env("GH_STUB_LOG", &self.log_file)
            .env("GH_STUB_PAYLOAD_DIR", &self.payload_dir);
        cmd
    }

    fn gh_calls(&self) -> Vec<Vec<String>> {
        if !self.log_file.exists() {
            return Vec::new();
        }
        let text = fs::read_to_string(&self.log_file).expect("read gh log");
        text.lines()
            .filter_map(|line| line.strip_prefix("CALL:\t"))
            .map(|rest| rest.split('\t').map(String::from).collect())
            .collect()
    }

    fn assert_workflow_files_empty(&self) {
        assert_eq!(
            fs::read_to_string(&self.github_path).expect("read github_path"),
            "",
            "GITHUB_PATH must remain untouched"
        );
        assert_eq!(
            fs::read_to_string(&self.github_output)
                .expect("read github_output"),
            "",
            "GITHUB_OUTPUT must remain untouched"
        );
    }

    fn expected_install_dir(
        &self,
        bare_version: &str,
        triple: &str,
    ) -> PathBuf {
        self.tool_cache
            .join("doxite")
            .join(bare_version)
            .join(triple)
            .join("bin")
    }
}

fn assert_failed(out: &Output, label: &str) {
    assert!(
        !out.status.success(),
        "{label}: expected non-zero exit, stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn assert_succeeded(out: &Output, label: &str) {
    assert!(
        out.status.success(),
        "{label}: expected exit 0, stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn action_yaml_avoids_input_interpolation_in_run() {
    let yaml = fs::read_to_string(action_yaml()).expect("read action.yaml");
    assert!(yaml.contains("DOXITE_VERSION: ${{ inputs.version }}"));
    assert!(yaml.contains("GH_TOKEN: ${{ inputs.github-token }}"));
    assert!(yaml.contains("ACTION_PATH: ${{ github.action_path }}"));
    assert!(yaml.contains("location:"));
    assert!(yaml.contains("version:"));
    let run_section = yaml
        .split("run:")
        .nth(1)
        .expect("action.yaml must contain a run block");
    assert!(
        !run_section.contains("${{"),
        "run block must not contain GitHub Actions expressions: {run_section}"
    );
}

#[test]
fn rejects_invalid_floating_and_leading_zero_versions_before_gh() {
    let invalid_cases = [
        "v1.2.3-01",
        "1.2.3-alpha.00",
        "01.2.3",
        "latest",
        "gha-1",
        "0.1",
        "--help",
        "0.1.1 ",
        " 0.1.1",
        "",
        "vv0.1.1",
        "0.1.1/extra",
        "0.1.1\nextra",
    ];
    for raw in invalid_cases {
        let fixture = StubFixture::new(
            "x86_64-unknown-linux-gnu",
            &valid_stub_binary_bytes(),
        );
        let out = fixture
            .base_command(raw, "Linux", "X64")
            .output()
            .expect("run install.sh");
        assert_failed(&out, &format!("version={raw:?}"));
        assert!(
            fixture.gh_calls().is_empty(),
            "gh must not be called for invalid version {raw:?}"
        );
        fixture.assert_workflow_files_empty();
        assert!(
            !fixture.tool_cache.join("doxite").exists(),
            "install dir must stay untouched for {raw:?}"
        );
    }
}

#[test]
fn accepts_valid_semver_controls_and_normalizes_version() {
    let valid_cases = [
        ("v0.1.1", "0.1.1"),
        ("1.2.3-0", "1.2.3-0"),
        ("1.2.3-01a", "1.2.3-01a"),
        ("1.2.3+001", "1.2.3+001"),
    ];
    for (input, expected_bare) in valid_cases {
        let fixture = StubFixture::new(
            "x86_64-unknown-linux-gnu",
            &valid_stub_binary_bytes(),
        );
        let out = fixture
            .base_command(input, "Linux", "X64")
            .output()
            .expect("run install.sh");
        assert_succeeded(&out, &format!("version={input}"));
        let expected_tag = format!("v{expected_bare}");
        let calls = fixture.gh_calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0].last().map(String::as_str),
            Some(expected_tag.as_str())
        );
        let output_text =
            fs::read_to_string(&fixture.github_output).expect("read output");
        assert!(
            output_text.contains(&format!("version={expected_bare}\n")),
            "expected bare version {expected_bare} in {output_text}"
        );
    }
}

#[test]
fn rejects_unsupported_runner_platforms_before_gh() {
    let unsupported = [
        ("Windows", "X64"),
        ("Linux", "X86"),
        ("FreeBSD", "X64"),
        ("", "X64"),
        ("Linux", ""),
    ];
    for (os, arch) in unsupported {
        let fixture = StubFixture::new(
            "x86_64-unknown-linux-gnu",
            &valid_stub_binary_bytes(),
        );
        let out = fixture
            .base_command("0.1.1", os, arch)
            .output()
            .expect("run install.sh");
        assert_failed(&out, &format!("os={os}, arch={arch}"));
        assert!(
            fixture.gh_calls().is_empty(),
            "gh must not be called for unsupported {os}/{arch}"
        );
        fixture.assert_workflow_files_empty();
    }
}

#[test]
fn maps_all_four_platforms_and_verifies_exact_gh_arguments() {
    let matrix = [
        ("Linux", "X64", "x86_64-unknown-linux-gnu"),
        ("Linux", "ARM64", "aarch64-unknown-linux-gnu"),
        ("macOS", "X64", "x86_64-apple-darwin"),
        ("macOS", "ARM64", "aarch64-apple-darwin"),
    ];
    for (os, arch, triple) in matrix {
        let fixture = StubFixture::new(triple, &valid_stub_binary_bytes());
        let out = fixture
            .base_command("v0.1.1", os, arch)
            .output()
            .expect("run install.sh");
        assert_succeeded(&out, &format!("{os}/{arch}"));

        let asset = format!("doxite-{triple}");
        let calls = fixture.gh_calls();
        assert_eq!(calls.len(), 3, "expected 1 download + 2 verify calls");

        let dl = &calls[0];
        assert_eq!(dl[0], "release");
        assert_eq!(dl[1], "download");
        assert_eq!(dl[2], "--repo");
        assert_eq!(dl[3], "emcd/doxite");
        assert_eq!(dl[4], "--dir");
        let staging_dir = &dl[5];
        assert!(
            staging_dir.starts_with('/'),
            "staging dir must be absolute: {staging_dir}"
        );
        assert!(
            !Path::new(staging_dir).exists(),
            "staging dir must be cleaned up on exit"
        );
        assert_eq!(
            &dl[6..],
            &[
                "--pattern",
                asset.as_str(),
                "--pattern",
                "SHA256SUMS.txt",
                "--pattern",
                "doxite-provenance.sigstore.json",
                "--",
                "v0.1.1",
            ]
        );

        let bundle = format!("{staging_dir}/doxite-provenance.sigstore.json");
        let expected_subjects = [
            format!("{staging_dir}/SHA256SUMS.txt"),
            format!("{staging_dir}/{asset}"),
        ];
        for (idx, subject) in expected_subjects.iter().enumerate() {
            assert_eq!(
                calls[idx + 1],
                vec![
                    "attestation",
                    "verify",
                    subject.as_str(),
                    "--bundle",
                    bundle.as_str(),
                    "--repo",
                    "emcd/doxite",
                    "--signer-workflow",
                    "emcd/doxite/.github/workflows/releaser.yaml",
                    "--source-ref",
                    "refs/tags/v0.1.1",
                    "--deny-self-hosted-runners",
                ]
            );
        }
    }
}

#[test]
fn accepts_binary_mode_crlf_uppercase_and_multi_entry_checksums() {
    let binary = valid_stub_binary_bytes();
    let triple = "x86_64-unknown-linux-gnu";
    let fixture = StubFixture::new(triple, &binary);
    let upper = sha256_hex(&binary).to_ascii_uppercase();
    let other_digest = "0".repeat(64);
    fs::write(
        fixture.payload_dir.join("SHA256SUMS.txt"),
        format!(
            "{other_digest}  doxite-aarch64-unknown-linux-gnu\r\n\
             {upper} *doxite-{triple}\r\n"
        ),
    )
    .expect("rewrite checksums");

    let out = fixture
        .base_command("0.1.1", "Linux", "X64")
        .output()
        .expect("run install.sh");
    assert_succeeded(&out, "binary-mode uppercase CRLF checksum");
}

#[test]
fn refuses_checksum_mismatch_missing_prefixed_and_duplicate_entries() {
    let binary = valid_stub_binary_bytes();
    let triple = "x86_64-unknown-linux-gnu";
    let asset = format!("doxite-{triple}");
    let good = sha256_hex(&binary);
    let bad = "f".repeat(64);
    let cases = [
        ("mismatch", format!("{bad}  {asset}\n")),
        (
            "missing",
            format!("{good}  doxite-aarch64-unknown-linux-gnu\n"),
        ),
        ("path-prefix", format!("{good}  ./{asset}\n")),
        ("duplicate", format!("{good}  {asset}\n{good}  {asset}\n")),
    ];

    for (label, content) in cases {
        let fixture = StubFixture::new(triple, &binary);
        fs::write(fixture.payload_dir.join("SHA256SUMS.txt"), content)
            .expect("write checksums");
        let out = fixture
            .base_command("0.1.1", "Linux", "X64")
            .output()
            .expect("run install.sh");
        assert_failed(&out, label);
        assert_eq!(
            fixture.gh_calls().len(),
            1,
            "{label}: must stop before attestation verify"
        );
        fixture.assert_workflow_files_empty();
        assert!(
            !fixture
                .expected_install_dir("0.1.1", triple)
                .join("doxite")
                .exists(),
            "{label}: target binary must not exist"
        );
    }
}

#[test]
fn refuses_symlink_downloaded_asset_and_attestation_failures() {
    let triple = "x86_64-unknown-linux-gnu";
    let asset = format!("doxite-{triple}");

    let symlink_fixture = StubFixture::new(triple, &valid_stub_binary_bytes());
    let out = symlink_fixture
        .base_command("0.1.1", "Linux", "X64")
        .env("GH_STUB_SYMLINK_ASSET", &asset)
        .output()
        .expect("run install.sh");
    assert_failed(&out, "symlink asset");
    symlink_fixture.assert_workflow_files_empty();

    for fail_subject in ["SHA256SUMS.txt", asset.as_str()] {
        let fixture = StubFixture::new(triple, &valid_stub_binary_bytes());
        let out = fixture
            .base_command("0.1.1", "Linux", "X64")
            .env("GH_STUB_FAIL_ATTEST", fail_subject)
            .output()
            .expect("run install.sh");
        assert_failed(&out, &format!("attestation fail {fail_subject}"));
        fixture.assert_workflow_files_empty();
        assert!(
            !fixture
                .expected_install_dir("0.1.1", triple)
                .join("doxite")
                .exists(),
            "binary must not be installed on attestation failure"
        );
    }
}

#[test]
fn refuses_existing_directory_and_directory_symlink_targets() {
    let triple = "x86_64-unknown-linux-gnu";
    for is_symlink in [false, true] {
        let fixture = StubFixture::new(triple, &valid_stub_binary_bytes());
        let install_dir = fixture.expected_install_dir("0.1.1", triple);
        fs::create_dir_all(&install_dir).expect("mkdir install_dir");
        let target = install_dir.join("doxite");

        let real_dir = if is_symlink {
            let outside = fixture.temp.path().join("linked-target-dir");
            fs::create_dir_all(&outside).expect("mkdir outside");
            symlink(&outside, &target).expect("symlink dir");
            outside
        } else {
            fs::create_dir_all(&target).expect("mkdir target dir");
            target.clone()
        };
        let sentinel = real_dir.join("keep.txt");
        fs::write(&sentinel, "preserve-me").expect("write sentinel");

        let out = fixture
            .base_command("0.1.1", "Linux", "X64")
            .output()
            .expect("run install.sh");
        assert_failed(
            &out,
            if is_symlink {
                "dir symlink"
            } else {
                "existing dir"
            },
        );
        fixture.assert_workflow_files_empty();
        assert!(sentinel.exists(), "sentinel file must remain intact");
        let entries: Vec<_> = fs::read_dir(&real_dir)
            .expect("read target dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(
            entries,
            vec!["keep.txt"],
            "binary must not be moved inside destination directory"
        );
        let install_entries: Vec<_> = fs::read_dir(&install_dir)
            .expect("read install dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(
            install_entries,
            vec!["doxite"],
            "no temporary .doxite.* file may remain"
        );
    }
}

#[test]
fn canonicalizes_relative_tool_cache_and_runner_temp_to_absolute_paths() {
    let triple = "x86_64-unknown-linux-gnu";
    for use_tool_cache in [true, false] {
        let fixture = StubFixture::new(triple, &valid_stub_binary_bytes());
        let work_cwd = fixture.temp.path().join("work-cwd");
        fs::create_dir_all(&work_cwd).expect("mkdir work_cwd");
        let mut cmd = fixture.base_command("0.1.1", "Linux", "X64");
        cmd.current_dir(&work_cwd)
            .env("CDPATH", fixture.temp.path());
        if use_tool_cache {
            cmd.env("RUNNER_TOOL_CACHE", "rel-cache");
        } else {
            cmd.env("RUNNER_TOOL_CACHE", "")
                .env("RUNNER_TEMP", "rel-temp");
        }
        let out = cmd.output().expect("run install.sh");
        assert_succeeded(
            &out,
            if use_tool_cache {
                "rel cache"
            } else {
                "rel temp"
            },
        );

        let expected_rel = if use_tool_cache {
            "rel-cache"
        } else {
            "rel-temp"
        };
        let canonical_dir = fs::canonicalize(
            work_cwd
                .join(expected_rel)
                .join("doxite/0.1.1")
                .join(triple)
                .join("bin"),
        )
        .expect("canonicalize install dir");
        let expected_bin = canonical_dir.join("doxite");

        let path_line = fs::read_to_string(&fixture.github_path)
            .expect("read github_path");
        assert_eq!(path_line, format!("{}\n", canonical_dir.display()));
        assert!(path_line.starts_with('/'));

        let output_text = fs::read_to_string(&fixture.github_output)
            .expect("read github_output");
        assert_eq!(
            output_text,
            format!("location={}\nversion=0.1.1\n", expected_bin.display())
        );
    }
}

#[test]
fn refuses_smoke_check_failures_and_cleans_up_staged_binary() {
    let triple = "x86_64-unknown-linux-gnu";
    let bad_binaries: [(&str, &[u8]); 2] = [
        ("nonzero-exit", b"#!/usr/bin/env bash\nexit 1\n"),
        (
            "missing-flags",
            b"#!/usr/bin/env bash\necho 'Usage: doxite update'\nexit 0\n",
        ),
    ];
    for (label, bytes) in bad_binaries {
        let fixture = StubFixture::new(triple, bytes);
        let install_dir = fixture.expected_install_dir("0.1.1", triple);
        fs::create_dir_all(&install_dir).expect("mkdir install_dir");
        let sentinel_target = install_dir.join("doxite");
        fs::write(&sentinel_target, "previous-version")
            .expect("seed existing binary");

        let out = fixture
            .base_command("0.1.1", "Linux", "X64")
            .output()
            .expect("run install.sh");
        assert_failed(&out, label);
        fixture.assert_workflow_files_empty();
        assert_eq!(
            fs::read_to_string(&sentinel_target).expect("read sentinel"),
            "previous-version",
            "{label}: existing target must stay untouched"
        );
        let remaining: Vec<_> = fs::read_dir(&install_dir)
            .expect("read install dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(
            remaining,
            vec!["doxite"],
            "{label}: staged temp must be removed"
        );
    }
}

#[test]
fn refuses_newline_and_carriage_return_in_install_path() {
    let triple = "x86_64-unknown-linux-gnu";
    for bad_root in ["bad\npath", "bad\rpath"] {
        let fixture = StubFixture::new(triple, &valid_stub_binary_bytes());
        let out = fixture
            .base_command("0.1.1", "Linux", "X64")
            .env("RUNNER_TOOL_CACHE", bad_root)
            .output()
            .expect("run install.sh");
        assert_failed(&out, &format!("bad_root={bad_root:?}"));
        assert!(
            fixture.gh_calls().is_empty(),
            "gh must not run when install path has line break"
        );
        fixture.assert_workflow_files_empty();
    }
}

#[test]
fn clean_end_to_end_install_with_real_doxite_binary_and_no_cache_bypass() {
    let triple = "x86_64-unknown-linux-gnu";
    let real_bin_bytes =
        fs::read(env!("CARGO_BIN_EXE_doxite")).expect("read real doxite bin");
    let fixture = StubFixture::new(triple, &real_bin_bytes);

    let install_dir = fixture.expected_install_dir("0.1.1", triple);
    fs::create_dir_all(&install_dir).expect("mkdir install_dir");
    let target_bin = install_dir.join("doxite");
    fs::write(&target_bin, b"stale-unverified-cache")
        .expect("seed stale cache binary");

    let out = fixture
        .base_command("v0.1.1", "Linux", "X64")
        .output()
        .expect("run install.sh");
    assert_succeeded(&out, "clean e2e install");

    assert_eq!(
        fixture.gh_calls().len(),
        3,
        "must never bypass download and attestation verification on warm cache"
    );
    let meta = fs::symlink_metadata(&target_bin).expect("lstat target");
    assert!(
        meta.file_type().is_file(),
        "installed target must be regular file"
    );
    assert_eq!(
        meta.permissions().mode() & 0o777,
        0o755,
        "installed binary must have mode 0755"
    );
    assert_eq!(
        fs::read(&target_bin).expect("read installed bin"),
        real_bin_bytes,
        "installed binary must match verified real doxite executable"
    );

    let canonical_dir = fs::canonicalize(&install_dir).expect("canon dir");
    let canonical_bin = canonical_dir.join("doxite");
    assert_eq!(
        fs::read_to_string(&fixture.github_path).expect("read github_path"),
        format!("{}\n", canonical_dir.display())
    );
    assert_eq!(
        fs::read_to_string(&fixture.github_output)
            .expect("read github_output"),
        format!("location={}\nversion=0.1.1\n", canonical_bin.display())
    );
}

#[test]
fn refuses_nonzero_checksum_tool_even_with_valid_digest_output() {
    let triple = "x86_64-unknown-linux-gnu";
    let binary = valid_stub_binary_bytes();
    let fixture = StubFixture::new(triple, &binary);
    let digest = sha256_hex(&binary);

    let install_dir = fixture.expected_install_dir("0.1.1", triple);
    fs::create_dir_all(&install_dir).expect("mkdir install_dir");
    let target_bin = install_dir.join("doxite");
    fs::write(&target_bin, "existing-binary").expect("seed existing binary");

    let fake_sha = fixture.stub_bin_dir.join("sha256sum");
    fs::write(
        &fake_sha,
        format!("#!/usr/bin/env bash\nprintf '%s  -\\n' '{digest}'\nexit 7\n"),
    )
    .expect("write failing sha256sum stub");
    make_executable(&fake_sha);

    let out = fixture
        .base_command("0.1.1", "Linux", "X64")
        .output()
        .expect("run install.sh");
    assert_failed(&out, "nonzero sha256sum exit");
    assert_eq!(
        fixture.gh_calls().len(),
        1,
        "must stop before attestation verify on checksum tool error"
    );
    assert_eq!(
        fs::read_to_string(&target_bin).expect("read existing target"),
        "existing-binary",
        "existing binary must remain untouched"
    );
    fixture.assert_workflow_files_empty();
}

#[test]
fn refuses_symlinked_install_dir_whose_physical_path_ends_with_lf() {
    let triple = "x86_64-unknown-linux-gnu";
    let fixture = StubFixture::new(triple, &valid_stub_binary_bytes());

    let sibling = fixture.temp.path().join("real-bin");
    let trailing_lf = fixture.temp.path().join("real-bin\n");
    fs::create_dir_all(&sibling).expect("mkdir sibling");
    fs::create_dir_all(&trailing_lf).expect("mkdir trailing_lf");
    fs::write(sibling.join("keep.txt"), "sibling-sentinel")
        .expect("write sibling sentinel");

    let parent = fixture.tool_cache.join("doxite/0.1.1").join(triple);
    fs::create_dir_all(&parent).expect("mkdir parent");
    symlink(&trailing_lf, parent.join("bin")).expect("symlink bin -> lf dir");

    let out = fixture
        .base_command("0.1.1", "Linux", "X64")
        .output()
        .expect("run install.sh");
    assert_failed(&out, "physical path ending with LF");
    fixture.assert_workflow_files_empty();
    let sibling_entries: Vec<_> = fs::read_dir(&sibling)
        .expect("read sibling")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(
        sibling_entries,
        vec!["keep.txt"],
        "sibling dir without trailing LF must remain untouched"
    );
    assert!(
        !trailing_lf.join("doxite").exists(),
        "trailing-LF target dir must remain untouched"
    );
}

#[test]
fn omits_untrusted_multiline_version_from_diagnostic_output() {
    let triple = "x86_64-unknown-linux-gnu";
    let fixture = StubFixture::new(triple, &valid_stub_binary_bytes());
    let out = fixture
        .base_command("0.1.1\nBENIGN_MULTILINE_MARKER", "Linux", "X64")
        .output()
        .expect("run install.sh");
    assert_failed(&out, "multiline invalid version");
    assert!(
        fixture.gh_calls().is_empty(),
        "gh must not run for multiline invalid version"
    );
    fixture.assert_workflow_files_empty();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.is_empty(), "stdout must stay empty: {stdout:?}");
    assert!(
        !stderr.contains("BENIGN_MULTILINE_MARKER"),
        "diagnostic must not echo untrusted multiline input: {stderr:?}"
    );
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "diagnostic must be a single prefixed line: {stderr:?}"
    );
    assert!(
        lines[0].starts_with("setup-doxite: error: "),
        "diagnostic must carry setup-doxite prefix: {stderr:?}"
    );
}
