#![cfg(feature = "persistence")]

//! What a save after a small change writes of the sets that memos refer to.
//!
//! The shape is that of a rust-analyzer workspace as a saved one measures it: a memo that reads through a query that reads a
//! great many inputs refers to a set of all of them, and each memo has also something of its own, so there are as many
//! sets as memos, each a long run shared with the others and a few edges that are not. The sets are most of what the memos
//! save (90% of `body_fingerprint`, 80% of `trait_impl_key`).

#[path = "common/process.rs"]
mod process;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use salsa::container::{SaveStats, SavedFile, save};
use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Node>
    + salsa::Has<Group>
    + salsa::Has<group_sum>
    + salsa::Has<reach>
    + salsa::Has<member>
{
}

impl Needs for Db {}

const GROUP: usize = 400;
const MEMBERS: usize = 20_000;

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

/// As `make`, for a singleton, which there is one of.
macro_rules! make_single {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).unwrap().key(); session.detach(made) }
        })
        .unwrap()
    }};
}

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct Group {
    #[returns(ref)]
    nodes: Vec<salsa::Detached<Node, Db>>,
}

/// Reads every input of the group.
#[salsa::tracked(returns(copy))]
fn group_sum<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(Group::nodes_in(Group::get_in(query).unwrap(), query)
        .iter()
        .map(|n| Node::value_in(query.attach_slot(*n).unwrap(), query))
        .sum())
}

/// What `member` reads through: a query that is not saved, so that what `member` is saved as depending on is the edges this
/// reaches (all of the group and a node of its own), a set of its own, and not an edge to this.
#[salsa::tracked(returns(copy))]
fn reach<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    own: salsa::Branded<'db, 'b, Node>,
) -> Result<usize, salsa::Stopped> {
    Ok(*group_sum::in_query(query)? + Node::value_in(query.slotted(own), query))
}

/// How many times `member` ran.
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn member<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    own: salsa::Branded<'db, 'b, Node>,
) -> Result<usize, salsa::Stopped> {
    RAN.fetch_add(1, Ordering::Relaxed);
    Ok(*reach::in_query(query, own)? + 1)
}

/// What `member` gives for a node.
fn member_of(outside: &mut salsa::Outside<Db>, db: &Db, node: salsa::Detached<Node, Db>) -> usize {
    outside
        .session(db, |session| {
            member::in_session(session, session.attach(node).unwrap()).unwrap()
        })
        .unwrap()
}

/// Nodes, made with the numbers.
fn nodes_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    numbers: impl IntoIterator<Item = usize>,
) -> Vec<salsa::Detached<Node, Db>> {
    outside
        .session(db, |session| {
            numbers
                .into_iter()
                .map(|n| {
                    let made = Node::new_in(session, n).key();
                    session.detach(made)
                })
                .collect()
        })
        .unwrap()
}

/// Every node read through `member`, as a host reads them.
fn read_all(outside: &mut salsa::Outside<Db>, db: &Db, nodes: &Vec<salsa::Detached<Node, Db>>) {
    outside
        .session(db, |session| {
            for &node in nodes {
                member::in_session(session, session.attach(node).unwrap()).unwrap();
            }
        })
        .unwrap();
}

#[salsa::db(jars(Node, Group, group_sum, reach, member))]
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

/// What a saved state keeps of structs, and what is carried to the process that restores it: a handle is not carried, its number is.
fn bits(nodes: &[salsa::Detached<Node, Db>]) -> Vec<u64> {
    nodes.iter().map(|node| node.id().as_bits()).collect()
}

/// The handles of the structs that `bits` names in `db`, a storage that a state was restored into.
fn handles(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    bits: &[u64],
) -> Vec<salsa::Detached<Node, Db>> {
    outside
        .session(db, |session| {
            bits.iter()
                .map(|&bits| {
                    let key = session
                        .adopt_id::<Node>(salsa::Id::from_bits(bits))
                        .unwrap();
                    session.detach(key)
                })
                .collect()
        })
        .unwrap()
}

