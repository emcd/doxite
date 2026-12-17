//! Unit tests for portable Windows-safe namespace preflight, verbatim path
//! normalization, non-ordinary archive/path rejection, and host directory alias
//! materialization guards.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    io::{Cursor, ErrorKind, Write},
    path::{Path, PathBuf},
};

use doxite::{
    ArchiveFormat, CheckpointClearanceAction, CheckpointMetadata, DirHostOps,
    DoxiteError, EntryKind, ExclusiveTreeWriter, FILE_ATTRIBUTE_REPARSE_POINT,
    HostMeta, NamespacePreflight, VersionScheme,
    compute_windows_readonly_attributes, decide_checkpoint_clearance,
    ensure_exact_directory_with, inspect_archive_bytes,
    is_windows_reparse_attribute, normalize_windows_verbatim_path,
    remove_exact_directory_with, safe_extract_archive_bytes, validate_alias,
    validate_legacy_inventory, validate_species_id,
    validate_species_relative_path, validate_version_label,
    validate_windows_safe_segment,
};
use lzma_rust2::{XzOptions, XzWriter};
use tar::{Builder, EntryType, Header};
use tempfile::TempDir;

fn build_raw_tar_xz(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar_buf = Vec::new();
    {
        let mut builder = Builder::new(&mut tar_buf);
        for (name, data) in members {
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Regular);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            // Write member name directly into GNU long-name / header path
            // without `tar::Builder` rejecting drive letters or special names.
            let name_bytes = name.as_bytes();
            assert!(name_bytes.len() < 100, "test member name too long");
            let raw = header.as_gnu_mut().expect("gnu header");
            raw.name[..name_bytes.len()].copy_from_slice(name_bytes);
            raw.name[name_bytes.len()..].fill(0);
            header.set_cksum();
            builder
                .append(&header, Cursor::new(*data))
                .expect("append raw member");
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
    xz_buf
}

#[test]
fn verbatim_windows_path_normalization_handles_drive_unc_and_limits() {
    assert_eq!(
        normalize_windows_verbatim_path(r"\\?\C:\Users\runner\repo"),
        Some(r"C:\Users\runner\repo".to_string())
    );
    assert_eq!(
        normalize_windows_verbatim_path(r"\\?\C:\"),
        Some(r"C:\".to_string())
    );
    assert_eq!(
        normalize_windows_verbatim_path(r"\\?\UNC\fileserver\share\repo"),
        Some(r"\\fileserver\share\repo".to_string())
    );
    // Non-verbatim paths and Volume GUID paths stay untouched.
    assert_eq!(normalize_windows_verbatim_path(r"C:\Users\runner"), None);
    assert_eq!(normalize_windows_verbatim_path("/home/me/doxite"), None);
    assert_eq!(
        normalize_windows_verbatim_path(r"\\?\Volume{1234-5678}\repo"),
        None
    );
    // Paths >= 260 UTF-16 units stay verbatim.
    let long = format!(r"\\?\C:\{}", "a".repeat(260));
    assert_eq!(normalize_windows_verbatim_path(&long), None);
    // Trailing dot, trailing space, or reserved DOS device segments stay verbatim.
    assert_eq!(
        normalize_windows_verbatim_path(r"\\?\C:\dir\trailing."),
        None
    );
    assert_eq!(
        normalize_windows_verbatim_path(r"\\?\C:\dir\trailing "),
        None
    );
    assert_eq!(normalize_windows_verbatim_path(r"\\?\C:\dir\CON"), None);
}

#[test]
fn non_ordinary_windows_names_refused_portably_with_leading_dot_controls() {
    let temp = TempDir::new().expect("tempdir");

    // Positive controls: leading-dot files like .nojekyll and .buildinfo succeed.
    for ok_name in [".nojekyll", ".buildinfo", "v1.0.0/.buildinfo"] {
        let xz = build_raw_tar_xz(&[(ok_name, b"ok")]);
        let out = temp
            .path()
            .join(format!("ok-{}", ok_name.replace(['/', '.'], "_")));
        safe_extract_archive_bytes(
            &xz,
            ArchiveFormat::TarXz,
            &out,
            "ok.tar.xz",
        )
        .unwrap_or_else(|e| panic!("positive control {ok_name} failed: {e}"));
    }

    // Non-ordinary Windows names MUST fail closed on all operating systems
    // before extracting any file (including an earlier benign sibling).
    let bad_members = [
        "C:evil.txt",
        "C:/evil.txt",
        "./C:/evil.txt",
        "index.html:extra",
        "docs/index.html:Zone.Identifier",
        "CON.html",
        "nul",
        "COM¹.txt",
        "LPT².html",
        "com9",
        "lpt³.md",
        "index.html.",
        "guide ",
        "bad<name>.html",
        "bad|pipe.html",
        "bad?query.html",
        "bad*glob.html",
        "ctrl\x01char.html",
    ];
    for (idx, bad) in bad_members.iter().enumerate() {
        let xz = build_raw_tar_xz(&[("benign.txt", b"safe"), (bad, b"boom")]);
        let dest = temp.path().join(format!("reject-{idx}"));
        let err = safe_extract_archive_bytes(
            &xz,
            ArchiveFormat::TarXz,
            &dest,
            "bad.tar.xz",
        )
        .unwrap_err();
        assert!(
            matches!(err, DoxiteError::ArchiveInvalidity { .. }),
            "expected ArchiveInvalidity for {bad:?}, got {err:?}"
        );
        assert!(
            !dest.exists(),
            "destination must stay uncreated on Pass-1 rejection of {bad:?}"
        );
        assert!(
            inspect_archive_bytes(&xz, ArchiveFormat::TarXz, "bad.tar.xz")
                .is_err(),
            "inspect_archive_bytes must also reject {bad:?}"
        );
    }

    // Relative-path validators reject non-ordinary Windows names too.
    assert!(validate_windows_safe_segment(".nojekyll").is_ok());
    assert!(validate_windows_safe_segment(".buildinfo").is_ok());
    assert!(validate_species_id("con").is_err());
    assert!(validate_species_id("nul").is_err());
    assert!(validate_species_id("com1").is_err());
    assert!(validate_alias("prn").is_err());
    assert!(validate_alias("lpt9").is_err());
    assert!(
        validate_species_relative_path("docs", "source", "C:evil").is_err()
    );
    assert!(
        validate_species_relative_path("docs", "entry", "index.html:extra")
            .is_err()
    );
    assert!(
        validate_species_relative_path("docs", "report", "COM¹.xml").is_err()
    );
    assert!(
        validate_species_relative_path("docs", "source", "docs ").is_err()
    );
    assert!(validate_version_label("C:1.0.0", VersionScheme::SemVer).is_err());
    assert!(validate_version_label("1.0.0.", VersionScheme::SemVer).is_err());

    // Legacy inventory rejects drive prefixes, ADS, and reserved device names.
    let site = temp.path().join("inv-site");
    fs::create_dir_all(&site).expect("mkdir site");
    for bad in ["C:evil.html", "index.html:extra", "CON.html", "COM¹.txt"] {
        let inv = temp.path().join("inv.toml");
        fs::write(
            &inv,
            format!("[[entries]]\npath = \"{bad}\"\nsemantics = \"follow\"\n"),
        )
        .expect("write inv");
        assert!(
            validate_legacy_inventory(&site, &inv).is_err(),
            "inventory must reject {bad:?}"
        );
    }
}

#[test]
fn implicit_ancestor_and_dual_fold_archive_collisions_refused_before_extract()
{
    let temp = TempDir::new().expect("tempdir");

    // File-only archive cases whose full paths differ, but implicit ancestor
    // directories collide under portable dual-fold preflight.
    let collision_pairs: &[(&str, &str, &str)] = &[
        ("ascii-ancestor", "Guide/a.html", "guide/b.html"),
        ("kelvin-ancestor", "k/a.html", "\u{212A}/b.html"),
        ("eszett-ancestor", "\u{00DF}/a.html", "SS/b.html"),
        ("sibling-file", "v1.0.0/Guide.html", "v1.0.0/guide.html"),
        ("kelvin-file", "v1.0.0/K.html", "v1.0.0/\u{212A}.html"),
    ];
    for (label, first, second) in collision_pairs {
        let xz = build_raw_tar_xz(&[
            ("benign.txt", b"safe"),
            (first, b"one"),
            (second, b"two"),
        ]);
        let dest = temp.path().join(format!("collide-{label}"));
        let err = safe_extract_archive_bytes(
            &xz,
            ArchiveFormat::TarXz,
            &dest,
            label,
        )
        .expect_err("colliding archive must fail closed");
        assert!(
            matches!(err, DoxiteError::ArchiveInvalidity { .. }),
            "{label}: expected ArchiveInvalidity, got {err:?}"
        );
        assert!(
            !dest.exists(),
            "{label}: pre-extraction preflight must prevent creating any files or directories"
        );
    }

    // File-vs-directory collision in pure preflight.
    let mut preflight = NamespacePreflight::new();
    preflight
        .register("Guide/a.html", EntryKind::File)
        .expect("register first");
    assert!(preflight.register("Guide", EntryKind::File).is_err());
    assert!(preflight.register("guide/b.html", EntryKind::File).is_err());
}

struct VirtualDir {
    original_name: String,
    files: BTreeMap<String, Vec<u8>>,
}

/// Deterministic in-memory [`DirHostOps`] fixture simulating a volume with
/// host-level directory aliasing (such as Windows 8.3 short names where
/// `LONGDI~1` and `longdirectory` resolve to the same physical directory while
/// `read_dir` reports only the originally created name).
struct AliasingHostOps {
    /// Maps an incoming segment name to its canonical physical key.
    alias_map: BTreeMap<String, String>,
    /// Physical directory key -> original created spelling and child files.
    dirs: RefCell<BTreeMap<String, VirtualDir>>,
    removed_calls: RefCell<Vec<PathBuf>>,
}

impl AliasingHostOps {
    fn new_83_fixture() -> Self {
        let mut alias_map = BTreeMap::new();
        alias_map.insert("LONGDI~1".to_string(), "phys-longdir".to_string());
        alias_map
            .insert("longdirectory".to_string(), "phys-longdir".to_string());
        Self {
            alias_map,
            dirs: RefCell::new(BTreeMap::new()),
            removed_calls: RefCell::new(Vec::new()),
        }
    }

    fn phys_key(&self, segment: &str) -> String {
        self.alias_map
            .get(segment)
            .cloned()
            .unwrap_or_else(|| segment.to_string())
    }
}

impl DirHostOps for AliasingHostOps {
    fn create_dir(&self, path: &Path) -> std::io::Result<()> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("utf8 dir name");
        let key = self.phys_key(name);
        let mut dirs = self.dirs.borrow_mut();
        if dirs.contains_key(&key) {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                "simulated 8.3 host directory alias collision",
            ));
        }
        dirs.insert(
            key,
            VirtualDir {
                original_name: name.to_string(),
                files: BTreeMap::new(),
            },
        );
        Ok(())
    }

    fn read_dir_names(&self, _dir: &Path) -> std::io::Result<Vec<String>> {
        let dirs = self.dirs.borrow();
        Ok(dirs.values().map(|dir| dir.original_name.clone()).collect())
    }

    fn symlink_metadata(&self, path: &Path) -> std::io::Result<HostMeta> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("utf8 name");
        let key = self.phys_key(name);
        let dirs = self.dirs.borrow();
        if dirs.contains_key(&key) {
            Ok(HostMeta {
                is_dir: true,
                is_link: false,
            })
        } else {
            Err(std::io::Error::new(ErrorKind::NotFound, "absent"))
        }
    }

    fn remove_dir_all(&self, path: &Path) -> std::io::Result<()> {
        self.removed_calls.borrow_mut().push(path.to_path_buf());
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("utf8 name");
        let key = self.phys_key(name);
        self.dirs.borrow_mut().remove(&key);
        Ok(())
    }

    fn write_new_file(
        &self,
        path: &Path,
        bytes: &[u8],
    ) -> std::io::Result<()> {
        let parent_name = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .expect("parent dir");
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("file name");
        let key = self.phys_key(parent_name);
        let mut dirs = self.dirs.borrow_mut();
        let Some(vdir) = dirs.get_mut(&key) else {
            return Err(std::io::Error::new(ErrorKind::NotFound, "no dir"));
        };
        if vdir.files.contains_key(file_name) {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                "file exists",
            ));
        }
        vdir.files.insert(file_name.to_string(), bytes.to_vec());
        Ok(())
    }
}

