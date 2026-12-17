//! Unit tests for templates, archives, inventory, and git primitives.

use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write},
    path::Path,
    process::Command,
};

use doxite::{
    ArchiveFormat, DoxiteError, LfsPointer, PushPorcelainClassification,
    SpeciesLink, TemplateEngine, TemplateLayers, WebsiteRenderContext,
    classify_porcelain_push_failure, extract_element_ids,
    fetch_publication_baseline, inspect_archive_bytes,
    pack_deterministic_archive, parse_lfs_pointer,
    prepare_and_push_publication_commit, read_archive_member,
    reject_alias_collisions, reject_symlinks_in_tree, resolve_push_failure,
    run_git, safe_extract_archive, safe_extract_archive_bytes, sha256_file,
    validate_legacy_inventory,
};
use indexmap::IndexMap;
use lzma_rust2::{XzOptions, XzWriter};
use tar::{Builder, EntryType, Header};
use tempfile::TempDir;

fn git_ok(cwd: &Path, args: &[&str]) -> String {
    let out = run_git(cwd, args, &[], None).expect("spawn git");
    assert!(out.success, "git {:?} failed: {}", args, out.stderr);
    out.stdout_trimmed()
}

fn init_git_repo_with_origin(
    temp: &TempDir,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let bare = temp.path().join("origin.git");
    let work = temp.path().join("work");
    fs::create_dir_all(&bare).expect("mkdir bare");
    fs::create_dir_all(&work).expect("mkdir work");
    git_ok(&bare, &["init", "--bare"]);
    git_ok(&work, &["init"]);
    git_ok(&work, &["config", "user.name", "Doxite Test"]);
    git_ok(&work, &["config", "user.email", "test@example.com"]);
    let bare_arg = bare.to_string_lossy().replace('\\', "/");
    git_ok(&work, &["remote", "add", "origin", &bare_arg]);
    (work, bare)
}

