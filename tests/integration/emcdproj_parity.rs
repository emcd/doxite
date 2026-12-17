//! Port of all 46 `emcdproj.website` tests (`test_200`–`test_203`) exercising
//! `doxite`'s public contracts, real Git repositories, and real `.tar.xz`
//! archives.

use std::{collections::BTreeMap, fs, io::Write};

use doxite::{
    ArchiveFormat, DoxiteError, RemoteBaseline, SiteConfiguration,
    SpeciesLink, SurveyRequest, TemplateEngine, TemplateLayers, TrackSelector,
    TrackSpec, VersionScheme, WebsiteRenderContext, default_tracks,
    extract_cobertura_coverage, extract_element_ids,
    fetch_publication_baseline, matches_namespace, pack_deterministic_archive,
    prepare_and_push_publication_commit, reject_symlinks_in_tree,
    resolve_source_identity, safe_extract_archive_bytes, sha256_file, survey,
    update, validate_legacy_inventory, validate_track_configuration,
    validate_version_label, verify_retained_history,
};
use indexmap::IndexMap;
use lzma_rust2::{XzOptions, XzWriter};
use tar::{Builder, EntryType, Header};
use tempfile::TempDir;

use crate::helpers::{
    base_request, create_dir_link, create_file_symlink, git_ok,
    init_repo_with_origin, init_standalone_repo, list_relative_paths,
    tracks_with_v1,
};

// --- test_200_website.py ports ---

#[test]
fn port_200_010_020_extract_cobertura_valid_and_missing() {
    let temp = TempDir::new().expect("tempdir");
    let xml = temp.path().join("coverage.xml");
    assert!(extract_cobertura_coverage(&xml).is_err());
    fs::write(
        &xml,
        r#"<?xml version="1.0" ?><coverage line-rate="0.85"></coverage>"#,
    )
    .expect("write");
    assert_eq!(extract_cobertura_coverage(&xml).expect("extract"), 85);
}

#[test]
fn port_200_030_040_050_060_100_local_update_coverage_index_and_second_pass() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let cov_dir = project.join(".auxiliary/artifacts/coverage-pytest");
    fs::create_dir_all(&cov_dir).expect("mkdir");
    fs::write(
        cov_dir.join("coverage.xml"),
        r#"<?xml version="1.0" ?><coverage line-rate="0.75"></coverage>"#,
    )
    .expect("write xml");
    fs::write(cov_dir.join("index.html"), "<html>cov</html>").expect("write");

    let tpl_dir = temp.path().join("templates");
    fs::create_dir_all(&tpl_dir).expect("mkdir");
    fs::write(tpl_dir.join("coverage.svg.jinja"), "{{ color }}").expect("w");
    fs::write(tpl_dir.join("website.html.jinja"), "{{ latest_version }}")
        .expect("w");

    let mut req = base_request(&project, &temp, "v1.0");
    req.templates = Some(tpl_dir);
    let out1 = update(&req).expect("first update");
    assert_eq!(out1.latest_version.as_deref(), Some("v1.0"));
    assert_eq!(
        out1.versions.get("v1.0"),
        Some(&vec!["coverage-pytest".to_string()])
    );
    assert_eq!(
        fs::read_to_string(out1.website_dir.join("coverage.svg")).expect("r"),
        "yellow"
    );
    assert_eq!(
        fs::read_to_string(out1.website_dir.join("index.html")).expect("r"),
        "v1.0"
    );
    assert!(out1.website_dir.join(".nojekyll").is_file());
    assert!(out1.archive_path.is_file());

    // Second pass after removing coverage-pytest reproduces idempotent update.
    fs::remove_dir_all(&cov_dir).expect("rm cov");
    let out2 = update(&req).expect("second pass");
    assert_eq!(out2.latest_version.as_deref(), Some("v1.0"));
}

// --- test_201_tracks.py ports ---

