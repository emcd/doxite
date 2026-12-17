//! Targeted Plan-Gate-Apply, multi-language, discovery, and CLI tests
//! covering every scenario specified in Task 5.2 and Tier-1 review notes.

use std::fs;

use doxite::{
    ArchiveFormat, DoxiteError, SurveyRequest, apply_update,
    apply_update_with, normalize_canonical_path, pack_deterministic_archive,
    plan_update, run_git, sha256_file, survey, update,
};
use tempfile::TempDir;

use crate::helpers::{
    FailingCommitter, base_request, create_dir_link, create_file_symlink,
    git_ok, init_repo_with_origin, join_segments, run_doxite_cli,
};

#[test]
fn rust_species_rustdoc_html_and_report_only_lcov() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("rust-proj");
    let rustdoc = project.join(".auxiliary/artifacts/rustdoc");
    let cov = project.join(".auxiliary/artifacts/coverage-llvm-cov");
    fs::create_dir_all(&rustdoc).expect("mkdir");
    fs::create_dir_all(&cov).expect("mkdir");
    fs::write(rustdoc.join("index.html"), "<html>rustdoc</html>").expect("w");
    fs::write(
        cov.join("lcov.info"),
        "SF:src/lib.rs\nDA:1,1\nDA:2,1\nDA:3,1\nDA:4,0\nDA:5,1\nend_of_record\n",
    )
    .expect("w");

    // Report-only lcov (no index.html inside coverage-llvm-cov): badge renders,
    // index.html shows Docs link and N/A for coverage HTML.
    let cfg_path =
        project.join(".auxiliary/configuration/doxite/general.toml");
    fs::create_dir_all(cfg_path.parent().expect("p")).expect("mkdir");
    fs::write(&cfg_path, "version-scheme = \"semver\"\n").expect("w");

    let out = update(&base_request(&project, &temp, "v0.1.0"))
        .expect("report-only lcov");
    let index_html =
        fs::read_to_string(out.website_dir.join("index.html")).expect("read");
    assert!(index_html.contains("stable/rustdoc/index.html"));
    assert!(!index_html.contains("coverage-llvm-cov/index.html"));
    assert!(index_html.contains("N/A"));
    let svg =
        fs::read_to_string(out.website_dir.join("coverage.svg")).expect("svg");
    assert!(svg.contains("80%"));
    assert!(svg.contains("green"));

    // Now add coverage-llvm-cov/index.html for v0.2.0 -> renders HTML link.
    fs::write(cov.join("index.html"), "<html>llvm-cov</html>").expect("w");
    let out2 =
        update(&base_request(&project, &temp, "v0.2.0")).expect("html lcov");
    let index_html2 =
        fs::read_to_string(out2.website_dir.join("index.html")).expect("read");
    assert!(index_html2.contains("stable/coverage-llvm-cov/index.html"));
}

