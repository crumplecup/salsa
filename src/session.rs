//! A session: a database for the length of one job, with a brand that nothing outside it can have.
//!
//! The database that is held for long, and handed to the threads that serve requests, is not
//! branded: it is `'static` and moves wherever its owner sends it. A job opens a session on it, and
//! for as long as the session is open the handles made in it are of it and no other, which the types
//! say: `'b` is made fresh by [`with_session`] and is invariant, so a [`Branded`] of one session is not
//! accepted by another, cannot be kept past the session, and cannot be sent to a thread that
//! outlives it.
//!
//! What a name must be checked for is where it comes from: a salsa struct that was made elsewhere says
//! nothing of the database it is of. [`Session::adopt`] is that one check, and what it finds out is
//! kept in the [`Branded`] it returns, so that a query run with it is not asked again.

use std::marker::PhantomData;
use std::panic::AssertUnwindSafe;

use crate::Cancelled;
use crate::function::{Configuration, IngredientImpl};
use crate::id::AsId;
use crate::ingredient_cache::Bound;
use crate::input;
use crate::salsa_struct::{SalsaStructInDb, SlotStruct};
use crate::table::memo::MemoTableWithTypes;
use crate::zalsa::Zalsa;
use crate::zalsa_local::ZalsaLocal;
use crate::{Database, Id};

/// Invariant in `'b`: it can be neither shortened nor lengthened, so it is exactly one session's.
#[derive(Clone, Copy)]
struct Brand<'b>(PhantomData<fn(&'b ()) -> &'b ()>);

/// The database of a job.
///
/// `'s` is the borrow of the storage, as `'db` is; `'b` is the identity of this session.
pub struct Session<'s, 'b, Db: ?Sized> {
    db: &'s Db,
    zalsa: &'s Zalsa,
    zalsa_local: &'s ZalsaLocal,
    _brand: Brand<'b>,
}

/// A salsa struct that was found to be a live slot of the storage of a session, and the memos of
/// that slot: made by [`Session::adopt`] and nothing else.
pub struct Branded<'s, 'b, S> {
    id: Id,
    table: MemoTableWithTypes<'s>,
    _brand: Brand<'b>,
    _of: PhantomData<fn() -> S>,
}

impl<S> Clone for Branded<'_, '_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for Branded<'_, '_, S> {}

/// Runs `job` with a session on `db`: the database is attached to the thread for as long.
///
/// What is given back is the result of the job, or the cancellation that ended it, and it is one or the
/// other: `Ok` says no cancellation was raised on this thread while the job ran. That is so even when
/// the job caught an unwind of its own and went on, because the cancellation is noted where it is raised,
/// and not only where it is caught; a job that swallows one is given back as cancelled all the same.
/// Whatever the job captured by mutable reference may be half-updated when this is `Err`, as after any
/// caught unwind. A panic that is not a cancellation is not caught.
///
/// Cancellation is an unwind, so this cannot be had with `panic = "abort"`.
pub fn with_session<'s, Db, R>(
    db: &'s Db,
    job: impl for<'b> FnOnce(&Session<'s, 'b, Db>) -> R,
) -> Result<R, Cancelled>
where
    Db: ?Sized + Database,
{
    let mark = Cancelled::mark();
    let ran = Cancelled::catch(AssertUnwindSafe(|| {
        crate::attach::attach_query(db, |zalsa, zalsa_local| {
            job(&Session {
                db,
                zalsa,
                zalsa_local,
                _brand: Brand(PhantomData),
            })
        })
    }));
    match (ran, Cancelled::raised_since(mark)) {
        (Ok(result), None) => Ok(result),
        (Ok(_), Some(swallowed)) => Err(swallowed),
        (Err(cancelled), _) => Err(cancelled),
    }
}

impl<'s, 'b, Db: ?Sized + Database> Session<'s, 'b, Db> {
    /// The door: what is known of a name made elsewhere is that it is a name. The slot is looked up
    /// in this session's storage, which panics, as a query would, when it is not of it; and what is
    /// found there is kept.
    #[inline]
    pub fn adopt<S: SalsaStructInDb + AsId>(&self, key: S) -> Branded<'s, 'b, S> {
        let id = key.as_id();
        Branded {
            id,
            table: self.zalsa.memo_table_for::<S>(id),
            _brand: Brand(PhantomData),
            _of: PhantomData,
        }
    }

