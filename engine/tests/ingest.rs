//! Unpack + unlock over the synthetic fixtures in `samples/pdf`, using the real PDFium library.
//! Needs `runtime/fetch-pdfium.sh` to have run (or `PRAMANAM_PDFIUM` set).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use pramanam_engine::ingest::Limits;
use pramanam_engine::pdf::{LockState, Pdf};
use pramanam_engine::sniff::FileKind;
use pramanam_engine::unlock::{Candidate, PasswordSource, Secrets};
use pramanam_engine::vault::{DerivationKind, Vault};
use zip::write::SimpleFileOptions;

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../samples/pdf")
        .join(name)
}

/// Try the fixture's password on every file, labelled as Aranya's saved password.
fn aranya() -> Vec<Candidate> {
    vec![Candidate {
        password: "ASHA3101".into(),
        source: PasswordSource::Saved("Aranya".into()),
    }]
}

fn pdf() -> &'static Pdf {
    Pdf::get().expect("PDFium missing: run runtime/fetch-pdfium.sh")
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut z = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in entries {
        z.start_file(*name, opts).unwrap();
        z.write_all(bytes).unwrap();
    }
    z.finish().unwrap();
}

#[test]
fn fixtures_are_what_they_claim() {
    let p = pdf();
    let open = fs::read(sample("statement-open.pdf")).unwrap();
    let locked = fs::read(sample("statement-locked.pdf")).unwrap();
    assert_eq!(p.lock_state(&open).unwrap(), LockState::Open);
    assert_eq!(p.lock_state(&locked).unwrap(), LockState::Locked);
    assert!(p.unlock(&locked, "wrong").unwrap().is_none());
    let unlocked = p.unlock(&locked, "ASHA3101").unwrap().unwrap();
    assert_eq!(p.lock_state(&unlocked).unwrap(), LockState::Open);
    assert_eq!(p.page_count(&unlocked).unwrap(), 1);
}

#[test]
fn saved_password_unlocks_and_original_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    let r = v
        .ingest(
            &[sample("statement-locked.pdf")],
            &aranya(),
            Limits::default(),
        )
        .unwrap();
    assert_eq!((r.added, r.unlocked), (1, 1));
    assert!(r.needs_password.is_empty(), "{r:?}");

    let files = v.files().unwrap();
    assert_eq!(files.len(), 2);
    let original = files.iter().find(|f| f.locked).unwrap();
    let copy = files.iter().find(|f| !f.locked).unwrap();
    assert_eq!(original.unlocked_copy, Some(copy.hash));
    assert!(!original.needs_password());
    assert_eq!(copy.names, vec!["statement-locked.pdf"]);
    let d = &copy.derived_from[0];
    assert_eq!(
        (d.parent, d.kind),
        (original.hash, DerivationKind::Unlocked)
    );
    assert_eq!(d.detail, "remembered:Aranya");
    assert!(d.engine.starts_with("pdfium "), "{}", d.engine);
    // The original bytes are untouched.
    assert_eq!(
        fs::read(v.store().path_of(&original.hash)).unwrap(),
        fs::read(sample("statement-locked.pdf")).unwrap()
    );

    // Adding it again changes nothing.
    let again = v
        .ingest(
            &[sample("statement-locked.pdf")],
            &aranya(),
            Limits::default(),
        )
        .unwrap();
    assert_eq!((again.duplicates, again.unlocked), (1, 0));
    assert_eq!(v.files().unwrap().len(), 2);
}

#[test]
fn unknown_password_is_asked_then_saved_by_caller() {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    let r = v
        .ingest(
            &[sample("statement-locked-other.pdf")],
            &aranya(),
            Limits::default(),
        )
        .unwrap();
    assert_eq!(r.needs_password.len(), 1);
    let h = r.needs_password[0];
    assert_eq!(v.locked_files().unwrap().len(), 1);

    assert!(!v.unlock_with_password(&h, "guess").unwrap());
    assert!(v.unlock_with_password(&h, "not-in-profile-77").unwrap());
    assert!(v.locked_files().unwrap().is_empty());
    let copy = v.file(&h).unwrap().unwrap().unlocked_copy.unwrap();
    assert_eq!(
        v.file(&copy).unwrap().unwrap().derived_from[0].detail,
        "typed"
    );

    // Saved for its institution, it opens the next file recognised as coming from there.
    let mut k = Secrets::default();
    k.save_for("Kosh", "not-in-profile-77");
    let tmp2 = tempfile::tempdir().unwrap();
    let mut v2 = Vault::create(&tmp2.path().join("v")).unwrap();
    let dir = tmp2.path().join("Kosh");
    fs::create_dir_all(&dir).unwrap();
    fs::copy(sample("statement-locked-other.pdf"), dir.join("note.pdf")).unwrap();
    let r2 = v2
        .ingest(&[dir.join("note.pdf")], &k, Limits::default())
        .unwrap();
    assert_eq!(r2.unlocked, 1);
}

#[test]
fn retry_after_saving_a_password() {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    let r = v
        .ingest(
            &[sample("statement-locked.pdf")],
            &Vec::new(),
            Limits::default(),
        )
        .unwrap();
    assert_eq!(r.needs_password.len(), 1);
    let r = v.retry_locked(&aranya()).unwrap();
    assert!(r.needs_password.is_empty());
    assert!(v.locked_files().unwrap().is_empty());
}

