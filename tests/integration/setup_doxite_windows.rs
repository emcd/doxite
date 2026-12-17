//! Six-platform and Windows `cygpath`/`.exe` integration tests for
//! `.github/actions/setup-doxite`.

use std::{fs, path::Path};

use crate::setup_doxite_action::{
    StubFixture, assert_failed, assert_succeeded, make_executable,
    valid_stub_binary_bytes,
};

#[test]
fn maps_all_six_platforms_and_verifies_exact_gh_arguments_and_native_outputs()
{
    let matrix = [
        ("Linux", "X64", "x86_64-unknown-linux-gnu", false),
        ("Linux", "ARM64", "aarch64-unknown-linux-gnu", false),
        ("macOS", "X64", "x86_64-apple-darwin", false),
        ("macOS", "ARM64", "aarch64-apple-darwin", false),
        ("Windows", "X64", "x86_64-pc-windows-msvc", true),
        ("Windows", "ARM64", "aarch64-pc-windows-msvc", true),
    ];

    for (os, arch, triple, is_windows) in matrix {
        #[cfg_attr(windows, allow(unused_mut))]
        let mut fixture = StubFixture::new(triple, &valid_stub_binary_bytes());
        #[cfg(not(windows))]
        if is_windows {
            let _ = fixture.install_unix_cygpath_stub();
        }

        let out = fixture
            .base_command("v0.1.2", os, arch)
            .output()
            .expect("run install.sh");
        assert_succeeded(&out, &format!("{os}/{arch}"));

        let expected_asset = if is_windows {
            format!("doxite-{triple}.exe")
        } else {
            format!("doxite-{triple}")
        };
        let expected_bin_name =
            if is_windows { "doxite.exe" } else { "doxite" };
        let calls = fixture.gh_calls();
        assert_eq!(calls.len(), 3, "expected 1 download + 2 verify calls");

        let dl = &calls[0];
        assert_eq!(dl[0], "release");
        assert_eq!(dl[1], "download");
        assert_eq!(dl[2], "--repo");
        assert_eq!(dl[3], "emcd/doxite");
        assert_eq!(dl[4], "--dir");
        let staging_dir = &dl[5];
        if is_windows {
            assert!(
                staging_dir.contains(":\\") || staging_dir.starts_with(r"\\"),
                "Windows --dir must be native Windows path: {staging_dir}"
            );
        } else {
            assert!(
                staging_dir.starts_with('/'),
                "Unix --dir must be absolute POSIX path: {staging_dir}"
            );
            assert!(
                !Path::new(staging_dir).exists(),
                "staging dir must be cleaned up on exit"
            );
        }
        assert_eq!(
            &dl[6..],
            &[
                "--pattern",
                expected_asset.as_str(),
                "--pattern",
                "SHA256SUMS.txt",
                "--pattern",
                "doxite-provenance.sigstore.json",
                "--",
                "v0.1.2",
            ]
        );

        let sep = if is_windows { "\\" } else { "/" };
        let bundle =
            format!("{staging_dir}{sep}doxite-provenance.sigstore.json");
        let expected_subjects = [
            format!("{staging_dir}{sep}SHA256SUMS.txt"),
            format!("{staging_dir}{sep}{expected_asset}"),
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
                    "refs/tags/v0.1.2",
                    "--deny-self-hosted-runners",
                ]
            );
        }

        // Installed binary name and zero leftover staging dirs.
        let install_dir = fixture.expected_install_dir("0.1.2", triple);
        assert!(
            install_dir.join(expected_bin_name).is_file(),
            "{os}/{arch}: expected installed binary {expected_bin_name}"
        );
        let dir_entries: Vec<_> = fs::read_dir(&install_dir)
            .expect("read install_dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(
            dir_entries,
            vec![expected_bin_name],
            "{os}/{arch}: sibling .doxite-stage.* dir must be removed"
        );

        // Verify $GITHUB_PATH and $GITHUB_OUTPUT native formatting.
        let path_line = fs::read_to_string(&fixture.github_path)
            .expect("read github_path");
        let output_text = fs::read_to_string(&fixture.github_output)
            .expect("read github_output");
        let trimmed_path = path_line
            .strip_suffix('\n')
            .expect("GITHUB_PATH must end with LF");
        assert!(
            !trimmed_path.contains('\n') && !trimmed_path.contains('\r'),
            "GITHUB_PATH must be single-line: {trimmed_path:?}"
        );
        let expected_location =
            format!("{trimmed_path}{sep}{expected_bin_name}");
        if is_windows {
            assert!(
                trimmed_path.contains(":\\")
                    || trimmed_path.starts_with(r"\\"),
                "Windows GITHUB_PATH must be native Windows path: {trimmed_path}"
            );
            assert!(
                expected_location.ends_with(r"\doxite.exe"),
                "Windows location must end in \\doxite.exe: {expected_location}"
            );
        } else {
            assert!(
                trimmed_path.starts_with('/'),
                "Unix GITHUB_PATH must start with /: {trimmed_path}"
            );
        }
        assert_eq!(
            output_text,
            format!("location={expected_location}\nversion=0.1.2\n")
        );
    }
}