    /// The value of the query of `C` for `key`.
    ///
    /// `ingredient` finds the query's ingredient in a storage; it is given this session's, so what it
    /// finds is bound to the storage that `key` was found in.
    #[inline]
    pub fn fetch<C>(
        &self,
        ingredient: fn(&Db, &'s Zalsa) -> Bound<'s, IngredientImpl<C>>,
        key: Branded<'s, 'b, C::SalsaStruct<'s>>,
    ) -> &'s C::Output<'s>
    where
        C: Configuration<DbView = Db>,
    {
        ingredient(self.db, self.zalsa).fetch_in(self.db, self.zalsa_local, key.id, key.table)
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
        self.key.id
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
    pub fn field<Db: ?Sized + Database>(
        self,
        session: &Session<'s, 'b, Db>,
        field_index: usize,
    ) -> &'s <S::Configuration as input::Configuration>::Fields {
        input::IngredientImpl::<S::Configuration>::field_in(
            session.zalsa_local,
            self.key.id,
            self.resolved,
            field_index,
        )
    }
}

impl<'s, 'b, Db: ?Sized + Database> Session<'s, 'b, Db> {
    /// Interns `key` in the storage of this session, which the key it gives is of, so it is not
    /// adopted: the interner is the one that was found in the session's own storage.
    #[inline]
    pub fn intern<C, Key>(
        &self,
        ingredient: fn(&'s Zalsa) -> &'s crate::interned::IngredientImpl<C>,
        key: Key,
    ) -> Branded<'s, 'b, C::Struct<'s>>
    where
        C: crate::interned::Configuration,
        C::Struct<'s>: SalsaStructInDb,
        Key: std::hash::Hash + crate::interned::Lookup<C::Fields<'s>>,
        C::Fields<'s>: crate::interned::HashEqLike<Key>,
    {
        let id = ingredient(self.zalsa).intern_id(self.zalsa, self.zalsa_local, key);
        self.adopt_known(id)
    }

    /// [`Self::intern`], which keeps the slot of what was interned too.
    #[inline]
    pub fn intern_slotted<C, Key>(
        &self,
        ingredient: fn(&'s Zalsa) -> &'s crate::interned::IngredientImpl<C>,
        key: Key,
    ) -> Slotted<'s, 'b, C::Struct<'s>>
    where
        C: crate::interned::Configuration,
        C::Struct<'s>: SlotStruct,
        Key: std::hash::Hash + crate::interned::Lookup<C::Fields<'s>>,
        C::Fields<'s>: crate::interned::HashEqLike<Key>,
    {
        let id = ingredient(self.zalsa).intern_id(self.zalsa, self.zalsa_local, key);
        Slotted {
            key: self.adopt_known(id),
            resolved: <C::Struct<'s> as SlotStruct>::resolve(self.zalsa, id),
        }
    }

    /// The state of the session's storage, for what is made in it.
    #[inline(always)]
    pub fn zalsa(&self) -> &'s Zalsa {
        self.zalsa
    }

    /// Makes an input in the storage of this session: what is made is of it and no other, so it is
    /// not adopted, and its slot is the one it was allocated in.
    ///
    /// `ingredient` finds the input's ingredient in a storage; it is given this session's.
    #[inline]
    pub fn create_input<C>(
        &self,
        ingredient: fn(&'s Zalsa) -> &'s input::IngredientImpl<C>,
        fields: C::Fields,
        revisions: C::Revisions,
        durabilities: C::Durabilities,
    ) -> Slotted<'s, 'b, C::Struct>
    where
        C: input::Configuration,
        C::Struct:
            input::Struct<Configuration = C> + SlotStruct<Resolved<'s> = input::Resolved<'s, C>>,
    {
        let ingredient = ingredient(self.zalsa);
        let (key, value) = ingredient.new_input_slot(
            self.zalsa,
            self.zalsa_local,
            fields,
            revisions,
            durabilities,
        );
        let id = key.as_id();
        Slotted {
            key: self.adopt_known(id),
            resolved: input::Resolved::new(
                crate::ingredient::Ingredient::ingredient_index(ingredient),
                value,
            ),
        }
    }

    /// The key of a slot that was made in this session's storage, whose table is looked for once.
    #[inline(always)]
    fn adopt_known<S: SalsaStructInDb>(&self, id: Id) -> Branded<'s, 'b, S> {
        Branded {
            id,
            table: self.zalsa.memo_table_for::<S>(id),
            _brand: Brand(PhantomData),
            _of: PhantomData,
        }
    }

    /// [`Self::adopt`] for a struct whose slot is kept too, which what is read of it is read from.
    #[inline]
    pub fn adopt_slot<S: SlotStruct>(&self, key: S) -> Slotted<'s, 'b, S> {
        let id = key.as_id();
        Slotted {
            key: self.adopt(key),
            resolved: S::resolve(self.zalsa, id),
        }
    }

    /// The database of the session, for what has no way in the session of its own (a tracked method,
    /// for one): it is the database the session was opened on, and is attached for as long.
    #[inline(always)]
    pub fn db(&self) -> &'s Db {
        self.db
    }

    /// The access to the thread's state, for what is read in the session.
    #[inline(always)]
    pub fn zalsa_local(&self) -> &'s ZalsaLocal {
        self.zalsa_local
    }
}