#[test]
fn zips_unpack_recursively_and_skip_junk() {
    let tmp = tempfile::tempdir().unwrap();
    let inner = tmp.path().join("inner.zip");
    write_zip(
        &inner,
        &[("2024/may.csv", b"date,amount\n2024-05-01,10.00\n")],
    );
    let outer = tmp.path().join("statements.zip");
    write_zip(
        &outer,
        &[
            (
                "april/statement-open.pdf",
                &fs::read(sample("statement-open.pdf")).unwrap(),
            ),
            (
                "april/statement-locked.pdf",
                &fs::read(sample("statement-locked.pdf")).unwrap(),
            ),
            ("more/inner.zip", &fs::read(&inner).unwrap()),
            ("__MACOSX/april/._statement-open.pdf", b"junk"),
            ("april/.DS_Store", b"junk"),
        ],
    );

    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    let r = v
        .ingest(&[outer.clone()], &aranya(), Limits::default())
        .unwrap();
    // open pdf, locked pdf, inner zip, may.csv
    assert_eq!((r.added, r.extracted, r.unlocked), (1, 4, 1), "{r:?}");
    assert!(r.problems.is_empty(), "{r:?}");

    let files = v.files().unwrap();
    // outer + 4 extracted + 1 unlocked copy
    assert_eq!(files.len(), 6);
    let outer_entry = files
        .iter()
        .find(|f| f.names == ["statements.zip"])
        .unwrap();
    assert_eq!(
        (outer_entry.kind, outer_entry.extracted),
        (FileKind::Zip, 3)
    );
    let csv = files.iter().find(|f| f.names == ["may.csv"]).unwrap();
    assert_eq!(csv.derived_from[0].detail, "2024/may.csv");
    assert!(!files.iter().any(|f| {
        f.names
            .iter()
            .any(|n| n.contains("DS_Store") || n.starts_with("._"))
    }));

    // Same archive again: nothing new, nothing doubled.
    let again = v.ingest(&[outer], &aranya(), Limits::default()).unwrap();
    assert_eq!(
        (again.duplicates, again.extracted, again.unlocked),
        (1, 0, 0)
    );
    assert_eq!(v.files().unwrap().len(), 6);
}

#[test]
fn oversized_entries_are_not_stored() {
    let tmp = tempfile::tempdir().unwrap();
    let bomb = tmp.path().join("bomb.zip");
    write_zip(
        &bomb,
        &[("zeros.bin", &vec![0u8; 200_000]), ("ok.csv", b"a,b\n")],
    );
    let limits = Limits {
        max_entry_bytes: 100_000,
        ..Limits::default()
    };
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    let r = v.ingest(&[bomb], &Vec::new(), limits).unwrap();
    assert_eq!(r.extracted, 1);
    assert_eq!(r.problems.len(), 1, "{r:?}");
    assert!(v.files().unwrap().iter().all(|f| f.names != ["zeros.bin"]));
}

#[test]
fn nesting_is_bounded() {
    let tmp = tempfile::tempdir().unwrap();
    let mut path = tmp.path().join("z0.zip");
    write_zip(&path, &[("deep.csv", b"x\n")]);
    for i in 1..6 {
        let next = tmp.path().join(format!("z{i}.zip"));
        write_zip(
            &next,
            &[(&format!("z{}.zip", i - 1), &fs::read(&path).unwrap())],
        );
        path = next;
    }
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    let r = v
        .ingest(
            &[path],
            &Vec::new(),
            Limits {
                max_depth: 3,
                ..Limits::default()
            },
        )
        .unwrap();
    assert_eq!(r.problems.len(), 1, "{r:?}");
    assert!(v.files().unwrap().iter().all(|f| f.names != ["deep.csv"]));
}

#[test]
fn saved_password_is_used_only_when_institution_is_recognised() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Secrets::default();
    s.save_for("Aranya", "ASHA3101");

    // Recognised from the archive path: opened automatically, provenance names the institution.
    let zip_path = tmp.path().join("downloads.zip");
    write_zip(
        &zip_path,
        &[(
            "Aranya/2024-04.pdf",
            &fs::read(sample("statement-locked.pdf")).unwrap(),
        )],
    );
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    let r = v.ingest(&[zip_path], &s, Limits::default()).unwrap();
    assert_eq!(r.unlocked, 1, "{r:?}");
    let copy = v
        .files()
        .unwrap()
        .into_iter()
        .find(|f| {
            f.derived_from
                .iter()
                .any(|d| d.kind == DerivationKind::Unlocked)
        })
        .unwrap();
    assert_eq!(copy.derived_from[0].detail, "remembered:Aranya");

    // Recognised from the folder it was dropped from.
    let dir = tmp.path().join("Aranya Statements");
    fs::create_dir_all(&dir).unwrap();
    fs::copy(sample("statement-locked.pdf"), dir.join("apr.pdf")).unwrap();
    let mut v2 = Vault::create(&tmp.path().join("v2")).unwrap();
    assert_eq!(
        v2.ingest(&[dir.join("apr.pdf")], &s, Limits::default())
            .unwrap()
            .unlocked,
        1
    );

    // Not recognised: the saved password would work, but it is not tried. Ask the user.
    let mut v3 = Vault::create(&tmp.path().join("v3")).unwrap();
    let r3 = v3
        .ingest(&[sample("statement-locked.pdf")], &s, Limits::default())
        .unwrap();
    assert_eq!((r3.unlocked, r3.needs_password.len()), (0, 1));
}
