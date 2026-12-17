//! Integration tests pinning Windows-safe pre-materialization assembly
//! collisions, rollback-safe read-only checkpoints, and `TransportContext`
//! LFS cache preservation on drop.

use std::{fs, io::Cursor, io::Write, path::Path};

use doxite::{
    ArchiveFormat, DoxiteError, TransportContext, apply_update,
    apply_update_with, pack_deterministic_archive, plan_update,
    read_archive_member, run_git, sha256_file, update,
};
use lzma_rust2::{XzOptions, XzWriter};
use tar::{Builder, EntryType, Header};
use tempfile::TempDir;

use crate::helpers::{
    FailingCommitter, base_request, create_file_symlink, git_ok,
    init_repo_with_origin,
};

fn write_tar_xz(dest: &Path, members: &[(&str, &[u8])]) {
    let mut tar_buf = Vec::new();
    {
        let mut builder = Builder::new(&mut tar_buf);
        for (name, data) in members {
            let mut h = Header::new_gnu();
            h.set_entry_type(EntryType::Regular);
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_mtime(0);
            h.set_cksum();
            builder
                .append_data(&mut h, name, Cursor::new(*data))
                .expect("append tar member");
        }
        builder.finish().expect("finish tar");
    }
    let mut xz_buf = Vec::new();
    {
        let mut w =
            XzWriter::new(&mut xz_buf, XzOptions::with_preset(1)).expect("xz");
        w.write_all(&tar_buf).expect("write xz");
        w.finish().expect("finish xz");
    }
    fs::create_dir_all(dest.parent().expect("parent")).expect("mkdir");
    fs::write(dest, xz_buf).expect("write archive");
}

