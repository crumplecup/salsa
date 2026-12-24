#![cfg(feature = "persistence")]

//! What a save after a small change writes of the sets that memos refer to.
//!
//! The shape is that of a rust-analyzer workspace as a saved one measures it: a memo that reads through a query that reads a
//! great many inputs refers to a set of all of them, and each memo has also something of its own, so there are as many
//! sets as memos, each a long run shared with the others and a few edges that are not. The sets are most of what the memos
//! save (90% of `body_fingerprint`, 80% of `trait_impl_key`).

use std::path::Path;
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
    ($db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        salsa::with_session(db, |session| {
            session.detach($input::new_in(session $(, $arg)*).key()).to_db(db).unwrap()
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
    nodes: Vec<Node>,
}

/// Reads every input of the group.
#[salsa::tracked(returns(copy))]
fn group_sum<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> usize {
    Group::nodes_in(Group::get_in(query).unwrap(), query)
        .iter()
        .map(|n| Node::value_in(query.adopt_slot(*n).unwrap(), query))
        .sum()
}

/// What `member` reads through: a query that is not saved, so that what `member` is saved as depending on is the edges this
/// reaches (all of the group and a node of its own), a set of its own, and not an edge to this.
#[salsa::tracked(returns(copy))]
fn reach<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    own: salsa::Branded<'db, 'b, Node>,
) -> usize {
    *group_sum::in_query(query) + Node::value_in(query.slotted(own), query)
}

/// How many times `member` ran.
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn member<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    own: salsa::Branded<'db, 'b, Node>,
) -> usize {
    RAN.fetch_add(1, Ordering::Relaxed);
    *reach::in_query(query, own) + 1
}

/// What `member` gives for a node.
fn member_of(db: &Db, node: Node) -> usize {
    salsa::with_session(db, |session| {
        member::in_session(session, session.adopt(node).unwrap())
    })
    .unwrap()
}

/// Nodes, made with the numbers.
fn nodes_of(db: &Db, numbers: impl IntoIterator<Item = usize>) -> Vec<Node> {
    salsa::with_session(db, |session| {
        numbers
            .into_iter()
            .map(|n| {
                session
                    .detach(Node::new_in(session, n).key())
                    .to_db(db)
                    .unwrap()
            })
            .collect()
    })
    .unwrap()
}

/// Every node read through `member`, as a host reads them.
fn read_all(db: &Db, nodes: &[Node]) {
    salsa::with_session(db, |session| {
        for &node in nodes {
            member::in_session(session, session.adopt(node).unwrap());
        }
    })
    .unwrap();
}

#[salsa::db(jars(Node, Group, group_sum, reach, member))]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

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

fn restored(path: &Path) -> (SavedFile, Db) {
    let file = SavedFile::open(path).unwrap();
    let mut db = Db::default();
    file.restore(&mut db, &|_| true).unwrap();
    (file, db)
}