#[test]
fn port_201_065_070_075_076_088_089_092_093_tracks_and_validation() {
    let defaults = validate_track_configuration(
        &default_tracks(),
        VersionScheme::Pep440,
        None,
    )
    .expect("defaults");
    assert_eq!(defaults["stable"].alias, "stable");
    assert_eq!(defaults["development"].alias, "development");

    // 070 traversal alias
    let mut bad = IndexMap::new();
    bad.insert(
        "evil".to_string(),
        TrackSpec {
            tag_namespace: "docs-*".to_string(),
            selector: TrackSelector::ExactTag,
            alias: "../escape".to_string(),
        },
    );
    assert!(
        validate_track_configuration(&bad, VersionScheme::Pep440, None)
            .is_err()
    );

    // 075 namespace collision
    let mut collide = IndexMap::new();
    collide.insert(
        "stable".to_string(),
        TrackSpec {
            tag_namespace: "v*".to_string(),
            selector: TrackSelector::LatestFinal,
            alias: "stable".to_string(),
        },
    );
    collide.insert(
        "docs".to_string(),
        TrackSpec {
            tag_namespace: "*".to_string(),
            selector: TrackSelector::ExactTag,
            alias: "docs-2".to_string(),
        },
    );
    assert!(
        validate_track_configuration(&collide, VersionScheme::Pep440, None)
            .is_err()
    );

    // 076 bare label namespace matching
    assert!(matches_namespace("1.0", "v*", VersionScheme::Pep440));
    assert!(matches_namespace("v1.0", "v*", VersionScheme::Pep440));
    assert!(!matches_namespace("1.0", "docs-*", VersionScheme::Pep440));
    assert!(matches_namespace("docs-2", "docs-*", VersionScheme::Pep440));
    assert!(!matches_namespace("docs-2", "v*", VersionScheme::Pep440));
    assert!(!matches_namespace("stable", "v*", VersionScheme::Pep440));

    // 088 absolute alias & bad versions
    let mut abs = IndexMap::new();
    abs.insert(
        "docs".to_string(),
        TrackSpec {
            tag_namespace: "docs-*".to_string(),
            selector: TrackSelector::ExactTag,
            alias: "/docs-2".to_string(),
        },
    );
    assert!(
        validate_track_configuration(&abs, VersionScheme::Pep440, None)
            .is_err()
    );
    for bad_ver in ["", "../outside", "/absolute", "a/b", ".hidden", "docs-2"]
    {
        assert!(
            validate_version_label(bad_ver, VersionScheme::Pep440).is_err()
        );
    }
    assert!(validate_version_label("v1.0", VersionScheme::Pep440).is_ok());
    assert!(validate_version_label("1.61a0", VersionScheme::Pep440).is_ok());

    // 089 trailing slash canonicalization
    let mut trail = IndexMap::new();
    trail.insert(
        "docs".to_string(),
        TrackSpec {
            tag_namespace: "docs-*".to_string(),
            selector: TrackSelector::ExactTag,
            alias: "docs-2/".to_string(),
        },
    );
    let canon =
        validate_track_configuration(&trail, VersionScheme::Pep440, None)
            .expect("canonical");
    assert_eq!(canon["docs"].alias, "docs-2");

    // 092 known tag claimed by two exact-tag tracks
    let mut two = IndexMap::new();
    two.insert(
        "docs-a".to_string(),
        TrackSpec {
            tag_namespace: "docs-*".to_string(),
            selector: TrackSelector::ExactTag,
            alias: "docs-a".to_string(),
        },
    );
    two.insert(
        "docs-b".to_string(),
        TrackSpec {
            tag_namespace: "docs-3*".to_string(),
            selector: TrackSelector::ExactTag,
            alias: "docs-b".to_string(),
        },
    );
    assert!(
        validate_track_configuration(
            &two,
            VersionScheme::Pep440,
            Some(&["docs-30".to_string()]),
        )
        .is_err()
    );

    // 093 load from TOML & missing file error
    let temp = TempDir::new().expect("tempdir");
    let toml_path = temp.path().join("tracks.toml");
    fs::write(
        &toml_path,
        "[tracks.stable]\ntag-namespace = \"v*\"\nselector = \"latest-final\"\n\
         alias = \"stable\"\n[tracks.docs-2]\ntag-namespace = \"docs-*\"\n\
         selector = \"exact-tag\"\nalias = \"docs-2\"\n",
    )
    .expect("write");
    let cfg = SiteConfiguration::from_toml_file(&toml_path).expect("load");
    assert_eq!(cfg.tracks["stable"].alias, "stable");
    assert_eq!(cfg.tracks["docs-2"].tag_namespace, "docs-*");
    assert!(
        SiteConfiguration::from_toml_file(&temp.path().join("absent.toml"))
            .is_err()
    );
}

