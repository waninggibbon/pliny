mod common;

use std::fs;

use common::{file, fixture, fixtures};
use pliny_proto_core::{DiskState, Document, Error, SaveOutcome};

const TEXT_FIXTURES: [&str; 7] = [
    "draft-10k.md",
    "crlf.md",
    "mixed-endings.md",
    "bom.md",
    "no-final-newline.md",
    "trailing-spaces.md",
    "empty.md",
];

/// Saves `edited` over `original` and returns the bytes on disk.
fn save(original: impl AsRef<[u8]>, edited: &str) -> Vec<u8> {
    let (_folder, path) = file(original);
    let mut doc = Document::open(&path).unwrap();
    doc.save(edited).unwrap();
    assert_eq!(doc.text(), edited);
    assert_eq!(Document::open(&path).unwrap().text(), edited);
    fs::read(path).unwrap()
}

#[test]
fn every_fixture_round_trips_byte_for_byte() {
    for name in TEXT_FIXTURES {
        let (_folder, path) = fixture(name);
        let before = fs::read(&path).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let mut doc = Document::open(&path).unwrap();
        let text = doc.text().to_owned();
        assert!(!text.contains('\r') && !text.starts_with('\u{feff}'));

        assert_eq!(doc.save(&text).unwrap(), SaveOutcome::Unchanged, "{name}");
        assert_eq!(fs::read(&path).unwrap(), before, "{name}");
        let after = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(after, modified, "{name} was rewritten");
    }
}

#[test]
fn edits_that_are_undone_and_saved_again_restore_every_fixture() {
    for name in TEXT_FIXTURES {
        let (_folder, path) = fixture(name);
        let before = fs::read(&path).unwrap();
        let mut doc = Document::open(&path).unwrap();
        let text = doc.text().to_owned();
        let edited = format!("x{text}");
        assert_eq!(doc.save(&edited).unwrap(), SaveOutcome::Written, "{name}");
        assert_ne!(fs::read(&path).unwrap(), before, "{name}");
        assert_eq!(doc.save(&text).unwrap(), SaveOutcome::Written, "{name}");
        assert_eq!(fs::read(&path).unwrap(), before, "{name}");
    }
}

#[test]
fn fixtures_still_contain_the_bytes_they_are_named_for() {
    let read = |name: &str| fs::read(fixtures().join(name)).unwrap();
    let crlf = String::from_utf8(read("crlf.md")).unwrap();
    assert_eq!(crlf.matches('\n').count(), crlf.matches("\r\n").count());
    let mixed = String::from_utf8(read("mixed-endings.md")).unwrap();
    let crlfs = mixed.matches("\r\n").count();
    assert!(crlfs > 0 && mixed.matches('\n').count() > crlfs);
    assert!(mixed.matches('\r').count() > crlfs);
    assert!(read("bom.md").starts_with(b"\xef\xbb\xbf"));
    assert!(!read("no-final-newline.md").ends_with(b"\n"));
    assert!(read("empty.md").is_empty());
    assert!(String::from_utf8(read("invalid-utf8.md")).is_err());
    assert!(read("trailing-spaces.md").windows(2).any(|w| w == b" \n"));
}

#[test]
fn a_one_word_edit_changes_only_that_word() {
    for (name, old, new) in [
        ("draft-10k.md", "disapproving", "patient"),
        ("draft-10k.md", "もったいない", "勿体無い"),
        ("crlf.md", "second", "2nd"),
        ("mixed-endings.md", "Unix", "Linux"),
        ("mixed-endings.md", "old Mac", "Classic"),
        ("mixed-endings.md", "Windows again", "Windows"),
        ("mixed-endings.md", "café", "tea"),
        ("bom.md", "Starts", "Opens"),
        ("no-final-newline.md", "stops", "ends"),
        ("trailing-spaces.md", "four", "4"),
    ] {
        let (_folder, path) = fixture(name);
        let before = String::from_utf8(fs::read(&path).unwrap()).unwrap();
        let mut doc = Document::open(&path).unwrap();
        let edited = doc.text().replacen(old, new, 1);
        assert_ne!(edited, doc.text(), "{old} isn't in {name}");
        doc.save(&edited).unwrap();
        let after = String::from_utf8(fs::read(&path).unwrap()).unwrap();
        assert_eq!(after, before.replacen(old, new, 1), "{name}: {old}");
    }
}

#[test]
fn edits_at_both_ends_leave_a_mixed_middle_alone() {
    let saved = save(
        "first\r\n\r\nsecond\n\nthird\r\rlast\r\n",
        "FIRST\n\nsecond\n\nthird\n\nLAST\n",
    );
    assert_eq!(saved, b"FIRST\r\n\r\nsecond\n\nthird\r\rLAST\r\n");
}

#[test]
fn new_lines_use_the_ending_nearby() {
    let mixed = "a\r\nb\r\nc\nd\n";
    assert_eq!(save(mixed, "a\nx\nb\nc\nd\n"), b"a\r\nx\r\nb\r\nc\nd\n");
    assert_eq!(save(mixed, "a\nb\nc\nx\nd\n"), b"a\r\nb\r\nc\nx\nd\n");
    assert_eq!(save("a\r\nb", "a\nb\n"), b"a\r\nb\r\n");
}

#[test]
fn deleting_lines_and_emptying_a_file_work() {
    assert_eq!(save("a\r\nb\nc\r\n", "a\nc\n"), b"a\r\nc\r\n");
    assert_eq!(save("a\r\nb\r\n", ""), b"");
    assert_eq!(save("\u{feff}a\r\n", ""), b"\xef\xbb\xbf");
    assert_eq!(save("", "hello\n"), b"hello\n");
}

