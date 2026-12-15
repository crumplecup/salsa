//! What a tracked method makes must not trip `unused_lifetimes` in the crate that uses it, which a crate may deny: the
//! user's own `allow` on the method does not reach what the macros make beside it.
#![deny(unused_lifetimes)]
#![cfg(all(feature = "inventory", feature = "persistence"))]

use salsa::Database;

#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX, persist)]
struct Call {
    id: u32,
}

#[salsa::tracked]
impl Call {
    #[salsa::tracked(returns(ref), persist)]
    fn big(self, db: &dyn Database) -> Vec<u32> {
        vec![*self.id(db)]
    }

    #[salsa::tracked(persist)]
    fn small(self, db: &dyn Database) -> u32 {
        *self.id(db)
    }
}

#[test]
fn a_persisted_tracked_method_with_no_lifetime_of_its_own_compiles_under_deny() {
    let db = salsa::DatabaseImpl::default();
    let call = Call::new(&db, 1);
    assert_eq!(call.big(&db).len(), 1);
    assert_eq!(*call.small(&db), 1);
}