#[test]
fn cli_help_and_dual_config_precedence_with_warning_naming_both_paths() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("cli-proj");
    fs::create_dir_all(project.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir");
    fs::write(
        project.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html>docs</html>",
    )
    .expect("w");

    // Verify `doxite update --help` advertises --configuration and --legacy-inventory
    let help = run_doxite_cli(&project, &temp, &["update", "--help"]);
    assert!(help.status.success());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.contains("--configuration"));
    assert!(help_stdout.contains("--legacy-inventory"));

    // Create valid canonical doxite/general.toml AND broken/dangling legacy website.toml
    let canonical =
        project.join(".auxiliary/configuration/doxite/general.toml");
    let legacy = project.join(".auxiliary/configuration/website.toml");
    fs::create_dir_all(canonical.parent().expect("p")).expect("mkdir");
    fs::write(
        &canonical,
        "[tracks.canon]\ntag-namespace = \"v*\"\nselector = \"latest-final\"\n\
         alias = \"canon\"\n",
    )
    .expect("w");
    if !create_file_symlink(&project.join("nonexistent-legacy.toml"), &legacy)
    {
        fs::write(&legacy, "[[invalid toml").expect("write broken legacy");
    }

    let run = run_doxite_cli(
        &project,
        &temp,
        &[
            "update",
            "v1.0.0",
            "--project-anchor",
            project.to_str().expect("utf8"),
        ],
    );
    assert!(
        run.status.success(),
        "dual-config must succeed with canonical: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stderr = String::from_utf8_lossy(&run.stderr);
    let canon_project =
        normalize_canonical_path(fs::canonicalize(&project).expect("canon"));
    let canon_real = join_segments(
        &canon_project,
        &[".auxiliary", "configuration", "doxite", "general.toml"],
    );
    let legacy_real = join_segments(
        &canon_project,
        &[".auxiliary", "configuration", "website.toml"],
    );
    assert!(
        stderr.contains(&canon_real.display().to_string()),
        "stderr warning must include canonical path: {stderr}"
    );
    assert!(
        stderr.contains(&legacy_real.display().to_string()),
        "stderr warning must include legacy path: {stderr}"
    );
    assert!(project.join(".auxiliary/artifacts/website/canon").is_dir());

    // Explicit --configuration short-circuits both and emits no legacy warning.
    let explicit = temp.path().join("explicit.toml");
    fs::write(
        &explicit,
        "[tracks.exp]\ntag-namespace = \"v*\"\nselector = \"latest-final\"\n\
         alias = \"exp\"\n",
    )
    .expect("w");
    let run_exp = run_doxite_cli(
        &project,
        &temp,
        &[
            "update",
            "v1.1.0",
            "--project-anchor",
            project.to_str().expect("utf8"),
            "--configuration",
            explicit.to_str().expect("utf8"),
        ],
    );
    assert!(run_exp.status.success());
    assert!(project.join(".auxiliary/artifacts/website/exp").is_dir());
    assert!(
        !String::from_utf8_lossy(&run_exp.stderr).contains("ignoring legacy")
    );
}

#[test]
fn gate_revalidates_resolved_config_selection_against_higher_tier_arrival() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("cfg-drift");
    fs::create_dir_all(project.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir");
    fs::write(
        project.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html></html>",
    )
    .expect("w");

    let legacy = project.join(".auxiliary/configuration/website.toml");
    fs::create_dir_all(legacy.parent().expect("p")).expect("mkdir");
    fs::write(
        &legacy,
        "[tracks.stable]\ntag-namespace = \"v*\"\nselector = \"latest-final\"\n\
         alias = \"stable\"\n",
    )
    .expect("w");

    // Plan binds legacy website.toml.
    let plan =
        plan_update(&base_request(&project, &temp, "v1.0.0")).expect("plan");

    // Before Gate runs, higher-priority doxite/general.toml appears!
    let canonical =
        project.join(".auxiliary/configuration/doxite/general.toml");
    fs::create_dir_all(canonical.parent().expect("p")).expect("mkdir");
    fs::write(
        &canonical,
        "[tracks.custom]\ntag-namespace = \"v*\"\nselector = \"latest-final\"\n\
         alias = \"custom\"\n",
    )
    .expect("w");

    let err = apply_update(plan)
        .expect_err("appearing higher-tier config must trigger BaselineDrift");
    assert!(matches!(err, DoxiteError::BaselineDrift { .. }));
}

