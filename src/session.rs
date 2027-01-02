//! A session: a database for the length of one job, with a brand that nothing outside it can have.
//!
//! The database that is held for long, and handed to the threads that serve requests, is not
//! branded: it is `'static` and moves wherever its owner sends it. A job opens a session on it, and
//! for as long as the session is open the handles made in it are of it and no other, which the types
//! say: `'b` is made fresh by [`Outside::session`](crate::Outside::session) and is invariant, so a [`Branded`] of one session is not
//! accepted by another, cannot be kept past the session, and cannot be sent to a thread that
//! outlives it.
//!
//! What a name must be checked for is where it comes from: a salsa struct that was made elsewhere says
//! nothing of the database it is of. [`Session::adopt`] is that one check, and what it finds out is
//! kept in the [`Branded`] it returns, so that a query run with it is not asked again.

use crate::zalsa_local::Local;
use std::marker::PhantomData;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::Cancelled;
use crate::function::{IngredientImpl, Inputs};
use crate::id::AsId;
use crate::ingredient::Jar;
use crate::ingredient_cache::Bound;
use crate::input;
use crate::salsa_struct::{Detachable, ResolveIn, SalsaStructInDb, SlotStruct};
use crate::storage_layout::Headed;
use crate::table::column::SlotGuard;
use crate::zalsa::{IngredientIndex, StoresJar, Zalsa};
use crate::{Database, Id};

/// Invariant in `'b`: it can be neither shortened nor lengthened, so it is exactly one session's.
#[derive(Clone, Copy)]
struct Brand<'b>(PhantomData<fn(&'b ()) -> &'b ()>);

/// The proof that the storage of the session `'b` has the jar `J`, and its first ingredient as the type it is: made only by
/// [`Session::registered`], and the brand is the session's, so it is not taken for another storage's (a lifetime would not tell them
/// apart). Holding one, nothing looks the jar or its ingredient up again: that lookup is where "the jar was not registered" is a
/// failure, and it is made once, by whoever makes the proof.
#[doc(hidden)]
pub struct Registered<'s, 'b, J: Jar<Db>, Db: Database>
where
    J::Ingredients: Headed<Db>,
{
    first: &'s <J::Ingredients as Headed<Db>>::Head,
    index: IngredientIndex,
    _brand: Brand<'b>,
}

impl<J: Jar<Db>, Db: Database> Clone for Registered<'_, '_, J, Db>
where
    J::Ingredients: Headed<Db>,
{
    fn clone(&self) -> Self {
        *self
    }
}

impl<J: Jar<Db>, Db: Database> Copy for Registered<'_, '_, J, Db> where J::Ingredients: Headed<Db> {}

impl<'s, J: Jar<Db>, Db: Database> Registered<'s, '_, J, Db>
where
    J::Ingredients: Headed<Db>,
{
    /// The index of the jar's first ingredient.
    #[inline(always)]
    pub fn index(self) -> IngredientIndex {
        self.index
    }

    /// The jar's first ingredient.
    #[inline(always)]
    pub fn first(self) -> &'s <J::Ingredients as Headed<Db>>::Head {
        self.first
    }
}

/// The database of a job.
///
/// `'s` is the borrow of the storage, as `'db` is; `'b` is the identity of this session.
pub struct Session<'s, 'b, 'q, Db: Database, P: Role = Member> {
    db: &'s Db,
    zalsa: &'s Zalsa<Db>,
    zalsa_local: Hold<'q, Db, P>,
    _brand: Brand<'b>,
    /// What is read is read for the run, and the run is within the borrow of the storage: said once, here, so that whatever is given a session
    /// knows it without being told.
    _outlives: PhantomData<&'q &'s ()>,
}

/// A salsa struct that was found to be a live slot of the storage of a session, and the memos of
/// that slot: made by [`Session::adopt`] and nothing else.
/// The shape is a parameter of its own, with the one `S` says as its default, so that the type stays covariant in what `S` borrows: a
/// projection of `S` in a field would not.
pub struct Branded<'s, 'b, S: SalsaStructInDb, Sh = <S as SalsaStructInDb>::Shape> {
    id: Id<Sh>,
    guard: SlotGuard<'s, Sh>,
    _brand: Brand<'b>,
    _of: PhantomData<fn() -> S>,
}

impl<S: SalsaStructInDb, Sh> Clone for Branded<'_, '_, S, Sh> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: SalsaStructInDb, Sh> Copy for Branded<'_, '_, S, Sh> {}

impl<'s, S: SalsaStructInDb, Sh> Branded<'s, '_, S, Sh> {
    /// The guard of the slot of the struct: the proof that it is live in the storage it was found in.
    #[inline(always)]
    pub(crate) fn guard(self) -> SlotGuard<'s, Sh> {
        self.guard
    }
}

impl<S: SalsaStructInDb, Sh> Branded<'_, '_, S, Sh> {
    /// The id this key names: data only, which gives no access to what it names. For the code that the macros write.
    #[doc(hidden)]
    #[inline(always)]
    pub fn id(self) -> Id {
        self.id.erase()
    }

    /// The id, of the shape of the slot that the table found it to name: for the code that the macros write, which makes the
    /// struct of it.
    #[doc(hidden)]
    #[inline(always)]
    pub fn tag(self) -> Id<Sh> {
        self.id
    }
}

impl<S: Detachable> Branded<'_, '_, S> {
    /// The part of this key that a query with several arguments keeps in its own key: `'static`, and of no database in its type, since the
    /// interner it is kept in is the storage's own and it is opened again only by the query that runs with it ([`Query::reopen`]).
    ///
    /// For the code that the macros write.
    #[doc(hidden)]
    #[inline(always)]
    pub fn keyed(self) -> Keyed<S::Static> {
        Keyed {
            id: self.id,
            _of: PhantomData,
        }
    }
}

/// A salsa struct named with no session and no borrow: `'static`, `Copy` and `Send`, so it can be kept
/// in a memo, sent to a thread, or kept until a later revision. It says which database it is of (its type, `Db`), and where, and
/// nothing else; what is found at that slot is for the session that [`Session::attach`]es it.
///
/// It is made by [`Session::detach`] and [`Movement::detach`] from a key that was found to be live, and
/// by nothing else, so its id was a real slot of the storage of `Db`, of which there is one alive at a time (the lease taken where a
/// storage is made): the storage it names is a fact of its type, and nothing is compared where it is read. A session of another
/// database does not take it because it does not type-check; one that finds the slot gone does not take it either.
///
/// The fourth says which variant a key of a supertype is, as far as the link knows: [`Unknown`], or [`Is<V>`] from [`Self::widen`].
/// It is no data. Widening a variant's key puts it there, narrowing takes it out, and attaching a key that has it opens the variant's slot
/// and does not search the variants for it.
///
/// The third parameter says who made the struct, as far as the link knows: `Anyone` (nobody in particular, which is what a link is unless it
/// says more) or `By<F>`, a link that the tracked function `F` made and gave in its own result (see [`Maker`]). It is a fact of the type and
/// no data: what a link of either is opened by is not the same (`Query::open`), and what the attach of one does is.
pub struct Detached<D: SalsaStructInDb, Db, B = Anyone, C = Unknown> {
    id: Id<D::Shape>,
    _of: Names<D, Db, B, C>,
}

/// What a [`Detached`] of a supertype knows of which variant it is: nothing, because it was read from somewhere that does not say. No
/// data, only a type, so it is exchanged as the key moves and costs no byte of it.
pub struct Unknown;

/// A [`Detached`] of a supertype that is known to be a `V`: only [`Detached::widen`] says it.
pub struct Is<V>(PhantomData<fn() -> V>);

impl<V> Clone for Is<V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<V> Copy for Is<V> {}

/// What a link names, as types only: the struct, the storage, and who made it.
type Names<D, Db, B, C> = PhantomData<fn() -> (D, Db, B, C)>;

/// Who made the struct that a [`Detached`] names, as its type says: [`Anyone`] or [`By`].
pub trait Maker: maker_sealed::Sealed {}

mod maker_sealed {
    pub trait Sealed {}
}

/// A link that says nothing of who made the struct it names.
#[derive(Debug, Clone, Copy)]
pub enum Anyone {}

/// A link to a struct that the tracked function `F` made, and gave in its own result: it is live when a read of `F` gave it.
pub struct By<F>(PhantomData<fn() -> F>, std::convert::Infallible);

impl Maker for Anyone {}
impl maker_sealed::Sealed for Anyone {}
impl<F> Maker for By<F> {}
impl<F> maker_sealed::Sealed for By<F> {}

impl<D: SalsaStructInDb, Db, B, C> Clone for Detached<D, Db, B, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D: SalsaStructInDb, Db, B, C> Copy for Detached<D, Db, B, C> {}

/// A kept handle is a part of a value that is saved with the rows of its database: written as its id, and read with the evidence of the reader.
#[cfg(feature = "persistence")]
impl<D: crate::Persist + SalsaStructInDb, Db, B, C> crate::Persist for Detached<D, Db, B, C> {
    fn held<H: crate::Holds>(&self, holds: &mut H) {
        holds.handle(self.id.erase());
    }

    fn save<S: serde::Serializer>(
        &self,
        _: &crate::rows::RowWriter<'_>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.id.erase(), serializer)
    }

    fn load<'de, De: serde::Deserializer<'de>>(
        rows: &crate::rows::RowReader<'_>,
        deserializer: De,
    ) -> Result<Self, De::Error> {
        let id = <Id as serde::Deserialize>::deserialize(deserializer)?;
        Ok(Self {
            id: Id::of_restored(id, rows.evidence()),
            _of: PhantomData,
        })
    }
}

impl<D: SalsaStructInDb, Db, B, C> PartialEq for Detached<D, Db, B, C> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<D: SalsaStructInDb, Db, B, C> Eq for Detached<D, Db, B, C> {}