#[test]
fn retained_vs_new_and_surviving_same_version_collisions_refused_before_mutation()
 {
    let temp = TempDir::new().expect("tempdir");

    // Case A: retained V1.0.0/ vs new v1.0.0/ collides in preflight before any
    // colliding create/copy/delete, leaving prior archive byte-identical.
    {
        let project = temp.path().join("proj-version-case");
        let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
        fs::create_dir_all(&sphinx).expect("mkdir");
        fs::write(sphinx.join("index.html"), "<html>v1</html>").expect("w");

        let archive = project.join(".auxiliary/publications/website.tar.xz");
        write_tar_xz(
            &archive,
            &[
                (
                    "versions.json",
                    br#"{"versions":{"V1.0.0":["sphinx-html"]}}"#,
                ),
                ("V1.0.0/sphinx-html/index.html", b"<html>upper-v1</html>"),
                ("index.html", b"<html>old</html>"),
            ],
        );
        let prior_sha = sha256_file(&archive).expect("sha");

        let cfg = temp.path().join("semver-case-collision.toml");
        fs::write(&cfg, "version-scheme = \"semver\"\n").expect("write cfg");
        let mut req = base_request(&project, &temp, "v1.0.0");
        req.configuration = Some(cfg);
        let err = update(&req)
            .expect_err("retained V1.0.0/ vs new v1.0.0/ must refuse");
        assert!(
            matches!(err, DoxiteError::PublicationSourceInvalidity { .. }),
            "expected PublicationSourceInvalidity, got {err:?}"
        );
        assert_eq!(sha256_file(&archive).expect("sha"), prior_sha);
    }

    // Case B: surviving sibling directory inside the SAME version
    // (`v1.0.0/Guide/`) collides with newly added species `v1.0.0/guide/` on
    // same-version republish (proving replacement exclusion does NOT skip the
    // entire `<version>` subtree!).
    {
        let project = temp.path().join("proj-surviving-sibling");
        let guide_src = project.join(".auxiliary/artifacts/guide");
        fs::create_dir_all(&guide_src).expect("mkdir guide");
        fs::write(guide_src.join("index.html"), "<html>lower-guide</html>")
            .expect("w");

        let cfg = temp.path().join("guide-species.toml");
        fs::write(
            &cfg,
            "[species.guide]\nrole = \"documentation\"\nsource = \"guide\"\n",
        )
        .expect("write cfg");

        let archive = project.join(".auxiliary/publications/website.tar.xz");
        write_tar_xz(
            &archive,
            &[
                ("versions.json", br#"{"versions":{"v1.0.0":["Guide"]}}"#),
                ("v1.0.0/Guide/index.html", b"<html>surviving-Guide</html>"),
                ("index.html", b"<html>old</html>"),
            ],
        );
        let prior_sha = sha256_file(&archive).expect("sha");

        let mut req = base_request(&project, &temp, "v1.0.0");
        req.configuration = Some(cfg);
        let err = update(&req).expect_err(
            "surviving v1.0.0/Guide/ vs new v1.0.0/guide/ must refuse",
        );
        assert!(
            matches!(err, DoxiteError::PublicationSourceInvalidity { .. }),
            "expected PublicationSourceInvalidity, got {err:?}"
        );
        assert_eq!(sha256_file(&archive).expect("sha"), prior_sha);
    }

    // Case C: retained Guide.html vs new guide.html (and retained Index.html
    // vs generated index.html) refuse before any copy/delete mutates staging.
    {
        let project = temp.path().join("proj-retained-file-case");
        let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
        fs::create_dir_all(&sphinx).expect("mkdir");
        fs::write(sphinx.join("index.html"), "<html>v1</html>").expect("w");
        fs::write(sphinx.join("guide.html"), "<html>lower-guide</html>")
            .expect("w");

        let archive = project.join(".auxiliary/publications/website.tar.xz");
        write_tar_xz(
            &archive,
            &[
                ("versions.json", br#"{"versions":{}}"#),
                ("Index.html", b"<html>upper-index</html>"),
            ],
        );
        let prior_sha = sha256_file(&archive).expect("sha");

        let err = update(&base_request(&project, &temp, "v1.0.0"))
            .expect_err("retained Index.html vs new index.html must refuse");
        assert!(
            matches!(err, DoxiteError::PublicationSourceInvalidity { .. }),
            "expected PublicationSourceInvalidity, got {err:?}"
        );
        assert_eq!(sha256_file(&archive).expect("sha"), prior_sha);

        // Also pin surviving version-root file `v1.0.0/Coverage.svg` colliding
        // with newly generated `v1.0.0/coverage.svg` before mutation.
        let project2 = temp.path().join("proj-retained-coverage-case");
        let cov = project2.join(".auxiliary/artifacts/coverage-pytest");
        fs::create_dir_all(&cov).expect("mkdir cov");
        fs::write(
            cov.join("coverage.xml"),
            r#"<?xml version="1.0" ?><coverage line-rate="0.9"></coverage>"#,
        )
        .expect("write cov");
        let archive2 = project2.join(".auxiliary/publications/website.tar.xz");
        write_tar_xz(
            &archive2,
            &[
                ("versions.json", br#"{"versions":{"v1.0.0":[]}}"#),
                ("v1.0.0/Coverage.svg", b"<svg>old</svg>"),
                ("index.html", b"<html>old</html>"),
            ],
        );
        let prior_sha2 = sha256_file(&archive2).expect("sha2");
        let err2 = update(&base_request(&project2, &temp, "v1.0.0"))
            .expect_err(
                "retained v1.0.0/Coverage.svg vs new coverage.svg must refuse",
            );
        assert!(
            matches!(err2, DoxiteError::PublicationSourceInvalidity { .. }),
            "expected PublicationSourceInvalidity, got {err2:?}"
        );
        assert_eq!(sha256_file(&archive2).expect("sha2"), prior_sha2);
    }

    // Case D: retained Guide.html inside surviving same-version root vs new
    // coverage.svg / surviving species vs exact-spelling replacement positive
    // control (republish exact `v1.0.0/sphinx-html` and refresh `stable` alias
    // from `v1.0.0` to `v1.1.0` both succeed cleanly!).
    {
        let project = temp.path().join("proj-exact-replacement-ok");
        let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
        fs::create_dir_all(&sphinx).expect("mkdir");
        fs::write(sphinx.join("index.html"), "<html>v1-exact</html>")
            .expect("w");

        let out1 =
            update(&base_request(&project, &temp, "v1.0.0")).expect("v1");
        assert_eq!(
            out1.track_versions.get("stable").map(String::as_str),
            Some("v1.0.0")
        );

        // Intentional exact-spelling republish of v1.0.0/sphinx-html succeeds.
        let out_repub = update(&base_request(&project, &temp, "v1.0.0"))
            .expect("exact-spelling republish must succeed");
        assert_eq!(out_repub.versions, out1.versions);
        assert_eq!(
            read_archive_member(
                &out_repub.archive_path,
                "v1.0.0/sphinx-html/index.html"
            )
            .expect("read republished v1"),
            Some(b"<html>v1-exact</html>".to_vec())
        );

        // Intentional track alias refresh (stable: v1.0.0 -> v1.1.0) succeeds.
        fs::write(sphinx.join("index.html"), "<html>v1.1-exact</html>")
            .expect("w");
        let out2 = update(&base_request(&project, &temp, "v1.1.0"))
            .expect("exact-spelling alias refresh must succeed");
        assert_eq!(
            out2.track_versions.get("stable").map(String::as_str),
            Some("v1.1.0")
        );
        assert_eq!(
            read_archive_member(
                &out2.archive_path,
                "stable/sphinx-html/index.html"
            )
            .expect("read stable"),
            Some(b"<html>v1.1-exact</html>".to_vec())
        );
    }
}

#[test]
fn readonly_live_archive_restores_metadata_on_step1_and_step2_failures_and_never_touches_symlinks()
 {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("proj-readonly");
    let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&sphinx).expect("mkdir");
    fs::write(sphinx.join("index.html"), "<html>v1</html>").expect("w");

    let out1 =
        update(&base_request(&project, &temp, "v1.0.0")).expect("seed v1");
    let archive_path = out1.archive_path.clone();
    let v1_sha = out1.archive_sha256.clone();
    let v1_index =
        fs::read_to_string(out1.website_dir.join("index.html")).expect("read");

    // Mark live archive read-only.
    let mut perms = fs::metadata(&archive_path).expect("meta").permissions();
    perms.set_readonly(true);
    fs::set_permissions(&archive_path, perms).expect("set readonly");
    assert!(
        fs::metadata(&archive_path)
            .expect("meta")
            .permissions()
            .readonly()
    );

    // 1. Step-1 commit_archive failure MUST restore readonly = true and keep
    //    live archive bytes intact.
    fs::write(sphinx.join("index.html"), "<html>v2-step1-fail</html>")
        .expect("w");
    let plan1 =
        plan_update(&base_request(&project, &temp, "v2.0.0")).expect("plan1");
    let err1 = apply_update_with(
        plan1,
        &FailingCommitter {
            fail_archive_step: true,
        },
    )
    .expect_err("Step-1 failure must error");
    assert!(matches!(err1, DoxiteError::Io { .. }));
    assert_eq!(sha256_file(&archive_path).expect("sha"), v1_sha);
    assert!(
        fs::metadata(&archive_path)
            .expect("meta")
            .permissions()
            .readonly(),
        "Step-1 failure MUST restore readonly = true on live archive"
    );

    // 2. Step-2 swap_website_tree failure MUST roll back prior archive bytes,
    //    restore readonly = true, and restore live website tree.
    let plan2 =
        plan_update(&base_request(&project, &temp, "v2.0.0")).expect("plan2");
    let err2 = apply_update_with(
        plan2,
        &FailingCommitter {
            fail_archive_step: false,
        },
    )
    .expect_err("Step-2 failure must roll back");
    assert!(
        matches!(
            err2,
            DoxiteError::LocalCommitRollback {
                rollback_error: None,
                ..
            }
        ),
        "expected clean LocalCommitRollback, got {err2:?}"
    );
    assert_eq!(sha256_file(&archive_path).expect("sha"), v1_sha);
    assert!(
        fs::metadata(&archive_path)
            .expect("meta")
            .permissions()
            .readonly(),
        "Step-2 rollback MUST restore readonly = true on live archive"
    );
    assert_eq!(
        fs::read_to_string(out1.website_dir.join("index.html")).expect("read"),
        v1_index
    );

    // 3. Normal update over a read-only regular archive MUST succeed (clearing
    //    readonly on Windows before atomic replacement).
    let out2 = update(&base_request(&project, &temp, "v2.0.0"))
        .expect("normal update over read-only archive must succeed");
    assert!(out2.versions.contains_key("v1.0.0"));
    assert!(out2.versions.contains_key("v2.0.0"));

    // 4. Live archive replaced by a symlink to an external read-only file MUST
    //    refuse fail-closed WITHOUT altering the external target's permissions.
    let ext_site = temp.path().join("ext-site");
    fs::create_dir_all(&ext_site).expect("mkdir ext");
    fs::write(ext_site.join("versions.json"), "{\"versions\":{}}").expect("w");
    let external_archive = temp.path().join("external-readonly.tar.xz");
    pack_deterministic_archive(
        &ext_site,
        &external_archive,
        ArchiveFormat::TarXz,
    )
    .expect("pack ext");
    let ext_sha = sha256_file(&external_archive).expect("sha ext");
    let mut ext_perms = fs::metadata(&external_archive)
        .expect("ext meta")
        .permissions();
    ext_perms.set_readonly(true);
    fs::set_permissions(&external_archive, ext_perms).expect("set ext ro");

    // Replace live archive with a symlink to the external read-only archive
    // BEFORE planning so Plan reads the symlink target's SHA and Apply reaches
    // execute_local_checkpoint_commit's symlink_metadata guard directly!
    fs::remove_file(&archive_path).expect("rm archive");
    if create_file_symlink(&external_archive, &archive_path) {
        let plan3 = plan_update(&base_request(&project, &temp, "v3.0.0"))
            .expect("plan with valid symlink archive");
        let err_sym = apply_update(plan3).expect_err(
            "commit must refuse symlink live archive without altering target",
        );
        assert!(
            matches!(err_sym, DoxiteError::PublicationSourceInvalidity { .. }),
            "expected PublicationSourceInvalidity on symlink live archive, got {err_sym:?}"
        );
        assert_eq!(sha256_file(&external_archive).expect("sha"), ext_sha);
        assert!(
            fs::metadata(&external_archive)
                .expect("ext meta")
                .permissions()
                .readonly(),
            "external read-only symlink target MUST remain read-only"
        );
    }

    // Restore writable on external_archive so TempDir cleanup succeeds on Windows.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(
            &external_archive,
            fs::Permissions::from_mode(0o644),
        );
    }
    #[cfg(windows)]
    {
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut ext_rw = fs::metadata(&external_archive)
                .expect("ext meta")
                .permissions();
            ext_rw.set_readonly(false);
            let _ = fs::set_permissions(&external_archive, ext_rw);
        }
    }
}

