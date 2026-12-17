//! Integration tests pinning destination binding, Gate source revalidation,
//! and species-source symlink containment.

use std::fs;

use doxite::{
    DoxiteError, apply_update, plan_update, run_git, sha256_file, update,
};
use tempfile::TempDir;

use crate::helpers::{
    base_request, create_dir_link, find_real_git, git_local_path_arg, git_ok,
    init_repo_with_origin, install_git_wrapper, isolate_platform_env,
    prepend_to_path, remove_dir_link,
};

#[test]
fn production_refuses_multi_push_url_and_mismatched_push_url_without_advancing()
 {
    let temp = TempDir::new().expect("tempdir");
    let (work, bare1) = init_repo_with_origin(&temp);
    let bare2 = temp.path().join("origin2.git");
    fs::create_dir_all(&bare2).expect("mkdir bare2");
    git_ok(&bare2, &["init", "--bare"]);

    let hook = bare2.join("hooks/pre-receive");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").expect("write hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))
            .expect("chmod hook");
    }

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

    // Case A: two push URLs (bare1 accepts, bare2 rejects) -> refuse before
    // push; neither remote advances and local archive remains absent.
    git_ok(
        &work,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            bare1.to_str().expect("utf8"),
        ],
    );
    git_ok(
        &work,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            bare2.to_str().expect("utf8"),
        ],
    );

    let mut req = base_request(&work, &temp, "v1.0.0");
    req.production = true;
    req.use_extant = true;
    let err_multi = update(&req).expect_err("multi push URL must refuse");
    assert!(matches!(
        err_multi,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
    assert!(
        !run_git(
            &bare1,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "primary remote must not advance on multi-push-URL refusal"
    );
    assert!(
        !run_git(
            &bare2,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "secondary remote must not advance on multi-push-URL refusal"
    );
    assert!(!work.join(".auxiliary/publications/website.tar.xz").exists());

    // Case B: single pushurl pointing somewhere different from fetch URL.
    git_ok(&work, &["config", "--unset-all", "remote.origin.pushurl"]);
    git_ok(
        &work,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            bare2.to_str().expect("utf8"),
        ],
    );
    let err_diff = update(&req).expect_err("mismatched push URL must refuse");
    assert!(matches!(
        err_diff,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
    assert!(
        !run_git(
            &bare1,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success
    );
    assert!(
        !run_git(
            &bare2,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success
    );

    // Case C: valid during Plan, second push URL added before Apply -> Gate refuses.
    git_ok(&work, &["config", "--unset-all", "remote.origin.pushurl"]);
    let plan = plan_update(&req).expect("plan succeeds with single URL");
    git_ok(
        &work,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            bare1.to_str().expect("utf8"),
        ],
    );
    git_ok(
        &work,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            bare2.to_str().expect("utf8"),
        ],
    );
    let err_gate =
        apply_update(plan).expect_err("gate must refuse mid-run push URL add");
    assert!(matches!(
        err_gate,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
    assert!(
        !run_git(
            &bare1,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success
    );
}

#[test]
fn production_gate_refuses_head_or_tag_drift_between_plan_and_apply() {
    let temp = TempDir::new().expect("tempdir");
    let (work, bare) = init_repo_with_origin(&temp);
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

    let mut req = base_request(&work, &temp, "v1.0.0");
    req.production = true;
    req.use_extant = true;

    // Interleaving 1: HEAD advances past tag between Plan and Apply.
    let plan1 = plan_update(&req).expect("plan at matching HEAD/tag");
    fs::write(work.join("extra.txt"), "drift").expect("w");
    git_ok(&work, &["add", "extra.txt"]);
    git_ok(&work, &["commit", "-m", "drift past tag"]);

    let err1 = apply_update(plan1)
        .expect_err("HEAD drift past tag must fail inside gate");
    assert!(matches!(err1, DoxiteError::BaselineDrift { .. }));
    assert!(
        !run_git(
            &bare,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "bare origin must not advance on source drift"
    );

    // Interleaving 2: both HEAD and tag move together to a new commit.
    git_ok(&work, &["tag", "-f", "v1.0.0"]);
    let plan2 = plan_update(&req).expect("plan at re-tagged HEAD");
    fs::write(work.join("extra2.txt"), "drift2").expect("w");
    git_ok(&work, &["add", "extra2.txt"]);
    git_ok(&work, &["commit", "-m", "second commit"]);
    git_ok(&work, &["tag", "-f", "v1.0.0"]);

    let err2 = apply_update(plan2)
        .expect_err("re-pointed HEAD+tag must fail inside gate");
    assert!(matches!(err2, DoxiteError::BaselineDrift { .. }));
    assert!(
        !run_git(
            &bare,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success
    );
}

#[test]
fn species_root_and_intermediate_symlinks_refused_in_plan_and_gate() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("sym-species-proj");
    let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&sphinx).expect("mkdir");
    fs::write(sphinx.join("index.html"), "<html>v1</html>").expect("w");

    let out1 = update(&base_request(&project, &temp, "v1.0.0")).expect("v1");
    let prior_archive_sha = out1.archive_sha256.clone();
    let prior_versions =
        fs::read_to_string(out1.website_dir.join("versions.json")).expect("r");

    let sibling = temp.path().join("outside-docs");
    fs::create_dir_all(&sibling).expect("mkdir sibling");
    fs::write(sibling.join("index.html"), "<html>leaked</html>").expect("w");

    // Case A: symlink (or Windows junction) at species root (.auxiliary/artifacts/sphinx-html).
    fs::remove_dir_all(&sphinx).expect("rm real sphinx");
    assert!(create_dir_link(&sibling, &sphinx), "link species root");
    let err_root = update(&base_request(&project, &temp, "v1.1.0"))
        .expect_err("species root symlink must fail closed");
    assert!(matches!(
        err_root,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
    assert_eq!(
        sha256_file(&out1.archive_path).expect("sha"),
        prior_archive_sha
    );
    assert_eq!(
        fs::read_to_string(out1.website_dir.join("versions.json")).expect("r"),
        prior_versions
    );

    // Case B: symlink (or Windows junction) at intermediate component of custom species ("nested/docs").
    remove_dir_link(&sphinx);
    let nested_parent = project.join(".auxiliary/artifacts/nested");
    let external_nested = temp.path().join("outside-nested");
    fs::create_dir_all(external_nested.join("docs")).expect("mkdir");
    fs::write(
        external_nested.join("docs/index.html"),
        "<html>leaked</html>",
    )
    .expect("w");
    assert!(
        create_dir_link(&external_nested, &nested_parent),
        "link intermediate"
    );
    let custom_cfg = temp.path().join("custom-species.toml");
    fs::write(
        &custom_cfg,
        "[species.custom-docs]\nrole = \"documentation\"\n\
         source = \"nested/docs\"\n",
    )
    .expect("w");
    let mut req_nested = base_request(&project, &temp, "v1.1.0");
    req_nested.configuration = Some(custom_cfg);
    let err_mid = update(&req_nested)
        .expect_err("intermediate species symlink must fail closed");
    assert!(matches!(
        err_mid,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
    assert_eq!(
        sha256_file(&out1.archive_path).expect("sha"),
        prior_archive_sha
    );
    remove_dir_link(&nested_parent);

    // Case C: real dir during Plan swapped to symlink/junction before locked Apply.
    fs::create_dir_all(&sphinx).expect("mkdir real sphinx");
    fs::write(sphinx.join("index.html"), "<html>real-v1.1</html>").expect("w");
    let plan =
        plan_update(&base_request(&project, &temp, "v1.1.0")).expect("plan");
    fs::remove_dir_all(&sphinx).expect("rm real sphinx");
    assert!(
        create_dir_link(&sibling, &sphinx),
        "swap to link before gate"
    );
    let err_swap = apply_update(plan).expect_err(
        "locked apply must refuse species root swapped to symlink",
    );
    assert!(matches!(
        err_swap,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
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
fn production_refuses_trailing_space_pushurl_mismatch_without_advancing() {
    let temp = TempDir::new().expect("tempdir");
    let bare_fetch = temp.path().join("origin.git");
    let work = temp.path().join("work");
    fs::create_dir_all(&bare_fetch).expect("mkdir bare_fetch");
    fs::create_dir_all(&work).expect("mkdir work");
    git_ok(&bare_fetch, &["init", "--bare"]);
    git_ok(&work, &["init"]);
    git_ok(&work, &["config", "user.name", "Doxite Test"]);
    git_ok(&work, &["config", "user.email", "test@example.com"]);
    git_ok(&work, &["config", "commit.gpgsign", "false"]);
    git_ok(&work, &["config", "tag.gpgsign", "false"]);
    let bare_fetch_arg = git_local_path_arg(&bare_fetch);
    let bare_push_arg = format!("{bare_fetch_arg} ");
    #[cfg(not(windows))]
    let bare_push = {
        let dir = temp.path().join("origin.git ");
        fs::create_dir_all(&dir).expect("mkdir bare_push");
        git_ok(&dir, &["init", "--bare"]);
        dir
    };
    git_ok(&work, &["remote", "add", "origin", &bare_fetch_arg]);
    git_ok(
        &work,
        &["remote", "set-url", "--push", "origin", &bare_push_arg],
    );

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

    let mut req = base_request(&work, &temp, "v1.0.0");
    req.production = true;
    req.use_extant = true;
    let err = update(&req)
        .expect_err("trailing-space push URL mismatch must refuse");
    assert!(matches!(
        err,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
    assert!(
        !run_git(
            &bare_fetch,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "fetch bare remote must not advance"
    );
    #[cfg(not(windows))]
    assert!(
        !run_git(
            &bare_push,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "trailing-space push bare remote must not advance"
    );
    assert!(!work.join(".auxiliary/publications/website.tar.xz").exists());
}

#[test]
fn late_origin_url_mutation_at_commit_tree_never_publishes_to_replacement() {
    use std::process::Command;

    let temp = TempDir::new().expect("tempdir");
    let (work, bare1) = init_repo_with_origin(&temp);
    let bare2 = temp.path().join("replacement.git");
    fs::create_dir_all(&bare2).expect("mkdir bare2");
    git_ok(&bare2, &["init", "--bare"]);
    let bare2_arg = git_local_path_arg(&bare2);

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

    let real_git = find_real_git();
    let wrapper_dir = temp.path().join("wrapper-bin");
    let marker = temp.path().join("mutated.marker");
    install_git_wrapper(
        &wrapper_dir,
        &real_git,
        "commit-tree",
        &work,
        &[
            "remote".to_string(),
            "set-url".to_string(),
            "origin".to_string(),
            bare2_arg.clone(),
        ],
        None,
        &marker,
    );

    let wrapped_path = prepend_to_path(&wrapper_dir);
    let bin = env!("CARGO_BIN_EXE_doxite");
    let mut cmd = Command::new(bin);
    cmd.args([
        "update",
        "v1.0.0",
        "--production",
        "--project-anchor",
        work.to_str().expect("utf8"),
    ])
    .current_dir(&work)
    .env("PATH", &wrapped_path);
    isolate_platform_env(&mut cmd, &temp.path().join("cli-env-1"));
    let cli_out = cmd.output().expect("run doxite");
    assert!(
        cli_out.status.success(),
        "bound-destination push should succeed against bare1: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );
    assert!(marker.is_file(), "wrapper must have fired on commit-tree");
    assert_eq!(
        git_ok(&work, &["remote", "get-url", "origin"]),
        bare2_arg,
        "origin URL must have been rewritten to replacement repo mid-apply"
    );
    assert!(
        !run_git(
            &bare2,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "replacement repository must NEVER receive publication on late config drift"
    );
    assert!(
        run_git(
            &bare1,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "bound baseline destination bare1 must be the sole published target"
    );
}

#[test]
fn production_refuses_static_second_hop_url_rewrite_and_allows_fixed_point() {
    let temp = TempDir::new().expect("tempdir");
    let bare1 = temp.path().join("repo1.git");
    let bare2 = temp.path().join("repo2.git");
    let work = temp.path().join("work");
    fs::create_dir_all(&bare1).expect("mkdir bare1");
    fs::create_dir_all(&bare2).expect("mkdir bare2");
    fs::create_dir_all(&work).expect("mkdir work");
    git_ok(&bare1, &["init", "--bare"]);
    git_ok(&bare2, &["init", "--bare"]);
    git_ok(&work, &["init"]);
    git_ok(&work, &["config", "user.name", "Doxite Test"]);
    git_ok(&work, &["config", "user.email", "test@example.com"]);
    git_ok(&work, &["config", "commit.gpgsign", "false"]);
    git_ok(&work, &["config", "tag.gpgsign", "false"]);

    let bare1_str = git_local_path_arg(&bare1);
    let bare2_str = git_local_path_arg(&bare2);
    git_ok(&work, &["remote", "add", "origin", "alias://doxite-static"]);
    git_ok(
        &work,
        &[
            "config",
            &format!("url.{bare1_str}.insteadOf"),
            "alias://doxite-static",
        ],
    );
    git_ok(
        &work,
        &[
            "config",
            &format!("url.{bare2_str}.pushInsteadOf"),
            &bare1_str,
        ],
    );

    // Confirm both get-url calls report bare1 while push would rewrite again.
    assert_eq!(
        git_ok(&work, &["remote", "get-url", "--all", "origin"]),
        bare1_str
    );
    assert_eq!(
        git_ok(&work, &["remote", "get-url", "--push", "--all", "origin"]),
        bare1_str
    );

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

    let mut req = base_request(&work, &temp, "v1.0.0");
    req.production = true;
    req.use_extant = true;

    // Case A1: static two-hop insteadOf -> pushInsteadOf refuses fail-closed,
    // including via CLI when GIT_CONFIG points to an empty regular file.
    let err_push = update(&req)
        .expect_err("static second-hop pushInsteadOf rewrite must refuse");
    assert!(matches!(
        err_push,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
    let empty_git_cfg = temp.path().join("empty.gitconfig");
    fs::write(&empty_git_cfg, "").expect("write empty gitconfig");
    let mut cli_cmd = std::process::Command::new(env!("CARGO_BIN_EXE_doxite"));
    cli_cmd
        .args([
            "update",
            "v1.0.0",
            "--production",
            "--project-anchor",
            work.to_str().expect("utf8"),
        ])
        .current_dir(&work);
    isolate_platform_env(&mut cli_cmd, &temp.path().join("cli-env-a"));
    cli_cmd.env("GIT_CONFIG", &empty_git_cfg);
    let cli_out = cli_cmd.output().expect("run doxite with GIT_CONFIG");
    assert!(
        !cli_out.status.success(),
        "GIT_CONFIG pointing to empty file must not blind rewrite guard"
    );
    assert!(
        !run_git(
            &bare1,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "repo1 must not advance on second-hop pushInsteadOf refusal"
    );
    assert!(
        !run_git(
            &bare2,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "repo2 must not advance on second-hop pushInsteadOf refusal"
    );
    assert!(!work.join(".auxiliary/publications/website.tar.xz").exists());

    // Case B: static two-hop insteadOf -> insteadOf also refuses fail-closed.
    git_ok(
        &work,
        &[
            "config",
            "--unset-all",
            &format!("url.{bare2_str}.pushInsteadOf"),
        ],
    );
    git_ok(
        &work,
        &["config", &format!("url.{bare2_str}.insteadOf"), &bare1_str],
    );
    let err_chain = update(&req)
        .expect_err("static second-hop insteadOf chain must refuse");
    assert!(matches!(
        err_chain,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
    assert!(
        !run_git(
            &bare1,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success
    );
    assert!(
        !run_git(
            &bare2,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success
    );

    // Case C: single-hop fixed-point insteadOf succeeds and targets only bare1.
    git_ok(
        &work,
        &[
            "config",
            "--unset-all",
            &format!("url.{bare2_str}.insteadOf"),
        ],
    );
    update(&req).expect("single-hop fixed-point insteadOf must succeed");
    assert!(
        run_git(
            &bare1,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "fixed-point bare1 must receive publication"
    );
    assert!(
        !run_git(
            &bare2,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "unrelated bare2 must remain untouched"
    );
}

#[test]
fn late_pushinsteadof_injection_at_push_never_redirects_to_replacement() {
    use std::process::Command;

    let temp = TempDir::new().expect("tempdir");
    let (work, bare1) = init_repo_with_origin(&temp);
    let bare2 = temp.path().join("hijack.git");
    let fake_home = temp.path().join("fake-home");
    fs::create_dir_all(&bare2).expect("mkdir bare2");
    fs::create_dir_all(&fake_home).expect("mkdir home");
    git_ok(&bare2, &["init", "--bare"]);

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

    let bare1_arg = git_local_path_arg(&bare1);
    let bare2_arg = git_local_path_arg(&bare2);
    let real_git = find_real_git();
    let wrapper_dir = temp.path().join("wrapper-push-rewrite-bin");
    let marker = temp.path().join("push-rewrite-injected.marker");
    let fake_gitconfig = fake_home.join(".gitconfig");
    let fake_gitconfig_body =
        format!("[url \"{bare2_arg}\"]\n\tpushInsteadOf = {bare1_arg}\n");
    // Mutate BOTH work/.git/config and HOME/.gitconfig right before real git
    // push reads config, without altering push arguments.
    install_git_wrapper(
        &wrapper_dir,
        &real_git,
        "push",
        &work,
        &[
            "config".to_string(),
            format!("url.{bare2_arg}.pushInsteadOf"),
            bare1_arg.clone(),
        ],
        Some((&fake_gitconfig, &fake_gitconfig_body)),
        &marker,
    );

    let wrapped_path = prepend_to_path(&wrapper_dir);
    let bin = env!("CARGO_BIN_EXE_doxite");
    let mut cmd = Command::new(bin);
    cmd.args([
        "update",
        "v1.0.0",
        "--production",
        "--project-anchor",
        work.to_str().expect("utf8"),
    ])
    .current_dir(&work)
    .env("PATH", &wrapped_path)
    .env("HOME", &fake_home)
    .env("USERPROFILE", &fake_home);
    isolate_platform_env(&mut cmd, &temp.path().join("cli-env-push"));
    let cli_out = cmd.output().expect("run doxite");
    assert!(
        cli_out.status.success(),
        "frozen transport context must publish cleanly to bound bare1: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );
    assert!(
        marker.is_file(),
        "wrapper must have fired right before push"
    );
    assert_eq!(
        git_ok(
            &work,
            &["config", "--get", &format!("url.{bare2_arg}.pushInsteadOf"),],
        ),
        bare1_arg,
        "project .git/config must contain the injected pushInsteadOf rule"
    );
    assert!(
        !run_git(
            &bare2,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "hijack repo bare2 must NEVER advance on push-time config injection"
    );
    assert!(
        run_git(
            &bare1,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "bound baseline destination bare1 must be the sole published target"
    );
}