#[test]
fn template_engine_renders_embedded_defaults_and_wraps_errors() {
    let temp = TempDir::new().expect("tempdir");
    let layers = TemplateLayers::Layered(vec![temp.path().join("absent")]);
    let engine = TemplateEngine::load(&layers).expect("load embedded");

    let mut versions = IndexMap::new();
    versions.insert(
        "v1.1.0".to_string(),
        vec!["coverage-pytest".to_string(), "sphinx-html".to_string()],
    );
    let mut track_versions = IndexMap::new();
    track_versions.insert("stable".to_string(), "v1.1.0".to_string());
    let mut documentation_links = BTreeMap::new();
    documentation_links.insert(
        "v1.1.0".to_string(),
        vec![SpeciesLink {
            path: "sphinx-html/index.html".to_string(),
            label: "Docs".to_string(),
        }],
    );
    let mut coverage_links = BTreeMap::new();
    coverage_links.insert(
        "v1.1.0".to_string(),
        vec![SpeciesLink {
            path: "coverage-pytest/index.html".to_string(),
            label: "Coverage".to_string(),
        }],
    );

    let ctx = WebsiteRenderContext {
        versions,
        latest_version: Some("v1.1.0".to_string()),
        track_versions,
        stable_dev_versions: IndexMap::new(),
        stable_version: Some("v1.1.0".to_string()),
        development_version: None,
        documentation_links,
        coverage_links,
    };
    let html = engine.render_index(&ctx).expect("render index");
    assert!(html.contains("stable (v1.1.0)"));
    assert!(html.contains(r#"href="stable/sphinx-html/index.html""#));
    assert!(html.contains(r#"href="v1.1.0/coverage-pytest/index.html""#));

    let svg = engine.render_coverage_badge(85).expect("render svg");
    assert!(svg.contains("green"));
    assert!(svg.contains("85%"));

    let bad_dir = temp.path().join("bad-tpl");
    fs::create_dir_all(&bad_dir).expect("mkdir");
    fs::write(bad_dir.join("website.html.jinja"), "{{ unclosed")
        .expect("write bad");
    let err = TemplateEngine::load(&TemplateLayers::Explicit(bad_dir))
        .expect_err("bad template must fail");
    assert!(matches!(
        err,
        DoxiteError::TemplateRender { ref template, .. }
            if template == "website.html.jinja"
    ));
}

#[test]
fn archive_packing_is_deterministic_and_python_tarfile_compatible() {
    let temp = TempDir::new().expect("tempdir");
    let src = temp.path().join("site");
    fs::create_dir_all(src.join("v1.0.0/sphinx-html")).expect("mkdir");
    fs::write(src.join("index.html"), "<html>ok</html>").expect("write");
    fs::write(src.join("v1.0.0/sphinx-html/index.html"), "docs")
        .expect("write");

    let arch_a = temp.path().join("a.tar.xz");
    let arch_b = temp.path().join("b.tar.xz");
    let sha_a =
        pack_deterministic_archive(&src, &arch_a, ArchiveFormat::TarXz)
            .expect("pack a");
    let sha_b =
        pack_deterministic_archive(&src, &arch_b, ArchiveFormat::TarXz)
            .expect("pack b");
    assert_eq!(sha_a, sha_b);
    assert_eq!(sha256_file(&arch_a).expect("sha"), sha_a);

    let extracted_member =
        read_archive_member(&arch_a, "v1.0.0/sphinx-html/index.html")
            .expect("read member");
    assert_eq!(extracted_member.as_deref(), Some(b"docs".as_slice()));

    let out_dir = temp.path().join("out");
    safe_extract_archive(&arch_a, &out_dir).expect("safe extract");
    assert_eq!(
        fs::read_to_string(out_dir.join("index.html")).expect("read"),
        "<html>ok</html>"
    );

    if let Ok(output) = Command::new("python3")
        .args([
            "-c",
            "import sys, tarfile; \
             t = tarfile.open(sys.argv[1], 'r:xz'); \
             names = sorted(m.name for m in t.getmembers() if m.isfile()); \
             print(','.join(names))",
            arch_a.to_str().expect("utf8"),
        ])
        .output()
        && output.status.success()
    {
        let py_names = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            py_names.trim(),
            "index.html,v1.0.0/sphinx-html/index.html"
        );
    }
}

#[test]
fn archive_rejects_traversal_and_symlink_before_extracting_anything() {
    let temp = TempDir::new().expect("tempdir");

    let mut tar_buf = Vec::new();
    {
        let mut builder = Builder::new(&mut tar_buf);
        let good = b"safe";
        let mut h1 = Header::new_gnu();
        h1.set_entry_type(EntryType::Regular);
        h1.set_size(good.len() as u64);
        h1.set_mode(0o644);
        h1.set_cksum();
        builder
            .append_data(&mut h1, "good.txt", Cursor::new(good))
            .expect("append good");

        let mut h2 = Header::new_gnu();
        h2.set_entry_type(EntryType::Symlink);
        h2.set_size(0);
        h2.set_mode(0o777);
        h2.set_cksum();
        builder
            .append_link(&mut h2, "evil-link", "/etc/passwd")
            .expect("append symlink");
        builder.finish().expect("finish");
    }
    let mut xz_buf = Vec::new();
    {
        let mut w =
            XzWriter::new(&mut xz_buf, XzOptions::with_preset(1)).expect("xz");
        w.write_all(&tar_buf).expect("write");
        w.finish().expect("finish");
    }

    let dest = temp.path().join("dest");
    let err = safe_extract_archive_bytes(
        &xz_buf,
        ArchiveFormat::TarXz,
        &dest,
        "evil.tar.xz",
    )
    .expect_err("symlink member must be rejected");
    assert!(matches!(err, DoxiteError::ArchiveInvalidity { .. }));
    assert!(
        !dest.join("good.txt").exists(),
        "pass-1 validation must prevent partial extraction"
    );
    assert!(
        inspect_archive_bytes(&xz_buf, ArchiveFormat::TarXz, "evil.tar.xz")
            .is_err()
    );
}

#[test]
fn html5_id_extraction_ignores_comments_and_inventory_validates_entries() {
    let html = r#"
        <!-- <a id="commented-out"></a> -->
        <script>const x = '<div id="in-script"></div>';</script>
        <section id="real-section"><a id="a&amp;b"></a></section>
    "#;
    let ids = extract_element_ids(html);
    assert!(ids.contains("real-section"));
    assert!(ids.contains("a&b"));
    assert!(!ids.contains("commented-out"));
    assert!(!ids.contains("in-script"));

    let temp = TempDir::new().expect("tempdir");
    let site = temp.path().join("site");
    fs::create_dir_all(&site).expect("mkdir");
    let page = site.join("guide.html");
    fs::write(&page, html).expect("write");
    let digest = sha256_file(&page).expect("sha");

    let inv_ok = temp.path().join("ok.toml");
    fs::write(
        &inv_ok,
        format!(
            "[[entries]]\npath = \"guide.html\"\nsemantics = \"frozen\"\n\
             sha256 = \"{digest}\"\nfragments = [\"real-section\"]\n"
        ),
    )
    .expect("write ok");
    validate_legacy_inventory(&site, &inv_ok).expect("valid inventory");

    let inv_comment = temp.path().join("comment.toml");
    fs::write(
        &inv_comment,
        format!(
            "[[entries]]\npath = \"guide.html\"\nsemantics = \"frozen\"\n\
             sha256 = \"{digest}\"\nfragments = [\"commented-out\"]\n"
        ),
    )
    .expect("write comment");
    assert!(validate_legacy_inventory(&site, &inv_comment).is_err());

    let mut versions = IndexMap::new();
    versions.insert("v1.0".to_string(), vec![]);
    versions.insert("v2.0".to_string(), vec![]);
    let mut track_versions = IndexMap::new();
    track_versions.insert("v1.0".to_string(), "v2.0".to_string());
    assert!(
        reject_alias_collisions(&versions, &track_versions, "v2.0").is_err()
    );

    let external_dir = temp.path().join("external-dir");
    fs::create_dir_all(&external_dir).expect("mkdir external");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&page, site.join("bad-link")).expect("symlink");
    #[cfg(windows)]
    {
        if let Err(err) =
            std::os::windows::fs::symlink_file(&page, site.join("bad-link"))
        {
            assert_eq!(
                err.raw_os_error(),
                Some(1314),
                "unexpected Windows symlink error: {err}"
            );
            junction::create(&external_dir, site.join("bad-link"))
                .expect("junction fallback");
        }
    }
    assert!(reject_symlinks_in_tree(&site).is_err());
}

#[test]
fn git_per_plan_fetch_and_porcelain_classification_behave_as_specified() {
    let temp = TempDir::new().expect("tempdir");
    let (work, bare) = init_git_repo_with_origin(&temp);

    // Seed initial commit + nested .auxiliary/.gitattributes on master.
    fs::create_dir_all(work.join(".auxiliary")).expect("mkdir");
    fs::write(work.join("README.md"), "hello\n").expect("write");
    fs::write(
        work.join(".auxiliary/.gitattributes"),
        "# marker attribute without lfs\n*.txt text\n",
    )
    .expect("write attrs");
    git_ok(&work, &["add", "."]);
    git_ok(&work, &["commit", "-m", "Initial"]);
    let source_sha = git_ok(&work, &["rev-parse", "HEAD"]);

    // Pack an archive and push it directly to origin/publication.
    let site = temp.path().join("site");
    fs::create_dir_all(&site).expect("mkdir site");
    fs::write(site.join("versions.json"), "{\"versions\":{}}").expect("w");
    let staged_archive = temp.path().join("website.tar.xz");
    pack_deterministic_archive(&site, &staged_archive, ArchiveFormat::TarXz)
        .expect("pack");

    let pushed_sha = prepare_and_push_publication_commit(
        &work,
        &staged_archive,
        "v1.0.0",
        &source_sha,
        None,
    )
    .expect("push root publication commit");

    // Verify minimal staged tree contains archive + preserved nested .gitattributes.
    let tree_files =
        git_ok(&bare, &["ls-tree", "-r", "--name-only", &pushed_sha]);
    let mut listed: Vec<&str> = tree_files.lines().collect();
    listed.sort_unstable();
    assert_eq!(
        listed,
        vec![
            ".auxiliary/.gitattributes",
            ".auxiliary/publications/website.tar.xz",
        ]
    );

    // Clear tracking ref and FETCH_HEAD, then verify --refmap= fetch touches neither.
    let _ = run_git(
        &work,
        &["update-ref", "-d", "refs/remotes/origin/publication"],
        &[],
        None,
    );
    let fetch_head = work.join(".git/FETCH_HEAD");
    let _ = fs::remove_file(&fetch_head);

    let (plan_ref_name, transport_dir) = {
        let fetched =
            fetch_publication_baseline(&work).expect("isolated fetch");
        let tdir = fetched
            .transport_git_dir()
            .expect("isolated transport git_dir")
            .to_path_buf();
        assert!(
            run_git(
                &work,
                &[
                    "--git-dir",
                    tdir.to_str().expect("utf8"),
                    "show-ref",
                    "--verify",
                    &fetched.plan_ref,
                ],
                &[],
                None,
            )
            .expect("git")
            .stdout_trimmed()
            .starts_with(&pushed_sha)
        );
        assert!(
            !run_git(
                &work,
                &["show-ref", "--verify", "refs/remotes/origin/publication"],
                &[],
                None,
            )
            .expect("git")
            .success,
            "per-plan fetch must not create refs/remotes/origin/publication"
        );
        assert!(
            !fetch_head.exists(),
            "per-plan fetch must not write FETCH_HEAD"
        );
        (fetched.plan_ref.clone(), tdir)
    };
    assert!(
        !transport_dir.exists(),
        "drop guard must delete isolated transport store holding {plan_ref_name}"
    );
    assert!(
        !run_git(&work, &["show-ref", "--verify", &plan_ref_name], &[], None)
            .expect("git")
            .success,
        "project repo must never retain per-plan ref"
    );

    // Porcelain classification: [rejected] vs [remote failure] + later different SHA.
    let fake_prepared = "1111111111111111111111111111111111111111";
    let stale_out = format!(
        "To origin\n!\t{fake_prepared}:refs/heads/publication\t\
         [rejected] (stale info)\nDone\n"
    );
    assert!(matches!(
        classify_porcelain_push_failure(&stale_out, fake_prepared),
        PushPorcelainClassification::LeaseRejected { .. }
    ));

    let remote_failure_out = format!(
        "To origin\n!\t{fake_prepared}:refs/heads/publication\t\
         [remote failure] (connection reset)\nDone\n"
    );
    assert!(matches!(
        classify_porcelain_push_failure(&remote_failure_out, fake_prepared),
        PushPorcelainClassification::NeedsObservation { .. }
    ));
    let indeterminate = resolve_push_failure(
        &work,
        &remote_failure_out,
        "connection reset",
        fake_prepared,
        Some(&pushed_sha),
    )
    .expect_err(
        "[remote failure] with different remote SHA must be indeterminate",
    );
    assert!(matches!(
        indeterminate,
        DoxiteError::RemotePushIndeterminate {
            ref observed_remote_sha,
            ..
        } if observed_remote_sha.as_deref() == Some(pushed_sha.as_str())
    ));

    // LFS pointer parser check.
    let valid_ptr = b"version https://git-lfs.github.com/spec/v1\n\
oid sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n\
size 42\n";
    assert_eq!(
        parse_lfs_pointer(valid_ptr),
        Some(LfsPointer {
            oid: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .to_string(),
            size: 42,
        })
    );

    // Multi-push-URL and mismatched pushURL layouts refuse before upload/push.
    let bare2 = temp.path().join("origin2.git");
    fs::create_dir_all(&bare2).expect("mkdir bare2");
    git_ok(&bare2, &["init", "--bare"]);
    let bare_arg = bare.to_string_lossy().replace('\\', "/");
    let bare2_arg = bare2.to_string_lossy().replace('\\', "/");
    git_ok(
        &work,
        &["remote", "set-url", "--push", "origin", &bare2_arg],
    );
    assert!(doxite::git::validate_single_origin_destination(&work).is_err());
    git_ok(
        &work,
        &["remote", "set-url", "--add", "--push", "origin", &bare_arg],
    );
    assert!(doxite::git::validate_single_origin_destination(&work).is_err());
}