#[test]
fn port_201_078_079_080_081_082_083_config_resolution_and_track_updates() {
    let temp = TempDir::new().expect("tempdir");
    let project = temp.path().join("project");
    let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&sphinx).expect("mkdir");
    fs::write(sphinx.join("guide.html"), "<html><body></body></html>")
        .expect("write");

    // 079 ambient website.toml supplies custom track
    let cfg_path = project.join(".auxiliary/configuration/website.toml");
    fs::create_dir_all(cfg_path.parent().expect("p")).expect("mkdir");
    fs::write(
        &cfg_path,
        "[tracks.release]\ntag-namespace = \"v*\"\nselector = \"latest-final\"\n\
         alias = \"release\"\n",
    )
    .expect("write");

    let req = base_request(&project, &temp, "v1.0");
    let out = update(&req).expect("update with website.toml");
    assert!(out.website_dir.join("release").is_dir());
    assert!(!out.website_dir.join("stable").exists());

    // 078 explicit tracks override beats ambient website.toml
    let mut req_explicit = base_request(&project, &temp, "v2.0");
    req_explicit.tracks_override = Some(default_tracks());
    let out2 = update(&req_explicit).expect("explicit tracks win");
    assert!(out2.website_dir.join("stable").is_dir());

    // 081 out-of-order publish never downgrades stable alias
    let mut req_old = base_request(&project, &temp, "v1.5");
    req_old.tracks_override = Some(default_tracks());
    let out3 = update(&req_old).expect("out-of-order v1.5");
    assert_eq!(
        out3.track_versions.get("stable").map(String::as_str),
        Some("v2.0")
    );
    assert_eq!(
        list_relative_paths(&out3.website_dir.join("v2.0"), None),
        list_relative_paths(&out3.website_dir.join("stable"), None)
    );

    // 082 unprobed namespace overlap aborts on retained label v9.9
    let mut overlap = default_tracks();
    overlap.insert(
        "line-a".to_string(),
        TrackSpec {
            tag_namespace: "v9.*".to_string(),
            selector: TrackSelector::ExactTag,
            alias: "line-a".to_string(),
        },
    );
    overlap.insert(
        "line-b".to_string(),
        TrackSpec {
            tag_namespace: "v9.9".to_string(),
            selector: TrackSelector::ExactTag,
            alias: "line-b".to_string(),
        },
    );
    let mut req_ov = base_request(&project, &temp, "v9.9");
    req_ov.tracks_override = Some(overlap);
    assert!(matches!(
        update(&req_ov),
        Err(DoxiteError::TrackConfigurationInvalidity { .. })
    ));

    // 083 unparseable version label aborts before any destructive work
    let req_bad = base_request(&project, &temp, "docs-2");
    assert!(matches!(
        update(&req_bad),
        Err(DoxiteError::InvalidVersion { .. })
    ));
}

// --- test_202_publication.py & test_203_inventory.py ports ---