impl<D: SalsaStructInDb, Db, B, C> std::hash::Hash for Detached<D, Db, B, C> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl<D: SalsaStructInDb, Db, B, C> std::fmt::Debug for Detached<D, Db, B, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Detached").field(&self.id).finish()
    }
}

impl<D: SalsaStructInDb, Db> Detached<D, Db> {
    /// The link of an id that a [`Pinned`](crate::Pinned) holds, which is a real slot of the storage `Db` names.
    #[inline(always)]
    pub(crate) fn of_id(id: Id<D::Shape>) -> Self {
        Self {
            id,
            _of: PhantomData,
        }
    }
}

impl<D: SalsaStructInDb, Db, B, C> Detached<D, Db, B, C> {
    /// The id, for a key that is kept as a number.
    pub fn id(self) -> Id {
        self.id.erase()
    }

    #[inline]
    pub(crate) fn tag(self) -> Id<D::Shape> {
        self.id
    }
}

impl<V: SalsaStructInDb, Db, B> Detached<V, Db, B> {
    /// This key as a key of the supertype `S` that it is a variant of. What was known stays known, in the type: it is a `V`.
    #[inline]
    pub fn widen<S>(self) -> Detached<S, Db, B, Is<V>>
    where
        S: SalsaStructInDb<Shape = crate::table::column::Many>,
        V: crate::salsa_struct::VariantOf<S>,
    {
        Detached {
            id: self
                .id
                .enclosed(<V as crate::salsa_struct::VariantOf<S>>::FIRST),
            _of: PhantomData,
        }
    }
}

impl<S: SalsaStructInDb, Db, B, V: SalsaStructInDb + crate::salsa_struct::VariantOf<S>>
    Detached<S, Db, B, Is<V>>
where
    S: SalsaStructInDb<Shape = crate::table::column::Many>,
{
    /// The key as the variant's own, which the type says it is: nothing is looked at.
    #[inline]
    pub fn narrow(self) -> Detached<V, Db, B> {
        Detached {
            id: self
                .id
                .opened::<V::Shape>(<V as crate::salsa_struct::VariantOf<S>>::FIRST),
            _of: PhantomData,
        }
    }

    /// The key with what is known of its variant set aside, for where the case does not matter: a list of keys of several.
    #[inline]
    pub fn any(self) -> Detached<S, Db, B> {
        Detached {
            id: self.id,
            _of: PhantomData,
        }
    }
}

/// The key of a struct as the interner of a query with several arguments keeps it: the id, of the struct whose type is `D`, and nothing
/// else. The interner is the storage's own, so its keys are of the storage that holds it and say nothing of which that is.
pub struct Keyed<D: SalsaStructInDb> {
    id: Id<D::Shape>,
    _of: PhantomData<fn() -> D>,
}

impl<D: SalsaStructInDb> Clone for Keyed<D> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D: SalsaStructInDb> Copy for Keyed<D> {}

impl<D: SalsaStructInDb> PartialEq for Keyed<D> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<D: SalsaStructInDb> Eq for Keyed<D> {}

impl<D: SalsaStructInDb> std::hash::Hash for Keyed<D> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl<D: SalsaStructInDb> std::fmt::Debug for Keyed<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Keyed").field(&self.id).finish()
    }
}

/// A key is a part of a value that is saved with the rows of its database, as a kept handle is.
#[cfg(feature = "persistence")]
impl<D: crate::Persist + SalsaStructInDb> crate::Persist for Keyed<D> {
    fn held<H: crate::Holds>(&self, holds: &mut H) {
        holds.handle(self.id.erase());
    }

    fn save<S: serde::Serializer>(
        &self,
        _: &crate::rows::RowWriter<'_>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.id.erase(), serializer)
    }

    fn load<'de, De: serde::Deserializer<'de>>(
        rows: &crate::rows::RowReader<'_>,
        deserializer: De,
    ) -> Result<Self, De::Error> {
        let id = <Id as serde::Deserialize>::deserialize(deserializer)?;
        Ok(Self {
            id: Id::of_restored(id, rows.evidence()),
            _of: PhantomData,
        })
    }
}

/// A session that the engine gives to a callback of the host, for the length of the call: where the callback is called is where the
/// engine is, which may be in the frame of a query, so the callback is not left to open a session of its own (it has no token to).
/// What it reads through this is read without being depended on, as in any session.
#[cfg(feature = "persistence")]
pub(crate) fn describing_session<'s, 'q, Db: Database, R>(
    db: &'s Db,
    zalsa_local: crate::zalsa_local::Survey<'q, 'q, Db>,
    callback: impl for<'b> FnOnce(&mut Session<'s, 'b, 'q, Db, Reading>) -> R,
) -> R
where
    's: 'q,
{
    let zalsa = crate::zalsa::ZalsaDatabase::zalsa(db);
    callback(&mut Session {
        db,
        zalsa,
        zalsa_local,
        _brand: Brand(PhantomData),
        _outlives: PhantomData,
    })
}

/// A session that the engine gives to a callback of the host, for the length of the call: where the callback is called is where the
/// engine is, which may be in the frame of a query, so the callback is not left to open a session of its own (it has no token to).
/// What it reads through this is read without being depended on, as in any session.
#[cfg(feature = "persistence")]
pub(crate) fn engine_session<'s, 'q, Db: Database, R>(
    db: &'s Db,
    zalsa_local: Local<
        'q,
        'q,
        Db,
        crate::round::Beneath<'q, Db>,
        crate::zalsa_local::Runs,
        &'q mut crate::active_query::Frame<Db>,
    >,
    callback: impl for<'b> FnOnce(&mut Session<'s, 'b, 'q, Db>) -> R,
) -> R
where
    's: 'q,
{
    let zalsa = crate::zalsa::ZalsaDatabase::zalsa(db);
    callback(&mut Session {
        db,
        zalsa,
        zalsa_local,
        _brand: Brand(PhantomData),
        _outlives: PhantomData,
    })
}

/// What [`Outside::session`](crate::Outside::session) does, whatever it is asked to show first.
pub(crate) fn open_session<'s, R, Db: Database, H: crate::task::Holds>(
    mut lent: crate::outside::Lent<'s, Db, H>,
    job: impl for<'b, 'q> FnOnce(&mut Session<'s, 'b, 'q, Db, Outer>) -> R,
) -> Result<R, Cancelled> {
    let db = lent.db();
    let mark = lent.mark();
    let ran = Cancelled::catch(AssertUnwindSafe(|| {
        job(&mut Session {
            db,
            zalsa: db.zalsa(),
            zalsa_local: lent.local(),
            _brand: Brand(PhantomData),
            _outlives: PhantomData,
        })
    }));
    match (ran, lent.raised_since(mark)) {
        (Ok(result), None) => Ok(result),
        (Ok(_), Some(swallowed)) => Err(swallowed),
        (Err(cancelled), _) => Err(cancelled),
    }
}

/// A session inside a running query: it is the proof that one is running, which making a tracked struct
/// needs, and has the identity of its own, so what is made in it is a key that cannot leave it.
///
/// It is given to the body of a tracked function. Everything a [`Session`] does it does, and it is the one that makes
/// tracked structs, which are made by the query that is running and no other.
///
/// The fourth parameter says which tracked function is running, when the function says: `By<F>` for the function `F`, or `Anyone` for a
/// query that is not said to be one in particular, which is what every `Query` is unless it is written otherwise. A `Query<_, _, _, By<F>>`
/// is the proof that the running query is `F`, which is what lets it give out links that say so (`Query::detach_made`).
///
/// The fifth says what the running query is to the round it runs under: [`Owns`] for a query that recovers from cycles, which runs under a
/// round of its own, and [`Member`] for every other, which never does. It is the kind's, and the kind says it: a function that recovers is
/// written with `Owns` and one that does not with `Member` (which is what is meant when it is not written), and no other is given to it.
pub struct Query<'s, 'b, 'q, Db: Database, M = Anyone, P: Running = Member> {
    session: Session<'s, 'b, 'q, Db, P>,
    /// The query that is running: found once, at the door, so nothing that the token is the proof of looks for it again.
    running: crate::DatabaseKeyIndex,
    _by: PhantomData<fn() -> (M, P)>,
}

/// What a session of the role `P` lends of the thread's state, for as long as it is borrowed: the right to run, with the frame lent with it.
pub type Lent<'a, 'q, Db, P> = Local<
    'a,
    'q,
    Db,
    <P as Role>::Standing<'q, Db>,
    <P as Role>::Walk,
    <<P as Role>::Frame<'q, Db> as crate::zalsa_local::Top<Db>>::Lent<'a>,
>;

/// What a session of the role `P` holds of the thread's state: the standing and the walk of the role, and the frame that the role has, which is
/// the running query's for a role of a query and none for a role that is not in one.
pub(crate) type Hold<'q, Db, P> =
    Local<'q, 'q, Db, <P as Role>::Standing<'q, Db>, <P as Role>::Walk, <P as Role>::Frame<'q, Db>>;

/// What a running query is to the round it runs under, as its type says, and not as it is found out: the one that a kind has by whether
/// it recovers from cycles. Sealed: [`Owns`] and [`Member`] are the two.
pub trait Role: role_sealed::Sealed {
    /// What a query of this role stands as to the round it runs under: the value that the engine carries, of which the role is the name that
    /// a signature can write.
    type Standing<'r, Db: Database>: crate::round::Standing<'r, Db>;

    /// What a verification that a session of this role makes does with what it cannot tell without running a query: the roles that [`Asks`]
    /// run it ([`Runs`](crate::zalsa_local::Runs)), and [`Reading`] takes it as changed ([`Reads`](crate::zalsa_local::Reads)), so what a
    /// session of it can reach is what its type says, and not what a check on the way says.
    type Walk: crate::zalsa_local::Walks;