#[test]
fn transport_context_drop_preserves_project_lfs_cache_contents() {
    let temp = TempDir::new().expect("tempdir");
    let (work, _bare) = init_repo_with_origin(&temp);

    // Seed a sentinel file inside `<common_dir>/lfs/objects/...`.
    let lfs_obj = work.join(".git/lfs/objects/aa/bb/sentinel-object");
    fs::create_dir_all(lfs_obj.parent().expect("parent")).expect("mkdir lfs");
    let sentinel_bytes = b"precious-lfs-payload-bytes";
    fs::write(&lfs_obj, sentinel_bytes).expect("write lfs sentinel");

    let transport_dir = {
        let ctx = TransportContext::bind_origin(&work)
            .expect("bind origin")
            .expect("origin configured");
        let tdir = ctx.git_dir().to_path_buf();
        let linked_sentinel = tdir.join("lfs/objects/aa/bb/sentinel-object");
        assert!(
            linked_sentinel.is_file(),
            "transport.git/lfs link must expose project LFS cache contents"
        );
        assert_eq!(
            fs::read(&linked_sentinel).expect("read via link"),
            sentinel_bytes
        );
        tdir
    };

    assert!(
        !transport_dir.exists(),
        "dropping TransportContext must remove isolated transport.git store"
    );
    assert!(
        lfs_obj.is_file(),
        "dropping TransportContext must preserve <common_dir>/lfs files"
    );
    assert_eq!(
        fs::read(&lfs_obj).expect("read sentinel after drop"),
        sentinel_bytes
    );
}

