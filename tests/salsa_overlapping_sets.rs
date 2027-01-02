#![cfg(all(feature = "persistence", feature = "statistics"))]

//! Sets that overlap are verified for what they share only once in a revision.
//!
//! A restored memo refers to the set of edges it reaches, and the set is checked once for every memo that shares it. In cordial the
//! sets are not the same ones: 275,205 of them, of about 122 edges each, drawn from 374,060 edges in all, because a crate's functions
//! each reach the crate's common edges and a few of their own. An incremental run that changed one constant checked 97.5 million
//! members of sets (60 s of loading), where a verdict kept for each edge would have looked at the 374,060 once.

#[path = "common/process.rs"]
mod process;

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Library>
    + salsa::Has<Cell>
    + salsa::Has<Group>
    + salsa::Has<Key<'static>>
    + salsa::Has<total>
    + salsa::Has<member>
{
}

impl Needs for Db {}

/// Held at a high durability: a watermark every set has among its edges.
#[salsa::input(persist, singleton)]
struct Library {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist)]
struct Cell {
    #[returns(copy)]
    value: usize,
}

/// The cells a group of queries reads.
#[salsa::input(persist)]
struct Group {
    #[returns(ref)]
    cells: Vec<salsa::Detached<Cell, Db>>,
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: usize,
}

#[salsa::db(jars(Library, Cell, Group, Key<'static>, total, member))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl Database for Db {}

/// Not persisted: what a persisted query of the group reaches goes through here, so its set is the group's cells and the library.
#[salsa::tracked(returns(copy))]
fn total<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
) -> Result<usize, salsa::Stopped> {
    let cells: usize = Group::cells_in(query.slotted(group), query)
        .iter()
        .map(|&cell| {
            Cell::value_in(
                {
                    let made = query.attach(cell).unwrap();
                    query.slotted(made)
                },
                query,
            )
        })
        .sum();
    Ok(cells + Library::value_in(Library::get_in(query).unwrap(), query))
}

#[salsa::tracked(returns(copy), persist)]
fn member<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
    key: salsa::Detached<Key<'static>, Db>,
) -> Result<usize, salsa::Stopped> {
    let key = query.attach::<Key<'static>>(key).unwrap();

    Ok(*total::in_query(query, group)? + *Key::n_in(query.slotted(key), query))
}

const GROUPS: usize = 60;
const COMMON: usize = 150;
const OWN: usize = 10;

struct Fixture {
    groups: Vec<salsa::Detached<Group, Db>>,
    /// A cell no query reads.
    unread: salsa::Detached<Cell, Db>,
}

