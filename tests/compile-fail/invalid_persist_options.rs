trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<Input2> + salsa::Has<Input3> + salsa::Has<Input4> + salsa::Has<Input5> + salsa::Has<InvalidInput> + salsa::Has<InvalidInput2> + salsa::Has<InvalidInput3> {}

#[salsa::input(persist)]
struct Input {
    text: String,
}

#[salsa::input(persist())]
struct Input2 {
    text: String,
}

#[salsa::input(persist(serialize = ser))]
struct Input3 {
    text: String,
}

#[salsa::input(persist(deserialize = de))]
struct Input4 {
    text: String,
}

#[salsa::input(persist(serialize = ser, deserialize = de))]
struct Input5 {
    text: String,
}

#[salsa::input(persist(serialize = ser, serialize = ser))]
struct InvalidInput {
    text: String,
}

#[salsa::input(persist(deserialize = de, deserialize = de))]
struct InvalidInput2 {
    text: String,
}

#[salsa::input(persist(not_an_option = std::convert::identity))]
struct InvalidInput3 {
    text: String,
}

#[salsa::tracked(persist)]
fn tracked_fn<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, impl Needs>, input: salsa::Branded<'db, 'b, Input>) -> Result<String, salsa::Stopped> {
    Ok(Input::text_in(query.slotted(input), query).clone())
}

#[salsa::tracked(persist())]
fn tracked_fn2<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, impl Needs>, input: salsa::Branded<'db, 'b, Input>) -> Result<String, salsa::Stopped> {
    Ok(Input::text_in(query.slotted(input), query).clone())
}

#[salsa::tracked(persist(serialize = ser, deserialize = de))]
fn invalid_tracked_fn<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, impl Needs>, input: salsa::Branded<'db, 'b, Input>) -> Result<String, salsa::Stopped> {
    Ok(Input::text_in(query.slotted(input), query).clone())
}

fn ser<T: salsa::plumbing::serde::Serialize, S: salsa::plumbing::serde::Serializer>(
    value: &T,
    _rows: &salsa::plumbing::RowWriter<'_>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value.serialize(serializer)
}

fn de<'de, T: salsa::plumbing::serde::Deserialize<'de>, D: salsa::plumbing::serde::Deserializer<'de>>(
    _rows: &salsa::plumbing::RowReader<'_>,
    deserializer: D,
) -> Result<T, D::Error> {
    T::deserialize(deserializer)
}

fn main() {}
