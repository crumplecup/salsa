trait Needs:
    salsa::Database
    + salsa::Has<DefaultInput>
    + salsa::Has<DefaultInterned<'static>>
    + salsa::Has<DefaultTracked<'static>>
    + salsa::Has<CopyInput>
    + salsa::Has<CloneInput>
    + salsa::Has<RefInput>
    + salsa::Has<DerefInput>
    + salsa::Has<AsRefInput>
    + salsa::Has<AsDerefInput>
    + salsa::Has<default_fn>
    + salsa::Has<copy_fn>
    + salsa::Has<clone_fn>
    + salsa::Has<ref_fn>
    + salsa::Has<deref_fn>
    + salsa::Has<as_ref_fn>
    + salsa::Has<as_deref_fn>
    + salsa::Has<AsDerefInput_as_deref_method>
{
}

#[salsa::db(jars(DefaultInput, DefaultInterned<'static>, DefaultTracked<'static>, CopyInput, CloneInput, RefInput, DerefInput, AsRefInput, AsDerefInput, default_fn, copy_fn, clone_fn, ref_fn, deref_fn, as_ref_fn, as_deref_fn, AsDerefInput_as_deref_method))]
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

#[salsa::input]
struct DefaultInput {
    text: String,
}

#[salsa::interned]
struct DefaultInterned<'db> {
    text: String,
}

#[salsa::tracked]
struct DefaultTracked<'db> {
    text: String,
}

#[salsa::tracked]
fn default_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, DefaultInput>,
) -> Result<String, salsa::Stopped> {
    let input: &String = DefaultInput::text_in(query.slotted(input), query);

    let interned = DefaultInterned::new_in(query, input.clone());
    let _: &String = DefaultInterned::text_in(interned, query);

    let tracked = DefaultTracked::new_in(query, input.clone());
    let _: &String = DefaultTracked::text_in(tracked.slotted(), query);

    Ok(input.clone())
}

#[test]
fn default_test() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = DefaultInput::new_in(session, "Test".into());
            let _: &String = DefaultInput::text_in(input, session);
            let x: &String = default_fn::in_session(session, input.key()).unwrap();
            expect_test::expect![[r#"
            "Test"
        "#]]
            .assert_debug_eq(x);
        })
        .unwrap()
}

#[salsa::input]
struct CopyInput {
    #[returns(copy)]
    text: &'static str,
}

#[salsa::tracked(returns(copy))]
fn copy_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, CopyInput>,
) -> Result<&'static str, salsa::Stopped> {
    let input: &'static str = CopyInput::text_in(query.slotted(input), query);
    Ok(input)
}

#[test]
fn copy_test() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = CopyInput::new_in(session, "Test");
            let x: &str = copy_fn::in_session(session, input.key()).unwrap();
            expect_test::expect![[r#"
            "Test"
        "#]]
            .assert_debug_eq(&x);
        })
        .unwrap()
}

#[salsa::input]
struct CloneInput {
    #[returns(clone)]
    text: String,
}

#[salsa::tracked(returns(clone))]
fn clone_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, CloneInput>,
) -> Result<String, salsa::Stopped> {
    let input: String = CloneInput::text_in(query.slotted(input), query);
    Ok(input)
}

#[test]
fn clone_test() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = CloneInput::new_in(session, "Test".into());
            let x: String = clone_fn::in_session(session, input.key()).unwrap();
            expect_test::expect![[r#"
            "Test"
        "#]]
            .assert_debug_eq(&x);
        })
        .unwrap()
}

#[salsa::input]
struct RefInput {
    #[returns(ref)]
    text: String,
}

#[salsa::tracked(returns(ref))]
fn ref_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, RefInput>,
) -> Result<String, salsa::Stopped> {
    let input: &String = RefInput::text_in(query.slotted(input), query);
    Ok(input.to_owned())
}

#[test]
fn ref_test() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = RefInput::new_in(session, "Test".into());
            let x: &String = ref_fn::in_session(session, input.key()).unwrap();
            expect_test::expect![[r#"
            "Test"
        "#]]
            .assert_debug_eq(&x);
        })
        .unwrap()
}

#[salsa::input]
struct DerefInput {
    #[returns(deref)]
    text: String,
}

#[salsa::tracked(returns(deref))]
fn deref_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, DerefInput>,
) -> Result<String, salsa::Stopped> {
    let input: &str = DerefInput::text_in(query.slotted(input), query);
    Ok(input.to_owned())
}

#[test]
fn deref_test() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = DerefInput::new_in(session, "Test".into());
            let x: &str = deref_fn::in_session(session, input.key()).unwrap();
            expect_test::expect![[r#"
            "Test"
        "#]]
            .assert_debug_eq(&x);
        })
        .unwrap()
}

#[salsa::input]
struct AsRefInput {
    #[returns(as_ref)]
    text: Option<String>,
}

#[salsa::tracked(returns(as_ref))]
fn as_ref_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, AsRefInput>,
) -> Result<Option<String>, salsa::Stopped> {
    let input: Option<&String> = AsRefInput::text_in(query.slotted(input), query);
    Ok(input.cloned())
}

#[test]
fn as_ref_test() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = AsRefInput::new_in(session, Some("Test".into()));
            let x: Option<&String> = as_ref_fn::in_session(session, input.key()).unwrap();
            expect_test::expect![[r#"
            Some(
                "Test",
            )
        "#]]
            .assert_debug_eq(&x);
        })
        .unwrap()
}

#[salsa::input]
struct AsDerefInput {
    #[returns(as_deref)]
    text: Option<String>,
}

#[salsa::tracked(returns(as_deref))]
fn as_deref_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, AsDerefInput>,
) -> Result<Option<String>, salsa::Stopped> {
    let input: Option<&str> = AsDerefInput::text_in(query.slotted(input), query);
    Ok(input.map(|s| s.to_owned()))
}

#[salsa::tracked]
impl AsDerefInput {
    #[salsa::tracked(returns(as_deref))]
    fn as_deref_method<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, Self>,
    ) -> Result<Option<String>, salsa::Stopped> {
        let input: Option<&str> = AsDerefInput::text_in(query.slotted(this), query);
        Ok(input.map(|s| s.to_owned()))
    }
}

#[test]
fn as_deref_test() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = AsDerefInput::new_in(session, Some("Test".into()));
            let x: Option<&str> = as_deref_fn::in_session(session, input.key()).unwrap();
            expect_test::expect![[r#"
            Some(
                "Test",
            )
        "#]]
            .assert_debug_eq(&x);
        })
        .unwrap();
}

#[test]
fn as_deref_method_test() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = AsDerefInput::new_in(session, Some("Test".into()));
            let x: Option<&str> =
                AsDerefInput_as_deref_method::in_session(session, input.key()).unwrap();
            expect_test::expect![[r#"
            Some(
                "Test",
            )
        "#]]
            .assert_debug_eq(&x);
        })
        .unwrap();
}