/// A new cell, as the database holds it.
fn cell(outside: &mut salsa::Outside<Db>, db: &Db, value: usize) -> salsa::Detached<Cell, Db> {
    outside
        .session(db, |session| {
            let made = Cell::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

impl Fixture {
    fn new(outside: &mut salsa::Outside<Db>, db: &Db) -> Self {
        outside
            .session(db, |session| {
                Library::builder(10)
                    .durability(salsa::Durability::HIGH)
                    .new_in(session)
                    .unwrap();
            })
            .unwrap();
        let common: Vec<salsa::Detached<Cell, Db>> =
            (0..COMMON).map(|n| cell(outside, db, n)).collect();
        let groups = (0..GROUPS)
            .map(|group| {
                let own: Vec<salsa::Detached<Cell, Db>> = (0..OWN)
                    .map(|n| cell(outside, db, 1000 * (group + 1) + n))
                    .collect();
                let cells = common.iter().copied().chain(own).collect();
                outside
                    .session(db, |session| {
                        let made = Group::new_in(session, cells).key();
                        session.detach(made)
                    })
                    .unwrap()
            })
            .collect();
        Self {
            groups,
            unread: cell(outside, db, 5),
        }
    }

    fn ask_all(&self, outside: &mut salsa::Outside<Db>, db: &Db) {
        outside
            .session(db, |session| {
                for (group, handle) in self.groups.iter().enumerate() {
                    for n in 0..2 {
                        let made = Key::new_in(session, group * 2 + n).key();
                        let key = session.detach(made);
                        {
                            let arg = session.attach(*handle).unwrap();
                            member::in_session(session, arg, key)
                        }
                        .unwrap();
                    }
                }
            })
            .unwrap();
    }
}

/// What a saved state keeps of a fixture, which a handle is not: the numbers of its structs, carried to the process that restores it.
#[derive(serde::Serialize, serde::Deserialize)]
struct FixtureIds {
    groups: Vec<u64>,
    unread: u64,
}

impl Fixture {
    fn ids(&self) -> FixtureIds {
        FixtureIds {
            groups: self
                .groups
                .iter()
                .map(|group| group.id().as_bits())
                .collect(),
            unread: self.unread.id().as_bits(),
        }
    }

    /// The fixture as a restored database holds it.
    fn of(outside: &mut salsa::Outside<Db>, db: &Db, ids: &FixtureIds) -> Self {
        outside
            .session(db, |session| {
                let adopt = |bits: u64| {
                    let id = salsa::Id::from_bits(bits);
                    (
                        session.adopt_id::<Group>(id).map(|key| session.detach(key)),
                        session.adopt_id::<Cell>(id).map(|key| session.detach(key)),
                    )
                };
                Self {
                    groups: ids
                        .groups
                        .iter()
                        .map(|&bits| adopt(bits).0.unwrap())
                        .collect(),
                    unread: adopt(ids.unread).1.unwrap(),
                }
            })
            .unwrap()
    }
}

/// A database that asked everything of the fixture, saved; and `after` run on what is restored from it in a new process, with the
/// fixture in the database that was restored.
fn after_a_round_trip(test: &str, after: impl FnOnce(Db, salsa::Outside<Db>, Fixture)) {
    process::across_restart(
        test,
        || {
            let (mut db, mut outside) = Db::open();
            let fixture = Fixture::new(&mut outside, &db);
            fixture.ask_all(&mut outside, &db);
            let saved =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .expect("serializing");
            (saved, fixture.ids())
        },
        |(saved, ids): (String, FixtureIds)| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .expect("deserializing");
            let fixture = Fixture::of(&mut outside, &restored, &ids);
            after(restored, outside, fixture);
        },
    );
}

#[test]
fn what_overlapping_sets_share_is_looked_at_once_in_a_revision() {
    after_a_round_trip(
        "what_overlapping_sets_share_is_looked_at_once_in_a_revision",
        |mut restored, mut outside, fixture| {
            // A write that nothing reads is a new revision: every memo is verified through its set, and none finds anything changed.
            Cell::set_value(&mut outside, fixture.unread, &mut restored)
                .unwrap()
                .to(6);
            let before = outside.statistics().set_verifications();
            fixture.ask_all(&mut outside, &restored);
            let now = outside.statistics().set_verifications();
            let (references, checks, members) =
                (now.0 - before.0, now.1 - before.1, now.2 - before.2);

            let universe = (COMMON + GROUPS * OWN + 1) as u64;
            assert!(
                references >= (2 * GROUPS) as u64,
                "every memo had its set verified: {references}"
            );
            assert_eq!(
                checks, GROUPS as u64,
                "each of the distinct sets was checked once"
            );
            let separately = checks * (COMMON + OWN + 1) as u64;
            // Each edge is looked at in each of the two passes (the queries, then the rest), and each set has the library's watermark among its own.
            assert!(
                members <= 3 * universe,
                "{checks} sets that overlap were checked at {members} members, where the {universe} edges they are made of are looked at at \
         most {} times in all; each set separately is {separately}",
                3 * universe
            );
        },
    );
}

/// The check of a set is not paid for in the edges it looks at, which are known by then, but in finding which ones those are: a
/// set that is walked position by position costs its whole length however much of it is known. In cordial that was 275,205 sets of
/// about 122 edges, each walked in all three passes, for a restored database that nothing had changed.
#[test]
fn what_is_known_of_a_list_is_stepped_over_and_not_walked() {
    after_a_round_trip(
        "what_is_known_of_a_list_is_stepped_over_and_not_walked",
        |mut restored, mut outside, fixture| {
            Cell::set_value(&mut outside, fixture.unread, &mut restored)
                .unwrap()
                .to(6);
            let before = outside.statistics().set_positions_scanned();
            fixture.ask_all(&mut outside, &restored);
            let scanned = outside.statistics().set_positions_scanned() - before;

            let universe = (COMMON + GROUPS * OWN + 1) as u64;
            let walked = GROUPS as u64 * (COMMON + OWN + 1) as u64 * 3;
            // What is not known is looked at in each of the three passes, and what is known is stepped over in whole words.
            assert!(
                scanned <= 3 * universe,
                "{scanned} positions were scanned, where the {universe} edges that the sets are made of are looked at at most {} times; \
         walking each set is {walked}",
                3 * universe
            );
        },
    );
}

/// The design of `docs/planning/watershed.md`: what a write changed is pushed downhill once, where the write is, so the check of a set reads
/// the summary of what changed and does not walk the set. These two state what that is for. They fail now, for the right reason: a set is
/// walked position by position to find what it holds that is not known, and they are run with `--ignored` to see how far off.
#[test]
#[ignore = "the watershed: a write is pushed to the sets that hold it, and a set that holds nothing written is not walked"]
fn a_write_that_no_set_holds_is_answered_without_a_scan() {
    after_a_round_trip(
        "a_write_that_no_set_holds_is_answered_without_a_scan",
        |mut restored, mut outside, fixture| {
            Cell::set_value(&mut outside, fixture.unread, &mut restored)
                .unwrap()
                .to(6);
            let before = outside.statistics().set_positions_scanned();
            fixture.ask_all(&mut outside, &restored);
            let scanned = outside.statistics().set_positions_scanned() - before;
            assert_eq!(
                scanned, 0,
                "the write is in no set, and what the summary says of every set is that nothing of it moved"
            );
        },
    );
}

#[test]
#[ignore = "the watershed: a write is pushed to the sets that hold it, and the edge that moved is found by the summary, not by a walk"]
fn a_write_of_a_member_is_found_without_a_scan() {
    after_a_round_trip(
        "a_write_of_a_member_is_found_without_a_scan",
        |mut restored, mut outside, fixture| {
            let member_cell = outside
                .session(&restored, |session| {
                    let group = session.attach(fixture.groups[0]).unwrap();
                    Group::cells_in(session.slotted(group), session)[0]
                })
                .unwrap();
            Cell::set_value(&mut outside, member_cell, &mut restored)
                .unwrap()
                .to(999);
            let before = outside.statistics().set_positions_scanned();
            fixture.ask_all(&mut outside, &restored);
            let scanned = outside.statistics().set_positions_scanned() - before;
            assert_eq!(
                scanned, 0,
                "the write is of an edge that every set holds, and the summary says which; no position of a set is looked at to find it"
            );
        },
    );
}