#[test]
fn interleaved_two_plan_use_extant_refuses_local_overwrite_via_baseline_drift()
{
    let temp = TempDir::new().expect("tempdir");
    let (work, _bare) = init_repo_with_origin(&temp);
    fs::create_dir_all(work.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir");
    fs::write(
        work.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html>v1</html>",
    )
    .expect("w");
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-m", "v1"]);
    git_ok(&work, &["tag", "v1.0.0"]);

    // Publish initial v1.0.0 to origin/publication.
    let mut seed_req = base_request(&work, &temp, "v1.0.0");
    seed_req.production = true;
    seed_req.use_extant = true;
    update(&seed_req).expect("seed remote");

    // Plan A and Plan B both start with --use-extant against the SAME remote SHA and local archive L0.
    let mut req_a = base_request(&work, &temp, "v1.1.0");
    req_a.use_extant = true;
    let mut req_b = base_request(&work, &temp, "v1.2.0");
    req_b.use_extant = true;

    let plan_a = plan_update(&req_a).expect("plan A");
    let plan_b = plan_update(&req_b).expect("plan B");
    let plan_b_fetched = plan_b.fetched.as_ref().expect("fetched B");
    let plan_b_ref = plan_b_fetched.plan_ref.clone();
    let plan_b_tdir = plan_b_fetched
        .transport_git_dir()
        .expect("plan B transport git_dir")
        .to_path_buf();

    // Plan A commits local archive L1.
    let out_a = apply_update(plan_a).expect("apply A");
    // Plan A's lock sweep MUST NOT delete Plan B's isolated transport ref!
    assert!(
        run_git(
            &work,
            &[
                "--git-dir",
                plan_b_tdir.to_str().expect("utf8"),
                "show-ref",
                "--verify",
                &plan_b_ref,
            ],
            &[],
            None,
        )
        .expect("git")
        .success,
        "Plan A must never delete Plan B's per-plan fetch ref"
    );

    // Plan B enters Gate and MUST refuse with BaselineDrift without overwriting L1.
    let err_b = apply_update(plan_b)
        .expect_err("interleaved Plan B must refuse with BaselineDrift");
    assert!(matches!(err_b, DoxiteError::BaselineDrift { .. }));
    assert_eq!(
        sha256_file(&out_a.archive_path).expect("sha"),
        out_a.archive_sha256
    );
}

#[test]
fn remote_absence_then_validation_failure_leaves_live_local_state_untouched() {
    let temp = TempDir::new().expect("tempdir");
    let (work, _bare) = init_repo_with_origin(&temp);
    let sphinx = work.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&sphinx).expect("mkdir");
    fs::write(sphinx.join("index.html"), "<html>v1</html>").expect("w");
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-m", "init"]);
    git_ok(&work, &["branch", "publication"]);
    let local_pub_before =
        git_ok(&work, &["rev-parse", "refs/heads/publication"]);

    // Create a local website + archive first.
    let out1 =
        update(&base_request(&work, &temp, "v1.0.0")).expect("local v1");
    let archive_sha_before = out1.archive_sha256.clone();
    let index_before =
        fs::read_to_string(out1.website_dir.join("index.html")).expect("r");

    // Introduce a symlink (or Windows junction) in artifacts so staging
    // validation fails AFTER remote absence is confirmed!
    let external_dir = temp.path().join("outside-symlink-target");
    fs::create_dir_all(&external_dir).expect("mkdir external");
    if !create_file_symlink(
        &sphinx.join("index.html"),
        &sphinx.join("bad-link.html"),
    ) {
        assert!(create_dir_link(&external_dir, &sphinx.join("bad-link-dir")));
    }
    let mut req = base_request(&work, &temp, "v2.0.0");
    req.use_extant = true;
    let err = update(&req).expect_err("symlink must fail validation");
    assert!(matches!(
        err,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));

    // Live local archive, website tree, and local refs/heads/publication MUST remain byte-identical!
    assert_eq!(
        sha256_file(&out1.archive_path).expect("sha"),
        archive_sha_before
    );
    assert_eq!(
        fs::read_to_string(out1.website_dir.join("index.html")).expect("r"),
        index_before
    );
    assert_eq!(
        git_ok(&work, &["rev-parse", "refs/heads/publication"]),
        local_pub_before
    );
}

