//! Prototype: the database type names its jars, and what needs a jar says so in a bound. No `dyn`, no lookup that can fail.
//!
//! | guarantee                                   | type                    | issued by                                  |
//! |---------------------------------------------|-------------------------|--------------------------------------------|
//! | this database has jar `J`                   | `Db::Jars: Has<J, I>`   | the database's own `jars!` list (or blanket) |
//! | this jar's ingredient index is known        | `Registered<J>` (ZST)   | `Storage::<Db>::new`, from the same list    |
//! | a query can be called on this database      | `Db: View`              | the user's `impl View for Db` (a bound)    |
//!
//! Build: `rustc --edition 2024 jarset.rs && ./jarset`; add `--cfg missing` to see the compile error for a database without a jar.

use std::marker::PhantomData;

// ---- the type-level list of jars -------------------------------------------------------------------------------------------
pub struct Nil;
pub struct Cons<J, T>(PhantomData<(J, T)>);

pub struct Here;
pub struct There<I>(PhantomData<I>);

/// `Self` (a list) has jar `J`; `I` says where, so that the impls do not overlap and inference finds the one.
pub trait Has<J, I> {}
impl<J, T> Has<J, Here> for Cons<J, T> {}
impl<J, H, T, I> Has<J, There<I>> for Cons<H, T> where T: Has<J, I> {}

/// What the list does when the storage is made: each jar says what ingredients it adds, once.
pub trait JarList {
    fn register(reg: &mut Registrar);
}
impl JarList for Nil {
    fn register(_: &mut Registrar) {}
}
impl<J: Jar, T: JarList> JarList for Cons<J, T> {
    fn register(reg: &mut Registrar) {
        reg.insert::<J>();
        T::register(reg);
    }
}

pub trait Jar: 'static {
    const NAME: &'static str;
    /// What it needs, which the registrar adds first (the registrar of the tree).
    type Needs: JarList;
}

// ---- the registrar, and the proof it hands out -----------------------------------------------------------------------------
#[derive(Default)]
pub struct Registrar {
    order: Vec<(std::any::TypeId, &'static str)>,
}
impl Registrar {
    fn insert<J: Jar>(&mut self) {
        let id = std::any::TypeId::of::<J>();
        if self.order.iter().any(|(t, _)| *t == id) {
            return;
        }
        J::Needs::register(self);
        self.order.push((id, J::NAME));
    }
}

/// The index of jar `J` in the storage: made only by `Storage::new` for a database that has `J`. A ZST here; the real one is a number.
pub struct Registered<J>(PhantomData<J>);

// ---- a database, a storage -------------------------------------------------------------------------------------------------
pub trait Database: Sized {
    type Jars: JarList;
    fn storage(&self) -> &Storage<Self>;
}
pub struct Storage<Db: Database> {
    names: Vec<&'static str>,
    db: PhantomData<Db>,
}
impl<Db: Database> Storage<Db> {
    /// Cannot fail: what the database has is the list, and the list is what is registered.
    pub fn new() -> Self {
        let mut reg = Registrar::default();
        Db::Jars::register(&mut reg);
        Storage { names: reg.order.iter().map(|(_, n)| *n).collect(), db: PhantomData }
    }
    /// The proof for `J`, which exists only if the list has it: no lookup, no `None`.
    pub fn registered<J: Jar, I>(&self) -> Registered<J>
    where
        Db::Jars: Has<J, I>,
    {
        Registered(PhantomData)
    }
}

// ---- a salsa struct, a tracked function, a view ------------------------------------------------------------------------------
pub struct NumberJar;
impl Jar for NumberJar {
    const NAME: &'static str = "Number";
    type Needs = Nil;
}
pub struct DoubleJar;
impl Jar for DoubleJar {
    const NAME: &'static str = "double";
    type Needs = Cons<NumberJar, Nil>;
}

pub struct Number(u32);
impl Number {
    /// The constructor says it needs the jar, in a bound: a database without it does not compile.
    pub fn new<Db: Database, I>(db: &Db, v: u32) -> Number
    where
        Db::Jars: Has<NumberJar, I>,
    {
        let _proof: Registered<NumberJar> = db.storage().registered::<NumberJar, I>();
        Number(v)
    }
}

/// A view: a bound that functions are generic over (no `dyn`).
pub trait AppDb: Database {}

/// `#[salsa::tracked] fn double(db: &dyn AppDb, n: Number)` becomes, with the bounds of its own jar and of what it needs.
pub fn double<Db: AppDb, I1, I2>(db: &Db, n: &Number) -> u32
where
    Db::Jars: Has<DoubleJar, I1> + Has<NumberJar, I2>,
{
    let _p = db.storage().registered::<DoubleJar, I1>();
    n.0 * 2 + Number::new::<Db, I2>(db, 0).0
}

// ---- databases ---------------------------------------------------------------------------------------------------------------
pub struct Good {
    storage: Storage<Good>,
}
impl Database for Good {
    type Jars = Cons<DoubleJar, Cons<NumberJar, Nil>>;
    fn storage(&self) -> &Storage<Self> {
        &self.storage
    }
}
impl AppDb for Good {}

/// Inventory: every linked jar is there, so the blanket says so for each, with its own index type so it overlaps with nothing.
pub struct AllLinked;
pub struct Anywhere;
impl<J> Has<J, Anywhere> for AllLinked {}
impl JarList for AllLinked {
    fn register(reg: &mut Registrar) {
        // inventory: every collected jar, in the collected order
        reg.insert::<NumberJar>();
        reg.insert::<DoubleJar>();
    }
}
pub struct Inv {
    storage: Storage<Inv>,
}
impl Database for Inv {
    type Jars = AllLinked;
    fn storage(&self) -> &Storage<Self> {
        &self.storage
    }
}
impl AppDb for Inv {}

/// A caller of `double`: what it needs is its own jar and everything `double` needs, written out.
pub fn quad<Db: AppDb, I0, I1, I2>(db: &Db, n: &Number) -> u32
where
    Db::Jars: Has<QuadJar, I0> + Has<DoubleJar, I1> + Has<NumberJar, I2>,
{
    double::<Db, I1, I2>(db, n) * 2
}
pub struct QuadJar;
impl Jar for QuadJar {
    const NAME: &'static str = "quad";
    type Needs = Cons<DoubleJar, Nil>;
}

#[cfg(missing)]
pub struct Bad {
    storage: Storage<Bad>,
}
#[cfg(missing)]
impl Database for Bad {
    type Jars = Cons<DoubleJar, Nil>; // forgot NumberJar, which `double` needs
    fn storage(&self) -> &Storage<Self> {
        &self.storage
    }
}
#[cfg(missing)]
impl AppDb for Bad {}

fn main() {
    let db = Good { storage: Storage::new() };
    println!("registered in order: {:?}", db.storage.names);
    println!("double(21) = {}", double(&db, &Number::new(&db, 21)));
    let inv = Inv { storage: Storage::new() };
    println!("inventory db: {:?}", inv.storage.names);
    println!("inventory double(4) = {}", double(&inv, &Number::new(&inv, 4)));
    #[cfg(missing)]
    {
        let bad = Bad { storage: Storage::new() };
        println!("{}", double(&bad, &Number(1)));
    }
}