fn written(stats: &SaveStats) -> String {
    let it = stats
        .ingredients
        .iter()
        .find(|it| it.name == "member")
        .unwrap_or_else(|| panic!("`member` is saved: {stats:?}"));
    format!(
        "`member`: {} bytes, {} of them sets, {} copied, so {} written",
        it.bytes,
        it.table,
        it.reused,
        it.bytes - it.reused
    )
}

fn amount_written(stats: &SaveStats) -> u64 {
    let it = stats
        .ingredients
        .iter()
        .find(|it| it.name == "member")
        .unwrap();
    it.bytes - it.reused
}

fn restored(path: &Path) -> (SavedFile, Db, salsa::Outside<Db>) {
    let file = SavedFile::open(path).unwrap();
    let (mut db, mut outside) = Db::open();
    file.restore(&mut outside, &mut db, &|_| true).unwrap();
    (file, db, outside)
}

#[test]
fn the_sets_of_memos_are_not_written_again_after_no_change_a_new_memo_or_a_new_revision() {
    const TEST: &str =
        "the_sets_of_memos_are_not_written_again_after_no_change_a_new_memo_or_a_new_revision";
    // The first process saves; each of the next three restores the last file, does one thing, and saves onto it.
    process::across_restarts::<(PathBuf, Vec<u64>)>(TEST, 4, |stage, carried| {
        let path = |directory: &Path, n: usize| directory.join(format!("{n}.saved"));
        let Some((directory, members)) = carried else {
            let directory = std::env::temp_dir().join(format!("salsa-container-sets-{TEST}"));
            std::fs::remove_dir_all(&directory).ok();
            std::fs::create_dir_all(&directory).unwrap();
            let (mut db, mut outside) = Db::open();
            let group: Vec<salsa::Detached<Node, Db>> = nodes_of(&mut outside, &db, 0..GROUP);
            make_single!(outside, &db, Group, group);
            let members: Vec<salsa::Detached<Node, Db>> = nodes_of(&mut outside, &db, 0..MEMBERS);
            read_all(&mut outside, &db, &members);
            let made = save(&mut outside, &mut db, b"", None, &path(&directory, 1)).unwrap();
            eprintln!("first save:     {}", written(&made));
            assert!(
                made.ingredients
                    .iter()
                    .any(|it| it.name == "member" && it.table > 100_000),
                "the memos have sets of their own to write: {made:?}"
            );
            return (directory, bits(&members));
        };
        let (file, mut db, mut outside) = restored(&path(&directory, stage));
        let nodes = handles(&mut outside, &db, &members);
        let saved = match stage {
            1 => {
                // Nothing changed, and every memo is read as a host reads them.
                read_all(&mut outside, &db, &nodes);
                let again = save(
                    &mut outside,
                    &mut db,
                    b"",
                    Some(&file),
                    &path(&directory, 2),
                )
                .unwrap();
                eprintln!("nothing changed: {}", written(&again));
                again
            }
            2 => {
                // One new memo, and so one new set.
                let extra = make!(outside, &db, Node, 7);
                member_of(&mut outside, &db, extra);
                let one_new = save(
                    &mut outside,
                    &mut db,
                    b"",
                    Some(&file),
                    &path(&directory, 3),
                )
                .unwrap();
                eprintln!("one new memo:   {}", written(&one_new));
                one_new
            }
            _ => {
                // An input that nothing reads is changed, so there is a new revision and no memo's value changes: each memo that is
                // read is verified in it, and says what it said.
                let unrelated = make!(outside, &db, Node, 0);
                Node::set_value(&mut outside, unrelated, &mut db)
                    .unwrap()
                    .to(5);
                read_all(&mut outside, &db, &nodes);
                let verified = save(
                    &mut outside,
                    &mut db,
                    b"",
                    Some(&file),
                    &path(&directory, 4),
                )
                .unwrap();
                eprintln!(
                    "a new revision, nothing a memo reads changed: {}",
                    written(&verified)
                );
                std::fs::remove_dir_all(&directory).ok();
                verified
            }
        };
        assert!(amount_written(&saved) < 100_000, "{}", written(&saved));
        (directory, members)
    });
}

