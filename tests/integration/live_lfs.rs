//! Real `git-lfs` round-trip and upload-failure tests behind `--features live-lfs`.

use std::{fs, path::Path};

use doxite::{
    DoxiteError, PUBLICATION_ARCHIVE_REPO_PATH, SurveyRequest,
    parse_lfs_pointer, read_archive_member, run_git, sha256_file, survey,
    update,
};
use tempfile::TempDir;

use crate::helpers::{base_request, git_ok};

fn init_file_url_lfs_repo(
    temp: &TempDir,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let bare = temp.path().join("origin.git");
    let pub_work = temp.path().join("publisher");
    fs::create_dir_all(&bare).expect("mkdir bare");
    fs::create_dir_all(&pub_work).expect("mkdir publisher");
    git_ok(&bare, &["init", "--bare"]);
    git_ok(&pub_work, &["init"]);
    git_ok(&pub_work, &["config", "user.name", "Doxite Test"]);
    git_ok(&pub_work, &["config", "user.email", "test@example.com"]);
    git_ok(&pub_work, &["config", "commit.gpgsign", "false"]);
    git_ok(&pub_work, &["config", "tag.gpgsign", "false"]);
    let file_url = format!("file://{}", bare.display());
    git_ok(&pub_work, &["remote", "add", "origin", &file_url]);
    (pub_work, bare)
}

fn assert_git_lfs_present(cwd: &Path) {
    let out = run_git(cwd, &["lfs", "version"], &[], None).expect("spawn git");
    assert!(
        out.success,
        "live-lfs feature requires git-lfs to be installed and executable: {}",
        out.stderr
    );
}