    /// What a session of this role holds of the frame on top: the frame of the running query for the roles of a query ([`Running`]), and
    /// nothing for a role that is not in one, so that what needs a running query is asked of the roles that have one, and what is read
    /// where none runs is not recorded by the type and not by a look.
    type Frame<'q, Db: Database>: crate::zalsa_local::Top<Db>;

    /// The right to run of a query of this role, with the round that it stands under lent for less: what code that does not know the role
    /// is given to run the body of a kind on, which wants the one lifetime for all of what it holds. The role is concrete where the
    /// coercion is, so it is no more than the reference being shortened.
    fn shorten_local<'s, 'a, 'b: 'a, Db: Database>(
        local: Local<'s, 'b, Db, Self::Standing<'b, Db>, Self::Walk, Self::Frame<'s, Db>>,
    ) -> Local<'s, 'a, Db, Self::Standing<'a, Db>, Self::Walk, Self::Frame<'s, Db>>;
}

/// The role of a query that recovers from cycles: it runs under the round that is its own, and is the head of the cycle that it makes.
#[derive(Debug, Clone, Copy)]
pub enum Owns {}

/// The role of a query that does not recover from cycles: it runs under the round of the head that drives it, if it is in a cycle, and
/// is never the head of one.
#[derive(Debug, Clone, Copy)]
pub enum Member {}

/// The role of a session that is opened from outside every query ([`Outside::session`](crate::Outside::session)): it asks for queries and is
/// in none, so it holds no frame, and what it reads is not recorded.
#[derive(Debug, Clone, Copy)]
pub enum Outer {}

/// The role of a session that only reads: a callback of the host that says what a key holds (see `PersistenceExt::describe_keys`) is given one,
/// and the queries are not run by a session of it, which its type says: a query is asked for in a session of a role that [`Asks`], and
/// asking for one while a result is being compared can ask for the very query that is being computed.
#[derive(Debug, Clone, Copy)]
pub enum Reading {}

/// The roles that ask for queries: a session of one of them can ask for a query, and a query can ask for another. [`Reading`] is not one.
pub trait Asks: Role<Walk = crate::zalsa_local::Runs> + asks_sealed::Sealed {}

impl Asks for Owns {}
impl Asks for Member {}
impl Asks for Outer {}

/// The roles of a query that runs: what [`Query`] is of, the proof that a frame is held. [`Outer`] and [`Reading`] are in no query, and are
/// not one, which is what keeps what is made by the running query out of a session that is not.
pub trait Running: Asks + running_sealed::Sealed {
    /// The frame of the running query as what a session of this role holds of it: the exchange that gives the guard's right to run,
    /// which holds the frame it is the guard of, the type that the role names for it.
    #[doc(hidden)]
    fn hold<'s, 'r, Db: Database, S, W: crate::zalsa_local::Walks>(
        local: Local<'s, 'r, Db, S, W, &'s mut crate::active_query::Frame<Db>>,
    ) -> Local<'s, 'r, Db, S, W, <Self as Role>::Frame<'s, Db>>;

    /// The right to run of a session of this role, lent, as what holds the frame that it is the guard of: what the roles that run a
    /// query give to what needs the frame of the running query (making a tracked struct), which the roles that are in none cannot.
    #[doc(hidden)]
    fn lent<'a, 's: 'a, 'r, Db: Database, S, W: crate::zalsa_local::Walks>(
        local: Local<
            'a,
            'r,
            Db,
            S,
            W,
            <<Self as Role>::Frame<'s, Db> as crate::zalsa_local::Top<Db>>::Lent<'a>,
        >,
    ) -> Local<'a, 'r, Db, S, W, &'a mut crate::active_query::Frame<Db>>;

    /// The frame that a session of this role holds: there is one, since the role is of a query that runs.
    #[doc(hidden)]
    fn frame<'a, 'q, Db: Database>(
        held: &'a mut <Self as Role>::Frame<'q, Db>,
    ) -> &'a mut crate::active_query::Frame<Db>;
}

impl Running for Owns {
    #[inline(always)]
    fn lent<'a, 's: 'a, 'r, Db: Database, S, W: crate::zalsa_local::Walks>(
        local: Local<'a, 'r, Db, S, W, &'a mut crate::active_query::Frame<Db>>,
    ) -> Local<'a, 'r, Db, S, W, &'a mut crate::active_query::Frame<Db>> {
        local
    }

    #[inline(always)]
    fn hold<'s, 'r, Db: Database, S, W: crate::zalsa_local::Walks>(
        local: Local<'s, 'r, Db, S, W, &'s mut crate::active_query::Frame<Db>>,
    ) -> Local<'s, 'r, Db, S, W, &'s mut crate::active_query::Frame<Db>> {
        local
    }

    #[inline(always)]
    fn frame<'a, Db: Database>(
        held: &'a mut &mut crate::active_query::Frame<Db>,
    ) -> &'a mut crate::active_query::Frame<Db> {
        held
    }
}

impl Running for Member {
    #[inline(always)]
    fn lent<'a, 's: 'a, 'r, Db: Database, S, W: crate::zalsa_local::Walks>(
        local: Local<'a, 'r, Db, S, W, &'a mut crate::active_query::Frame<Db>>,
    ) -> Local<'a, 'r, Db, S, W, &'a mut crate::active_query::Frame<Db>> {
        local
    }

    #[inline(always)]
    fn hold<'s, 'r, Db: Database, S, W: crate::zalsa_local::Walks>(
        local: Local<'s, 'r, Db, S, W, &'s mut crate::active_query::Frame<Db>>,
    ) -> Local<'s, 'r, Db, S, W, &'s mut crate::active_query::Frame<Db>> {
        local
    }

    #[inline(always)]
    fn frame<'a, Db: Database>(
        held: &'a mut &mut crate::active_query::Frame<Db>,
    ) -> &'a mut crate::active_query::Frame<Db> {
        held
    }
}

mod running_sealed {
    pub trait Sealed {}
    impl Sealed for super::Owns {}
    impl Sealed for super::Member {}
}

mod asks_sealed {
    pub trait Sealed {}
    impl Sealed for super::Owns {}
    impl Sealed for super::Member {}
    impl Sealed for super::Outer {}
}

impl Role for Reading {
    type Standing<'r, Db: Database> = crate::round::Beneath<'r, Db>;
    type Walk = crate::zalsa_local::Reads;
    type Frame<'q, Db: Database> = ();

    #[inline(always)]
    fn shorten_local<'s, 'a, 'b: 'a, Db: Database>(
        local: Local<'s, 'b, Db, crate::round::Beneath<'b, Db>, crate::zalsa_local::Reads, ()>,
    ) -> Local<'s, 'a, Db, crate::round::Beneath<'a, Db>, crate::zalsa_local::Reads, ()> {
        local
    }
}

impl Role for Owns {
    type Standing<'r, Db: Database> = crate::round::Heading<'r, Db>;
    type Walk = crate::zalsa_local::Runs;
    type Frame<'q, Db: Database> = &'q mut crate::active_query::Frame<Db>;

    #[inline(always)]
    fn shorten_local<'s, 'a, 'b: 'a, Db: Database>(
        local: Local<
            's,
            'b,
            Db,
            crate::round::Heading<'b, Db>,
            crate::zalsa_local::Runs,
            &'s mut crate::active_query::Frame<Db>,
        >,
    ) -> Local<
        's,
        'a,
        Db,
        crate::round::Heading<'a, Db>,
        crate::zalsa_local::Runs,
        &'s mut crate::active_query::Frame<Db>,
    > {
        local
    }
}

impl Role for Member {
    type Standing<'r, Db: Database> = crate::round::Beneath<'r, Db>;
    type Walk = crate::zalsa_local::Runs;
    type Frame<'q, Db: Database> = &'q mut crate::active_query::Frame<Db>;

    #[inline(always)]
    fn shorten_local<'s, 'a, 'b: 'a, Db: Database>(
        local: Local<
            's,
            'b,
            Db,
            crate::round::Beneath<'b, Db>,
            crate::zalsa_local::Runs,
            &'s mut crate::active_query::Frame<Db>,
        >,
    ) -> Local<
        's,
        'a,
        Db,
        crate::round::Beneath<'a, Db>,
        crate::zalsa_local::Runs,
        &'s mut crate::active_query::Frame<Db>,
    > {
        local
    }
}

impl Role for Outer {
    type Standing<'r, Db: Database> = crate::round::Beneath<'r, Db>;
    type Walk = crate::zalsa_local::Runs;
    type Frame<'q, Db: Database> = ();

    #[inline(always)]
    fn shorten_local<'s, 'a, 'b: 'a, Db: Database>(
        local: Local<'s, 'b, Db, crate::round::Beneath<'b, Db>, crate::zalsa_local::Runs, ()>,
    ) -> Local<'s, 'a, Db, crate::round::Beneath<'a, Db>, crate::zalsa_local::Runs, ()> {
        local
    }
}

mod role_sealed {
    pub trait Sealed {}
    impl Sealed for super::Owns {}
    impl Sealed for super::Member {}
    impl Sealed for super::Reading {}
    impl Sealed for super::Outer {}
}

/// What a tracked function's body is given its query from: the borrowed parts, and which function is running. The body is given the
/// form of the query that its signature names (the one that says nothing of which function is running, or the one that says it is `F`),
/// found by [`Queries::pick`], which builds that one and no other.
#[doc(hidden)]
pub struct Queries<'s, 'b, 'q, Db: Database, F, P: Running = Member> {
    db: &'s Db,
    zalsa: &'s Zalsa<Db>,
    zalsa_local: Hold<'q, Db, P>,
    running: crate::DatabaseKeyIndex,
    _by: PhantomData<fn() -> (F, P)>,
    _brand: PhantomData<fn() -> Brand<'b>>,
    _outlives: PhantomData<&'q &'s ()>,
}