#[test]
fn hard_linked_readonly_checkpoint_never_leaks_permission_mutation() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("proj-hardlink-ro");
    let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&sphinx).expect("mkdir");
    fs::write(sphinx.join("index.html"), "<html>v1-hardlink</html>")
        .expect("w");

    let out1 =
        update(&base_request(&project, &temp, "v1.0.0")).expect("seed v1");
    let archive_path = out1.archive_path.clone();
    let v1_sha = out1.archive_sha256.clone();

    let retained_link = temp.path().join("retained-hardlink.tar.xz");
    fs::hard_link(&archive_path, &retained_link).expect("create hard link");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&archive_path, fs::Permissions::from_mode(0o444))
            .expect("chmod 0444");
        assert_eq!(
            fs::metadata(&retained_link)
                .expect("link meta")
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
    }
    #[cfg(windows)]
    {
        let mut perms =
            fs::metadata(&archive_path).expect("meta").permissions();
        perms.set_readonly(true);
        fs::set_permissions(&archive_path, perms).expect("set readonly");
        assert!(
            fs::metadata(&retained_link)
                .expect("link meta")
                .permissions()
                .readonly()
        );
    }

    fs::write(sphinx.join("index.html"), "<html>v2-hardlink</html>")
        .expect("w v2");
    let result = update(&base_request(&project, &temp, "v2.0.0"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let out2 =
            result.expect("Unix rename replaces read-only hard link cleanly");
        assert!(out2.versions.contains_key("v2.0.0"));
        assert_eq!(sha256_file(&retained_link).expect("sha retained"), v1_sha);
        assert_eq!(
            fs::metadata(&retained_link)
                .expect("link meta")
                .permissions()
                .mode()
                & 0o777,
            0o444,
            "Unix update must NEVER mutate mode of a retained hard link"
        );
        let _ = fs::set_permissions(
            &retained_link,
            fs::Permissions::from_mode(0o644),
        );
    }

    #[cfg(windows)]
    {
        let err = result.expect_err(
            "Windows must refuse in-place readonly clearance on multi-linked \
             checkpoint",
        );
        assert!(
            matches!(err, DoxiteError::PublicationSourceInvalidity { .. }),
            "expected PublicationSourceInvalidity, got {err:?}"
        );
        assert_eq!(sha256_file(&archive_path).expect("sha"), v1_sha);
        assert_eq!(sha256_file(&retained_link).expect("sha retained"), v1_sha);
        assert!(
            fs::metadata(&retained_link)
                .expect("link meta")
                .permissions()
                .readonly(),
            "retained hard link must remain read-only after Windows refusal"
        );
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut rw =
                fs::metadata(&retained_link).expect("meta").permissions();
            rw.set_readonly(false);
            let _ = fs::set_permissions(&retained_link, rw);
        }
    }
}

