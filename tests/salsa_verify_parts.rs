#![cfg(all(feature = "persistence", feature = "inventory"))]

//! Verifying the persisted memos in parts verifies every memo, whatever the memos that exist while the parts run.
//!
//! A save is canonical (and so can take what is unchanged from the last state) only when every persisted memo is verified in
//! the revision it is made. The parts of a parallel verification run queries, which make memos, so the set of memos is not the
//! same when one part looks at it as when another does: a memo that exists for an earlier key when a later part looks shifts
//! what that part counts, and a memo that no part took is never verified. On amenable, one memo of ten thousand of
//! `crate_modules_in_file` kept every save from being canonical, and with it the chunk plan and all reuse.

use salsa::{Database, Setter, Storage};

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: usize,
}

#[salsa::db]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

#[salsa::db]
impl Database for Db {}

#[salsa::tracked(returns(ref), persist)]
fn saved_of<'db>(db: &'db dyn Database, key: Key<'db>) -> String {
    format!("{}:{}", key.n(db), Source::get(db).value(db))
}

/// Whether a save of the database after the two parts of a verification is canonical.
fn canonical_after_two_parts(second_key_has_a_memo_when_the_first_part_runs: bool) -> bool {
    let mut db = Db::default();
    let source = Source::new(&db, 1);
    // The first of the three keys has a memo when the first part runs, or only when the second does.
    let early: &[usize] = if second_key_has_a_memo_when_the_first_part_runs {
        &[0, 1, 2]
    } else {
        &[1, 2]
    };
    let late: &[usize] = if second_key_has_a_memo_when_the_first_part_runs {
        &[]
    } else {
        &[0]
    };
    for n in 0..3 {
        Key::new(&db, n);
    }
    for n in early {
        saved_of(&db, Key::new(&db, *n));
    }
    // Every memo is out of date, so verifying one runs it again.
    source.set_value(&mut db).to(2);
    <dyn Database>::verify_persisted_memos_part(&db, 1, 2);
    for n in late {
        saved_of(&db, Key::new(&db, *n));
    }
    <dyn Database>::verify_persisted_memos_part(&db, 0, 2);
    let mut canonical = false;
    <dyn Database>::save_segments(
        &mut db,
        |_| Ok::<(), serde_json::Error>(()),
        |segment, _| {
            if segment.name == "saved_of" {
                canonical = segment.canonical;
            }
            Ok(())
        },
    )
    .expect("the database is saved");
    canonical
}

#[test]
fn a_memo_that_appears_for_an_earlier_key_while_the_parts_run_is_still_verified() {
    assert!(
        canonical_after_two_parts(true),
        "not vacuous: with the memos there from the start, two parts verify them all"
    );
    assert!(
        canonical_after_two_parts(false),
        "the memo of the first key appeared after the second part had counted the others, and no part verified the one \
         between: the save is not canonical"
    );
}
