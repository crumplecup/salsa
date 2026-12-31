use crate::KnobsDatabase;
use crate::sync::thread;

trait Needs:
    salsa::Database + KnobsDatabase + salsa::Has<Input> + salsa::Has<query_a> + salsa::Has<query_b>
{
}

crate::setup::knobs!(jars(Input, query_a, query_b));

impl Needs for Knobs {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    query.db().signal(1);
    query.db().wait_for(2);
    Ok(Input::value_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    query.db().wait_for(1);
    query.db().signal(2);
    Ok(Input::value_in(query.slotted(input), query))
}

#[test_log::test]
fn concurrent_first_insert() {
    crate::sync::check(|| {
        let (db_a, mut db_a_outside) = Knobs::open();
        let input = make!(db_a_outside, &db_a, Input, 42);
        let db_b = db_a.clone();
        let mut db_b_outside = db_a_outside.another();

        let a = thread::spawn(move || ask!(db_a_outside, &db_a, query_a, input));
        let b = thread::spawn(move || ask!(db_b_outside, &db_b, query_b, input));

        assert_eq!(a.join().unwrap(), 42);
        assert_eq!(b.join().unwrap(), 42);
    });
}