#[test]
fn pasted_crlf_is_normalized_on_save() {
    let (_folder, path) = file("a\nb\n");
    let mut doc = Document::open(&path).unwrap();
    doc.save("a\r\nnew\r\nb\n").unwrap();
    assert_eq!(fs::read(path).unwrap(), b"a\nnew\nb\n");
    assert_eq!(doc.text(), "a\nnew\nb\n");
}

#[test]
fn refuses_text_that_is_not_utf8() {
    let (_folder, path) = fixture("invalid-utf8.md");
    let before = fs::read(&path).unwrap();
    let error = Document::open(&path).unwrap_err();
    assert!(matches!(error, Error::NotUtf8 { valid_up_to, .. } if valid_up_to == 21));
    assert!(error.to_string().contains("not UTF-8"));
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn a_missing_file_is_an_error() {
    let folder = tempfile::tempdir().unwrap();
    let error = Document::open(folder.path().join("nope.md")).unwrap_err();
    assert!(matches!(error, Error::Io { .. }));
}

#[test]
fn an_outside_change_is_a_conflict_until_reopened() {
    let (_folder, path) = file("mine\n");
    let mut doc = Document::open(&path).unwrap();
    assert_eq!(doc.disk_state().unwrap(), DiskState::Unchanged);
    fs::write(&path, "theirs\n").unwrap();
    assert_eq!(doc.disk_state().unwrap(), DiskState::Changed);

    for text in ["mine, edited\n", "mine\n"] {
        let error = doc.save(text).unwrap_err();
        let changed = DiskState::Changed;
        assert!(matches!(error, Error::Conflict { state, .. } if state == changed));
        assert_eq!(fs::read(&path).unwrap(), b"theirs\n");
    }

    // The documented way to overwrite: reopen, then save the editor's text.
    let mut reopened = Document::open(&path).unwrap();
    reopened.save("mine, edited\n").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"mine, edited\n");
}

#[test]
fn a_change_after_our_own_save_is_a_conflict() {
    let (_folder, path) = file("one\n");
    let mut doc = Document::open(&path).unwrap();
    doc.save("two\n").unwrap();
    doc.save("three\n").unwrap();
    fs::write(&path, "theirs\n").unwrap();
    assert!(matches!(doc.save("four\n"), Err(Error::Conflict { .. })));
}

#[test]
fn a_deleted_file_is_a_conflict_and_is_not_recreated() {
    let (_folder, path) = file("one\n");
    let mut doc = Document::open(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let missing = DiskState::Missing;
    assert_eq!(doc.disk_state().unwrap(), missing);
    assert!(matches!(doc.save("two\n"), Err(Error::Conflict { state, .. }) if state == missing));
    assert!(!path.exists());
}

#[test]
fn the_same_change_made_outside_is_not_a_conflict() {
    let (_folder, path) = file("one\r\n");
    let mut doc = Document::open(&path).unwrap();
    fs::write(&path, "two\r\n").unwrap();
    assert_eq!(doc.save("two\n").unwrap(), SaveOutcome::Unchanged);
    assert_eq!(doc.save("three\n").unwrap(), SaveOutcome::Written);
    assert_eq!(fs::read(&path).unwrap(), b"three\r\n");
}

#[test]
fn saving_leaves_no_temporary_files() {
    let (folder, path) = file("one\n");
    Document::open(&path).unwrap().save("two\n").unwrap();
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    use super::*;

    #[test]
    fn saving_replaces_the_file_and_keeps_its_permissions() {
        for mode in [0o600, 0o644, 0o755] {
            let (_folder, path) = file("one\n");
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let inode = fs::metadata(&path).unwrap().ino();
            Document::open(&path).unwrap().save("two\n").unwrap();
            let saved = fs::metadata(&path).unwrap();
            assert_eq!(saved.permissions().mode() & 0o777, mode);
            assert_ne!(
                saved.ino(),
                inode,
                "the save should rename a new file into place"
            );
        }
    }

    #[test]
    fn a_read_only_file_is_refused() {
        let (_folder, path) = file("one\n");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        let mut doc = Document::open(&path).unwrap();
        assert!(matches!(doc.save("two\n"), Err(Error::ReadOnly { .. })));
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
    }

    #[test]
    fn a_failed_write_leaves_the_file_alone() {
        let (folder, path) = file("one\n");
        let mut doc = Document::open(&path).unwrap();
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let result = doc.save("two\n");
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(result, Err(Error::Io { .. })));
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        assert_eq!(doc.text(), "one\n");
        assert_eq!(doc.save("two\n").unwrap(), SaveOutcome::Written);
    }

    #[test]
    fn saving_through_a_symlink_changes_its_target() {
        let (folder, path) = file("one\n");
        fs::create_dir(folder.path().join("links")).unwrap();
        let link = folder.path().join("links/link.md");
        symlink("../draft.md", &link).unwrap();
        let mut doc = Document::open(&link).unwrap();
        doc.save("two\n").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(&path).unwrap(), b"two\n");
        let direct = Document::open(&path).unwrap();
        assert_eq!(doc.comments_path(), direct.comments_path());
    }

    #[test]
    fn a_symlink_pointed_elsewhere_is_a_conflict() {
        let (folder, _) = file("one\n");
        let other = folder.path().join("other.md");
        fs::write(&other, "one\n").unwrap();
        let link = folder.path().join("link.md");
        symlink("draft.md", &link).unwrap();
        let mut doc = Document::open(&link).unwrap();
        fs::remove_file(&link).unwrap();
        symlink("other.md", &link).unwrap();
        assert!(matches!(doc.save("two\n"), Err(Error::Conflict { .. })));
        assert_eq!(fs::read(&other).unwrap(), b"one\n");
    }
}