#[test]
fn apply_single_roster_keeps_manifest_preflight_and_staged_coverage_aligned() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("proj-roster-align");
    let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
    let cov = project.join(".auxiliary/artifacts/coverage-pytest");
    fs::create_dir_all(&sphinx).expect("mkdir sphinx");
    fs::create_dir_all(&cov).expect("mkdir cov");
    fs::write(sphinx.join("index.html"), "<html>v1-docs</html>").expect("w");
    fs::write(
        cov.join("coverage.xml"),
        r#"<?xml version="1.0" ?><coverage line-rate="0.88"></coverage>"#,
    )
    .expect("w cov");

    // 1. Plan with both species present, then remove coverage-pytest before
    //    Apply: Apply captures a single inside-lock roster (`["sphinx-html"]`),
    //    so manifest, staged directories, and coverage badge absence all match.
    let plan1 =
        plan_update(&base_request(&project, &temp, "v1.0.0")).expect("plan1");
    fs::remove_dir_all(&cov).expect("remove optional coverage before apply");
    let out1 = apply_update(plan1).expect("apply with single roster");
    assert_eq!(
        out1.versions.get("v1.0.0"),
        Some(&vec!["sphinx-html".to_string()])
    );
    assert!(
        out1.website_dir
            .join("v1.0.0/sphinx-html/index.html")
            .is_file()
    );
    assert!(!out1.website_dir.join("v1.0.0/coverage-pytest").exists());
    assert!(!out1.website_dir.join("coverage.svg").exists());
    assert!(!out1.website_dir.join("v1.0.0/coverage.svg").exists());

    // 2. Plan with only sphinx-html, then add coverage-pytest before Apply:
    //    inside-lock roster includes both, preflight approves coverage.svg,
    //    and both manifest and staged tree contain both + coverage.svg.
    let plan2 =
        plan_update(&base_request(&project, &temp, "v1.1.0")).expect("plan2");
    fs::create_dir_all(&cov).expect("recreate cov before apply");
    fs::write(
        cov.join("coverage.xml"),
        r#"<?xml version="1.0" ?><coverage line-rate="0.92"></coverage>"#,
    )
    .expect("w cov");
    let out2 = apply_update(plan2).expect("apply with added coverage");
    assert_eq!(
        out2.versions.get("v1.1.0"),
        Some(&vec![
            "coverage-pytest".to_string(),
            "sphinx-html".to_string(),
        ])
    );
    assert!(out2.website_dir.join("v1.1.0/coverage-pytest").is_dir());
    assert!(out2.website_dir.join("v1.1.0/sphinx-html").is_dir());
    assert!(out2.website_dir.join("coverage.svg").is_file());
    assert!(out2.website_dir.join("v1.1.0/coverage.svg").is_file());

    // 3. HTML-only coverage species (no report configured): roster expects NO
    //    coverage badge and Apply succeeds with no coverage.svg written.
    let html_cov_proj = temp.path().join("proj-html-only-cov");
    let html_cov_dir = html_cov_proj.join(".auxiliary/artifacts/html-cov");
    fs::create_dir_all(&html_cov_dir).expect("mkdir html-cov");
    fs::write(html_cov_dir.join("index.html"), "<html>cov-html</html>")
        .expect("w");
    let cfg = temp.path().join("html-only-cov.toml");
    fs::write(
        &cfg,
        "[species.html-cov]\nrole = \"coverage\"\nsource = \"html-cov\"\n",
    )
    .expect("write cfg");
    let mut req3 = base_request(&html_cov_proj, &temp, "v1.0.0");
    req3.configuration = Some(cfg);
    let out3 = update(&req3).expect("html-only coverage succeeds");
    assert_eq!(
        out3.versions.get("v1.0.0"),
        Some(&vec!["html-cov".to_string()])
    );
    assert!(!out3.website_dir.join("coverage.svg").exists());
    assert!(!out3.website_dir.join("v1.0.0/coverage.svg").exists());
}