/// A form of the query of [`Queries`]: for the code that the macros write.
#[doc(hidden)]
pub trait PickQuery<Q> {
    fn pick(self) -> Q;
}

impl<'s, 'b, 'q, Db: Database, F, P: Running> PickQuery<Query<'s, 'b, 'q, Db, Anyone, P>>
    for Queries<'s, 'b, 'q, Db, F, P>
{
    #[inline(always)]
    fn pick(self) -> Query<'s, 'b, 'q, Db, Anyone, P> {
        self.query()
    }
}

impl<'s, 'b, 'q, Db: Database, F, P: Running> PickQuery<Query<'s, 'b, 'q, Db, By<F>, P>>
    for Queries<'s, 'b, 'q, Db, F, P>
{
    #[inline(always)]
    fn pick(self) -> Query<'s, 'b, 'q, Db, By<F>, P> {
        self.query()
    }
}

impl<'s, 'b, 'q, Db: Database, F, P: Running> Queries<'s, 'b, 'q, Db, F, P> {
    /// The query in the form that `Q` is, which the signature of the body says.
    #[inline(always)]
    pub fn pick<Q>(self) -> Q
    where
        Self: PickQuery<Q>,
    {
        PickQuery::pick(self)
    }

    /// [`Query::reopen`], for the arguments of a query that has several, which are read before the body is given its query.
    #[doc(hidden)]
    #[inline]
    pub fn reopen<S>(&self, key: Keyed<S::Static>) -> Branded<'s, 'b, S>
    where
        S: Detachable + crate::salsa_struct::InDb<Db>,
    {
        reopen_in(self.zalsa, key)
    }

    #[inline(always)]
    fn query<M>(self) -> Query<'s, 'b, 'q, Db, M, P> {
        Query {
            session: Session {
                db: self.db,
                zalsa: self.zalsa,
                zalsa_local: self.zalsa_local,
                _brand: Brand(PhantomData),
                _outlives: PhantomData,
            },
            running: self.running,
            _by: PhantomData,
        }
    }

    #[inline(always)]
    fn new(
        db: &'s Db,
        zalsa: &'s Zalsa<Db>,
        zalsa_local: Hold<'q, Db, P>,
        running: crate::DatabaseKeyIndex,
    ) -> Self {
        Self {
            db,
            zalsa,
            zalsa_local,
            running,
            _by: PhantomData,
            _brand: PhantomData,
            _outlives: PhantomData,
        }
    }
}

impl<'s, 'b, 'q, Db: Database, M, P: Running> std::ops::Deref for Query<'s, 'b, 'q, Db, M, P> {
    type Target = Session<'s, 'b, 'q, Db, P>;

    #[inline(always)]
    fn deref(&self) -> &Session<'s, 'b, 'q, Db, P> {
        &self.session
    }
}

impl<Db: Database, M, P: Running> std::ops::DerefMut for Query<'_, '_, '_, Db, M, P> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}

impl<'s, 'b, 'q, Db: Database, M, P: Running> Query<'s, 'b, 'q, Db, M, P> {
    /// The right to run of the query, as what holds its frame: the proof that a query runs, which what is made in the running query
    /// (a tracked struct) needs, and which only a role of a query ([`Running`]) can give.
    #[doc(hidden)]
    #[inline(always)]
    pub fn running_state(
        &mut self,
    ) -> Local<
        '_,
        'q,
        Db,
        crate::round::Beneath<'q, Db>,
        crate::zalsa_local::Runs,
        &'_ mut crate::active_query::Frame<Db>,
    > {
        P::lent(self.session.zalsa_local.reborrow_beneath())
    }

    /// [`Session::intern_slotted`], as the running query's: what is interned is given back as the proof that the query interned it
    /// (`Made`), which interning in a session is not.
    #[inline]
    pub fn intern_made<C, Key>(
        &mut self,
        ingredient: fn(&'s Zalsa<Db>) -> &'s crate::interned::IngredientImpl<C>,
        key: Key,
    ) -> Made<'s, 'b, C::Struct<'s>>
    where
        C: crate::interned::Configuration + crate::interned::ReleasesPins<Db, C>,
        C::Struct<'s>: SlotStruct
            + ResolveIn<Db>
            + SalsaStructInDb<Shape = crate::table::column::One<crate::interned::Value<C>>>,
        Key: std::hash::Hash + crate::interned::Lookup<C::Fields>,
        C::Fields: crate::interned::HashEqLike<Key>,
    {
        Made(self.session.intern_slotted(ingredient, key))
    }
}

impl<'s, 'b, 'q, Db: Database, F, P: Running> Query<'s, 'b, 'q, Db, By<F>, P> {
    /// A link to a struct that the running query made, which says that `F` made it: the query is the function `F` (its type says so), and
    /// the struct is one it made (`Made`), so the link is to a struct that is there for as long as a read of `F` says its output is.
    /// Opened (`Query::open`) out of a read of `F`, it needs no check; kept anywhere else, it is attached as any link is.
    #[inline]
    pub fn detach_made<S: Detachable + SlotStruct + ResolveIn<Db>>(
        &self,
        made: &Made<'s, 'b, S>,
    ) -> Detached<S::Static, <Db as crate::Identity>::Is, By<F>> {
        Detached {
            id: made.key().id,
            _of: PhantomData,
        }
    }
}

impl<'s, 'b, 'q, Db: Database, M, P: Running> Query<'s, 'b, 'q, Db, M, P> {
    /// The query that is running.
    #[inline(always)]
    pub fn running(&self) -> crate::DatabaseKeyIndex {
        self.running
    }

    /// A struct that this query's storage has just made, as the proof that the running query made it: for the code that a macro writes
    /// where a tracked struct is made. A struct that was made anywhere else is not given to it.
    #[doc(hidden)]
    #[inline]
    pub fn made<S>(&self, made: S) -> Made<'s, 'b, S>
    where
        S: SlotStruct + ResolveIn<Db> + crate::id::Tagged<Kind = <S as SalsaStructInDb>::Shape>,
    {
        Made(self.session.adopt_made_slot(made))
    }

    /// The struct that a handle names, when the handle is in a value that this query read: its slot is not checked to be live.
    ///
    /// A value that a read gave is of a memo that was verified in this revision, and a verified memo names only structs that the
    /// queries it depends on still make: a query that stops making one has changed its output, and what read that output runs again.
    /// So the handle in hand is live, which is the proof the [`Seared`] stands for, and which only a read makes: a handle kept from
    /// before (a [`Detached`] in hand) does not take this door.
    #[inline]
    pub fn open<S: Detachable + crate::salsa_struct::InDb<Db>>(
        &self,
        held: impl Held<'s, 'b, S, <Db as crate::Identity>::Is>,
    ) -> Branded<'s, 'b, S> {
        let id = held.id();
        let guard = S::guard(self.session.zalsa, id);
        Branded {
            id,
            guard,
            _brand: Brand(PhantomData),
            _of: PhantomData,
        }
    }

    /// The door for what was detached, in the running query: as [`Session::attach`], and the query depends on the slot of a kind that can be
    /// reused, so that what it makes of it is verified by retaining the slot again, and made again if the slot was reused.
    #[inline]
    pub fn attach<S: Detachable + crate::salsa_struct::InDb<Db>>(
        &mut self,
        detached: Detached<S::Static, <Db as crate::Identity>::Is, impl Maker>,
    ) -> Result<Branded<'s, 'b, S>, AttachError> {
        let attached = attach_to(self.session.zalsa, detached)?;
        if S::CAN_BE_GONE {
            S::retain_for_query(
                self.session.zalsa,
                &mut self.session.zalsa_local.reborrow_beneath(),
                attached.id,
            );
        }
        Ok(attached)
    }

    /// The struct that a key of the running query names, `Branded` with the query again: for the body of a query that has several
    /// arguments, which are kept in its key as [`Branded::keyed`] made them. For the code that the macros write: the key is the one
    /// of the query that is running, which is in the interner of this storage.
    ///
    /// Only a kind that is not a tracked struct is given back so (`SalsaStructInDb::REOPENABLE`, which a tracked struct as an argument
    /// fails to compile on): a tracked struct can be gone by the time a key that names it is run again, which a query written for
    /// the proof does not take as an argument. An interned value that is reclaimed is taken, and what a key of it is not checked for
    /// here is that the value is the generation the key names: the read of its slot asserts that it is validated in this revision.
    #[doc(hidden)]
    #[inline]
    pub fn reopen<S>(&self, key: Keyed<S::Static>) -> Branded<'s, 'b, S>
    where
        S: Detachable + crate::salsa_struct::InDb<Db>,
    {
        reopen_in(self.session.zalsa, key)
    }