/// The events of the `salsa::save_reuse` target, as `name=value` lines.
#[derive(Clone, Default)]
struct Said(Arc<Mutex<Vec<String>>>);

struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Said {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "salsa::save_reuse" {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0.lock().unwrap().push(fields.0);
        }
    }
}

fn saying<R>(work: impl FnOnce() -> R) -> (R, Vec<String>) {
    use tracing_subscriber::layer::SubscriberExt;
    let said = Said::default();
    let subscriber = tracing_subscriber::registry().with(said.clone());
    let result = tracing::subscriber::with_default(subscriber, work);
    let events = said.0.lock().unwrap().clone();
    (result, events)
}

#[test]
fn a_save_says_why_it_encodes_what_it_does() {
    const TEST: &str = "a_save_says_why_it_encodes_what_it_does";
    // The first process saves; the next two each restore the last file, and say why they save what they do.
    process::across_restarts::<(PathBuf, Vec<u64>)>(TEST, 3, |stage, carried| {
        let path = |directory: &Path, n: usize| directory.join(format!("{n}.saved"));
        let Some((directory, members)) = carried else {
            let directory = std::env::temp_dir().join(format!("salsa-container-why-{TEST}"));
            std::fs::remove_dir_all(&directory).ok();
            std::fs::create_dir_all(&directory).unwrap();
            let (mut db, mut outside) = Db::open();
            let group: Vec<salsa::Detached<Node, Db>> = nodes_of(&mut outside, &db, 0..GROUP);
            make_single!(outside, &db, Group, group);
            let members: Vec<salsa::Detached<Node, Db>> = nodes_of(&mut outside, &db, 0..2_000);
            read_all(&mut outside, &db, &members);
            save(&mut outside, &mut db, b"", None, &path(&directory, 1)).unwrap();
            return (directory, bits(&members));
        };
        let (file, mut db, mut outside) = restored(&path(&directory, stage));
        if stage == 1 {
            // Nothing changed: every ingredient is copied whole, so there is nothing to say of why anything was encoded.
            let all = handles(&mut outside, &db, &members);
            read_all(&mut outside, &db, &all);
            let (_, events) = saying(|| {
                save(
                    &mut outside,
                    &mut db,
                    b"",
                    Some(&file),
                    &path(&directory, 2),
                )
                .unwrap()
            });
            assert!(events.is_empty(), "{events:#?}");
            return (directory, members);
        }
        // A node is made, and read through `member`: the ingredient of nodes is touched by the line that makes an input, and the
        // memos are encoded, which says whether the table of sets and each memo are as they were.
        let extra = make!(outside, &db, Node, 7);
        member_of(&mut outside, &db, extra);
        let (_, events) = saying(|| {
            save(
                &mut outside,
                &mut db,
                b"",
                Some(&file),
                &path(&directory, 3),
            )
            .unwrap()
        });
        let whole = events
            .iter()
            .find(|e| e.contains("untouched"))
            .unwrap_or_else(|| panic!("{events:#?}"));
        assert!(
            whole.contains("ingredient=\"Node\"") && whole.contains("untouched=false"),
            "{events:#?}"
        );
        assert!(whole.contains("src/input.rs"), "it says where: {events:#?}");
        let memos = events
            .iter()
            .find(|e| e.contains("ingredient=\"member\"") && e.contains("table="))
            .unwrap_or_else(|| panic!("{events:#?}"));
        assert!(memos.contains("kept=2000"), "{events:#?}");
        // The one new set is added to the table of the last file, which is taken as it is.
        assert!(
            memos.contains("table=\"taken\"") && memos.contains("sets_added=1"),
            "{events:#?}"
        );
        std::fs::remove_dir_all(&directory).ok();
        (directory, members)
    });
}