#[test]
fn failure_between_archive_rename_and_tree_swap_rolls_back_both() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("rollback-proj");
    let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&sphinx).expect("mkdir");
    fs::write(sphinx.join("index.html"), "<html>v1</html>").expect("w");

    let out1 = update(&base_request(&project, &temp, "v1.0.0")).expect("v1");
    let prior_archive_sha = out1.archive_sha256.clone();
    let prior_versions =
        fs::read_to_string(out1.website_dir.join("versions.json")).expect("r");

    fs::write(sphinx.join("index.html"), "<html>v2</html>").expect("w");
    let plan2 = plan_update(&base_request(&project, &temp, "v2.0.0"))
        .expect("plan v2");
    let err = apply_update_with(
        plan2,
        &FailingCommitter {
            fail_archive_step: false,
        },
    )
    .expect_err("Step 2 failure must roll back");
    assert!(matches!(
        err,
        DoxiteError::LocalCommitRollback {
            rollback_error: None,
            ..
        }
    ));

    // Both archive and website tree rolled back cleanly to v1.0.0!
    assert_eq!(
        sha256_file(&out1.archive_path).expect("sha"),
        prior_archive_sha
    );
    assert_eq!(
        fs::read_to_string(out1.website_dir.join("versions.json")).expect("r"),
        prior_versions
    );
}

#[test]
fn independent_local_publication_ref_mutation_does_not_affect_production_push()
{
    let temp = TempDir::new().expect("tempdir");
    let (work, bare) = init_repo_with_origin(&temp);
    let sphinx = work.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&sphinx).expect("mkdir");
    fs::write(sphinx.join("index.html"), "<html>v1</html>").expect("w");
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-m", "v1"]);
    git_ok(&work, &["tag", "v1.0.0"]);

    // Create an unrelated local refs/heads/publication branch pointing to HEAD.
    git_ok(&work, &["branch", "publication"]);
    let local_pub_sha =
        git_ok(&work, &["rev-parse", "refs/heads/publication"]);

    let mut req = base_request(&work, &temp, "v1.0.0");
    req.production = true;
    req.use_extant = true;
    let out = update(&req).expect("production push succeeds");
    let pushed = out.pushed_commit.expect("pushed sha");

    assert_eq!(
        git_ok(&bare, &["rev-parse", "refs/heads/publication"]),
        pushed
    );
    // Local refs/heads/publication was NEVER touched or used as parent!
    assert_eq!(
        git_ok(&work, &["rev-parse", "refs/heads/publication"]),
        local_pub_sha
    );
    assert!(
        git_ok(&bare, &["rev-list", "--parents", "-n", "1", &pushed])
            .split_whitespace()
            .count()
            == 1,
        "confirmed remote absence must create a root commit with no parent"
    );
}