    /// The value of the query of `C` for `key`, seared: kept with the proof that this query read it.
    ///
    /// A read of a value is what gives the running query a dependency on it, and a value that was read
    /// by another query, or by none, and is used here gives it none: it would not run again when that value
    /// changes. A [`Seared`] cannot be made by anything but this, so one in hand was read by this query, and
    /// is used any number of times without being read again, which is what a loop over it needs.
    #[inline]
    pub fn read<C, F>(
        &mut self,
        ingredient: fn(&Db, &'s Zalsa<Db>) -> Bound<'s, IngredientImpl<C>, Db>,
        key: Branded<'s, 'b, C::SalsaStruct<'s>>,
    ) -> Result<Seared<'q, 'b, C::Output, By<F>>, crate::Stopped>
    where
        C: Inputs<DbView = Db>,
        's: 'q,
    {
        Ok(Seared {
            value: self.session.fetch::<C>(ingredient, key)?,
            _brand: Brand(PhantomData),
            _read: PhantomData,
        })
    }
}

/// [`Query::reopen`], from the storage alone: nothing of the thread's state is read by it.
#[inline]
fn reopen_in<'s, 'b, S, Db: Database>(
    zalsa: &'s Zalsa<Db>,
    key: Keyed<S::Static>,
) -> Branded<'s, 'b, S>
where
    S: Detachable + crate::salsa_struct::InDb<Db>,
{
    const {
        assert!(
            S::REOPENABLE,
            "a tracked struct is not an argument of a query with several"
        )
    };
    let guard = S::guard(zalsa, key.id);
    Branded {
        id: key.id,
        guard,
        _brand: Brand(PhantomData),
        _of: PhantomData,
    }
}

/// A link in a value that the running query read, which the kind of struct it names can be opened from (`OpensFrom`): what `Query::open`
/// takes. It is made of a [`Seared`] link and nothing else.
pub trait Held<'s, 'b, S: Detachable, Is> {
    /// The id of the slot the link names.
    fn id(self) -> Id<S::Shape>;
}

impl<'a, 's, 'b, S: Detachable + crate::salsa_struct::OpensFrom<B, R>, Is, B, R> Held<'s, 'b, S, Is>
    for Seared<'a, 'b, Detached<S::Static, Is, B>, R>
{
    #[inline(always)]
    fn id(self) -> Id<S::Shape> {
        self.value.id
    }
}

/// A value that the running query read, and so depends on: made by [`Query::read`] and nothing else.
///
/// It is the value, borrowed for as long as it is held, and the brand of the query that read it: so it is
/// not accepted where another query's is wanted, and cannot be kept past the query, as a [`Branded`] key
/// cannot. What it stands for is that the dependency is recorded: a function that takes one asks for that, and
/// a value read in a loop is read once and held.
///
/// The third parameter says which function's read it is, when the read says: `By<F>` for a value that a read of the tracked function `F`
/// gave, and `Anyone` for one that does not say (a part that was projected keeps what the whole said). A link to a struct that `F`
/// made is opened out of a read of `F` and out of nothing else (`Query::open`).
pub struct Seared<'s, 'b, T: ?Sized, R = Anyone> {
    value: &'s T,
    _brand: Brand<'b>,
    _read: PhantomData<fn() -> R>,
}

impl<T: ?Sized, R> Clone for Seared<'_, '_, T, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized, R> Copy for Seared<'_, '_, T, R> {}

impl<'s, 'b, T, R> Seared<'s, 'b, Option<T>, R> {
    /// What was read is something or nothing, and what it holds is read too.
    #[inline(always)]
    pub fn some(self) -> Option<Seared<'s, 'b, T, R>> {
        self.value.as_ref().map(|value| Seared {
            value,
            _brand: Brand(PhantomData),
            _read: PhantomData,
        })
    }
}

impl<'s, 'b, T: ?Sized, R> Seared<'s, 'b, T, R> {
    /// A part of a value that was read is read too: a field, an element, what a reference in it names. It is what a function
    /// that wants the handle in a value passes on, and it keeps the proof of the whole.
    #[inline(always)]
    pub fn project<U: ?Sized>(self, part: impl FnOnce(&'s T) -> &'s U) -> Seared<'s, 'b, U, R> {
        Seared {
            value: part(self.value),
            _brand: Brand(PhantomData),
            _read: PhantomData,
        }
    }
}

impl<T: ?Sized, R> std::ops::Deref for Seared<'_, '_, T, R> {
    type Target = T;

    /// The value is lent for as long as the `Seared` is borrowed, and not for as long as the database is:
    /// to use it past that is to hold the `Seared`.
    #[inline(always)]
    fn deref(&self) -> &T {
        self.value
    }
}

impl<T: ?Sized + std::fmt::Debug, R> std::fmt::Debug for Seared<'_, '_, T, R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(f)
    }
}

/// The body of a tracked function, for the fetch that is running a query: it has the guard of the query's key, so the body is given the key as a [`Branded`],
/// and nothing is looked for, attached, or checked.
#[inline(always)]
pub(crate) fn run_query<'s, 'q, Db: Database, S: SalsaStructInDb, F, P: Running, R>(
    db: &'s Db,
    zalsa: &'s Zalsa<Db>,
    zalsa_local: Hold<'q, Db, P>,
    running: crate::DatabaseKeyIndex,
    guard: SlotGuard<'s, S::Shape>,
    body: impl for<'b> FnOnce(Queries<'s, 'b, 'q, Db, F, P>, Branded<'s, 'b, S>) -> R,
) -> R
where
    's: 'q,
{
    body(
        Queries::new(db, zalsa, zalsa_local, running),
        Branded {
            id: running.key_index().of_guard(&guard),
            guard,
            _brand: Brand(PhantomData),
            _of: PhantomData,
        },
    )
}

/// Runs a callback of the running query, a cycle's, which reads through the query it is given as the body does.
pub(crate) fn run_callback<'s, 'q, Db: Database, R>(
    db: &'s Db,
    zalsa: &'s Zalsa<Db>,
    zalsa_local: Hold<'q, Db, Owns>,
    running: crate::DatabaseKeyIndex,
    callback: impl for<'b> FnOnce(&mut Query<'s, 'b, 'q, Db, Anyone, Owns>) -> R,
) -> R
where
    's: 'q,
{
    run_query_keyless::<Db, (), Owns, R>(db, zalsa, zalsa_local, running, |queries| {
        callback(&mut queries.pick())
    })
}

/// [`run_query`] for a query that has no key: there is the query that is running, and nothing else for it to be the proof of.
#[inline(always)]
pub(crate) fn run_query_keyless<'s, 'q, Db: Database, F, P: Running, R>(
    db: &'s Db,
    zalsa: &'s Zalsa<Db>,
    zalsa_local: Hold<'q, Db, P>,
    running: crate::DatabaseKeyIndex,
    body: impl for<'b> FnOnce(Queries<'s, 'b, 'q, Db, F, P>) -> R,
) -> R
where
    's: 'q,
{
    body(Queries::new(db, zalsa, zalsa_local, running))
}

/// A revision's worth of work, shared by the jobs that run for it: the conductor of its players.
///
/// A session has an identity of its own, and what is found in one is not accepted by another. A
/// movement has one identity for all of the sessions of its players, so what the conductor admits with
/// [`Movement::adopt`] is accepted by each of them with no further look. The storage is the one thing
/// that has to be the same, which is looked at once for each player, when it comes in
/// ([`Movement::player`]).
///
/// A key made in a player's session is of that player's borrow of its handle and does not go to another
/// player; keys go from the conductor to the players, and what the players give back is plain data.
pub struct Movement<'s, 'b, Db: Database> {
    zalsa: &'s Zalsa<Db>,
    /// The reason that a player was cancelled, plus one, or 0: the thread that opened the movement
    /// does not see what is raised on the threads of its players, and this is how it is told.
    raised: AtomicU8,
    _brand: Brand<'b>,
}

/// Runs `conductor` for a movement on the storage of `db`.
///
/// What is given back is as for [`Outside::session`](crate::Outside::session), and as much for the players: `Ok` says that neither
/// the conductor nor any player that ran in the movement was cancelled, whatever became of the results
/// that the conductor was given of them.
pub fn with_movement<'s, R, Db: Database>(
    db: &'s Db,
    conductor: impl for<'b> FnOnce(&Movement<'s, 'b, Db>) -> R,
) -> Result<R, Cancelled> {
    let movement = Movement {
        zalsa: db.zalsa(),
        raised: AtomicU8::new(0),
        _brand: Brand(PhantomData),
    };
    let ran = Cancelled::catch(AssertUnwindSafe(|| conductor(&movement)));
    match (ran, movement.raised.load(Ordering::Relaxed)) {
        (Ok(_), code) if code != 0 => Err(Cancelled::from_code(code - 1)),
        (ran, _) => ran,
    }
}

/// The struct that was offered to a door is not one of this storage: its id names no slot of its kind here, so it was made by another
/// database. What is of this storage and gone is for [`AttachError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownStruct;

impl std::fmt::Display for UnknownStruct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the struct is not of this storage: its id names no slot of its kind here")
    }
}

impl std::error::Error for UnknownStruct {}

/// Why a detached handle was not let in: what it names is not there to be found by the storage that was asked, as the handle may have
/// been kept for longer than the struct was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachError {
    /// The query that made the struct ran again and did not make it again.
    Deleted,
    /// The slot of the struct was reused for another struct.
    Replaced,
    /// The slot still holds the struct, but nothing has retained it in this revision, so it could be reused while it is read. Reading
    /// what made the link (the query that interned the value) retains it, and the link is let in after that.
    Unretained,
}

impl std::fmt::Display for AttachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Deleted => "a detached handle names a struct that was deleted",
            Self::Replaced => "a detached handle names a slot that was reused for another struct",
            Self::Unretained => {
                "a detached handle names a struct that nothing has retained in this revision"
            }
        })
    }
}

impl std::error::Error for AttachError {}

impl From<crate::Gone> for AttachError {
    fn from(gone: crate::Gone) -> Self {
        match gone {
            crate::Gone::Deleted => Self::Deleted,
            crate::Gone::Replaced => Self::Replaced,
            crate::Gone::Unretained => Self::Unretained,
            crate::Gone::Absent => Self::Deleted,
        }
    }
}

/// The door of a struct that a caller names: it is looked at once, and only an id that is an initialized slot of its kind in this
/// storage is let in, so no later step meets a slot of another type.
#[inline]
fn adopt_to<'s, 'b, S: crate::salsa_struct::InDb<Db> + AsId, Db: Database>(
    zalsa: &'s Zalsa<Db>,
    key: S,
) -> Result<Branded<'s, 'b, S>, UnknownStruct> {
    adopt_id_to(zalsa, key.as_id())
}

