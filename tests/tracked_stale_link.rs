//! A link to a tracked struct that is kept in the field of an interned struct is only as live as the query that made the struct: when that
//! query runs again and does not make it, the struct is gone. A query that read the struct through the link must not keep its answer.

use std::sync::{Arc, Mutex};

use salsa::Setter;
use tracing_subscriber::layer::SubscriberExt;

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked]
struct Child<'db> {
    #[tracked]
    tracked: u32,
    value: u32,
}

/// Never reused, so that what is gone is only the tracked struct.
#[salsa::interned(revisions = usize::MAX)]
struct Holder<'db> {
    #[returns(copy)]
    link: salsa::Detached<Child<'static>, TestDb>,
}

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Child<'static>>
    + salsa::Has<Holder<'static>>
    + salsa::Has<make>
    + salsa::Has<read_tracked>
    + salsa::Has<read_untracked>
{
}

#[salsa::db(jars(Input, Child<'static>, Holder<'static>, make, read_tracked, read_untracked))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}
impl salsa::Database for TestDb {}
impl Needs for TestDb {}

/// Makes a child, and a holder of the link to it, while the input is not zero.
#[salsa::tracked(returns(copy))]
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<salsa::Detached<Holder<'static>, TestDb>>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    if value == 0 {
        return Ok(None);
    }
    let child = Child::new_in(query, value, value);
    let holder = {
        let arg = query.detach(child.key());
        Holder::new_in(query, arg)
    };
    Ok(Some(query.detach(holder.key())))
}

/// Reads a tracked field of the child through the link the holder keeps, and nothing else.
#[salsa::tracked(returns(copy))]
fn read_tracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    holder: salsa::Branded<'db, 'b, Holder<'db>>,
) -> Result<Option<u32>, salsa::Stopped> {
    let link = Holder::link_in(query.slotted(holder), query);
    let Ok(child) = query.attach::<Child<'static>>(link) else {
        return Ok(None);
    };
    Ok(Some(*Child::tracked_in(query.slotted(child), query)))
}

/// Reads an untracked field of the child through the link the holder keeps, and nothing else.
#[salsa::tracked(returns(copy))]
fn read_untracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    holder: salsa::Branded<'db, 'b, Holder<'db>>,
) -> Result<Option<u32>, salsa::Stopped> {
    let link = Holder::link_in(query.slotted(holder), query);
    let Ok(child) = query.attach::<Child<'static>>(link) else {
        return Ok(None);
    };
    Ok(Some(*Child::value_in(query.slotted(child), query)))
}

/// Makes the child and its holder, reads the child through the link with `$read`, then has the maker stop making the child: what `$read`
/// answers after that is what is asked of it, and the events say what happened if it is not that.
macro_rules! after_the_child_is_gone {
    ($outside:ident, $name:ident, $read:ident) => {
        #[test]
        fn $name() {
            let events = Events::default();
            let _guard = tracing::subscriber::set_default(
                tracing_subscriber::registry().with(events.clone()),
            );
            let (mut db, mut $outside) = TestDb::open();
            let input = $outside
                .session(&db, |session| {
                    let made = Input::new_in(session, 5).key();
                    session.detach(made)
                })
                .unwrap();
            let holder = $outside
                .session(&db, |session| {
                    {
                        let arg = session.attach(input).unwrap();
                        make::in_session(session, arg)
                    }
                    .unwrap()
                })
                .unwrap()
                .unwrap();
            let ask = |$outside: &mut salsa::Outside<TestDb>, db: &TestDb| {
                $outside
                    .session(db, |session| {
                        let holder = session.attach::<Holder<'static>>(holder).unwrap();
                        $read::in_session(session, holder).unwrap()
                    })
                    .unwrap()
            };
            assert_eq!(ask(&mut $outside, &db), Some(5));

            // The query that made the child runs again and does not make it: the child is gone.
            Input::set_value(&mut $outside, input, &mut db)
                .unwrap()
                .to(0);
            $outside
                .session(&db, |session| {
                    assert_eq!(
                        {
                            let arg = session.attach(input).unwrap();
                            make::in_session(session, arg)
                        }
                        .unwrap(),
                        None
                    );
                })
                .unwrap();
            assert_eq!(
                ask(&mut $outside, &db),
                None,
                "the answer was kept after the child was gone; the events:\n{}",
                events.said()
            );
        }
    };
}

after_the_child_is_gone!(
    outside,
    a_tracked_field_read_through_a_link_is_not_kept_when_it_is_gone,
    read_tracked
);
after_the_child_is_gone!(
    outside,
    an_untracked_field_read_through_a_link_is_not_kept_when_it_is_gone,
    read_untracked
);

/// The diagnostic events salsa said, one line each: its target, and the fields it had.
#[derive(Default, Clone)]
struct Events(Arc<Mutex<Vec<String>>>);

impl Events {
    fn said(&self) -> String {
        self.0.lock().unwrap().join("\n")
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Line(String);
        impl tracing::field::Visit for Line {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0 += &format!(" {}={value:?}", field.name());
            }
        }
        let mut line = Line(event.metadata().target().to_owned());
        event.record(&mut line);
        self.0.lock().unwrap().push(line.0);
    }
}