#[test]
fn remote_accepted_local_failure_with_later_advance_and_split_window_survey() {
    let temp = TempDir::new().expect("tempdir");
    let (work, bare) = init_repo_with_origin(&temp);
    let sphinx = work.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&sphinx).expect("mkdir");
    fs::write(sphinx.join("index.html"), "<html>v1</html>").expect("w");
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-m", "v1"]);
    git_ok(&work, &["tag", "v1.0.0"]);

    // Seed local v0.9.0 so we have an older live website tree on disk.
    let out0 = update(&base_request(&work, &temp, "v0.9.0")).expect("v0.9");
    let stale_versions_json =
        fs::read_to_string(out0.website_dir.join("versions.json")).expect("r");

    // Push v1.0.0 in production, injecting a Step 2 failure AFTER archive commit (split window!).
    let mut req1 = base_request(&work, &temp, "v1.0.0");
    req1.production = true;
    req1.use_extant = true;
    let plan1 = plan_update(&req1).expect("plan v1");
    let err = apply_update_with(
        plan1,
        &FailingCommitter {
            fail_archive_step: false,
        },
    )
    .expect_err("local finalization failure after remote push");
    let pushed_v1 = match err {
        DoxiteError::LocalFinalizationAfterRemotePush {
            pushed_commit,
            archive_committed,
            ..
        } => {
            assert!(archive_committed);
            pushed_commit
        },
        other => {
            panic!("expected LocalFinalizationAfterRemotePush, got {other:?}")
        },
    };
    assert_eq!(
        git_ok(&bare, &["rev-parse", "refs/heads/publication"]),
        pushed_v1
    );

    // Split-window check: live website/versions.json still holds v0.9.0,
    // while authoritative website.tar.xz holds v1.0.0 -> local survey MUST report v1.0.0!
    assert_eq!(
        fs::read_to_string(out0.website_dir.join("versions.json")).expect("r"),
        stale_versions_json
    );
    let local_survey = survey(&SurveyRequest {
        project_anchor: Some(work.clone()),
        use_extant: false,
    })
    .expect("split-window local survey");
    assert_eq!(local_survey.latest_version.as_deref(), Some("v1.0.0"));

    // Now delete all local build inputs and advance origin/publication to v2.0.0 from a second clone!
    fs::remove_dir_all(&sphinx).expect("delete build inputs");
    let clone2 = temp.path().join("clone2");
    git_ok(
        temp.path(),
        &[
            "clone",
            bare.to_str().expect("utf8"),
            clone2.to_str().expect("utf8"),
        ],
    );
    git_ok(&clone2, &["config", "user.name", "Doxite Test"]);
    git_ok(&clone2, &["config", "user.email", "test@example.com"]);
    git_ok(&clone2, &["config", "commit.gpgsign", "false"]);
    git_ok(&clone2, &["config", "tag.gpgsign", "false"]);
    fs::create_dir_all(clone2.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir");
    fs::write(
        clone2.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html>v2</html>",
    )
    .expect("w");
    git_ok(&clone2, &["add", "."]);
    git_ok(&clone2, &["commit", "-m", "v2"]);
    git_ok(&clone2, &["tag", "v2.0.0"]);
    let mut req2 = base_request(&clone2, &temp, "v2.0.0");
    req2.production = true;
    req2.use_extant = true;
    let out2 = update(&req2).expect("clone2 publishes v2.0.0");
    let pushed_v2 = out2.pushed_commit.expect("v2 sha");

    // Read-only `survey --use-extant` on `work` (with NO retained build inputs!)
    // observes v2.0.0 without mutating local files, tracking refs, or FETCH_HEAD.
    let _ = run_git(
        &work,
        &["update-ref", "-d", "refs/remotes/origin/publication"],
        &[],
        None,
    );
    let _ = fs::remove_file(work.join(".git/FETCH_HEAD"));
    let archive_before = sha256_file(&out0.archive_path).expect("sha");

    let remote_survey = survey(&SurveyRequest {
        project_anchor: Some(work.clone()),
        use_extant: true,
    })
    .expect("read-only remote survey");
    assert_eq!(remote_survey.latest_version.as_deref(), Some("v2.0.0"));
    assert_eq!(
        sha256_file(&out0.archive_path).expect("sha"),
        archive_before
    );
    assert!(!work.join(".git/FETCH_HEAD").exists());
    assert!(
        !run_git(
            &work,
            &["show-ref", "--verify", "refs/remotes/origin/publication"],
            &[],
            None,
        )
        .expect("git")
        .success
    );
    assert_eq!(
        git_ok(&bare, &["rev-parse", "refs/heads/publication"]),
        pushed_v2
    );
}