/// [`adopt_to`] for an id that a caller kept as a number: it is the same door, since a handle is only as good as its id.
#[inline]
fn adopt_id_to<'s, 'b, S: crate::salsa_struct::InDb<Db>, Db: Database>(
    zalsa: &'s Zalsa<Db>,
    id: Id,
) -> Result<Branded<'s, 'b, S>, UnknownStruct> {
    let guard = S::guard_if_of(zalsa, id).ok_or(UnknownStruct)?;
    Ok(Branded {
        id: id.of_guard(&guard),
        guard,
        _brand: Brand(PhantomData),
        _of: PhantomData,
    })
}

/// [`attach_to`] for a key whose variant is known: the variant's slot is opened, and no variant is looked for.
#[inline]
fn attach_case_to<'s, 'b, S, V, Db: Database, B>(
    zalsa: &'s Zalsa<Db>,
    detached: Detached<S::Static, <Db as crate::Identity>::Is, B, Is<V::Static>>,
) -> Result<Branded<'s, 'b, S>, AttachError>
where
    S: Detachable
        + crate::salsa_struct::InDb<Db>
        + SalsaStructInDb<Shape = crate::table::column::Many>,
    V: Detachable + crate::salsa_struct::InDb<Db>,
    V::Static: crate::salsa_struct::VariantOf<S::Static>,
{
    let variant: Detached<V::Static, <Db as crate::Identity>::Is, B> = detached.narrow();
    let guard = V::open(zalsa, variant.id)?;
    Ok(Branded {
        id: variant
            .id
            .enclosed(<V::Static as crate::salsa_struct::VariantOf<S::Static>>::FIRST),
        guard: <V::Shape as crate::table::column::Shape>::many(guard),
        _brand: Brand(PhantomData),
        _of: PhantomData,
    })
}

#[inline]
fn attach_to<'s, 'b, S: Detachable + crate::salsa_struct::InDb<Db>, Db: Database, B>(
    zalsa: &'s Zalsa<Db>,
    detached: Detached<S::Static, <Db as crate::Identity>::Is, B>,
) -> Result<Branded<'s, 'b, S>, AttachError> {
    let guard = S::open(zalsa, detached.id)?;
    Ok(Branded {
        id: detached.id,
        guard,
        _brand: Brand(PhantomData),
        _of: PhantomData,
    })
}

impl<'s, 'b, Db: Database> Movement<'s, 'b, Db> {
    /// The door, for the whole movement: as [`Session::adopt`], and what is found is accepted by every
    /// player's session.
    #[inline]
    pub fn adopt<S: crate::salsa_struct::InDb<Db> + AsId>(
        &self,
        key: S,
    ) -> Result<Branded<'s, 'b, S>, UnknownStruct> {
        adopt_to(self.zalsa, key)
    }

    /// [`Self::adopt`] for the id of a struct that is kept as a number (see [`Detached::id`]): the same door, since only an id that is an
    /// initialized slot of the kind of `S` in this storage is let in.
    #[inline]
    pub fn adopt_id<S: crate::salsa_struct::InDb<Db>>(
        &self,
        id: Id,
    ) -> Result<Branded<'s, 'b, S>, UnknownStruct> {
        adopt_id_to(self.zalsa, id)
    }

    /// [`Self::adopt`] for a struct whose slot is kept too, as [`Session::adopt_slot`].
    #[inline]
    pub fn adopt_slot<S: SlotStruct + ResolveIn<Db>>(
        &self,
        key: S,
    ) -> Result<Slotted<'s, 'b, S>, UnknownStruct> {
        let id = key.as_id();
        Ok(Slotted {
            key: self.adopt(key)?,
            resolved: <S as ResolveIn<Db>>::resolve_if_of(self.zalsa, id).ok_or(UnknownStruct)?,
        })
    }

    /// [`Self::attach`] for the key of a supertype that is known to be a `V`: the variant's slot is opened, and the variants are not
    /// searched for the one it is.
    #[inline]
    pub fn attach_case<S, V>(
        &self,
        detached: Detached<S::Static, <Db as crate::Identity>::Is, impl Maker, Is<V::Static>>,
    ) -> Result<Branded<'s, 'b, S>, AttachError>
    where
        S: Detachable
            + crate::salsa_struct::InDb<Db>
            + SalsaStructInDb<Shape = crate::table::column::Many>,
        V: Detachable + crate::salsa_struct::InDb<Db>,
        V::Static: crate::salsa_struct::VariantOf<S::Static>,
    {
        attach_case_to::<S, V, Db, _>(self.zalsa, detached)
    }

    /// [`Self::attach`] for a struct whose slot is kept too, which what is read of it is read from. The door that lets the key in
    /// proves the slot is there, so it is found with no second look.
    #[inline]
    pub fn attach_slot<S>(
        &self,
        detached: Detached<S::Static, <Db as crate::Identity>::Is, impl Maker>,
    ) -> Result<Slotted<'s, 'b, S>, AttachError>
    where
        S: Detachable + SlotStruct + ResolveIn<Db>,
    {
        let key = self.attach::<S>(detached)?;
        Ok(Slotted {
            resolved: <S as ResolveIn<Db>>::resolve(self.zalsa, key.id),
            key,
        })
    }

    /// Names a key of this movement with no borrow, to keep or to send.
    #[inline]
    pub fn detach<S: Detachable>(
        &self,
        key: Branded<'s, 'b, S>,
    ) -> Detached<S::Static, <Db as crate::Identity>::Is> {
        Detached {
            id: key.id,
            _of: PhantomData,
        }
    }

    /// The door for what was detached: it is found again in this movement's storage, and what is not of
    /// it is not let in, nor is a struct that is gone. As [`Self::adopt`], it is looked at once for every player.
    #[inline]
    pub fn attach<S: Detachable + crate::salsa_struct::InDb<Db>>(
        &self,
        detached: Detached<S::Static, <Db as crate::Identity>::Is, impl Maker>,
    ) -> Result<Branded<'s, 'b, S>, AttachError> {
        attach_to(self.zalsa, detached)
    }

    /// Runs `player` in a session on `handle`, which runs as a task of its own for as long, with the
    /// identity of the movement. The handle is the one of the thread that runs the player, as a clone of
    /// the database is; it must be of the storage of the movement, which is looked at here and not again.
    /// The token is the one of that thread ([`Outside::another`](crate::Outside::another)): a player is not
    /// run in a query, as a session is not opened there.
    ///
    /// What is given back is as for [`Outside::session`](crate::Outside::session). A player that was cancelled is noted in the
    /// movement, which is given back as cancelled too.
    pub fn player<'h, R>(
        &self,
        outside: &'h mut crate::Outside<<Db as crate::Identity>::Is>,
        handle: &'h Db,
        player: impl FnOnce(&mut Session<'h, 'b, '_, Db, Outer>) -> R,
    ) -> Result<R, Cancelled> {
        let _ends = crate::cancelled::Ends::of(handle.cancellation());
        let mut lent = outside.lend(handle);
        let mark = lent.mark();
        let ran = Cancelled::catch(AssertUnwindSafe(|| {
            player(&mut Session {
                db: handle,
                zalsa: handle.zalsa(),
                zalsa_local: lent.local(),
                _brand: Brand(PhantomData),
                _outlives: PhantomData,
            })
        }));
        let ran = match (ran, lent.raised_since(mark)) {
            (Ok(result), None) => Ok(result),
            (Ok(_), Some(swallowed)) => Err(swallowed),
            (Err(cancelled), _) => Err(cancelled),
        };
        if let Err(cancelled) = &ran {
            self.raised.store(cancelled.code() + 1, Ordering::Relaxed);
        }
        ran
    }
}

impl<'s, 'b, 'q, Db: Database, P: Role> Session<'s, 'b, 'q, Db, P> {
    /// That the tracked function that is being called was called from `at`: the hits of the fetch it makes are counted for that place, with
    /// the `statistics` feature, and nothing is done without it. What the macros of tracked functions say, and nothing else does.
    #[doc(hidden)]
    #[inline(always)]
    pub fn note_site(&mut self, at: &'static std::panic::Location<'static>) {
        #[cfg(feature = "statistics")]
        self.zalsa_local.note_site(at);
        #[cfg(not(feature = "statistics"))]
        let _ = at;
    }
}

impl<'s, 'b, 'q, Db: Database, P: Asks> Session<'s, 'b, 'q, Db, P> {
    /// Opens a session on `other` inside this one, on the same database: it runs as the task that this runs as, so what the outer
    /// session holds of a query is a cycle for it and not something it waits for. It is the one way to open a session inside a session that
    /// says so: a session that is opened on an `Outside` by [`Outside::session`](crate::Outside::session) is a task of its own, whatever
    /// thread it is opened on.
    ///
    /// What is given back is as for [`Outside::session`](crate::Outside::session), and a cancellation that the inner session raised is
    /// raised in this one too, whatever the job of this one makes of what it is given back.
    pub fn nested<'n, R>(
        &'n mut self,
        other: &'n mut crate::Outside<<Db as crate::Identity>::Is>,
        job: impl for<'b2> FnOnce(&mut Session<'n, 'b2, '_, Db, Outer>) -> R,
    ) -> Result<R, Cancelled> {
        let task = self.zalsa_local.task();
        let result = open_session(other.lend_inside(self.db, task), job);
        if let Err(cancelled) = &result {
            self.zalsa_local.note_raised(*cancelled);
        }
        result
    }
}

impl<'s, 'b, 'q, Db: Database, P: Role> Session<'s, 'b, 'q, Db, P> {
    /// The proof that this session's storage has the jar `J`, for a database that says it does (`StoresJar`).
    #[doc(hidden)]
    #[inline]
    pub fn registered<J: Jar<Db>>(&self) -> Registered<'s, 'b, J, Db>
    where
        J::Ingredients: Headed<Db>,
        Db: StoresJar<J>,
    {
        Registered {
            first: <J::Ingredients as Headed<Db>>::head(<Db as StoresJar<J>>::jar(self.zalsa)),
            index: <Db as StoresJar<J>>::FIRST,
            _brand: self._brand,
        }
    }

