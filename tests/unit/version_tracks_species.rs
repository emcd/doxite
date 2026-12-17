//! Unit and property tests for version, glob, track, and species modules.

use std::{cmp::Ordering, fs};

use doxite::{
    CoverageReportFormat, DoxiteError, SiteConfiguration, SpeciesRole,
    TrackSelector, TrackSpec, VersionScheme, default_species, default_tracks,
    extract_cobertura_coverage, extract_lcov_coverage,
    extract_species_coverage, fnmatchcase, matches_namespace,
    parse_package_version, select_latest, sort_versions_map, validate_alias,
    validate_track_configuration, validate_version_label,
};
use indexmap::IndexMap;
use proptest::prelude::*;
use tempfile::TempDir;

#[test]
fn ambiguous_1_0_0_dash_1_follows_declared_version_scheme() {
    let versions = vec!["v1.0.0".to_string(), "v1.0.0-1".to_string()];
    let tracks = default_tracks();

    let stable_pep = select_latest(
        &versions,
        "stable",
        &tracks["stable"],
        VersionScheme::Pep440,
    )
    .expect("pep440 stable");
    assert_eq!(stable_pep.as_deref(), Some("v1.0.0-1"));
    let dev_pep = select_latest(
        &versions,
        "development",
        &tracks["development"],
        VersionScheme::Pep440,
    )
    .expect("pep440 dev");
    assert_eq!(dev_pep, None);

    let stable_sem = select_latest(
        &versions,
        "stable",
        &tracks["stable"],
        VersionScheme::SemVer,
    )
    .expect("semver stable");
    assert_eq!(stable_sem.as_deref(), Some("v1.0.0"));
    let dev_sem = select_latest(
        &versions,
        "development",
        &tracks["development"],
        VersionScheme::SemVer,
    )
    .expect("semver dev");
    assert_eq!(dev_sem.as_deref(), Some("v1.0.0-1"));
}

#[test]
fn compound_pep440_pre_post_dev_and_local_ordering_matches_spec() {
    let ascending = [
        "1.0.0.dev0",
        "1.0.0a1.dev0",
        "1.0.0a1",
        "1.0.0a1.post1.dev0",
        "1.0.0a1.post1",
        "1.0.0",
        "1.0.0+a",
        "1.0.0+b",
        "1.0.0.post1.dev0",
        "1.0.0.post1",
    ];
    let mut map = IndexMap::new();
    for label in ascending {
        map.insert(label.to_string(), ());
    }
    let sorted = sort_versions_map(map, VersionScheme::Pep440);
    let actual: Vec<&str> = sorted.keys().map(String::as_str).collect();
    let mut expected: Vec<&str> = ascending.to_vec();
    expected.reverse();
    assert_eq!(actual, expected);
}

#[test]
fn semver_build_metadata_ties_break_deterministically_and_refuse_alias_tie() {
    let mut map = IndexMap::new();
    map.insert("v1.0.0+build.1".to_string(), ());
    map.insert("v1.0.0+build.2".to_string(), ());
    let sorted_a = sort_versions_map(map, VersionScheme::SemVer);

    let mut map_rev = IndexMap::new();
    map_rev.insert("v1.0.0+build.2".to_string(), ());
    map_rev.insert("v1.0.0+build.1".to_string(), ());
    let sorted_b = sort_versions_map(map_rev, VersionScheme::SemVer);

    let expected = vec!["v1.0.0+build.2", "v1.0.0+build.1"];
    assert_eq!(
        sorted_a.keys().map(String::as_str).collect::<Vec<_>>(),
        expected
    );
    assert_eq!(
        sorted_b.keys().map(String::as_str).collect::<Vec<_>>(),
        expected
    );

    let versions =
        vec!["v1.0.0+build.1".to_string(), "v1.0.0+build.2".to_string()];
    let tracks = default_tracks();
    let err = select_latest(
        &versions,
        "stable",
        &tracks["stable"],
        VersionScheme::SemVer,
    )
    .expect_err("tied semver build metadata must refuse alias");
    assert!(matches!(err, DoxiteError::AmbiguousVersionTie { .. }));
}