#[test]
fn live_lfs_round_trip_without_pre_push_hook_and_clean_consumer_clone() {
    let temp = TempDir::new().expect("tempdir");
    let (publisher, bare) = init_file_url_lfs_repo(&temp);
    assert_git_lfs_present(&publisher);

    // Explicitly verify publisher has NO git-lfs pre-push hook installed.
    let pre_push_hook = publisher.join(".git/hooks/pre-push");
    if pre_push_hook.exists() {
        fs::remove_file(&pre_push_hook).expect("remove pre-push hook");
    }
    assert!(!pre_push_hook.exists());

    // Configure LFS filter in committed .gitattributes.
    fs::write(
        publisher.join(".gitattributes"),
        "*.tar.xz filter=lfs diff=lfs merge=lfs -text\n",
    )
    .expect("write .gitattributes");
    fs::create_dir_all(publisher.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir docs");
    fs::write(
        publisher.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html><body>LFS Round Trip v1.0.0</body></html>",
    )
    .expect("write docs");
    git_ok(&publisher, &["add", ".gitattributes"]);
    git_ok(&publisher, &["commit", "-m", "Add LFS .gitattributes"]);
    git_ok(&publisher, &["push", "origin", "HEAD:refs/heads/master"]);
    git_ok(&publisher, &["tag", "v1.0.0"]);

    // Publish v1.0.0 with --production (must clean, verify pointer, upload via
    // `git lfs push --object-id`, and push pointer commit without pre-push hook).
    let mut req1 = base_request(&publisher, &temp, "v1.0.0");
    req1.production = true;
    req1.use_extant = true;
    let out1 = update(&req1).expect("publish LFS v1.0.0");
    let sha1 = out1.pushed_commit.expect("pushed sha1");

    // Verify bare remote holds an LFS pointer (NOT raw archive) + .gitattributes.
    let tree_files = git_ok(&bare, &["ls-tree", "-r", "--name-only", &sha1]);
    let mut files: Vec<&str> = tree_files.lines().collect();
    files.sort_unstable();
    assert_eq!(files, vec![PUBLICATION_ARCHIVE_REPO_PATH, ".gitattributes"]);
    let blob = run_git(
        &bare,
        &[
            "cat-file",
            "blob",
            &format!("{sha1}:{PUBLICATION_ARCHIVE_REPO_PATH}"),
        ],
        &[],
        None,
    )
    .expect("cat-file");
    assert!(blob.success);
    let pointer = parse_lfs_pointer(&blob.stdout)
        .expect("remote blob must be a valid Git LFS v1 pointer");
    assert_eq!(pointer.oid, out1.archive_sha256);

    // Clean separate consumer clone with an empty LFS cache reads it back byte-identically!
    let consumer = temp.path().join("clean-consumer");
    let file_url = format!("file://{}", bare.display());
    git_ok(
        temp.path(),
        &["clone", &file_url, consumer.to_str().expect("utf8")],
    );
    git_ok(&consumer, &["config", "user.name", "Consumer"]);
    git_ok(&consumer, &["config", "user.email", "consumer@example.com"]);
    git_ok(&consumer, &["config", "commit.gpgsign", "false"]);
    git_ok(&consumer, &["config", "tag.gpgsign", "false"]);
    assert!(
        !consumer.join(".git/lfs/objects").exists(),
        "consumer must start with an empty LFS cache"
    );

    // Read-only survey --use-extant materializes the LFS archive cleanly.
    let surveyed = survey(&SurveyRequest {
        project_anchor: Some(consumer.clone()),
        use_extant: true,
    })
    .expect("consumer survey --use-extant");
    assert_eq!(surveyed.latest_version.as_deref(), Some("v1.0.0"));

    // Consumer publishes v1.1.0 extending the LFS-materialized v1.0.0 archive!
    fs::create_dir_all(consumer.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir docs");
    fs::write(
        consumer.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html><body>LFS Round Trip v1.1.0</body></html>",
    )
    .expect("write docs");
    git_ok(&consumer, &["tag", "v1.1.0"]);
    let mut req2 = base_request(&consumer, &temp, "v1.1.0");
    req2.production = true;
    req2.use_extant = true;
    let out2 = update(&req2).expect("consumer publishes v1.1.0 over LFS");
    assert!(out2.versions.contains_key("v1.0.0"));
    assert!(out2.versions.contains_key("v1.1.0"));
    let v1_html = read_archive_member(
        &out2.archive_path,
        "v1.0.0/sphinx-html/index.html",
    )
    .expect("read v1.0.0 from extended archive");
    assert_eq!(
        v1_html.as_deref(),
        Some(b"<html><body>LFS Round Trip v1.0.0</body></html>".as_slice())
    );
}

#[test]
fn live_lfs_upload_failure_aborts_before_advancing_remote_publication_ref() {
    let temp = TempDir::new().expect("tempdir");
    let (publisher, bare) = init_file_url_lfs_repo(&temp);
    assert_git_lfs_present(&publisher);

    fs::write(
        publisher.join(".gitattributes"),
        "*.tar.xz filter=lfs diff=lfs merge=lfs -text\n",
    )
    .expect("write .gitattributes");
    fs::create_dir_all(publisher.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir docs");
    fs::write(
        publisher.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html>v1</html>",
    )
    .expect("write");
    git_ok(&publisher, &["add", ".gitattributes"]);
    git_ok(&publisher, &["commit", "-m", "init"]);
    git_ok(&publisher, &["tag", "v1.0.0"]);

    // Seed valid v1.0.0 first.
    let mut req1 = base_request(&publisher, &temp, "v1.0.0");
    req1.production = true;
    req1.use_extant = true;
    let out1 = update(&req1).expect("seed v1.0.0");
    let sha1 = out1.pushed_commit.expect("sha1");
    let local_archive_sha_before =
        sha256_file(&out1.archive_path).expect("sha");

    // Break LFS push target by pointing lfs.url to an unreachable local port
    // (remote Git URL stays intact so only LFS upload fails!).
    git_ok(
        &publisher,
        &[
            "config",
            "lfs.url",
            "http://127.0.0.1:1/unreachable.git/info/lfs",
        ],
    );
    git_ok(&publisher, &["tag", "v1.1.0"]);
    fs::write(
        publisher.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html>v1.1</html>",
    )
    .expect("write v1.1");

    // Note: fetching baseline v1.0.0 already has the object cached locally in
    // publisher's `.git/lfs/objects`, while uploading NEW v1.1.0 payload MUST fail!
    let mut req2 = base_request(&publisher, &temp, "v1.1.0");
    req2.production = true;
    req2.use_extant = true;
    let err = update(&req2).expect_err("broken lfs.url must fail LFS upload");
    assert!(
        matches!(err, DoxiteError::LfsUploadFailed { .. }),
        "expected LfsUploadFailed, got {err:?}"
    );

    // Remote origin/publication AND live local archive MUST remain untouched!
    assert_eq!(
        git_ok(&bare, &["rev-parse", "refs/heads/publication"]),
        sha1
    );
    assert_eq!(
        sha256_file(&out1.archive_path).expect("sha"),
        local_archive_sha_before
    );
}

#[test]
fn live_lfs_remote_origin_lfsurl_round_trip_and_split_lfspushurl_refusal() {
    use std::process::Command;

    let temp = TempDir::new().expect("tempdir");
    let (publisher, bare_git) = init_file_url_lfs_repo(&temp);
    assert_git_lfs_present(&publisher);

    // Separate bare repository acting strictly as the configured LFS endpoint.
    let bare_lfs = temp.path().join("lfs-endpoint.git");
    fs::create_dir_all(&bare_lfs).expect("mkdir bare_lfs");
    git_ok(&bare_lfs, &["init", "--bare"]);
    let lfs_endpoint_url = format!("file://{}", bare_lfs.display());
    git_ok(
        &publisher,
        &["config", "remote.origin.lfsurl", &lfs_endpoint_url],
    );

    let pre_push_hook = publisher.join(".git/hooks/pre-push");
    if pre_push_hook.exists() {
        fs::remove_file(&pre_push_hook).expect("remove pre-push hook");
    }

    fs::write(
        publisher.join(".gitattributes"),
        "*.tar.xz filter=lfs diff=lfs merge=lfs -text\n",
    )
    .expect("write .gitattributes");
    fs::create_dir_all(publisher.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir docs");
    fs::write(
        publisher.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html><body>Custom LFS Endpoint v1.0.0</body></html>",
    )
    .expect("write docs");
    git_ok(&publisher, &["add", ".gitattributes"]);
    git_ok(&publisher, &["commit", "-m", "Add LFS .gitattributes"]);
    git_ok(&publisher, &["push", "origin", "HEAD:refs/heads/master"]);
    git_ok(&publisher, &["tag", "v1.0.0"]);

    // Run real CLI to publish under remote.origin.lfsurl.
    let cli_out = Command::new(env!("CARGO_BIN_EXE_doxite"))
        .args([
            "update",
            "v1.0.0",
            "--production",
            "--project-anchor",
            publisher.to_str().expect("utf8"),
        ])
        .current_dir(&publisher)
        .env("XDG_CONFIG_HOME", temp.path().join("xdg-cfg"))
        .env("XDG_DATA_HOME", temp.path().join("xdg-data"))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_PREFIX")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .expect("run doxite");
    assert!(
        cli_out.status.success(),
        "doxite --production with remote.origin.lfsurl must succeed: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );

    let sha1 = git_ok(&bare_git, &["rev-parse", "refs/heads/publication"]);
    let blob = run_git(
        &bare_git,
        &[
            "cat-file",
            "blob",
            &format!("{sha1}:{PUBLICATION_ARCHIVE_REPO_PATH}"),
        ],
        &[],
        None,
    )
    .expect("cat-file");
    assert!(blob.success);
    let pointer = parse_lfs_pointer(&blob.stdout)
        .expect("remote blob must be a valid Git LFS v1 pointer");
    let obj_rel = format!(
        "lfs/objects/{}/{}/{}",
        &pointer.oid[0..2],
        &pointer.oid[2..4],
        pointer.oid
    );
    assert!(
        bare_lfs.join(&obj_rel).is_file(),
        "LFS payload MUST be uploaded to configured remote.origin.lfsurl store"
    );
    assert!(
        !bare_git.join(&obj_rel).exists(),
        "LFS payload MUST NOT silently fall back to default Git repo store"
    );

    // Clean empty-cache consumer with the same remote.origin.lfsurl reads back
    // via real `git lfs fetch origin refs/remotes/origin/publication` AND
    // `doxite survey --use-extant`.
    let consumer = temp.path().join("consumer-custom-lfs");
    let git_url = format!("file://{}", bare_git.display());
    git_ok(
        temp.path(),
        &["clone", &git_url, consumer.to_str().expect("utf8")],
    );
    git_ok(
        &consumer,
        &["config", "remote.origin.lfsurl", &lfs_endpoint_url],
    );
    assert!(
        !consumer.join(".git/lfs/objects").exists(),
        "consumer must start with an empty LFS cache"
    );
    // First prove doxite's own read-only survey fetches from remote.origin.lfsurl
    // with an empty LFS cache (and leaves consumer/.git/lfs/objects uncreated).
    let surveyed = survey(&SurveyRequest {
        project_anchor: Some(consumer.clone()),
        use_extant: true,
    })
    .expect("consumer survey with remote.origin.lfsurl");
    assert_eq!(surveyed.latest_version.as_deref(), Some("v1.0.0"));
    assert!(
        !consumer.join(".git/lfs/objects").exists(),
        "read-only survey must leave consumer LFS cache untouched"
    );
    // Then prove plain git + git-lfs fetch from the same empty cache succeeds.
    git_ok(&consumer, &["fetch", "origin", "publication"]);
    git_ok(
        &consumer,
        &["lfs", "fetch", "origin", "refs/remotes/origin/publication"],
    );
    assert!(
        consumer.join(".git").join(&obj_rel).is_file(),
        "clean consumer git lfs fetch must materialize payload from lfsurl"
    );

    // Split remote.origin.lfspushurl differing from remote.origin.lfsurl MUST
    // fail closed before any upload or ref advance.
    let other_lfs = temp.path().join("other-lfs.git");
    fs::create_dir_all(&other_lfs).expect("mkdir other_lfs");
    git_ok(&other_lfs, &["init", "--bare"]);
    git_ok(
        &publisher,
        &[
            "config",
            "remote.origin.lfspushurl",
            &format!("file://{}", other_lfs.display()),
        ],
    );
    git_ok(&publisher, &["tag", "v1.1.0"]);
    fs::write(
        publisher.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html><body>Split lfspushurl v1.1.0</body></html>",
    )
    .expect("write v1.1");
    let mut req2 = base_request(&publisher, &temp, "v1.1.0");
    req2.production = true;
    req2.use_extant = true;
    let err = update(&req2)
        .expect_err("split remote.origin.lfspushurl must fail closed");
    assert!(
        matches!(err, DoxiteError::PublicationSourceInvalidity { .. }),
        "expected PublicationSourceInvalidity, got {err:?}"
    );
    assert_eq!(
        git_ok(&bare_git, &["rev-parse", "refs/heads/publication"]),
        sha1,
        "remote publication ref must stay unchanged on split lfspushurl refusal"
    );
    assert!(
        !other_lfs.join("lfs/objects").exists(),
        "split lfspushurl endpoint must receive no uploads"
    );
}

#[test]
fn live_lfs_missing_worktree_lfsconfig_uses_index_and_head_round_trip() {
    use std::process::Command;

    let temp = TempDir::new().expect("tempdir");
    let (publisher, bare_git) = init_file_url_lfs_repo(&temp);
    assert_git_lfs_present(&publisher);

    let bare_lfs = temp.path().join("lfsconfig-store.git");
    fs::create_dir_all(&bare_lfs).expect("mkdir bare_lfs");
    git_ok(&bare_lfs, &["init", "--bare"]);
    let lfs_endpoint_url = format!("file://{}", bare_lfs.display());

    let pre_push_hook = publisher.join(".git/hooks/pre-push");
    if pre_push_hook.exists() {
        fs::remove_file(&pre_push_hook).expect("remove pre-push hook");
    }

    fs::write(
        publisher.join(".gitattributes"),
        "*.tar.xz filter=lfs diff=lfs merge=lfs -text\n",
    )
    .expect("write .gitattributes");
    fs::write(
        publisher.join(".lfsconfig"),
        format!("[lfs]\n\turl = {lfs_endpoint_url}\n"),
    )
    .expect("write .lfsconfig");
    fs::create_dir_all(publisher.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir docs");
    fs::write(
        publisher.join(".auxiliary/artifacts/sphinx-html/index.html"),
        "<html><body>Missing Worktree lfsconfig v1.0.0</body></html>",
    )
    .expect("write docs");
    git_ok(&publisher, &["add", ".gitattributes", ".lfsconfig"]);
    git_ok(&publisher, &["commit", "-m", "Commit .lfsconfig"]);
    git_ok(&publisher, &["push", "origin", "HEAD:refs/heads/master"]);
    git_ok(&publisher, &["tag", "v1.0.0"]);

    // Remove ONLY the publisher's worktree copy of .lfsconfig (still in index
    // and HEAD, matching git-lfs-config(5) fallback order).
    fs::remove_file(publisher.join(".lfsconfig"))
        .expect("remove worktree .lfsconfig");
    assert!(!publisher.join(".lfsconfig").exists());

    let cli_out = Command::new(env!("CARGO_BIN_EXE_doxite"))
        .args([
            "update",
            "v1.0.0",
            "--production",
            "--project-anchor",
            publisher.to_str().expect("utf8"),
        ])
        .current_dir(&publisher)
        .env("XDG_CONFIG_HOME", temp.path().join("xdg-cfg"))
        .env("XDG_DATA_HOME", temp.path().join("xdg-data"))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_PREFIX")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .expect("run doxite");
    assert!(
        cli_out.status.success(),
        "doxite --production with missing worktree .lfsconfig must succeed: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );

    let sha1 = git_ok(&bare_git, &["rev-parse", "refs/heads/publication"]);
    let blob = run_git(
        &bare_git,
        &[
            "cat-file",
            "blob",
            &format!("{sha1}:{PUBLICATION_ARCHIVE_REPO_PATH}"),
        ],
        &[],
        None,
    )
    .expect("cat-file");
    assert!(blob.success);
    let pointer = parse_lfs_pointer(&blob.stdout)
        .expect("remote blob must be a valid Git LFS v1 pointer");
    let obj_rel = format!(
        "lfs/objects/{}/{}/{}",
        &pointer.oid[0..2],
        &pointer.oid[2..4],
        pointer.oid
    );
    assert!(
        bare_lfs.join(&obj_rel).is_file(),
        "LFS payload MUST be uploaded to committed .lfsconfig store"
    );
    assert!(
        !bare_git.join(&obj_rel).exists(),
        "LFS payload MUST NOT fall back to default Git repo store"
    );

    // Clean empty-cache consumer clone inherits committed .lfsconfig: verify
    // plain `git lfs fetch` AND HEAD-only fallback (removed from worktree and
    // index via `git rm --cached .lfsconfig`) both materialize the payload.
    let consumer = temp.path().join("consumer-lfsconfig");
    let git_url = format!("file://{}", bare_git.display());
    git_ok(
        temp.path(),
        &["clone", &git_url, consumer.to_str().expect("utf8")],
    );
    assert!(
        !consumer.join(".git/lfs/objects").exists(),
        "consumer must start with an empty LFS cache"
    );
    fs::remove_file(consumer.join(".lfsconfig"))
        .expect("remove consumer worktree .lfsconfig");
    git_ok(&consumer, &["rm", "--cached", ".lfsconfig"]);
    let surveyed = survey(&SurveyRequest {
        project_anchor: Some(consumer.clone()),
        use_extant: true,
    })
    .expect("consumer survey must fall back to HEAD:.lfsconfig");
    assert_eq!(surveyed.latest_version.as_deref(), Some("v1.0.0"));

    let consumer_plain = temp.path().join("consumer-plain-git-lfs");
    git_ok(
        temp.path(),
        &["clone", &git_url, consumer_plain.to_str().expect("utf8")],
    );
    assert!(!consumer_plain.join(".git/lfs/objects").exists());
    git_ok(&consumer_plain, &["fetch", "origin", "publication"]);
    git_ok(
        &consumer_plain,
        &["lfs", "fetch", "origin", "refs/remotes/origin/publication"],
    );
    assert!(
        consumer_plain.join(".git").join(&obj_rel).is_file(),
        "clean consumer git lfs fetch using committed .lfsconfig must succeed"
    );
}