#[test]
fn refuses_missing_cygpath_on_windows_before_gh_or_workflow_writes() {
    let triple = "x86_64-pc-windows-msvc";
    let fixture = StubFixture::new(triple, &valid_stub_binary_bytes());

    // Restrict PATH solely to stub_bin_dir (which contains `gh`, no `cygpath`).
    // install.sh checks `command -v cygpath` using only Bash builtins before
    // invoking any external binary, so this runs identically on Unix & Windows!
    let mut cmd = fixture.base_command("0.1.2", "Windows", "X64");
    cmd.env("PATH", &fixture.stub_bin_dir);
    let out = cmd.output().expect("run install.sh");

    assert_failed(&out, "Windows runner missing cygpath");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cygpath"),
        "stderr must clearly report missing cygpath: {stderr:?}"
    );
    assert_eq!(
        stderr.lines().count(),
        1,
        "diagnostic must be single-line: {stderr:?}"
    );
    assert!(
        fixture.gh_calls().is_empty(),
        "gh must NOT be invoked when cygpath is unavailable"
    );
    fixture.assert_workflow_files_empty();
    assert!(
        !fixture.tool_cache.join("doxite").exists(),
        "install dir must remain untouched when cygpath is missing"
    );
}

/// Wraps `cygpath` in `stub_bin_dir` so conversions matching `fail_suffix`
/// exit 73 while earlier staging/attestation conversions still succeed.
fn install_cygpath_fail_on_suffix(
    fixture: &mut StubFixture,
    fail_suffix: &str,
) {
    #[cfg(not(windows))]
    {
        let _ = fixture.install_unix_cygpath_stub();
        let orig = fixture.stub_bin_dir.join("cygpath");
        let real = fixture.stub_bin_dir.join("cygpath-real");
        fs::rename(&orig, &real).expect("rename unix cygpath stub");
        let wrapper = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
input="${{@: -1}}"
if [[ "${{input}}" == *'{fail_suffix}' ]]; then
  echo "stubbed cygpath failure for ${{input}}" >&2
  exit 73
fi
exec "$(dirname -- "$0")/cygpath-real" "$@"
"#
        );
        fs::write(&orig, wrapper).expect("write failing cygpath wrapper");
        make_executable(&orig);
    }
    #[cfg(windows)]
    {
        let wrapper_path = fixture.stub_bin_dir.join("cygpath");
        let wrapper = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
input="${{@: -1}}"
if [[ "${{input}}" == *'{fail_suffix}' ]]; then
  echo "stubbed cygpath failure for ${{input}}" >&2
  exit 73
fi
self_dir="$(cd -- "$(dirname -- "$0")" && pwd -P)"
new_path=''
IFS=':' read -r -a entries <<< "${{PATH}}"
for entry in "${{entries[@]}}"; do
  if [[ -n "${{entry}}" && -d "${{entry}}" ]]; then
    resolved="$(cd -- "${{entry}}" && pwd -P)"
    if [[ "${{resolved}}" == "${{self_dir}}" ]]; then
      continue
    fi
  fi
  new_path="${{new_path:+${{new_path}}:}}${{entry}}"
done
PATH="${{new_path}}" exec cygpath "$@"
"#
        );
        fs::write(&wrapper_path, wrapper)
            .expect("write failing cygpath wrapper");
        make_executable(&wrapper_path);
    }
}

fn assert_final_cygpath_failure_leaves_target_and_workflow_unchanged(
    fail_suffix: &str,
    prior_bytes: Option<&[u8]>,
) {
    let triple = "x86_64-pc-windows-msvc";
    let mut fixture = StubFixture::new(triple, &valid_stub_binary_bytes());
    install_cygpath_fail_on_suffix(&mut fixture, fail_suffix);

    let install_dir = fixture.expected_install_dir("0.1.2", triple);
    let target_bin = install_dir.join("doxite.exe");
    if let Some(bytes) = prior_bytes {
        fs::create_dir_all(&install_dir).expect("mkdir install_dir");
        fs::write(&target_bin, bytes).expect("seed prior doxite.exe");
    }

    let out = fixture
        .base_command("0.1.2", "Windows", "X64")
        .output()
        .expect("run install.sh");

    assert_failed(
        &out,
        &format!(
            "cygpath failure on {fail_suffix} (prior={})",
            prior_bytes.is_some()
        ),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cygpath"),
        "stderr must report cygpath failure: {stderr:?}"
    );
    assert_eq!(
        fixture.gh_calls().len(),
        3,
        "download and both attestations should have run before final conversion"
    );
    fixture.assert_workflow_files_empty();

    match prior_bytes {
        Some(bytes) => {
            assert_eq!(
                fs::read(&target_bin)
                    .expect("read preserved prior doxite.exe"),
                bytes,
                "prior doxite.exe bytes must remain untouched on {fail_suffix} failure"
            );
            let entries: Vec<_> = fs::read_dir(&install_dir)
                .expect("read install_dir")
                .map(|e| e.expect("entry").file_name())
                .collect();
            assert_eq!(
                entries,
                vec!["doxite.exe"],
                "no staging directory should remain in install_dir"
            );
        },
        None => {
            assert!(
                !target_bin.exists(),
                "absent doxite.exe must remain absent on {fail_suffix} failure"
            );
            if install_dir.exists() {
                let entries: Vec<_> = fs::read_dir(&install_dir)
                    .expect("read install_dir")
                    .map(|e| e.expect("entry").file_name())
                    .collect();
                assert!(
                    entries.is_empty(),
                    "install_dir should contain no staged artifacts: {entries:?}"
                );
            }
        },
    }
}

#[test]
fn refuses_final_install_dir_cygpath_failure_before_promotion() {
    assert_final_cygpath_failure_leaves_target_and_workflow_unchanged(
        "/bin",
        Some(b"prior-doxite-exe-bytes"),
    );
    assert_final_cygpath_failure_leaves_target_and_workflow_unchanged(
        "/bin", None,
    );
}

#[test]
fn refuses_final_target_cygpath_failure_before_promotion() {
    assert_final_cygpath_failure_leaves_target_and_workflow_unchanged(
        "/bin/doxite.exe",
        Some(b"prior-doxite-exe-bytes"),
    );
    assert_final_cygpath_failure_leaves_target_and_workflow_unchanged(
        "/bin/doxite.exe",
        None,
    );
}