#[test]
fn mixed_retained_history_preserves_legacy_and_rejects_bad_incoming() {
    let mut map = IndexMap::new();
    map.insert("docs-1.9".to_string(), ());
    map.insert("v1.0".to_string(), ());
    map.insert("v1.2.0".to_string(), ());
    map.insert("v1.2.0-nightly.2".to_string(), ());
    map.insert("v1.2.0-nightly.10".to_string(), ());
    let sorted = sort_versions_map(map, VersionScheme::SemVer);
    let keys: Vec<&str> = sorted.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "v1.2.0",
            "v1.2.0-nightly.10",
            "v1.2.0-nightly.2",
            "docs-1.9",
            "v1.0"
        ]
    );

    assert!(validate_version_label("1.2", VersionScheme::SemVer).is_err());
    assert!(validate_version_label("../1.0", VersionScheme::SemVer).is_err());
    assert!(validate_version_label("v1.2.0", VersionScheme::SemVer).is_ok());
}

#[test]
fn fnmatchcase_matches_python_edge_cases() {
    assert!(fnmatchcase("v1.0.0", "v*"));
    assert!(fnmatchcase("a/b/c", "*"));
    assert!(fnmatchcase("a/b", "a?b"));
    assert!(!fnmatchcase("V1.0", "v*"));
    assert!(fnmatchcase("a[b", "a[b"));
    assert!(fnmatchcase("]", "[]]"));
    assert!(!fnmatchcase("]", "[!]]"));
    assert!(fnmatchcase("b", "[a-c]"));
    assert!(!fnmatchcase("d", "[a-c]"));
    assert!(fnmatchcase("d", "[!a-c]"));
    assert!(fnmatchcase("v1.0", "v[0-9].*"));
}

#[test]
fn namespace_matching_bare_version_v_fallback_respects_scheme() {
    assert!(matches_namespace("1.0", "v*", VersionScheme::Pep440));
    assert!(!matches_namespace("1.0", "v*", VersionScheme::SemVer));
    assert!(matches_namespace("1.0.0", "v*", VersionScheme::SemVer));
    assert!(!matches_namespace("docs-1", "v*", VersionScheme::Pep440));
    assert!(!matches_namespace("stable", "v*", VersionScheme::Pep440));
}

#[test]
fn track_validation_handles_trailing_slash_duplicates_and_collisions() {
    assert_eq!(validate_alias("v1/").expect("canonical"), "v1");
    assert!(validate_alias("../escape").is_err());
    assert!(validate_alias("/stable").is_err());
    assert!(validate_alias("Stable").is_err());

    let mut tracks = default_tracks();
    tracks.insert(
        "v1".to_string(),
        TrackSpec {
            tag_namespace: "v1.*".to_string(),
            selector: TrackSelector::LatestFinal,
            alias: "v1/".to_string(),
        },
    );
    let validated =
        validate_track_configuration(&tracks, VersionScheme::Pep440, None)
            .expect("overlapping latest-final allowed");
    assert_eq!(validated["v1"].alias, "v1");

    let cfg = SiteConfiguration::from_toml_str(
        r#"
version-scheme = "semver"

[tracks.v1]
tag-namespace = "v1.*"
selector = "latest-final"
alias = "v1"
"#,
        "test.toml",
    )
    .expect("parse site config");
    assert_eq!(cfg.version_scheme, VersionScheme::SemVer);
    assert_eq!(cfg.tracks.len(), 1);
    assert_eq!(cfg.species.len(), default_species().len());

    assert!(
        SiteConfiguration::from_toml_str(
            "version-scheme = \"unknown\"\n",
            "bad.toml"
        )
        .is_err()
    );
    assert!(SiteConfiguration::from_toml_str("", "empty.toml").is_err());
}