/// What a member answers: the group's total, its own value, and one.
fn answer(own: usize) -> usize {
    (0..GROUP).sum::<usize>() + own + 1
}

#[test]
fn a_table_that_sets_were_added_to_restores_what_was_saved_over_generations() {
    const TEST: &str = "a_table_that_sets_were_added_to_restores_what_was_saved_over_generations";
    // The first process saves. Each of four restores the last file, adds nodes (so memos with sets of their own, which are added to the
    // table as a piece), saves, and the next reads everything that was saved, and nothing runs again. The last reads the last file.
    process::across_restarts::<(PathBuf, Vec<(u64, usize)>, PathBuf)>(
        TEST,
        6,
        |generation, carried| {
            let Some((directory, numbers, path)) = carried else {
                let directory = std::env::temp_dir().join(format!("salsa-container-pieces-{TEST}"));
                std::fs::remove_dir_all(&directory).ok();
                std::fs::create_dir_all(&directory).unwrap();
                let (mut db, mut outside) = Db::open();
                let group: Vec<salsa::Detached<Node, Db>> = nodes_of(&mut outside, &db, 0..GROUP);
                make_single!(outside, &db, Group, group);
                let nodes: Vec<(salsa::Detached<Node, Db>, usize)> =
                    nodes_of(&mut outside, &db, 0..3_000)
                        .into_iter()
                        .zip(0..)
                        .collect();
                for &(node, own) in &nodes {
                    assert_eq!(member_of(&mut outside, &db, node), answer(own));
                }
                let path = directory.join("0.saved");
                save(&mut outside, &mut db, b"", None, &path).unwrap();
                let numbers = bits(&nodes.iter().map(|&(node, _)| node).collect::<Vec<_>>())
                    .into_iter()
                    .zip(nodes.iter().map(|&(_, own)| own))
                    .collect();
                return (directory, numbers, path);
            };
            let (file, mut db, mut outside) = restored(&path);
            let mut nodes: Vec<(salsa::Detached<Node, Db>, usize)> = handles(
                &mut outside,
                &db,
                &numbers.iter().map(|&(bits, _)| bits).collect::<Vec<_>>(),
            )
            .into_iter()
            .zip(numbers.iter().map(|&(_, own)| own))
            .collect();
            let ran = RAN.load(Ordering::Relaxed);
            for &(node, own) in &nodes {
                assert_eq!(
                    member_of(&mut outside, &db, node),
                    answer(own),
                    "generation {generation}"
                );
            }
            if generation == 5 {
                // The last file has the table and four pieces added to it: all of it is read back.
                assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
                std::fs::remove_dir_all(&directory).ok();
                return (directory, numbers, path);
            }
            // Nodes made in an order a restored database makes them in: `Node::new` hands out ids after the ones restored.
            for n in 0..50 {
                let own = 10_000 * generation + n;
                let node = make!(outside, &db, Node, own);
                assert_eq!(member_of(&mut outside, &db, node), answer(own));
                nodes.push((node, own));
            }
            assert_eq!(
                RAN.load(Ordering::Relaxed) - ran,
                50,
                "only the new memos ran in generation {generation}"
            );
            let path = directory.join(format!("{generation}.saved"));
            let stats = save(&mut outside, &mut db, b"", Some(&file), &path).unwrap();
            let made = stats
                .ingredients
                .iter()
                .find(|it| it.name == "member")
                .unwrap();
            assert!(
                (made.bytes - made.reused) * 10 < made.bytes,
                "generation {generation} wrote {} of the {} bytes of `member` ({} of them its table)",
                made.bytes - made.reused,
                made.bytes,
                made.table
            );
            let numbers = bits(&nodes.iter().map(|&(node, _)| node).collect::<Vec<_>>())
                .into_iter()
                .zip(nodes.iter().map(|&(_, own)| own))
                .collect();
            (directory, numbers, path)
        },
    );
}