#[test]
fn host_directory_alias_refuses_merge_with_distinct_children_and_aliased_removal()
 {
    // Notice "LONGDI~1" and "longdirectory" have distinct uppercase and
    // lowercase folds, so portable string preflight accepts both; host-enforced
    // exclusive create_dir + parent read_dir verification MUST catch them!
    let mut preflight = NamespacePreflight::new();
    preflight
        .register("LONGDI~1/a.html", EntryKind::File)
        .expect("preflight accepts LONGDI~1/a.html");
    preflight
        .register("longdirectory/b.html", EntryKind::File)
        .expect("preflight accepts longdirectory/b.html");

    let ops = AliasingHostOps::new_83_fixture();
    let root = PathBuf::from("/virtual-staging");

    // 1. Distinct child filenames (a.html vs b.html) under aliased directories:
    //    creating LONGDI~1/a.html succeeds, then longdirectory/b.html MUST fail
    //    closed on exclusive create_dir instead of merging into LONGDI~1!
    let mut writer = ExclusiveTreeWriter::new(root.clone(), &ops);
    writer
        .write_fresh_file("LONGDI~1/a.html", b"from-short", true)
        .expect("first aliased directory creates cleanly");
    let merge_err = writer
        .write_fresh_file("longdirectory/b.html", b"from-long", true)
        .expect_err("second aliased directory MUST refuse merge");
    assert!(matches!(merge_err, DoxiteError::ArchiveInvalidity { .. }));
    {
        let dirs = ops.dirs.borrow();
        let vdir = dirs.get("phys-longdir").expect("original dir retained");
        assert_eq!(vdir.original_name, "LONGDI~1");
        assert!(vdir.files.contains_key("a.html"));
        assert!(
            !vdir.files.contains_key("b.html"),
            "second file must NOT be written into aliased directory"
        );
    }

    // 2. Reusing "longdirectory" via ensure_exact_directory_with MUST fail
    //    closed because read_dir lists only "LONGDI~1".
    let reuse_err = ensure_exact_directory_with(&ops, &root, "longdirectory")
        .expect_err("aliased directory reuse must refuse");
    assert!(matches!(
        reuse_err,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));

    // 3. Removing "longdirectory" via remove_exact_directory_with MUST fail
    //    closed WITHOUT calling remove_dir_all on the aliased LONGDI~1 target!
    let remove_err = remove_exact_directory_with(&ops, &root, "longdirectory")
        .expect_err("aliased directory removal must refuse");
    assert!(matches!(
        remove_err,
        DoxiteError::PublicationSourceInvalidity { .. }
    ));
    assert!(
        ops.removed_calls.borrow().is_empty(),
        "remove_dir_all must NEVER be called for an unexpected host alias"
    );
    assert!(
        ops.dirs.borrow().contains_key("phys-longdir"),
        "aliased directory must survive untouched"
    );

    // 4. Positive control: exact-spelling removal ("LONGDI~1") succeeds cleanly.
    remove_exact_directory_with(&ops, &root, "LONGDI~1")
        .expect("exact-spelling directory removal succeeds");
    assert!(!ops.dirs.borrow().contains_key("phys-longdir"));
}