#[test]
fn cobertura_and_lcov_extraction_and_validation() {
    let temp = TempDir::new().expect("tempdir");

    let cobertura = temp.path().join("coverage.xml");
    fs::write(
        &cobertura,
        r#"<?xml version="1.0"?><coverage line-rate="0.856"></coverage>"#,
    )
    .expect("write cobertura");
    assert_eq!(extract_cobertura_coverage(&cobertura).expect("rate"), 85);

    let xxe = temp.path().join("xxe.xml");
    fs::write(
        &xxe,
        r#"<?xml version="1.0"?>
<!DOCTYPE foo [ <!ENTITY ext SYSTEM "file:///etc/passwd"> ]>
<coverage line-rate="0.50">&ext;</coverage>"#,
    )
    .expect("write xxe");
    assert_eq!(extract_cobertura_coverage(&xxe).expect("xxe-safe"), 50);

    let bad_cobertura = temp.path().join("bad.xml");
    fs::write(&bad_cobertura, r#"<coverage line-rate="1.5"/>"#).expect("w");
    assert!(extract_cobertura_coverage(&bad_cobertura).is_err());

    let lcov = temp.path().join("lcov.info");
    fs::write(
        &lcov,
        "TN:\nSF:src/lib.rs\nDA:1,1\nDA:2,0\nDA:3,5\nDA:4,1\nend_of_record\n",
    )
    .expect("write lcov");
    assert_eq!(extract_lcov_coverage(&lcov).expect("lcov"), 75);

    let unclosed = temp.path().join("unclosed.info");
    fs::write(&unclosed, "SF:src/lib.rs\nDA:1,1\n").expect("write");
    assert!(extract_lcov_coverage(&unclosed).is_err());

    let empty_lcov = temp.path().join("empty.info");
    fs::write(&empty_lcov, "").expect("write");
    assert!(extract_lcov_coverage(&empty_lcov).is_err());

    let non_numeric = temp.path().join("bad-da.info");
    fs::write(&non_numeric, "SF:src/lib.rs\nDA:1,abc\nend_of_record\n")
        .expect("write");
    assert!(extract_lcov_coverage(&non_numeric).is_err());

    let no_da = temp.path().join("no-da.info");
    fs::write(&no_da, "SF:src/lib.rs\nend_of_record\n").expect("write");
    assert!(extract_lcov_coverage(&no_da).is_err());

    let artifacts = temp.path().join("artifacts");
    let llvm = artifacts.join("coverage-llvm-cov");
    fs::create_dir_all(&llvm).expect("mkdir");
    fs::copy(&lcov, llvm.join("lcov.info")).expect("copy");
    let species = default_species();
    assert_eq!(
        extract_species_coverage(&artifacts, &species["coverage-llvm-cov"])
            .expect("species coverage"),
        Some(75)
    );
    assert_eq!(species["coverage-llvm-cov"].role, SpeciesRole::Coverage);
    assert_eq!(
        species["coverage-llvm-cov"].report_format,
        Some(CoverageReportFormat::Lcov)
    );
}

fn pep440_strategy() -> impl Strategy<Value = String> {
    (
        0u16..5,
        0u16..5,
        0u16..5,
        prop_oneof![
            Just(String::new()),
            (0u16..3).prop_map(|n| format!("a{n}")),
            (0u16..3).prop_map(|n| format!("b{n}")),
            (0u16..3).prop_map(|n| format!("rc{n}")),
        ],
        prop_oneof![
            Just(String::new()),
            (0u16..3).prop_map(|n| format!(".post{n}")),
        ],
        prop_oneof![
            Just(String::new()),
            (0u16..3).prop_map(|n| format!(".dev{n}")),
        ],
        prop_oneof![
            Just(String::new()),
            Just("+a".to_string()),
            Just("+b".to_string()),
        ],
    )
        .prop_map(|(maj, min, pat, pre, post, dev, local)| {
            format!("{maj}.{min}.{pat}{pre}{post}{dev}{local}")
        })
}

fn semver_strategy() -> impl Strategy<Value = String> {
    (
        0u16..5,
        0u16..5,
        0u16..5,
        prop_oneof![
            Just(String::new()),
            (0u16..5).prop_map(|n| format!("-{n}")),
            (0u16..5).prop_map(|n| format!("-alpha.{n}")),
            (0u16..5).prop_map(|n| format!("-rc.{n}")),
        ],
        prop_oneof![
            Just(String::new()),
            Just("+build.1".to_string()),
            Just("+build.2".to_string()),
        ],
    )
        .prop_map(|(maj, min, pat, pre, build)| {
            format!("{maj}.{min}.{pat}{pre}{build}")
        })
}

proptest! {
    #[test]
    fn pep440_ordering_is_total_preorder(
        a in pep440_strategy(),
        b in pep440_strategy(),
        c in pep440_strategy(),
    ) {
        let pa = parse_package_version(&a, VersionScheme::Pep440).expect("a");
        let pb = parse_package_version(&b, VersionScheme::Pep440).expect("b");
        let pc = parse_package_version(&c, VersionScheme::Pep440).expect("c");

        prop_assert_eq!(pa.cmp_precedence(&pa), Ordering::Equal);
        prop_assert_eq!(
            pa.cmp_precedence(&pb),
            pb.cmp_precedence(&pa).reverse()
        );
        if pa.cmp_precedence(&pb) != Ordering::Greater
            && pb.cmp_precedence(&pc) != Ordering::Greater
        {
            prop_assert_ne!(pa.cmp_precedence(&pc), Ordering::Greater);
        }
    }

    #[test]
    fn semver_ordering_is_total_preorder_and_ignores_build_metadata(
        a in semver_strategy(),
        b in semver_strategy(),
        c in semver_strategy(),
    ) {
        let pa = parse_package_version(&a, VersionScheme::SemVer).expect("a");
        let pb = parse_package_version(&b, VersionScheme::SemVer).expect("b");
        let pc = parse_package_version(&c, VersionScheme::SemVer).expect("c");

        prop_assert_eq!(pa.cmp_precedence(&pa), Ordering::Equal);
        prop_assert_eq!(
            pa.cmp_precedence(&pb),
            pb.cmp_precedence(&pa).reverse()
        );
        if pa.cmp_precedence(&pb) != Ordering::Greater
            && pb.cmp_precedence(&pc) != Ordering::Greater
        {
            prop_assert_ne!(pa.cmp_precedence(&pc), Ordering::Greater);
        }
    }

    #[test]
    fn fnmatchcase_wildcard_and_literal_invariants(
        text in "[a-zA-Z0-9._/-]{0,20}",
    ) {
        let wrapped = format!("*{text}*");
        prop_assert!(fnmatchcase(&text, "*"));
        prop_assert!(fnmatchcase(&text, &wrapped));
        if !text.contains(['*', '?', '[']) {
            prop_assert!(fnmatchcase(&text, &text));
        }
    }

    #[test]
    fn validate_alias_accepts_kebab_and_rejects_traversal(
        raw in "[a-z0-9][a-z0-9-]{0,16}",
        trailing_slashes in 0usize..3,
    ) {
        let with_slashes = format!("{raw}{}", "/".repeat(trailing_slashes));
        let is_reserved_dos = matches!(
            raw.as_str(),
            "con" | "prn" | "aux" | "nul"
                | "com1" | "com2" | "com3" | "com4" | "com5"
                | "com6" | "com7" | "com8" | "com9"
                | "lpt1" | "lpt2" | "lpt3" | "lpt4" | "lpt5"
                | "lpt6" | "lpt7" | "lpt8" | "lpt9"
        );
        if is_reserved_dos {
            prop_assert!(validate_alias(&with_slashes).is_err());
        } else {
            let canonical =
                validate_alias(&with_slashes).expect("valid kebab");
            prop_assert_eq!(canonical, raw);
        }
    }

    #[test]
    fn validate_alias_rejects_slash_prefix_and_parent_segments(
        suffix in "[a-z0-9-]{1,12}",
    ) {
        let abs = format!("/{suffix}");
        let lead_parent = format!("../{suffix}");
        let mid_parent = format!("{suffix}/../x");
        prop_assert!(validate_alias(&abs).is_err());
        prop_assert!(validate_alias(&lead_parent).is_err());
        prop_assert!(validate_alias(&mid_parent).is_err());
    }
}
