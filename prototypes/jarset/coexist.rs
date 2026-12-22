//! Prototype 4: can `StoresJar<J>` have, at once, (a) a transitional impl for `dyn Database` (dynamic lookup behind the token),
//! (b) an impl for a database that names its jars, (c) the inventory blanket? Coherence is the question.
use std::marker::PhantomData;

pub trait Jar: 'static { const NAME: &'static str; }
pub struct Registered<J: Jar>(pub u32, PhantomData<fn() -> J>);

pub trait Database { fn lookup(&self, name: &'static str) -> u32; }

/// The proof that this database stores jar `J`: for a concrete database it cannot fail; for `dyn Database` it is the lookup that can.
pub trait StoresJar<J: Jar> { fn registered(&self) -> Registered<J>; }

// (a) transitional: the erased database.
impl<J: Jar> StoresJar<J> for dyn Database { fn registered(&self) -> Registered<J> { Registered(self.lookup(J::NAME), PhantomData) } }

// (c) inventory: a marker, and a blanket over it.
pub trait Inventory: Database + Sized {}
impl<Db: Inventory, J: Jar> StoresJar<J> for Db { fn registered(&self) -> Registered<J> { Registered(self.lookup(J::NAME), PhantomData) } }

pub struct A; impl Jar for A { const NAME: &'static str = "A"; }
pub struct B; impl Jar for B { const NAME: &'static str = "B"; }

// (b) a database that names its jars (the macro writes these impls).
pub struct Named;
impl Database for Named { fn lookup(&self, n: &'static str) -> u32 { n.len() as u32 } }
impl StoresJar<A> for Named { fn registered(&self) -> Registered<A> { Registered(0, PhantomData) } }

pub struct Inv;
impl Database for Inv { fn lookup(&self, n: &'static str) -> u32 { n.len() as u32 + 10 } }
impl Inventory for Inv {}

fn needs_a<Db: ?Sized + StoresJar<A>>(db: &Db) -> u32 { db.registered().0 }

fn main() {
    let d: &dyn Database = &Inv;
    println!("dyn {} named {} inv {}", needs_a(d), needs_a(&Named), needs_a(&Inv));
    // `Named` has no `StoresJar<B>`:
    #[cfg(missing)] { fn needs_b<Db: ?Sized + StoresJar<B>>(db: &Db) -> u32 { db.registered().0 } println!("{}", needs_b(&Named)); }
}