#[test]
fn production_refuses_already_ineligible_live_checkpoint_before_push() {
    let temp = TempDir::new().expect("tempdir");
    let (work, bare) = init_repo_with_origin(&temp);

    let sphinx = work.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&sphinx).expect("mkdir sphinx");
    fs::write(sphinx.join("index.html"), "<html>v1-prod</html>").expect("w");
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-m", "v1"]);
    git_ok(&work, &["tag", "v1.0.0"]);

    // Prepare a valid read-only external archive so Plan succeeds when reading
    // the symlink target, verifying the locked Gate refuses eligibility BEFORE
    // any remote push occurs.
    let ext_site = temp.path().join("ext-prod-site");
    fs::create_dir_all(&ext_site).expect("mkdir ext");
    fs::write(ext_site.join("versions.json"), "{\"versions\":{}}").expect("w");
    let external_archive = temp.path().join("ext-prod-readonly.tar.xz");
    pack_deterministic_archive(
        &ext_site,
        &external_archive,
        ArchiveFormat::TarXz,
    )
    .expect("pack ext");
    let ext_sha = sha256_file(&external_archive).expect("sha ext");
    let mut ext_perms = fs::metadata(&external_archive)
        .expect("ext meta")
        .permissions();
    ext_perms.set_readonly(true);
    fs::set_permissions(&external_archive, ext_perms).expect("set ext ro");

    let live_archive = work.join(".auxiliary/publications/website.tar.xz");
    fs::create_dir_all(live_archive.parent().expect("parent"))
        .expect("mkdir pubs");

    let mut req = base_request(&work, &temp, "v1.0.0");
    req.production = true;
    req.use_extant = true;

    if create_file_symlink(&external_archive, &live_archive) {
        let err = update(&req).expect_err(
            "production must refuse symlink live checkpoint before remote push",
        );
        assert!(
            matches!(err, DoxiteError::PublicationSourceInvalidity { .. }),
            "expected PublicationSourceInvalidity (NOT LocalFinalizationAfterRemotePush), got {err:?}"
        );
        assert!(
            !run_git(
                &bare,
                &["rev-parse", "--verify", "refs/heads/publication"],
                &[],
                None,
            )
            .expect("git")
            .success,
            "remote origin/publication MUST remain absent/unchanged"
        );
        assert_eq!(sha256_file(&external_archive).expect("sha"), ext_sha);
        assert!(
            fs::metadata(&external_archive)
                .expect("ext meta")
                .permissions()
                .readonly(),
            "external read-only symlink target must remain read-only"
        );
        fs::remove_file(&live_archive).expect("rm live symlink");
    }

    // Also verify a pre-existing directory at live archive fails before push.
    fs::create_dir_all(&live_archive).expect("mkdir bad archive dir");
    let err_dir = update(&req).expect_err(
        "production must refuse non-regular live checkpoint before push",
    );
    assert!(matches!(
        err_dir,
        DoxiteError::ArchiveInvalidity { .. }
            | DoxiteError::PublicationSourceInvalidity { .. }
    ));
    assert!(
        !run_git(
            &bare,
            &["rev-parse", "--verify", "refs/heads/publication"],
            &[],
            None,
        )
        .expect("git")
        .success,
        "remote origin/publication MUST remain absent on non-regular live archive"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(
            &external_archive,
            fs::Permissions::from_mode(0o644),
        );
    }
    #[cfg(windows)]
    {
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut rw =
                fs::metadata(&external_archive).expect("meta").permissions();
            rw.set_readonly(false);
            let _ = fs::set_permissions(&external_archive, rw);
        }
    }
}
