#![cfg(feature = "persistence")]

//! Native reverse links follow exact memo publications and semantic argument owners.

#[path = "common/process.rs"]
mod process;

use salsa::plumbing::AsId;
use salsa::{Database, Id, QueryOwnership, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Arguments<'static>>
    + salsa::Has<first>
    + salsa::Has<second>
    + salsa::Has<footprint>
{
}

impl Needs for Db {}

/// A new input, as the database holds it.
macro_rules! make {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// What a query gives for the arguments that have the id.
macro_rules! run {
    ($outside:ident, $db:expr, $query:ident, $id:expr) => {{
        let db: &Db = &*$db;
        let id = $id;
        $outside
            .session(db, |session| {
                $query::in_session(session, session.adopt_id::<Arguments>(id).unwrap())
                    .unwrap()
                    .clone()
            })
            .unwrap()
    }};
}

/// The id of the arguments for the source and the offset.
fn arguments_id(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    source: salsa::Detached<Source, Db>,
    offset: u32,
) -> Id {
    outside
        .session(db, |session| {
            Arguments::new_in(session, source, offset).key().id()
        })
        .unwrap()
}

#[salsa::input(persist)]
struct Source {
    owners: Vec<Id>,
    value: u32,
}

#[salsa::interned(persist)]
struct Arguments<'db> {
    source: salsa::Detached<Source, Db>,
    offset: u32,
}

#[salsa::db(jars(Source, Arguments<'static>, first, second, footprint))]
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

/// The source the arguments are of, read in a session.
fn source_of<'db, 'b>(
    session: &mut salsa::Session<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> salsa::Slotted<'db, 'b, Source> {
    session
        .attach_slot(*Arguments::source_in(session.slotted(arguments), session))
        .unwrap()
}

#[salsa::tracked(returns(ref))]
fn first<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<Vec<u32>, salsa::Stopped> {
    let value = *Source::value_in(source_of(query, arguments), query);
    Ok(vec![
        value
            + Arguments::offset_in(
                query.slotted(arguments),
                query
            );
        16
    ])
}

#[salsa::tracked(returns(ref))]
fn second<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<Vec<u32>, salsa::Stopped> {
    Ok(vec![
        *Source::value_in(source_of(query, arguments), query);
        8
    ])
}

fn owners(session: &mut salsa::Session<'_, '_, '_, Db>, id: Id) -> QueryOwnership {
    let owners = {
        let arguments = session.adopt_id::<Arguments>(id).unwrap();
        Source::owners_in(source_of(session, arguments), session).clone()
    };
    QueryOwnership::owned(owners)
}

fn configured() -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    salsa::register_query_ownership::<first, Db>(&mut outside, &mut db, owners).unwrap();
    salsa::register_query_ownership::<second, Db>(&mut outside, &mut db, owners).unwrap();
    (db, outside)
}

#[test]
fn exact_functions_and_combinations_have_separate_memberships() {
    let (mut db, mut outside) = configured();
    let root = make!(outside, &db, Source, vec![], 0);
    salsa::activate_owner_roots(&mut outside, &mut db, &[root.id(), root.id()]);
    let source = make!(outside, &db, Source, vec![root.id(), root.id()], 7);
    let a = arguments_id(&mut outside, &db, source, 1);
    let b = arguments_id(&mut outside, &db, source, 2);
    assert_eq!(run!(outside, &db, first, a), &[8; 16]);
    run!(outside, &db, first, b);
    run!(outside, &db, second, a);
    let a = a.as_id();
    let stats = salsa::owner_index_stats(&mut outside, &mut db);
    assert_eq!(
        (
            stats.roots,
            stats.live_roots,
            stats.buckets,
            stats.memberships
        ),
        (1, 1, 1, 3)
    );
    run!(outside, &db, first, a);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db),
        stats,
        "cache hits reuse links"
    );
}

#[test]
fn replacement_detaches_the_previous_owner_set() {
    let (mut db, mut outside) = configured();
    let left = make!(outside, &db, Source, vec![], 0);
    let right = make!(outside, &db, Source, vec![], 0);
    salsa::activate_owner_roots(&mut outside, &mut db, &[left.id(), right.id()]);
    let source = make!(outside, &db, Source, vec![left.id(), right.id()], 7);
    run!(
        outside,
        &db,
        first,
        arguments_id(&mut outside, &db, source, 1)
    );
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        2
    );
    // Only the resolver reads this field: its reads must invalidate the memo normally.
    Source::set_owners(&mut outside, source, &mut db)
        .unwrap()
        .to(vec![right.id()]);
    run!(
        outside,
        &db,
        first,
        arguments_id(&mut outside, &db, source, 1)
    );
    let stats = salsa::owner_index_stats(&mut outside, &mut db);
    assert_eq!((stats.buckets, stats.memberships), (1, 1));
    Source::set_owners(&mut outside, source, &mut db)
        .unwrap()
        .to(vec![]);
    run!(
        outside,
        &db,
        first,
        arguments_id(&mut outside, &db, source, 1)
    );
    let stats = salsa::owner_index_stats(&mut outside, &mut db);
    assert_eq!(
        (stats.buckets, stats.memberships, stats.capacity),
        (0, 0, 0)
    );
}