#[test]
fn the_sets_of_memos_are_not_written_again_after_no_change_a_new_memo_or_a_new_revision() {
    let _exclusive = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let directory =
        std::env::temp_dir().join(format!("salsa-container-sets-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let paths: Vec<_> = (1..=4)
        .map(|n| directory.join(format!("{n}.saved")))
        .collect();

    let mut db = Db::default();
    let group: Vec<Node> = nodes_of(&db, 0..GROUP);
    make!(&db, Group, group);
    let members: Vec<Node> = nodes_of(&db, 0..MEMBERS);
    read_all(&db, &members);
    let made = save(&mut db, b"", None, &paths[0]).unwrap();
    eprintln!("first save:     {}", written(&made));
    assert!(
        made.ingredients
            .iter()
            .any(|it| it.name == "member" && it.table > 100_000),
        "the memos have sets of their own to write: {made:?}"
    );

    // Nothing changed, and every memo is read as a host reads them.
    drop(db);
    let (file, mut db) = restored(&paths[0]);
    read_all(&db, &members);
    let again = save(&mut db, b"", Some(&file), &paths[1]).unwrap();
    eprintln!("nothing changed: {}", written(&again));

    // One new memo, and so one new set.
    drop(db);
    let (file, mut db) = restored(&paths[1]);
    let extra = make!(&db, Node, 7);
    member_of(&db, extra);
    let one_new = save(&mut db, b"", Some(&file), &paths[2]).unwrap();
    eprintln!("one new memo:   {}", written(&one_new));

    // An input that nothing reads is changed, so there is a new revision and no memo's value changes: each memo that is read
    // is verified in it, and says what it said.
    drop(db);
    let (file, mut db) = restored(&paths[2]);
    let unrelated = make!(&db, Node, 0);
    unrelated.set_value(&mut db).to(5);
    read_all(&db, &members);
    let verified = save(&mut db, b"", Some(&file), &paths[3]).unwrap();
    eprintln!(
        "a new revision, nothing a memo reads changed: {}",
        written(&verified)
    );

    assert!(amount_written(&again) < 100_000, "{}", written(&again));
    assert!(amount_written(&one_new) < 100_000, "{}", written(&one_new));
    assert!(
        amount_written(&verified) < 100_000,
        "{}",
        written(&verified)
    );
    std::fs::remove_dir_all(directory).ok();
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
    let _exclusive = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let directory =
        std::env::temp_dir().join(format!("salsa-container-why-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let paths: Vec<_> = (1..=3)
        .map(|n| directory.join(format!("{n}.saved")))
        .collect();

    let mut db = Db::default();
    let group: Vec<Node> = nodes_of(&db, 0..GROUP);
    make!(&db, Group, group);
    let members: Vec<Node> = nodes_of(&db, 0..2_000);
    read_all(&db, &members);
    save(&mut db, b"", None, &paths[0]).unwrap();

    // Nothing changed: every ingredient is copied whole, so there is nothing to say of why anything was encoded.
    drop(db);
    let (file, mut db) = restored(&paths[0]);
    read_all(&db, &members);
    let (_, events) = saying(|| save(&mut db, b"", Some(&file), &paths[1]).unwrap());
    assert!(events.is_empty(), "{events:#?}");

    // A node is made, and read through `member`: the ingredient of nodes is touched by the line that makes an input, and the
    // memos are encoded, which says whether the table of sets and each memo are as they were.
    drop(db);
    let (file, mut db) = restored(&paths[1]);
    let extra = make!(&db, Node, 7);
    member_of(&db, extra);
    let (_, events) = saying(|| save(&mut db, b"", Some(&file), &paths[2]).unwrap());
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
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn a_table_that_sets_were_added_to_restores_what_was_saved_over_generations() {
    let _exclusive = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let directory =
        std::env::temp_dir().join(format!("salsa-container-pieces-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let group_total: usize = (0..GROUP).sum();
    let answer = |own: usize| group_total + own + 1;

    let mut db = Db::default();
    let group: Vec<Node> = nodes_of(&db, 0..GROUP);
    make!(&db, Group, group);
    let mut nodes: Vec<(Node, usize)> = nodes_of(&db, 0..3_000).into_iter().zip(0..).collect();
    for &(node, own) in &nodes {
        assert_eq!(member_of(&db, node), answer(own));
    }
    let mut path = directory.join("0.saved");
    save(&mut db, b"", None, &path).unwrap();

    // Each generation restores the last file, adds nodes (so memos with sets of their own, which are added to the table as a
    // piece), saves, and the next generation reads everything that was saved, and nothing runs again.
    drop(db);
    for generation in 1..=4usize {
        let (file, mut db) = restored(&path);
        let ran = RAN.load(Ordering::Relaxed);
        for &(node, own) in &nodes {
            assert_eq!(member_of(&db, node), answer(own), "generation {generation}");
        }
        // Nodes made in an order a restored database makes them in: `Node::new` hands out ids after the ones restored.
        for n in 0..50 {
            let own = 10_000 * generation + n;
            let node = make!(&db, Node, own);
            assert_eq!(member_of(&db, node), answer(own));
            nodes.push((node, own));
        }
        assert_eq!(
            RAN.load(Ordering::Relaxed) - ran,
            50,
            "only the new memos ran in generation {generation}"
        );
        path = directory.join(format!("{generation}.saved"));
        let stats = save(&mut db, b"", Some(&file), &path).unwrap();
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
    }
    // The last file has the table and four pieces added to it: all of it is read back.
    let (_, db) = restored(&path);
    let ran = RAN.load(Ordering::Relaxed);
    for &(node, own) in &nodes {
        assert_eq!(member_of(&db, node), answer(own));
    }
    assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
    std::fs::remove_dir_all(directory).ok();
}

/// A database that is restored, changed in a way that no memo reads, and saved again with no memo read: `high` says whether what
/// the memos read is of a durability that the change is not (as a library's files are, and a user's file is changed).
fn unread_memos_are_not_written_again(high: bool) {
    let _exclusive = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let directory =
        std::env::temp_dir().join(format!("salsa-container-unread-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let paths: Vec<_> = (1..=2)
        .map(|n| directory.join(format!("{n}.saved")))
        .collect();

    let mut db = Db::default();
    let make = |db: &Db, n: usize| {
        let durability = if high {
            salsa::Durability::HIGH
        } else {
            salsa::Durability::LOW
        };
        salsa::with_session(db, |session| {
            session
                .detach(
                    Node::builder(n)
                        .durability(durability)
                        .new_in(session)
                        .key(),
                )
                .to_db(db)
                .unwrap()
        })
        .unwrap()
    };
    let group: Vec<Node> = (0..GROUP).map(|n| make(&db, n)).collect();
    salsa::with_session(&db, |session| {
        Group::builder(group)
            .durability(if high {
                salsa::Durability::HIGH
            } else {
                salsa::Durability::LOW
            })
            .new_in(session);
    })
    .unwrap();
    let members: Vec<Node> = (0..MEMBERS).map(|n| make(&db, n)).collect();
    let unrelated = make!(&db, Node, 0);
    read_all(&db, &members);
    save(&mut db, b"", None, &paths[0]).unwrap();

    // A new revision, in which nothing is read: a host that restored a database and changed one thing it does not read
    // through the memos, and saved again.
    drop(db);
    let (file, mut db) = restored(&paths[0]);
    unrelated.set_value(&mut db).to(5);
    let stats = save(&mut db, b"", Some(&file), &paths[1]).unwrap();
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

    // And what was saved is as good: nothing runs when it is read.
    drop(db);
    let (_, db) = restored(&paths[1]);
    let ran = RAN.load(Ordering::Relaxed);
    for (n, &node) in members.iter().enumerate() {
        assert_eq!(member_of(&db, node), (0..GROUP).sum::<usize>() + n + 1);
    }
    assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn memos_that_are_not_read_in_a_new_revision_are_not_written_again() {
    unread_memos_are_not_written_again(false);
}

#[test]
fn memos_of_a_high_durability_that_are_not_read_in_a_new_revision_are_not_written_again() {
    unread_memos_are_not_written_again(true);
}

#[test]
fn certifying_memos_looks_at_each_edge_of_the_sets_once_and_not_once_for_each_set() {
    let _exclusive = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let directory =
        std::env::temp_dir().join(format!("salsa-container-certify-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("1.saved");

    let mut db = Db::default();
    let group: Vec<Node> = nodes_of(&db, 0..GROUP);
    make!(&db, Group, group);
    let members: Vec<Node> = nodes_of(&db, 0..MEMBERS);
    let unrelated = make!(&db, Node, 0);
    read_all(&db, &members);
    save(&mut db, b"", None, &path).unwrap();

    // A new revision, and nothing read: each memo has a set of its own that is the whole group and a node, and none of them has
    // been shown to be current.
    drop(db);
    let (_, mut db) = restored(&path);
    unrelated.set_value(&mut db).to(5);
    let report = salsa::Database::certify_unchanged_memos(&mut db);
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
}

#[test]
fn a_save_after_an_edit_says_where_its_time_went() {
    let _exclusive = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let directory =
        std::env::temp_dir().join(format!("salsa-container-phases-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let paths: Vec<_> = (1..=2)
        .map(|n| directory.join(format!("{n}.saved")))
        .collect();

    let mut db = Db::default();
    let group: Vec<Node> = nodes_of(&db, 0..GROUP);
    make!(&db, Group, group);
    let members: Vec<Node> = nodes_of(&db, 0..MEMBERS);
    read_all(&db, &members);
    save(&mut db, b"", None, &paths[0]).unwrap();

    // One node a memo reads of its own is changed, and everything is read as a host does.
    drop(db);
    let (file, mut db) = restored(&paths[0]);
    members[17].set_value(&mut db).to(5);
    read_all(&db, &members);
    let stats = save(&mut db, b"", Some(&file), &paths[1]).unwrap();
    let p = &stats.phases;
    eprintln!("save phases (microseconds): {p:?}");
    let parts = p.certify + p.before_first + p.ingredients + p.between + p.after_last + p.finish;
    assert!(
        parts <= p.total && p.total - parts <= p.total / 10 + 2_000,
        "the parts of the save do not make up its time: {p:?}"
    );
    assert!(written(&stats).contains("written"));
    std::fs::remove_dir_all(directory).ok();
}
