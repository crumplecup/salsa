
trait Needs: salsa::Database + salsa::Has<Other<'static>> + salsa::Has<Things_implicit> + salsa::Has<Things_implicit2> + salsa::Has<Things_explicit> + salsa::Has<Things_explicit2> + salsa::Has<Things_implicit3> + salsa::Has<Things_implicit4> + salsa::Has<Things_static_value> + salsa::Has<Things_static_value2> + salsa::Has<Things_body_annotation> + salsa::Has<Things_hrtb> + salsa::Has<Things_named_return> {}
#[derive(Copy, Clone, Debug, PartialEq, Eq, salsa::SalsaValue)]
pub struct Things<'db> {
    v: std::marker::PhantomData<&'db ()>,
}

#[salsa::interned]
pub struct Other {
    #[returns(copy)]
    b: bool,
}

#[salsa::tracked]
impl Things<'_> {
    #[salsa::tracked]
    pub fn implicit(db: &impl Needs, _: Other<'_>) -> Things<'_> {
        _ = db;
        todo!()
    }

    #[salsa::tracked(returns(copy))]
    pub fn implicit2(db: &impl Needs, _: Other<'_>) -> Things<'_> {
        _ = db;
        todo!()
    }
}

#[salsa::tracked]
impl<'db> Things<'db> {
    #[salsa::tracked]
    pub fn explicit(db: &'db impl Needs, _: Other<'db>) -> Things<'db> {
        _ = db;
        todo!()
    }

    #[salsa::tracked(returns(copy))]
    pub fn explicit2(db: &'db impl Needs, _: Other<'db>) -> Things<'db> {
        _ = db;
        todo!()
    }

    #[salsa::tracked]
    pub fn implicit3(db: &impl Needs, _: Other<'_>) -> Things<'_> {
        _ = db;
        todo!()
    }

    #[salsa::tracked(returns(copy))]
    pub fn implicit4(db: &impl Needs, _: Other<'_>) -> Things<'_> {
        _ = db;
        todo!()
    }

    #[salsa::tracked(returns(copy))]
    pub fn static_value(db: &impl Needs) -> &'static str {
        _ = db;
        "test"
    }

    #[salsa::tracked(returns(copy))]
    pub fn static_value2(db: &impl Needs) -> &'static str {
        _ = db;
        "test"
    }
}

#[salsa::tracked]
impl<'a> Things<'a> {
    // The body refers to the impl's lifetime by name; the generated signature
    // must keep using that same name.
    #[salsa::tracked(returns(copy))]
    fn body_annotation(db: &'a impl Needs) -> u32 {
        _ = db;
        0
    }

    // A higher-ranked function pointer return whose binder reuses `'db`; the db
    // lifetime must not be renamed into the binder. `no_eq` avoids comparing fn
    // pointers (which is unpredictable and only incidental to this test).
    #[salsa::tracked(returns(copy), no_eq, unsafe(non_salsa_values))]
    fn hrtb(db: &'a impl Needs) -> for<'db> fn(&'a (), &'db ()) {
        _ = db;
        unimplemented!()
    }

    // An elided, independent input lifetime (`Other<'_>`) must be tied to the db
    // lifetime on the outer signature so the call to the inner fn type-checks.
    #[salsa::tracked(returns(copy))]
    fn named_return(db: &'a impl Needs, other: Other<'_>) -> Things<'a> {
        _ = (db, other);
        unimplemented!()
    }
}

fn main() {}