#[test]
fn shared_and_unconfigured_queries_do_not_allocate_owner_buckets() {
    const TEST: &str = "shared_and_unconfigured_queries_do_not_allocate_owner_buckets";
    // With ownership configured, a query's owner is shared; with none, nothing is allocated for a root that a source names.
    process::each(TEST, &[true, false], |&configured_db| {
        if configured_db {
            let (mut db, mut outside) = configured();
            let source = make!(outside, &db, Source, vec![], 1);
            run!(
                outside,
                &db,
                first,
                arguments_id(&mut outside, &db, source, 0)
            );
            assert_eq!(salsa::owner_index_stats(&mut outside, &mut db).shared, 1);
        } else {
            let (mut plain, mut outside) = Db::open();
            let root = make!(outside, &plain, Source, vec![], 0);
            let source = make!(outside, &plain, Source, vec![root.id()], 2);
            run!(
                outside,
                &plain,
                first,
                arguments_id(&mut outside, &plain, source, 0)
            );
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut plain),
                Default::default()
            );
        }
    });
}

#[test]
fn all_owners_must_finish_and_reentry_reattaches_without_an_edit() {
    let (mut db, mut outside) = configured();
    let left = make!(outside, &db, Source, vec![], 0);
    let right = make!(outside, &db, Source, vec![], 0);
    let roots = [left.id(), right.id()];
    salsa::activate_owner_roots(&mut outside, &mut db, &roots);
    let source = make!(outside, &db, Source, roots.to_vec(), 7);
    let key = arguments_id(&mut outside, &db, source, 1);
    run!(outside, &db, first, key);
    let report = salsa::retire_owned_values(&mut outside, &mut db, &roots[..1]);
    assert_eq!(
        (
            report.visited,
            report.selected,
            report.protected,
            report.released
        ),
        (1, 1, 1, 0)
    );
    let report = salsa::retire_owned_values(&mut outside, &mut db, &roots[1..]);
    assert_eq!(
        (report.visited, report.selected, report.released),
        (1, 1, 1)
    );
    assert_eq!(salsa::owner_index_stats(&mut outside, &mut db).capacity, 0);
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &roots).selected,
        0
    );
    salsa::activate_owner_roots(&mut outside, &mut db, &roots);
    assert_eq!(run!(outside, &db, first, key), &[8; 16]);
    assert_eq!(
        salsa::owner_index_stats(&mut outside, &mut db).memberships,
        2
    );
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &roots).released,
        1
    );
}

#[test]
fn unknown_owners_fail_closed_and_are_reported() {
    let (mut db, mut outside) = configured();
    let root = make!(outside, &db, Source, vec![], 0);
    let source = make!(outside, &db, Source, vec![root.id()], 2);
    run!(
        outside,
        &db,
        first,
        arguments_id(&mut outside, &db, source, 0)
    );
    let stats = salsa::owner_index_stats(&mut outside, &mut db);
    assert_eq!(
        (stats.roots, stats.memberships, stats.unclassified),
        (0, 0, 1)
    );
    assert_eq!(
        salsa::retire_owned_values(&mut outside, &mut db, &[]).unclassified,
        1
    );
}