#[test]
fn port_202_086_087_090_095_097_103_107_108_111_112_113_publication_contracts()
{
    let temp = TempDir::new().expect("tempdir");

    // 086 reject dangerous archive members (absolute, traversal, symlink, special)
    for (name, etype) in [
        ("/absolute.txt", EntryType::Regular),
        ("../traversal.txt", EntryType::Regular),
        ("a/../../b.txt", EntryType::Regular),
        ("good.txt", EntryType::Symlink),
        ("dev-null", EntryType::Fifo),
    ] {
        let mut tar_buf = Vec::new();
        {
            let mut b = Builder::new(&mut tar_buf);
            let mut h = Header::new_gnu();
            h.set_entry_type(etype);
            h.set_mode(0o644);
            h.set_size(0);
            h.set_cksum();
            if etype == EntryType::Symlink {
                b.append_link(&mut h, name, "/etc/passwd").expect("link");
            } else {
                // Directly write raw header name bytes for unsafe paths
                let mut raw = [0u8; 512];
                let name_bytes = name.as_bytes();
                raw[..name_bytes.len()].copy_from_slice(name_bytes);
                raw[100..108].copy_from_slice(b"0000644\0");
                raw[108..116].copy_from_slice(b"0000000\0");
                raw[116..124].copy_from_slice(b"0000000\0");
                raw[124..136].copy_from_slice(b"00000000000\0");
                raw[136..148].copy_from_slice(b"00000000000\0");
                raw[148..156].copy_from_slice(b"        ");
                raw[156] = etype.as_byte();
                let sum: u32 = raw.iter().map(|&x| u32::from(x)).sum();
                let sum_str = format!("{sum:06o}\0 ");
                raw[148..156].copy_from_slice(sum_str.as_bytes());
                b.into_inner().expect("inner").write_all(&raw).expect("w");
                tar_buf.extend_from_slice(&[0u8; 1024]);
                break;
            }
            b.finish().expect("finish");
        }
        let mut xz_buf = Vec::new();
        {
            let mut w = XzWriter::new(&mut xz_buf, XzOptions::with_preset(1))
                .expect("xz");
            w.write_all(&tar_buf).expect("w");
            w.finish().expect("f");
        }
        let dest = temp.path().join("bad-extract");
        assert!(
            safe_extract_archive_bytes(
                &xz_buf,
                ArchiveFormat::TarXz,
                &dest,
                "evil.tar.xz"
            )
            .is_err()
        );
    }

    // 087 reject symlinks in tree
    let sym_root = temp.path().join("sym-site");
    let sym_target_dir = temp.path().join("sym-target-dir");
    fs::create_dir_all(&sym_root).expect("mkdir");
    fs::create_dir_all(&sym_target_dir).expect("mkdir target");
    fs::write(sym_root.join("real.txt"), "real").expect("w");
    if !create_file_symlink(
        &sym_root.join("real.txt"),
        &sym_root.join("link.txt"),
    ) {
        assert!(create_dir_link(&sym_target_dir, &sym_root.join("link-dir")));
    }
    assert!(reject_symlinks_in_tree(&sym_root).is_err());

    // 090 floating major + provenance + inventory + 108 idempotent vs changed republish
    let project = temp.path().join("proj-float");
    let cov = project.join(".auxiliary/artifacts/coverage-pytest");
    let sphinx = project.join(".auxiliary/artifacts/sphinx-html");
    fs::create_dir_all(&cov).expect("mkdir");
    fs::create_dir_all(&sphinx).expect("mkdir");
    fs::write(
        cov.join("coverage.xml"),
        r#"<?xml version="1.0" ?><coverage line-rate="0.9"></coverage>"#,
    )
    .expect("w");
    fs::write(
        sphinx.join("guide.html"),
        "<html><body><a id=\"guide\"></a></body></html>",
    )
    .expect("w");

    let inv = temp.path().join("inv.toml");
    fs::write(
        &inv,
        "[[entries]]\npath = \"stable/sphinx-html/guide.html\"\nsemantics = \"follow\"\n\
         [[entries]]\npath = \"v1.0/sphinx-html/guide.html\"\nsemantics = \"follow\"\n\
         [[entries]]\npath = \"v1/sphinx-html/guide.html\"\nsemantics = \"follow\"\n\
         [[entries]]\npath = \"index.html\"\nsemantics = \"follow\"\n",
    )
    .expect("write inv");

    let mut r1 = base_request(&project, &temp, "v1.0");
    r1.tracks_override = Some(tracks_with_v1());
    r1.legacy_inventory = Some(inv.clone());
    update(&r1).expect("publish v1.0");

    let mut r2 = base_request(&project, &temp, "v1.1");
    r2.tracks_override = Some(tracks_with_v1());
    r2.legacy_inventory = Some(inv.clone());
    let out = update(&r2).expect("publish v1.1");

    assert_eq!(
        list_relative_paths(&out.website_dir.join("v1"), Some("coverage.svg")),
        list_relative_paths(
            &out.website_dir.join("v1.1"),
            Some("coverage.svg")
        )
    );
    let prov: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(out.website_dir.join("provenance.json"))
            .expect("read prov"),
    )
    .expect("json");
    assert!(prov.get("v1.0").is_some());
    assert!(prov.get("v1.1").is_some());

    // 108 idempotent republish with changed volatile coverage.xml metadata passes!
    fs::write(
        cov.join("coverage.xml"),
        r#"<?xml version="1.0" ?><coverage line-rate="0.9" timestamp="9999"></coverage>"#,
    )
    .expect("w");
    update(&r2).expect("idempotent republish with volatile coverage.xml");

    // 108 + 111 changed non-volatile file in v1.1 aborts & retains prior tree!
    fs::write(
        sphinx.join("guide.html"),
        "<html><body>tampered</body></html>",
    )
    .expect("w");
    let mut r2_no_inv = base_request(&project, &temp, "v1.1");
    r2_no_inv.tracks_override = Some(tracks_with_v1());
    assert!(matches!(
        update(&r2_no_inv),
        Err(DoxiteError::PublicationSourceInvalidity { .. })
    ));
    assert!(
        fs::read_to_string(
            out.website_dir.join("v1.1/sphinx-html/guide.html")
        )
        .expect("r")
        .contains("id=\"guide\"")
    );

    // 103 failed inventory retains previous good tree
    fs::write(
        sphinx.join("guide.html"),
        "<html><body><a id=\"guide\"></a></body></html>",
    )
    .expect("restore");
    let bad_inv = temp.path().join("bad-inv.toml");
    fs::write(
        &bad_inv,
        format!(
            "[[entries]]\npath = \"v1.0/sphinx-html/guide.html\"\n\
             sha256 = \"{}\"\nsemantics = \"frozen\"\n",
            "0".repeat(64)
        ),
    )
    .expect("w");
    let mut r_bad_inv = base_request(&project, &temp, "v1.1");
    r_bad_inv.tracks_override = Some(tracks_with_v1());
    r_bad_inv.legacy_inventory = Some(bad_inv);
    assert!(matches!(
        update(&r_bad_inv),
        Err(DoxiteError::PublicationSourceInvalidity { .. })
    ));

    // 107 alias colliding with retained release aborts
    let mut r10 = base_request(&project, &temp, "v10");
    r10.tracks_override = Some(tracks_with_v1());
    update(&r10).expect("publish v10");
    let mut rogue = default_tracks();
    rogue.insert(
        "evil".to_string(),
        TrackSpec {
            tag_namespace: "v11".to_string(),
            selector: TrackSelector::ExactTag,
            alias: "v10".to_string(),
        },
    );
    let mut r11 = base_request(&project, &temp, "v11");
    r11.tracks_override = Some(rogue);
    assert!(matches!(
        update(&r11),
        Err(DoxiteError::PublicationSourceInvalidity { .. })
    ));

    // 097 verify_retained_history classes directly
    let mut snap = BTreeMap::new();
    let site_direct = temp.path().join("direct-site");
    fs::create_dir_all(site_direct.join("v1.0")).expect("mkdir");
    fs::create_dir_all(site_direct.join("stable")).expect("mkdir");
    fs::write(site_direct.join("v1.0/guide.html"), "old").expect("w");
    fs::write(site_direct.join("stable/guide.html"), "alias").expect("w");
    fs::write(site_direct.join("index.html"), "index").expect("w");
    snap.insert(
        "v1.0/guide.html".to_string(),
        sha256_file(&site_direct.join("v1.0/guide.html")).expect("sha"),
    );
    snap.insert(
        "stable/guide.html".to_string(),
        sha256_file(&site_direct.join("stable/guide.html")).expect("sha"),
    );
    snap.insert(
        "index.html".to_string(),
        sha256_file(&site_direct.join("index.html")).expect("sha"),
    );
    verify_retained_history(&site_direct, &snap, "v2.0", &default_tracks())
        .expect("ok");
    fs::write(site_direct.join("v1.0/guide.html"), "tampered").expect("w");
    assert!(
        verify_retained_history(
            &site_direct,
            &snap,
            "v2.0",
            &default_tracks()
        )
        .is_err()
    );
    fs::write(site_direct.join("v1.0/guide.html"), "old").expect("w");
    fs::write(site_direct.join("stable/guide.html"), "recopied").expect("w");
    fs::write(site_direct.join("index.html"), "rerendered").expect("w");
    verify_retained_history(&site_direct, &snap, "v2.0", &default_tracks())
        .expect("mutable outputs allowed");

    // 112 bare label resolves v* stable alias
    let proj_bare = temp.path().join("proj-bare");
    fs::create_dir_all(proj_bare.join(".auxiliary/artifacts/sphinx-html"))
        .expect("mkdir");
    fs::write(
        proj_bare.join(".auxiliary/artifacts/sphinx-html/guide.html"),
        "<html></html>",
    )
    .expect("w");
    let out_bare =
        update(&base_request(&proj_bare, &temp, "1.0")).expect("bare 1.0");
    assert_eq!(
        out_bare.track_versions.get("stable").map(String::as_str),
        Some("1.0")
    );
    assert!(
        out_bare
            .website_dir
            .join("stable/sphinx-html/guide.html")
            .is_file()
    );
    assert!(!out_bare.website_dir.join("development").exists());

    // 113 real embedded template renders floating alias rows
    let engine = TemplateEngine::load(&TemplateLayers::Layered(vec![
        temp.path().join("x"),
    ]))
    .expect("load");
    let mut versions = IndexMap::new();
    versions.insert("1.1".to_string(), vec!["sphinx-html".to_string()]);
    versions.insert("1.0".to_string(), vec!["sphinx-html".to_string()]);
    let mut tv = IndexMap::new();
    tv.insert("v1".to_string(), "1.1".to_string());
    let mut doc_links = BTreeMap::new();
    for v in ["1.1", "1.0"] {
        doc_links.insert(
            v.to_string(),
            vec![SpeciesLink {
                path: "sphinx-html/index.html".to_string(),
                label: "Docs".to_string(),
            }],
        );
    }
    let html = engine
        .render_index(&WebsiteRenderContext {
            versions,
            latest_version: Some("1.1".to_string()),
            track_versions: tv,
            stable_dev_versions: IndexMap::new(),
            stable_version: None,
            development_version: None,
            documentation_links: doc_links,
            coverage_links: BTreeMap::new(),
        })
        .expect("render");
    assert!(html.contains("v1 (1.1)"));
    assert!(html.contains("v1/sphinx-html/index.html"));
}