/// A database that is restored, changed in a way that no memo reads, and saved again with no memo read: `high` says whether what
/// the memos read is of a durability that the change is not (as a library's files are, and a user's file is changed).
fn unread_memos_are_not_written_again(test: &str, high: bool) {
    let make = move |outside: &mut salsa::Outside<Db>, db: &Db, n: usize| {
        let durability = if high {
            salsa::Durability::HIGH
        } else {
            salsa::Durability::LOW
        };
        outside
            .session(db, |session| {
                let made = Node::builder(n)
                    .durability(durability)
                    .new_in(session)
                    .key();
                session.detach(made)
            })
            .unwrap()
    };
    // Three processes: one saves; one restores that, changes what no memo reads, and saves again; one reads what that saved.
    process::across_restarts::<(PathBuf, Vec<u64>, u64)>(test, 3, |stage, carried| match stage {
        0 => {
            let directory = std::env::temp_dir().join(format!("salsa-container-unread-{test}"));
            std::fs::remove_dir_all(&directory).ok();
            std::fs::create_dir_all(&directory).unwrap();
            let (mut db, mut outside) = Db::open();
            let group: Vec<salsa::Detached<Node, Db>> =
                (0..GROUP).map(|n| make(&mut outside, &db, n)).collect();
            outside
                .session(&db, |session| {
                    Group::builder(group)
                        .durability(if high {
                            salsa::Durability::HIGH
                        } else {
                            salsa::Durability::LOW
                        })
                        .new_in(session)
                        .unwrap();
                })
                .unwrap();
            let members: Vec<salsa::Detached<Node, Db>> =
                (0..MEMBERS).map(|n| make(&mut outside, &db, n)).collect();
            let unrelated = make!(outside, &db, Node, 0);
            read_all(&mut outside, &db, &members);
            save(&mut outside, &mut db, b"", None, &directory.join("1.saved")).unwrap();
            (directory, bits(&members), bits(&[unrelated])[0])
        }
        1 => {
            // A new revision, in which nothing is read: a host that restored a database and changed one thing it does not read
            // through the memos, and saved again.
            let (directory, members, unrelated) = carried.unwrap();
            let (file, mut db, mut outside) = restored(&directory.join("1.saved"));
            let hoisted0 = handles(&mut outside, &db, &[unrelated])[0];
            Node::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(5);
            let stats = save(
                &mut outside,
                &mut db,
                b"",
                Some(&file),
                &directory.join("2.saved"),
            )
            .unwrap();
            assert!(
                amount_written(&stats) < 100_000,
                "memos nothing changed under were written again: {}",
                written(&stats)
            );

            // Nor were they looked at one by one to find that: the ingredient is taken from the last file whole.
            let saved = stats
                .ingredients
                .iter()
                .find(|it| it.name == "member")
                .unwrap();
            assert!(
                saved.copied,
                "the memos nothing changed under were walked, not copied whole: {saved:?}"
            );
            (directory, members, unrelated)
        }
        _ => {
            // And what was saved is as good: nothing runs when it is read.
            let (directory, members, unrelated) = carried.unwrap();
            let (_, db, mut outside) = restored(&directory.join("2.saved"));
            let ran = RAN.load(Ordering::Relaxed);
            for (n, &node) in handles(&mut outside, &db, &members).iter().enumerate() {
                assert_eq!(
                    member_of(&mut outside, &db, node),
                    (0..GROUP).sum::<usize>() + n + 1
                );
            }
            assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
            std::fs::remove_dir_all(&directory).ok();
            (directory, members, unrelated)
        }
    });
}

#[test]
fn memos_that_are_not_read_in_a_new_revision_are_not_written_again() {
    unread_memos_are_not_written_again(
        "memos_that_are_not_read_in_a_new_revision_are_not_written_again",
        false,
    );
}

#[test]
fn memos_of_a_high_durability_that_are_not_read_in_a_new_revision_are_not_written_again() {
    unread_memos_are_not_written_again(
        "memos_of_a_high_durability_that_are_not_read_in_a_new_revision_are_not_written_again",
        true,
    );
}