#[test]
fn checkpoint_clearance_policy_refuses_reparse_points_and_multi_linked_readonly()
 {
    // Undecodable Windows reparse attribute (even combined with readonly) MUST
    // classify as a reparse point unconditionally without needing read_link.
    assert!(is_windows_reparse_attribute(FILE_ATTRIBUTE_REPARSE_POINT));
    assert!(is_windows_reparse_attribute(
        FILE_ATTRIBUTE_REPARSE_POINT | 0x0001
    ));
    assert!(!is_windows_reparse_attribute(0x0001));
    assert!(!is_windows_reparse_attribute(0x0020));

    // Any symlink or reparse point refuses on both Unix and Windows.
    let reparse_meta = CheckpointMetadata {
        is_symlink_or_reparse: true,
        is_regular_file: true,
        is_readonly: true,
        link_count: 1,
    };
    assert!(decide_checkpoint_clearance(reparse_meta, false).is_err());
    assert!(decide_checkpoint_clearance(reparse_meta, true).is_err());

    // Non-regular entries refuse on both Unix and Windows.
    let non_regular = CheckpointMetadata {
        is_symlink_or_reparse: false,
        is_regular_file: false,
        is_readonly: false,
        link_count: 1,
    };
    assert!(decide_checkpoint_clearance(non_regular, false).is_err());
    assert!(decide_checkpoint_clearance(non_regular, true).is_err());

    // Unix never performs in-place readonly clearance (so retained hard links
    // keep their original mode untouched).
    let multi_linked_ro = CheckpointMetadata {
        is_symlink_or_reparse: false,
        is_regular_file: true,
        is_readonly: true,
        link_count: 2,
    };
    assert_eq!(
        decide_checkpoint_clearance(multi_linked_ro, false),
        Ok(CheckpointClearanceAction::ReplaceWithoutClearance)
    );

    // Windows refuses in-place readonly clearance when hard link count > 1 so
    // a separately retained hard link never loses read-only protection.
    assert!(decide_checkpoint_clearance(multi_linked_ro, true).is_err());

    // Windows clears readonly only for a verified sole-linked regular file.
    let sole_linked_ro = CheckpointMetadata {
        is_symlink_or_reparse: false,
        is_regular_file: true,
        is_readonly: true,
        link_count: 1,
    };
    assert_eq!(
        decide_checkpoint_clearance(sole_linked_ro, true),
        Ok(CheckpointClearanceAction::ClearReadonlyThenRestoreOnFailure)
    );

    // Writable multi-linked checkpoints need no clearance on Windows either.
    let multi_linked_rw = CheckpointMetadata {
        is_symlink_or_reparse: false,
        is_regular_file: true,
        is_readonly: false,
        link_count: 2,
    };
    assert_eq!(
        decide_checkpoint_clearance(multi_linked_rw, true),
        Ok(CheckpointClearanceAction::ReplaceWithoutClearance)
    );

    // Handle-bound Windows attribute toggle preserves sibling flags and
    // substitutes FILE_ATTRIBUTE_NORMAL (0x0080) when clearing leaves zero.
    assert_eq!(compute_windows_readonly_attributes(0x0080, true), 0x0001);
    assert_eq!(compute_windows_readonly_attributes(0x0001, false), 0x0080);
    assert_eq!(compute_windows_readonly_attributes(0x0020, true), 0x0021);
    assert_eq!(compute_windows_readonly_attributes(0x0021, false), 0x0020);
}