    /// The door: what is known of a name made elsewhere is that it is a name. The slot is looked up
    /// in this session's storage, and a name that is not of it (made by another database) is not let in; what is
    /// found there is kept.
    #[inline]
    pub fn adopt<S: crate::salsa_struct::InDb<Db> + AsId>(
        &self,
        key: S,
    ) -> Result<Branded<'s, 'b, S>, UnknownStruct> {
        adopt_to(self.zalsa, key)
    }

    /// [`Self::adopt`] for the id of a struct that is kept as a number (see [`Detached::id`]): the same door, since only an id that is an
    /// initialized slot of the kind of `S` in this storage is let in.
    #[inline]
    pub fn adopt_id<S: crate::salsa_struct::InDb<Db>>(
        &self,
        id: Id,
    ) -> Result<Branded<'s, 'b, S>, UnknownStruct> {
        adopt_id_to(self.zalsa, id)
    }

    /// Why a read of this session, or of the queries it ran, last gave no value. It is asked for with the proof that one did.
    pub fn why(&self, _stopped: crate::Stopped) -> Option<crate::Failed> {
        self.zalsa_local.why()
    }
}

impl<'s, 'b, 'q, Db: Database, P: Asks> Session<'s, 'b, 'q, Db, P> {
    /// The value of the query of `C` for `key`.
    ///
    /// `ingredient` finds the query's ingredient in a storage; it is given this session's, so what it
    /// finds is bound to the storage that `key` was found in.
    #[inline]
    pub fn fetch<C>(
        &mut self,
        ingredient: fn(&Db, &'s Zalsa<Db>) -> Bound<'s, IngredientImpl<C>, Db>,
        key: Branded<'s, 'b, C::SalsaStruct<'s>>,
    ) -> Result<&'q C::Output, crate::Stopped>
    where
        C: Inputs<DbView = Db>,
        's: 'q,
    {
        ingredient(self.db, self.zalsa).fetch_in(
            self.db,
            self.zalsa_local.reborrow(),
            key.id,
            key.guard,
        )
    }
}

/// A tracked struct that the running query made, and which of its query it is the proof of: it is made by the `new_in` of the struct and
/// by nothing else, and its brand is the query's, so it does not leave the query it was made in.
///
/// What `specify` is allowed on is exactly this: a struct that the running query made. The key of a struct from anywhere else (read from
/// a query, or adopted) is not a `Made`, so `specify_in` takes this and looks nowhere.
///
/// It is the right to specify the value of the struct, and the right is spent in specifying: it is not `Copy` and not `Clone`, and
/// `specify_in` takes it by value and gives back the [`Slotted`] of the struct, which is what is read of it from then on. So a struct
/// is specified once by the query that made it, and a second `specify` is not a thing that can be written.
pub struct Made<'s, 'b, S: SlotStruct>(Slotted<'s, 'b, S>);

impl<'s, 'b, S: SlotStruct> Made<'s, 'b, S> {
    /// The struct as a slot that the query read-locked, for the getters of it that read in a session.
    #[inline(always)]
    pub fn slotted(&self) -> Slotted<'s, 'b, S> {
        self.0
    }

    /// The key, for the queries that take one.
    #[inline(always)]
    pub fn key(&self) -> Branded<'s, 'b, S> {
        self.0.key()
    }

    /// The id of the struct.
    #[inline(always)]
    pub fn id(&self) -> Id {
        self.0.id()
    }

    /// The id of the struct as the tag of its slot, for the code that the macros write.
    #[doc(hidden)]
    #[inline(always)]
    pub fn tag(&self) -> Id<S::Shape> {
        self.0.key().tag()
    }

    /// The guard of the slot of the struct, which the query that made the struct read-locked: the proof that it is live in the storage it was
    /// made in, for what is kept in the slot of the struct.
    #[doc(hidden)]
    #[inline(always)]
    pub fn guard(&self) -> crate::table::column::SlotGuard<'s, S::Shape> {
        self.0.key().guard()
    }
}

/// A salsa struct that a session found the slot of, and keeps it: made by [`Session::adopt_slot`], or
/// by making the struct in the session. Reading a field is the slot's own, and not looked for.
pub struct Slotted<'s, 'b, S: SlotStruct> {
    key: Branded<'s, 'b, S>,
    resolved: S::Resolved<'s>,
}

impl<S: SlotStruct> Clone for Slotted<'_, '_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: SlotStruct> Copy for Slotted<'_, '_, S> {}

impl<'s, 'b, S: SlotStruct> Slotted<'s, 'b, S> {
    /// The key, for the queries that take one.
    #[inline(always)]
    pub fn key(self) -> Branded<'s, 'b, S> {
        self.key
    }

    /// What was found of the slot, which the getters of the struct read from.
    #[inline(always)]
    pub fn resolved(self) -> S::Resolved<'s> {
        self.resolved
    }

    /// The id of the struct.
    #[inline(always)]
    pub fn id(self) -> Id {
        self.key.id.erase()
    }
}

impl<'s, 'b, S> Slotted<'s, 'b, S>
where
    S: input::Struct
        + SlotStruct<Resolved<'s> = input::Resolved<'s, <S as input::Struct>::Configuration>>,
{
    /// The fields of the input as of this revision, as `field_index` is read: the read is recorded
    /// as a dependency of the query that is running, if any.
    #[inline]
    pub fn field<'q, Db: Database, P: Role>(
        self,
        session: &mut Session<'s, 'b, 'q, Db, P>,
        field_index: usize,
    ) -> &'s <S::Configuration as input::Configuration>::Fields {
        input::IngredientImpl::<S::Configuration>::field_in(
            &mut session.zalsa_local.reborrow_beneath(),
            self.key.id.erase(),
            self.resolved,
            field_index,
        )
    }
}

impl<'s, 'b, 'q, Db: Database, P: Role> Session<'s, 'b, 'q, Db, P> {
    /// Interns `key` in the storage of this session, which the key it gives is of, so it is not
    /// adopted: the interner is the one that was found in the session's own storage.
    #[inline]
    pub fn intern<C, Key>(
        &mut self,
        ingredient: fn(&'s Zalsa<Db>) -> &'s crate::interned::IngredientImpl<C>,
        key: Key,
    ) -> Branded<'s, 'b, C::Struct<'s>>
    where
        C: crate::interned::Configuration + crate::interned::ReleasesPins<Db, C>,
        C::Struct<'s>: crate::salsa_struct::SalsaStructInDb<
                Shape = crate::table::column::One<crate::interned::Value<C>>,
            >,
        Key: std::hash::Hash + crate::interned::Lookup<C::Fields>,
        C::Fields: crate::interned::HashEqLike<Key>,
    {
        let ingredient = ingredient(self.zalsa);
        let id = ingredient.intern_id(self.zalsa, &mut self.zalsa_local.reborrow_beneath(), key);
        // The slot is of the ingredient that made it, in the storage it was found in.
        let guard = ingredient.guard(self.zalsa, id);
        Branded {
            id,
            guard,
            _brand: Brand(PhantomData),
            _of: PhantomData,
        }
    }

    /// A struct that this session's storage has just made, and so is of it: the door that needs no look, for the code that a macro
    /// writes where the struct is made. A struct that was made anywhere else goes through [`Self::adopt_slot`].
    #[doc(hidden)]
    #[inline]
    pub fn adopt_made_slot<S>(&self, made: S) -> Slotted<'s, 'b, S>
    where
        S: SlotStruct + ResolveIn<Db> + crate::id::Tagged<Kind = <S as SalsaStructInDb>::Shape>,
    {
        let tag = made.tag();
        Slotted {
            key: self.adopt_known(tag),
            resolved: <S as ResolveIn<Db>>::resolve(self.zalsa, tag),
        }
    }

    /// [`Self::intern`], which keeps the slot of what was interned too.
    #[inline]
    pub fn intern_slotted<C, Key>(
        &mut self,
        ingredient: fn(&'s Zalsa<Db>) -> &'s crate::interned::IngredientImpl<C>,
        key: Key,
    ) -> Slotted<'s, 'b, C::Struct<'s>>
    where
        C: crate::interned::Configuration + crate::interned::ReleasesPins<Db, C>,
        C::Struct<'s>: SlotStruct
            + ResolveIn<Db>
            + SalsaStructInDb<Shape = crate::table::column::One<crate::interned::Value<C>>>,
        Key: std::hash::Hash + crate::interned::Lookup<C::Fields>,
        C::Fields: crate::interned::HashEqLike<Key>,
    {
        let id = ingredient(self.zalsa).intern_id(
            self.zalsa,
            &mut self.zalsa_local.reborrow_beneath(),
            key,
        );
        Slotted {
            key: self.adopt_known(id),
            resolved: <C::Struct<'s> as ResolveIn<Db>>::resolve(self.zalsa, id),
        }
    }

    /// The state of the session's storage, for what is made in it.
    #[inline(always)]
    pub fn zalsa(&self) -> &'s Zalsa<Db> {
        self.zalsa
    }

    /// Makes an input in the storage of this session: what is made is of it and no other, so it is
    /// not adopted, and its slot is the one it was allocated in.
    ///
    /// `registered` is the proof of this session's storage that the input's jar is in it, and holds its ingredient.
    #[inline]
    pub fn create_input<C>(
        &mut self,
        registered: Registered<'s, 'b, input::JarImpl<C>, Db>,
        fields: C::Fields,
        revisions: C::Revisions,
        durabilities: C::Durabilities,
    ) -> <C::Singleton as input::singleton::SingletonChoice>::Made<Slotted<'s, 'b, C::Struct>>
    where
        C: input::Configuration,
        C::Struct: input::Struct<Configuration = C>
            + SlotStruct<Resolved<'s> = input::Resolved<'s, C>>
            + crate::salsa_struct::InDb<Db>
            + SalsaStructInDb<Shape = crate::table::column::One<input::Value<C>>>
            + crate::id::Tagged<Kind = crate::table::column::One<input::Value<C>>>,
        Db: StoresJar<input::JarImpl<C>>,
    {
        let ingredient = registered.first();
        let made = ingredient.new_input_slot(
            self.zalsa,
            &mut self.zalsa_local.reborrow_beneath(),
            fields,
            revisions,
            durabilities,
        );
        <C::Singleton as input::singleton::SingletonChoice>::made(made, |(key, value)| {
            let id = crate::id::Tagged::tag(key);
            Slotted {
                key: self.adopt_known(id),
                resolved: input::Resolved::new(
                    crate::ingredient::Ingredient::<Db>::ingredient_index(ingredient),
                    value,
                ),
            }
        })
    }

    /// The key of a slot that was made in this session's storage, whose table is looked for once.
    #[inline(always)]
    fn adopt_known<S: crate::salsa_struct::InDb<Db>>(
        &self,
        id: Id<S::Shape>,
    ) -> Branded<'s, 'b, S> {
        let guard = self.zalsa.guard_of_live::<S>(id);
        Branded {
            id,
            guard,
            _brand: Brand(PhantomData),
            _of: PhantomData,
        }
    }

    /// [`Self::adopt`] for a struct whose slot is kept too, which what is read of it is read from.
    #[inline]
    pub fn adopt_slot<S: SlotStruct + ResolveIn<Db>>(
        &self,
        key: S,
    ) -> Result<Slotted<'s, 'b, S>, UnknownStruct> {
        let id = key.as_id();
        Ok(Slotted {
            key: self.adopt(key)?,
            resolved: <S as ResolveIn<Db>>::resolve_if_of(self.zalsa, id).ok_or(UnknownStruct)?,
        })
    }

    /// [`Self::attach`] for the key of a supertype that is known to be a `V`: the variant's slot is opened, and the variants are not
    /// searched for the one it is.
    #[inline]
    pub fn attach_case<S, V>(
        &self,
        detached: Detached<S::Static, <Db as crate::Identity>::Is, impl Maker, Is<V::Static>>,
    ) -> Result<Branded<'s, 'b, S>, AttachError>
    where
        S: Detachable
            + crate::salsa_struct::InDb<Db>
            + SalsaStructInDb<Shape = crate::table::column::Many>,
        V: Detachable + crate::salsa_struct::InDb<Db>,
        V::Static: crate::salsa_struct::VariantOf<S::Static>,
    {
        attach_case_to::<S, V, Db, _>(self.zalsa, detached)
    }

    /// [`Self::attach`] for a struct whose slot is kept too, which what is read of it is read from. The door that lets the key in
    /// proves the slot is there, so it is found with no second look.
    #[inline]
    pub fn attach_slot<S>(
        &self,
        detached: Detached<S::Static, <Db as crate::Identity>::Is, impl Maker>,
    ) -> Result<Slotted<'s, 'b, S>, AttachError>
    where
        S: Detachable + SlotStruct + ResolveIn<Db>,
    {
        let key = self.attach::<S>(detached)?;
        Ok(Slotted {
            resolved: <S as ResolveIn<Db>>::resolve(self.zalsa, key.id),
            key,
        })
    }

    /// Names a key of this session with no borrow, to keep or to send.
    #[inline]
    pub fn detach<S: Detachable>(
        &self,
        key: Branded<'s, 'b, S>,
    ) -> Detached<S::Static, <Db as crate::Identity>::Is> {
        Detached {
            id: key.id,
            _of: PhantomData,
        }
    }

    /// The slot that `slotted` found, to be given to a value that holds it pinned (as the field of an interned struct that is a
    /// [`Pinned`](crate::Pinned)): the slot is not reused while that value is. The pin is taken where the value is made.
    #[inline]
    pub fn pinning<S: Detachable + SlotStruct>(
        &self,
        slotted: Slotted<'s, 'b, S>,
    ) -> crate::Pinning<'s, S, <Db as crate::Identity>::Is> {
        crate::Pinning::new(slotted)
    }