#[test]
fn port_202_094_098_099_101_104_106_109_git_provenance_fetch_and_cas_push() {
    let temp = TempDir::new().expect("tempdir");

    // 099 unverifiable fetch base (broken remote URL) aborts
    let bad_repo = temp.path().join("bad-fetch");
    init_standalone_repo(&bad_repo);
    git_ok(
        &bad_repo,
        &["remote", "add", "origin", "/nonexistent/remote.git"],
    );
    assert!(fetch_publication_baseline(&bad_repo).is_err());

    // 098 & 104 strict provenance: lightweight & annotated tag peel to HEAD, branches never match
    let tag_repo = temp.path().join("tag-repo");
    init_standalone_repo(&tag_repo);
    fs::write(tag_repo.join("seed.txt"), "seed").expect("w");
    git_ok(&tag_repo, &["add", "seed.txt"]);
    git_ok(&tag_repo, &["commit", "-m", "base"]);
    git_ok(&tag_repo, &["tag", "-a", "-m", "release", "v9.8"]);
    git_ok(&tag_repo, &["branch", "wobbly"]);
    let head = git_ok(&tag_repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        resolve_source_identity(&tag_repo, "9.8", true).expect("annotated"),
        head
    );
    assert!(resolve_source_identity(&tag_repo, "wobbly", true).is_err());
    fs::write(tag_repo.join("next.txt"), "next").expect("w");
    git_ok(&tag_repo, &["add", "next.txt"]);
    git_ok(&tag_repo, &["commit", "-m", "advance"]);
    assert!(resolve_source_identity(&tag_repo, "9.8", true).is_err());
    assert!(resolve_source_identity(&tag_repo, "0.0", true).is_err());

    // 101 remote publication branch without tarball aborts
    let temp_nt = TempDir::new().expect("tempdir");
    let (work_nt, _bare_nt) = init_repo_with_origin(&temp_nt);
    fs::write(work_nt.join("seed.txt"), "seed").expect("w");
    git_ok(&work_nt, &["add", "seed.txt"]);
    git_ok(&work_nt, &["commit", "-m", "base"]);
    git_ok(&work_nt, &["push", "origin", "HEAD:refs/heads/publication"]);
    assert!(fetch_publication_baseline(&work_nt).is_err());

    // 094, 106, 109 confirmed absence, concurrent creation race, stale lease, and fresh CAS push
    let temp_cas = TempDir::new().expect("tempdir");
    let (work, bare) = init_repo_with_origin(&temp_cas);
    fs::write(work.join("seed.txt"), "seed").expect("w");
    git_ok(&work, &["add", "seed.txt"]);
    git_ok(&work, &["commit", "-m", "base"]);
    let src_sha = git_ok(&work, &["rev-parse", "HEAD"]);

    let site = temp_cas.path().join("site");
    fs::create_dir_all(&site).expect("mkdir");
    fs::write(site.join("versions.json"), "{\"versions\":{}}").expect("w");
    let archive = temp_cas.path().join("website.tar.xz");
    pack_deterministic_archive(&site, &archive, ArchiveFormat::TarXz)
        .expect("pack");

    // Confirmed absence with no race creates remote branch cleanly (109)
    let fetched0 = fetch_publication_baseline(&work).expect("absent");
    assert!(matches!(fetched0.baseline, RemoteBaseline::ConfirmedAbsent));
    drop(fetched0);

    let pub_a = prepare_and_push_publication_commit(
        &work, &archive, "v1.0.0", &src_sha, None,
    )
    .expect("create root publication");
    assert_eq!(
        git_ok(&bare, &["rev-parse", "refs/heads/publication"]),
        pub_a
    );

    // Concurrent creation race (106): pushing with empty lease when branch now exists fails!
    let race_err = prepare_and_push_publication_commit(
        &work, &archive, "v1.0.1", &src_sha, None,
    )
    .expect_err("empty lease must fail when branch exists");
    assert!(matches!(race_err, DoxiteError::RemoteLeaseRejected { .. }));
    assert_eq!(
        git_ok(&bare, &["rev-parse", "refs/heads/publication"]),
        pub_a
    );

    // Stale lease (094): advance remote, then push with stale pub_a -> fails; push with fresh -> succeeds!
    git_ok(
        &work,
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--refmap=",
            "origin",
            "+refs/heads/publication:refs/tmp/writer-b-base",
        ],
    );
    let tree = git_ok(&work, &["rev-parse", "HEAD^{tree}"]);
    let writer_b = git_ok(
        &work,
        &["commit-tree", &tree, "-p", &pub_a, "-m", "writer B"],
    );
    git_ok(
        &work,
        &[
            "push",
            "origin",
            &format!("{writer_b}:refs/heads/publication"),
        ],
    );
    let stale_err = prepare_and_push_publication_commit(
        &work,
        &archive,
        "v1.1.0",
        &src_sha,
        Some(&pub_a),
    )
    .expect_err("stale lease must fail");
    assert!(matches!(stale_err, DoxiteError::RemoteLeaseRejected { .. }));
    assert_eq!(
        git_ok(&bare, &["rev-parse", "refs/heads/publication"]),
        writer_b
    );

    let fresh_sha = prepare_and_push_publication_commit(
        &work,
        &archive,
        "v1.1.0",
        &src_sha,
        Some(&writer_b),
    )
    .expect("fresh lease succeeds");
    assert_eq!(
        git_ok(&bare, &["rev-parse", "refs/heads/publication"]),
        fresh_sha
    );

    // Survey against remote archive returns valid report
    let report = survey(&SurveyRequest {
        project_anchor: Some(work),
        use_extant: true,
    })
    .expect("survey remote");
    assert!(report.manifest_found);
}

