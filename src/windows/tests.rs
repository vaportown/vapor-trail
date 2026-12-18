// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::index::tests::Scratch;
use std::io::Write;

#[test]
fn only_local_regular_paths_can_supply_data() {
    let dir = Scratch::new();
    for leaf in ["file:alternate", "alias.", "name ", "aux.jsonl", "CON", "com1", r"child\..\target"] {
        assert!(local_path(&dir.0.join(leaf)).is_err(), "{leaf}");
    }
    for path in [r"\\example.invalid\share\record", r"\\.\pipe\local", r"C:partial"] {
        assert!(local_path(Path::new(path)).is_err());
    }
    assert!(local_path(&dir.0.join("Local report 例.jsonl")).is_ok());
}

#[test]
fn replay_requires_unchanged_open_and_named_files() {
    let dir = Scratch::new();
    let path = dir.0.join("native.jsonl");
    fs::write(&path, b"one\n").unwrap();
    let file = source(&path).unwrap();
    let initial = Revision::read(&file).unwrap();
    assert!(initial.unchanged(&path, &file, false).unwrap());
    File::options().append(true).open(&path).unwrap().write_all(b"two\n").unwrap();
    assert!(!initial.unchanged(&path, &file, false).unwrap());
    assert!(initial.unchanged(&path, &file, true).unwrap());
    let updated = Revision::read(&file).unwrap();
    let renamed = dir.0.join("old");
    assert!(fs::rename(&path, &renamed).is_err());
    drop(file);
    fs::rename(&path, &renamed).unwrap();
    fs::copy(&renamed, &path).unwrap();
    assert!(!updated.unchanged(&path, &source(&path).unwrap(), false).unwrap());
}

#[test]
fn private_database_and_sidecars_reject_extra_links() {
    let dir = Scratch::new();
    let path = dir.0.join("db.sqlite3");
    let db = crate::index::open_db(path.to_str().unwrap()).unwrap();
    db.execute_batch("CREATE TABLE checked (id INTEGER)").unwrap();
    let guard = database(&path, false).unwrap();
    assert!(guard.sidecars.len() >= 2);
    let second = crate::index::open_db(path.to_str().unwrap()).unwrap();
    let tables: i64 = second.query_row("SELECT count(*) FROM checked", [], |row| row.get(0)).unwrap();
    assert_eq!(tables, 0);
    drop(second);
    drop(guard);
    drop(db);
    let alias = dir.0.join("alias");
    fs::hard_link(&path, &alias).unwrap();
    assert!(database(&path, false).is_err());
    fs::remove_file(&alias).unwrap();
    fs::write(&alias, "not a journal").unwrap();
    fs::hard_link(&alias, dir.0.join("db.sqlite3-journal")).unwrap();
    assert!(database(&path, false).is_err());
    assert_eq!(fs::read_to_string(alias).unwrap(), "not a journal");
}

#[test]
fn another_opener_can_check_a_new_sidecar_before_its_creator_returns() {
    let dir = Scratch::new();
    let name = dir.0.join("new-wal");
    let held = security::create_sidecar(&name).unwrap();
    assert_eq!(security::create_sidecar(&name).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    let observer = checked_sidecar(&name).unwrap();
    drop(held);
    assert!(fs::rename(&name, dir.0.join("moved")).is_err());
    drop(observer);
    fs::rename(name, dir.0.join("moved")).unwrap();
}

#[test]
fn unrecognized_database_does_not_get_wal_files() {
    let dir = Scratch::new();
    let path = dir.0.join("db.sqlite3");
    private_file(&path).unwrap().write_all(b"unrelated file").unwrap();
    assert!(crate::index::open_db(path.to_str().unwrap()).is_err());
    assert!(!sidecar(&path, "-wal").exists());
    assert!(!sidecar(&path, "-shm").exists());
    assert_eq!(fs::read(&path).unwrap(), b"unrelated file");
}

#[test]
fn atomic_export_holds_parent_until_the_private_temporary_file_is_installed() {
    let dir = Scratch::new();
    let folder = dir.0.join("outbox");
    let path = folder.join("export");
    fs::create_dir(&folder).unwrap();
    let moved = dir.0.join("moved");
    crate::index::atomic_write(&path, |writer| {
        assert!(fs::rename(&folder, &moved).is_err());
        writer.write_all(b"selected output")?;
        Ok(())
    })
    .unwrap();
    security::private(&source(&path).unwrap(), false).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"selected output");
    fs::rename(folder, moved).unwrap();
}