    /// The key of the slot a [`Pinned`](crate::Pinned) names, which is retained for as long as the value that holds it is: it is read by
    /// reference out of a value this session has, so nothing of the slot is looked for.
    #[inline]
    pub fn open_pinned<S: Detachable + crate::salsa_struct::InDb<Db>>(
        &self,
        pinned: &'s crate::Pinned<S::Static, <Db as crate::Identity>::Is>,
    ) -> Branded<'s, 'b, S> {
        let id = pinned.tag();
        Branded {
            id,
            guard: S::guard_admitted(self.zalsa, id),
            _brand: Brand(PhantomData),
            _of: PhantomData,
        }
    }

    /// The door for what was detached, in this session's storage: what is not of it is not let in, nor is a struct that is no
    /// longer a live slot.
    #[inline]
    pub fn attach<S: Detachable + crate::salsa_struct::InDb<Db>>(
        &self,
        detached: Detached<S::Static, <Db as crate::Identity>::Is, impl Maker>,
    ) -> Result<Branded<'s, 'b, S>, AttachError> {
        attach_to(self.zalsa, detached)
    }

    /// Which leaf of its supertype the slot of a key is: what says which variant it is, with no look at the slot. The arm was made with
    /// the tag, by the variant that the tag was made from.
    ///
    /// For the code that the macros write (`Supertype` derives `split` from it).
    #[doc(hidden)]
    #[inline(always)]
    pub fn arm<S: SalsaStructInDb<Shape = crate::table::column::Many>>(
        &self,
        key: &Branded<'s, 'b, S>,
    ) -> crate::id::Arm {
        key.id.arm()
    }

    /// The key of a supertype as the key of the variant `V` that its arm says it is, when the first leaf of that variant is `first`: the
    /// tag is the variant's own, and its slot is opened with it. For the code that the macros write.
    #[doc(hidden)]
    #[inline]
    pub fn variant_at<
        S: SalsaStructInDb<Shape = crate::table::column::Many>,
        V: crate::salsa_struct::InDb<Db>,
    >(
        &self,
        key: Branded<'s, 'b, S>,
        first: crate::id::Arm,
    ) -> Branded<'s, 'b, V> {
        let tag = key.id.opened::<V::Shape>(first);
        let guard = V::guard(self.zalsa, tag);
        Branded {
            id: tag,
            guard,
            _brand: key._brand,
            _of: PhantomData,
        }
    }

    /// The slot of a struct that was admitted already, by this session or by the movement it is a
    /// player of: it is not looked up again to see that it is of the storage, which it says it is.
    #[inline]
    pub fn slotted<S: SlotStruct + ResolveIn<Db>>(
        &self,
        key: Branded<'s, 'b, S>,
    ) -> Slotted<'s, 'b, S> {
        Slotted {
            key,
            resolved: <S as ResolveIn<Db>>::resolve(self.zalsa, key.id),
        }
    }

    /// The database of the session, for what has no way in the session of its own (a tracked method,
    /// for one): it is the database the session was opened on, and is attached for as long.
    #[inline(always)]
    pub fn db(&self) -> &'s Db {
        self.db
    }

    /// The thread's state, as it is looked at: what is only read of it, and what its cells take.
    #[inline(always)]
    pub fn state(&self) -> &Hold<'q, Db, P> {
        &self.zalsa_local
    }

    /// The thread's state, as it is written: what makes something in the storage (an entity, a slot of a page) writes the pages that
    /// this thread has been dealt, which are the thread's alone, so it needs the right to run on it.
    #[doc(hidden)]
    #[inline(always)]
    pub fn state_mut(&mut self) -> &mut Hold<'q, Db, P> {
        &mut self.zalsa_local
    }

    /// The access to the thread's state, for what is read in the session: lent for as long as it is held, which is the right to run on it.
    #[inline(always)]
    pub fn zalsa_local(&mut self) -> Lent<'_, 'q, Db, P> {
        self.zalsa_local.reborrow()
    }

    /// The queries that are running, innermost first, as this session sees them.
    pub fn backtrace(&self) -> crate::Backtrace {
        crate::Backtrace::capture(self.zalsa, &self.zalsa_local)
    }

    /// What the query that is running has read so far, by the name of what it read and how many times, most first: what the memo it
    /// will make depends on. Empty when no query is running. For saying, in the log, why a memo is not out of date when something it
    /// should have read has changed: the thing is not in this list.
    pub fn current_query_inputs(&self) -> Vec<(crate::IngredientIndex, u64)> {
        crate::active_query::current_query_inputs(&self.zalsa_local)
    }

    /// What the query that is running has read so far, in the order it read it, by the name of what it read and its number: the order
    /// a memo's dependencies are verified in, and verifying stops at the first that changed. Empty when no query is running.
    pub fn current_query_inputs_in_order(&self) -> Vec<(crate::IngredientIndex, u64)> {
        crate::active_query::current_query_inputs_in_order(&self.zalsa_local)
    }

    /// Reports that the query depends on some state unknown to salsa.
    ///
    /// Queries which report untracked reads will be re-executed in the next revision.
    pub fn report_untracked_read(&mut self) {
        self.zalsa_local
            .report_untracked_read(self.zalsa.current_revision());
    }

    /// Whether the query that is running may go on. Query implementations that compute for long call this, so that a
    /// cancellation is met sooner than at their next read.
    ///
    /// An `Err` is returned as the query's own, with `?`. The query that was told it publishes nothing, whatever it goes on to
    /// return.
    ///
    /// Every read checks for this by itself. A `salsa_event` is emitted when it is checked.
    pub fn check_cancelled(&mut self) -> Result<(), crate::Stopped> {
        match self.zalsa.check_cancellation(&self.zalsa_local) {
            None => Ok(()),
            Some(cancelled) => {
                self.zalsa_local.mark_stopped();
                Err(self
                    .zalsa_local
                    .refused(crate::Failed::cancelled(cancelled)))
            }
        }
    }
}