#[test]
fn legacy_multifile_parent_out_of_tree_attrs_and_unmaterialized_lfs_refusal() {
    let temp = TempDir::new().expect("tempdir");
    let (work, bare) = init_repo_with_origin(&temp);

    // Seed a legacy emcdproj-style multi-file commit on origin/publication.
    fs::create_dir_all(work.join(".auxiliary/publications")).expect("mkdir");
    fs::write(work.join("unrelated-file-1.txt"), "legacy").expect("w");
    fs::write(work.join("unrelated-file-2.txt"), "legacy").expect("w");
    let seed_site = temp.path().join("seed-site");
    fs::create_dir_all(seed_site.join("v0.1.0/sphinx-html")).expect("mkdir");
    fs::write(
        seed_site.join("v0.1.0/sphinx-html/index.html"),
        "<html>0.1</html>",
    )
    .expect("w");
    fs::write(
        seed_site.join("versions.json"),
        r#"{"versions":{"v0.1.0":["sphinx-html"]},"latest_version":"v0.1.0"}"#,
    )
    .expect("w");
    pack_deterministic_archive(
        &seed_site,
        &work.join(".auxiliary/publications/website.tar.xz"),
        ArchiveFormat::TarXz,
    )
    .expect("pack legacy");
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-m", "legacy multi-file publication"]);
    let legacy_pub_sha = git_ok(&work, &["rev-parse", "HEAD"]);
    git_ok(
        &work,
        &[
            "push",
            "origin",
            &format!("{legacy_pub_sha}:refs/heads/publication"),
        ],
    );

    // Now publish v0.2.0 with doxite: parent MUST be legacy_pub_sha, tree MUST be minimal,
    // and retained v0.1.0 MUST be preserved inside website.tar.xz!
    fs::remove_file(work.join(".auxiliary/publications/website.tar.xz"))
        .expect("rm");
    fs::create_dir_all(work.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir");
    fs::write(
        work.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html>0.2</html>",
    )
    .expect("w");
    git_ok(&work, &["tag", "v0.2.0"]);
    let mut req = base_request(&work, &temp, "v0.2.0");
    req.production = true;
    req.use_extant = true;
    let out = update(&req).expect("extend legacy multi-file publication");
    let new_sha = out.pushed_commit.expect("sha");
    assert!(out.versions.contains_key("v0.1.0"));
    assert!(out.versions.contains_key("v0.2.0"));
    assert_eq!(
        git_ok(&bare, &["rev-parse", &format!("{new_sha}^")]),
        legacy_pub_sha
    );
    assert_eq!(
        git_ok(&bare, &["ls-tree", "-r", "--name-only", &new_sha]),
        ".auxiliary/publications/website.tar.xz"
    );

    // Out-of-tree .git/info/attributes altering filter MUST fail closed!
    let info_attrs = work.join(".git/info/attributes");
    fs::write(&info_attrs, "*.tar.xz filter=lfs\n").expect("write info attrs");
    git_ok(&work, &["tag", "v0.3.0"]);
    let mut req3 = base_request(&work, &temp, "v0.3.0");
    req3.production = true;
    req3.use_extant = true;
    let attr_err = update(&req3)
        .expect_err("out-of-tree .git/info/attributes must fail closed");
    assert!(matches!(
        attr_err,
        DoxiteError::UnsupportedAttributesLayout { .. }
    ));
    fs::write(&info_attrs, "").expect("clear info attrs");

    // Unmaterialized LFS pointer on origin/publication (missing object) MUST fail closed!
    let ptr = b"version https://git-lfs.github.com/spec/v1\n\
oid sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff\n\
size 12345\n";
    let ptr_blob = run_git(
        &work,
        &["hash-object", "-w", "--no-filters", "--stdin"],
        &[],
        Some(ptr),
    )
    .expect("hash")
    .stdout_trimmed();
    let idx_file = temp.path().join("ptr-idx");
    let idx_env = [("GIT_INDEX_FILE", idx_file.to_str().expect("utf8"))];
    assert!(
        run_git(
            &work,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!(
                    "100644,{ptr_blob},.auxiliary/publications/website.tar.xz"
                ),
            ],
            &idx_env,
            None,
        )
        .expect("git")
        .success
    );
    let ptr_tree = run_git(&work, &["write-tree"], &idx_env, None)
        .expect("git")
        .stdout_trimmed();
    let ptr_commit =
        git_ok(&work, &["commit-tree", &ptr_tree, "-m", "dangling lfs ptr"]);
    git_ok(
        &work,
        &[
            "push",
            "--force",
            "origin",
            &format!("{ptr_commit}:refs/heads/publication"),
        ],
    );
    let mut req_lfs = base_request(&work, &temp, "v0.4.0");
    req_lfs.use_extant = true;
    let lfs_err = plan_update(&req_lfs)
        .expect_err("unmaterialized LFS pointer must fail");
    assert!(matches!(
        lfs_err,
        DoxiteError::LfsMaterializationFailed { .. }
    ));
}