#[test]
fn certifying_memos_looks_at_each_edge_of_the_sets_once_and_not_once_for_each_set() {
    const TEST: &str =
        "certifying_memos_looks_at_each_edge_of_the_sets_once_and_not_once_for_each_set";
    process::across_restart(
        TEST,
        || {
            let directory = std::env::temp_dir().join(format!("salsa-container-certify-{TEST}"));
            std::fs::create_dir_all(&directory).unwrap();
            let path = directory.join("1.saved");

            let (mut db, mut outside) = Db::open();
            let group: Vec<salsa::Detached<Node, Db>> = nodes_of(&mut outside, &db, 0..GROUP);
            make_single!(outside, &db, Group, group);
            let members: Vec<salsa::Detached<Node, Db>> = nodes_of(&mut outside, &db, 0..MEMBERS);
            let unrelated = make!(outside, &db, Node, 0);
            read_all(&mut outside, &db, &members);
            save(&mut outside, &mut db, b"", None, &path).unwrap();

            // A new revision, and nothing read: each memo has a set of its own that is the whole group and a node, and none of them has
            // been shown to be current.
            (directory, path, bits(&[unrelated])[0])
        },
        |(directory, path, unrelated)| {
            let (_, mut db, mut outside) = restored(&path);
            let unrelated = handles(&mut outside, &db, &[unrelated])[0];
            Node::set_value(&mut outside, unrelated, &mut db)
                .unwrap()
                .to(5);
            let report = salsa::Database::certify_unchanged_memos(&mut db, &mut outside);
            assert_eq!(report.certified as usize, MEMBERS, "{report:?}");
            // Each node of the group is looked at once, as is each node of its own, and not once for each set that has it.
            let distinct = (GROUP + MEMBERS) as u64;
            eprintln!(
                "certify: {} edges looked at, {} microseconds, for {distinct} that there are",
                report.edges, report.micros
            );
            assert!(
                report.edges < 20 * distinct,
                "{} edges were looked at for {distinct} that there are ({:?})",
                report.edges,
                report.micros
            );
            std::fs::remove_dir_all(directory).ok();
        },
    );
}

#[test]
fn a_save_after_an_edit_says_where_its_time_went() {
    const TEST: &str = "a_save_after_an_edit_says_where_its_time_went";
    process::across_restart(
        TEST,
        || {
            let directory = std::env::temp_dir().join(format!("salsa-container-phases-{TEST}"));
            std::fs::create_dir_all(&directory).unwrap();
            let paths: Vec<_> = (1..=2)
                .map(|n| directory.join(format!("{n}.saved")))
                .collect();

            let (mut db, mut outside) = Db::open();
            let group: Vec<salsa::Detached<Node, Db>> = nodes_of(&mut outside, &db, 0..GROUP);
            make_single!(outside, &db, Group, group);
            let members: Vec<salsa::Detached<Node, Db>> = nodes_of(&mut outside, &db, 0..MEMBERS);
            read_all(&mut outside, &db, &members);
            save(&mut outside, &mut db, b"", None, &paths[0]).unwrap();

            // One node a memo reads of its own is changed, and everything is read as a host does.
            (directory, paths, bits(&members))
        },
        |(directory, paths, members)| {
            let (file, mut db, mut outside) = restored(&paths[0]);
            let members = handles(&mut outside, &db, &members);
            Node::set_value(&mut outside, members[17], &mut db)
                .unwrap()
                .to(5);
            read_all(&mut outside, &db, &members);
            let stats = save(&mut outside, &mut db, b"", Some(&file), &paths[1]).unwrap();
            let p = &stats.phases;
            eprintln!("save phases (microseconds): {p:?}");
            let parts =
                p.certify + p.before_first + p.ingredients + p.between + p.after_last + p.finish;
            assert!(
                parts <= p.total && p.total - parts <= p.total / 10 + 2_000,
                "the parts of the save do not make up its time: {p:?}"
            );
            assert!(written(&stats).contains("written"));
            std::fs::remove_dir_all(directory).ok();
        },
    );
}
