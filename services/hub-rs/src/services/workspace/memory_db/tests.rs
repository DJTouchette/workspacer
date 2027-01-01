use super::*;
use rusqlite::params;

fn shared(db: &MemoryDb, n: i64, text: &str) {
    db.write(|conn| {
        conn.execute(
            "INSERT INTO shared_notes VALUES (?1, ?2, 'k', ?3, NULL, ?1, 'p', 's')",
            params![n, n.to_string(), text],
        )?;
        index(conn, "shared_index", n, &folded(&[Some("k"), Some(text)]))
    })
    .unwrap();
}

fn forget(db: &MemoryDb, n: i64) {
    db.write(|conn| {
        conn.execute("DELETE FROM shared_notes WHERE n = ?1", [n])?;
        unindex(conn, "shared_index", n)?;
        gone_for_good(conn)
    })
    .unwrap();
}

fn hits(db: &MemoryDb, word: &str) -> usize {
    let query = any_of(&[word]).unwrap();
    db.read(|conn| {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM shared_index WHERE shared_index MATCH ?1",
            [query],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

/// A small pseudorandom sequence, the same each run.
fn random(seed: &mut u64) -> usize {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*seed >> 33) as usize
}

/// Cells that move between pages leave copies behind: nothing of a deleted
/// note may stay in them.
#[test]
fn nothing_of_a_deleted_note_stays_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = MemoryDb::open(dir.path());
    // Nothing here is about a power cut, and waiting for the disk takes long.
    match &db.held().state {
        State::Open(conn) => conn.pragma_update(None, "synchronous", "OFF").unwrap(),
        State::Closed { why, .. } => panic!("{why}"),
    }
    let mut seed = 7;
    // A mark at several places of each note, letters only.
    let mark = |n: usize| -> String {
        (0..8)
            .scan(n * 7919 + 13, |left, _| {
                let letter = (b'a' + (*left % 26) as u8) as char;
                *left = *left / 26 + n;
                Some(letter)
            })
            .chain("qzj".chars())
            .collect()
    };
    let mut live = Vec::new();
    let mut gone = Vec::new();
    for n in 1..=600_usize {
        let words = 1 + random(&mut seed) % if n % 29 == 0 { 900 } else { 60 };
        let text: Vec<String> = (0..words)
            .map(|at| match at % 9 {
                0 => mark(n),
                _ => format!("w{}", random(&mut seed) % 500),
            })
            .collect();
        shared(&db, n as i64, &text.join(" "));
        live.push(n);
        if n % 3 == 0 {
            let n = live.swap_remove(random(&mut seed) % live.len());
            forget(&db, n as i64);
            gone.push(n);
        }
    }
    db.read(|conn| sound(conn)).unwrap();
    let held = |gone: &[usize]| {
        let bytes = std::fs::read(dir.path().join(FILE)).unwrap();
        let bytes = String::from_utf8_lossy(&bytes).to_lowercase();
        gone.iter().filter(|n| bytes.contains(&mark(**n))).count()
    };
    assert_eq!(held(&gone), 0, "of {} deleted", gone.len());
    assert_eq!(held(&live), live.len());
    for n in &gone {
        assert_eq!(hits(&db, &mark(*n)), 0);
    }
    assert!(!dir.path().join(format!("{FILE}-journal")).exists());
    assert!(!dir.path().join(format!("{FILE}-wal")).exists());
}

#[test]
fn a_file_of_a_later_version_or_damaged_is_left_as_it_is() {
    for bytes in [
        None,
        Some(b"not a database at all, but long enough to look".repeat(40)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        match &bytes {
            Some(bytes) => std::fs::write(&path, bytes).unwrap(),
            None => {
                let db = MemoryDb::open(dir.path());
                db.write(|conn| Ok(conn.pragma_update(None, "user_version", VERSION + 1)?))
                    .unwrap();
            }
        }
        let before = std::fs::read(&path).unwrap();
        let db = MemoryDb::open(dir.path());
        let why = db.problem(&[]).unwrap();
        let said = if bytes.is_some() {
            "damaged"
        } else {
            "newer version"
        };
        assert!(why.contains(said) && why.contains(FILE), "{why}");
        assert!(db.write(|_| Ok(())).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn a_damaged_search_index_is_made_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = MemoryDb::open(dir.path());
    for n in 1..50 {
        shared(&db, n, &format!("note number{n}x of the harbour"));
    }
    db.write(|conn| {
        conn.execute(
            "UPDATE shared_index_data SET block = zeroblob(40) WHERE id > 10",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    drop(db);
    let db = MemoryDb::open(dir.path());
    assert_eq!(db.problem(&[]), None);
    assert_eq!(hits(&db, "harbour"), 49);
}

#[test]
fn a_database_that_could_not_be_opened_is_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    std::fs::create_dir(&path).unwrap();
    let db = MemoryDb::open(dir.path());
    assert!(db.problem(&[]).is_some());
    std::fs::remove_dir(&path).unwrap();
    if let State::Closed { again, .. } = &mut db.held.lock().unwrap().state {
        *again = Some(Instant::now());
    }
    shared(&db, 1, "here after all");
    assert_eq!(db.problem(&[]), None);
}

#[test]
fn everybody_in_the_process_has_the_same_one() {
    let dir = tempfile::tempdir().unwrap();
    let one = MemoryDb::at(dir.path());
    assert!(Arc::ptr_eq(&one, &MemoryDb::at(&dir.path().join("."))));
}

#[cfg(unix)]
#[test]
fn only_the_owner_can_read_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let mode = || std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    drop(MemoryDb::open(dir.path()));
    assert_eq!(mode(), 0o600);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    drop(MemoryDb::open(dir.path()));
    assert_eq!(mode(), 0o600);
}

#[test]
fn a_database_that_fails_while_it_is_open_is_told_until_it_works_again() {
    let db = MemoryDb::in_memory();
    let fails = |conn: &Connection| Ok(conn.execute("SELECT nothing FROM nowhere", [])?);
    assert!(db.read(fails).is_err());
    assert!(db.problem(&[]).unwrap().contains("cannot be read"));
    db.read(|_| Ok(())).unwrap();
    assert_eq!(db.problem(&[]), None);
    assert!(db.write(fails).is_err());
    db.read(|_| Ok(())).unwrap();
    assert!(db.problem(&[]).unwrap().contains("was not saved"));
    // What a caller refuses is no trouble with the database.
    assert!(db.write(|_| -> Result<()> { bail!("no") }).is_err());
    assert_eq!(db.problem(&[]), None);
}