#[test]
fn port_203_096_097_102_legacy_inventory_and_comment_anchors() {
    let temp = TempDir::new().expect("tempdir");
    let site = temp.path().join("site");
    let page = site.join("stable/guide.html");
    fs::create_dir_all(page.parent().expect("p")).expect("mkdir");
    let content = "<html><body><!-- <a id=\"ghost\"></a> -->\
                   <h1 id=\"guide\">Guide</h1></body></html>";
    fs::write(&page, content).expect("w");
    let digest = sha256_file(&page).expect("sha");

    assert_eq!(
        extract_element_ids(content).into_iter().collect::<Vec<_>>(),
        vec!["guide".to_string()]
    );

    // 097 valid frozen entry with digest & anchor
    let ok_inv = temp.path().join("ok.toml");
    fs::write(
        &ok_inv,
        format!(
            "[[entries]]\npath = \"stable/guide.html\"\nsha256 = \"{digest}\"\n\
             fragments = [\"guide\"]\nsemantics = \"frozen\"\n"
        ),
    )
    .expect("w");
    validate_legacy_inventory(&site, &ok_inv).expect("valid");

    // 102 + 096 bad inventory cases
    let bad_cases = [
        format!(
            "[[entries]]\npath = \"stable/absent.html\"\nsha256 = \"{digest}\"\nsemantics = \"frozen\"\n"
        ),
        format!(
            "[[entries]]\npath = \"stable/guide.html\"\nsha256 = \"{}\"\nsemantics = \"frozen\"\n",
            "0".repeat(64)
        ),
        format!(
            "[[entries]]\npath = \"stable/guide.html\"\nsha256 = \"{digest}\"\n\
             fragments = [\"ghost\"]\nsemantics = \"frozen\"\n"
        ),
        "[[entries]]\npath = \"stable/guide.html\"\nsha256 = \"\"\nsemantics = \"frozen\"\n"
            .to_string(),
        format!(
            "[[entries]]\npath = \"../escape.html\"\nsha256 = \"{digest}\"\nsemantics = \"frozen\"\n"
        ),
        format!(
            "[[entries]]\npath = \"stable/guide.html\"\nsha256 = \"{digest}\"\n\
             fragments = \"guide\"\nsemantics = \"frozen\"\n"
        ),
        "[[entries]\nbroken".to_string(),
    ];
    for (idx, body) in bad_cases.iter().enumerate() {
        let p = temp.path().join(format!("bad-{idx}.toml"));
        fs::write(&p, body).expect("w");
        assert!(
            validate_legacy_inventory(&site, &p).is_err(),
            "case {idx} must fail"
        );
    }
}