#[test]
fn retirement_work_is_independent_of_shared_and_completed_history() {
    let mut params = Vec::new();
    for contexts in [1, 4, 16] {
        for shared_entries in [1, 64] {
            for historical_contexts in [0, 32] {
                params.push((contexts, shared_entries, historical_contexts));
            }
        }
    }
    process::each(
        "retirement_work_is_independent_of_shared_and_completed_history",
        &params,
        |&(contexts, shared_entries, historical_contexts)| {
            let (mut db, mut outside) = configured();
            let shared = make!(outside, &db, Source, vec![], 17);
            let shared_keys: Vec<_> = (0..shared_entries)
                .map(|offset| arguments_id(&mut outside, &db, shared, offset))
                .collect();
            for &key in &shared_keys {
                run!(outside, &db, first, key);
            }
            for _ in 0..historical_contexts {
                let root = make!(outside, &db, Source, vec![], 0).id();
                salsa::activate_owner_roots(&mut outside, &mut db, &[root]);
                let source = make!(outside, &db, Source, vec![root], 3);
                run!(
                    outside,
                    &db,
                    first,
                    arguments_id(&mut outside, &db, source, 0)
                );
                assert_eq!(
                    salsa::retire_owned_values(&mut outside, &mut db, &[root]).released,
                    1
                );
            }
            let roots: Vec<_> = (0..contexts)
                .map(|_| make!(outside, &db, Source, vec![], 0).id())
                .collect();
            salsa::activate_owner_roots(&mut outside, &mut db, &roots);
            let expected: Vec<_> = roots
                .iter()
                .enumerate()
                .map(|(index, &root)| {
                    let source = make!(outside, &db, Source, vec![root], index as u32);
                    let key = arguments_id(&mut outside, &db, source, 2);
                    run!(outside, &db, first, key);
                    run!(outside, &db, second, key);
                    (key, index as u32)
                })
                .collect();
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut db).memberships,
                contexts * 2
            );
            for (retired, &root) in roots.iter().enumerate() {
                let report = salsa::retire_owned_values(&mut outside, &mut db, &[root]);
                assert_eq!(
                    (
                        report.visited,
                        report.selected,
                        report.owner_checks,
                        report.released
                    ),
                    (2, 2, 2, 2)
                );
                let stats = salsa::owner_index_stats(&mut outside, &mut db);
                assert_eq!(
                    (stats.memberships, stats.buckets, stats.shared),
                    (
                        (contexts - retired - 1) * 2,
                        contexts - retired - 1,
                        shared_entries as usize
                    )
                );
                // Read the independent expected unfinished/shared populations. Hits must
                // neither reclassify ownership nor grow the reverse index.
                for &(key, value) in &expected[retired + 1..] {
                    assert_eq!(run!(outside, &db, first, key), &[value + 2; 16]);
                    assert_eq!(run!(outside, &db, second, key), &[value; 8]);
                }
                for &key in &shared_keys {
                    run!(outside, &db, first, key);
                }
                assert_eq!(salsa::owner_index_stats(&mut outside, &mut db), stats);
            }
            let stats = salsa::owner_index_stats(&mut outside, &mut db);
            assert_eq!((stats.memberships, stats.capacity), (0, 0));
            assert_eq!(stats.roots, contexts + historical_contexts);
            let (key, value) = expected[0];
            salsa::activate_owner_roots(&mut outside, &mut db, &roots[..1]);
            assert_eq!(run!(outside, &db, first, key), &[value + 2; 16]);
            assert_eq!(
                salsa::retire_owned_values(&mut outside, &mut db, &roots[..1]).released,
                1
            );
        },
    );
}

#[salsa::tracked(returns(ref))]
fn footprint<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    arguments: salsa::Branded<'db, 'b, Arguments<'db>>,
) -> Result<Vec<u32>, salsa::Stopped> {
    // Keep the read set identical with and without the ownership callback.
    let source = source_of(query, arguments);
    std::hint::black_box(Source::owners_in(source, query));
    Ok(vec![*Source::value_in(source, query); 16])
}

#[test]
#[cfg(feature = "salsa_unstable")]
fn metadata_cost_uses_actual_records_and_owner_arrays() {
    fn metadata(registered: bool, owner_count: usize) -> usize {
        let (mut db, mut outside) = Db::open();
        if registered {
            salsa::register_query_ownership::<footprint, Db>(&mut outside, &mut db, owners)
                .unwrap();
        }
        let roots: Vec<_> = (0..owner_count)
            .map(|_| make!(outside, &db, Source, vec![], 0).id())
            .collect();
        salsa::activate_owner_roots(&mut outside, &mut db, &roots);
        let source = make!(outside, &db, Source, roots, 1);
        run!(
            outside,
            &db,
            footprint,
            arguments_id(&mut outside, &db, source, 0)
        );
        let report = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
        let info = &report.queries["footprint"];
        assert_eq!(info.count(), 1);
        info.size_of_metadata()
    }
    // Each measurement is of a storage of its own, so each is made in a process of its own.
    const TEST: &str = "metadata_cost_uses_actual_records_and_owner_arrays";
    let sizes = process::each(
        TEST,
        &[(false, 0), (true, 0), (true, 1), (true, 2)],
        |&(registered, owners)| metadata(registered, owners),
    );
    let (plain, shared, single, pair) = (sizes[0], sizes[1], sizes[2], sizes[3]);
    let layout = salsa::owner_index_layout();
    assert!(shared >= plain + layout.canonical_record);
    assert_eq!(single - shared, layout.root_id);
    assert_eq!(pair - shared, 2 * layout.root_id);
    assert_eq!(layout.root_id, std::mem::size_of::<Id>());
    assert_eq!(
        layout.reverse_entry,
        std::mem::size_of::<(salsa::DatabaseKeyIndex, u64)>()
    );
    println!(
        "owner metadata: unconfigured={plain}, shared={shared}, single={single}, pair={pair}; layout={layout:?}"
    );
}
