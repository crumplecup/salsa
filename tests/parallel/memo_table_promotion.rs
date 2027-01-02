use salsa::Setter;

use crate::sync::thread;

trait Needs:
    salsa::Database + salsa::Has<File> + salsa::Has<byte_len> + salsa::Has<line_count>
{
}

crate::setup::knobs!(jars(File, byte_len, line_count));

impl Needs for Knobs {}

#[salsa::input]
struct File {
    #[returns(ref)]
    text: String,
}

#[salsa::tracked(returns(ref))]
fn byte_len<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    file: salsa::Branded<'db, 'b, File>,
) -> Result<usize, salsa::Stopped> {
    Ok(File::text_in(query.slotted(file), query).len())
}

#[salsa::tracked(returns(copy))]
fn line_count<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    file: salsa::Branded<'db, 'b, File>,
) -> Result<usize, salsa::Stopped> {
    Ok(File::text_in(query.slotted(file), query).lines().count())
}

#[test_log::test]
fn promotion_preserves_a_concurrent_replacement() {
    let race = || {
        let (mut db, mut outside) = Knobs::open();
        let file = make!(outside, &db, File, "a".to_owned());
        assert_eq!(ask!(outside, &db, byte_len, file), 1);
        File::set_text(&mut outside, file, &mut db)
            .unwrap()
            .to("a\nb".to_owned());

        // Insert the first line count while replacing the cached byte length.
        let other = db.clone();
        let mut other_outside = outside.another();
        let lines = thread::spawn(move || ask!(other_outside, &other, line_count, file));
        let (len, again) = outside
            .session(&db, |session| {
                let key = session.attach(file).unwrap();
                let len = byte_len::in_session(session, key).unwrap();
                // Recomputing a lost memo would give the same value at a different address.
                (
                    *len,
                    std::ptr::eq(len, byte_len::in_session(session, key).unwrap()),
                )
            })
            .unwrap();

        assert_eq!(lines.join().unwrap(), 2);
        assert_eq!(len, 3);
        assert!(again);
    };

    // Random scheduling often switches writers between the load and compare-exchange.
    #[cfg(shuttle)]
    shuttle::check_random(race, 500);
    #[cfg(not(shuttle))]
    race();
}
