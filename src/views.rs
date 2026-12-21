use std::{
    any::{Any, TypeId},
    marker::PhantomData,
    mem,
    ptr::NonNull,
};

use crate::{Database, database::RawDatabase};

/// Borrow a registered view of this database, or return `None` if it is unregistered.
///
/// The view registry and the erased pointer are obtained from the same database
/// borrow, so callers cannot pair a downcaster with a different database type.
#[cfg(feature = "persistence")]
pub fn try_view<View: ?Sized + Any>(db: &dyn Database) -> Option<&View> {
    let caster = db.zalsa().views().try_downcaster_for::<View>()?;
    caster.try_downcast(db)
}

/// A `Views` struct is associated with some specific database type
/// (a `DatabaseImpl<U>` for some existential `U`). It contains functions
/// to downcast to `dyn DbView` for various traits `DbView` via this specific
/// database type.
/// None of these types are known at compilation time, they are all checked
/// dynamically through `TypeId` magic.
pub struct Views {
    view_casters: boxcar::Vec<Registered>,
}

/// The registry of views of a storage of the database type `Db`, which only a `Storage<Db>` has (see
/// [`Storage::views_of`](crate::storage::Storage)): so that a cast registered in it is of `Db`, which no check says and no panic can
/// refuse.
pub struct ViewsOf<'z, Db> {
    views: &'z Views,
    of: PhantomData<fn() -> Db>,
}

impl<'z, Db: Database> ViewsOf<'z, Db> {
    /// The views of a storage that was made for `Db`: the only caller is the storage's.
    pub(crate) fn of_storage(views: &'z Views) -> Self {
        Self {
            views,
            of: PhantomData,
        }
    }

    /// Add a new downcaster to `dyn DbView`, usually an ordinary trait coercion such as
    /// `|db| db`. The coercion borrows the database, so the view cannot outlive it.
    ///
    /// ```compile_fail
    /// // A raw-pointer cast cannot be registered: it could fabricate a view.
    /// fn register<Db: salsa::Database>(db: &Db) {
    ///     let cast: fn(std::ptr::NonNull<u32>) -> std::ptr::NonNull<u32> = |pointer| pointer;
    ///     salsa::plumbing::views(db).add::<u32>(cast);
    /// }
    /// ```
    pub fn add<DbView: ?Sized + Any>(
        self,
        func: for<'db> fn(&'db Db) -> &'db DbView,
    ) -> DatabaseDownCaster<DbView> {
        self.views.add::<Db, DbView>(func)
    }

    /// The downcaster to `dyn DbView` if one has been registered, and `None` if not.
    pub fn try_downcaster_for<DbView: ?Sized + Any>(
        &self,
    ) -> Option<&'z DatabaseDownCaster<DbView>> {
        self.views.try_downcaster_for::<DbView>()
    }

    /// The downcaster to `dyn DbView`.
    ///
    /// # Panics
    ///
    /// If none has been registered.
    pub fn downcaster_for<DbView: ?Sized + Any>(&self) -> &'z DatabaseDownCaster<DbView> {
        self.views.downcaster_for::<DbView>()
    }
}

/// A cast, with the type that it casts to beside it: looking up a cast of a type compares that, and does not
/// call the cast's metadata for each cast that there is, which is what verifying an edge does.
#[derive(Copy, Clone, Debug)]
struct Registered {
    target_type_id: TypeId,
    caster: ViewCaster,
}

impl Registered {
    /// A registered cast of `Concrete` to `DbView`, and the typed caster of it: the one that was made is what is given, so nothing finds it
    /// again afterwards.
    fn new<Concrete: 'static, DbView: ?Sized + Any>(
        func: ViewCoercion<Concrete, DbView>,
    ) -> (Self, DatabaseDownCaster<DbView>) {
        let (caster, typed) = ViewCaster::new::<Concrete, DbView>(func);
        (
            Self {
                target_type_id: TypeId::of::<DbView>(),
                caster,
            },
            typed,
        )
    }

    /// This cast as the cast of `DbView`, when `DbView` is what it casts to.
    ///
    /// The type that was registered is compared here, beside the one place that relies on it, so
    /// that no caller has anything to promise.
    #[inline]
    fn typed<DbView: ?Sized + Any>(&self) -> Option<&DatabaseDownCaster<DbView>> {
        if self.target_type_id != TypeId::of::<DbView>() {
            return None;
        }
        // SAFETY: `target_type_id` is that of the `DbView` that `Registered::new` was given the
        // coercion for, and it is the only thing that sets it with the caster.
        Some(unsafe { self.caster.typed::<DbView>() })
    }
}

#[cfg(feature = "persistence")]
impl Clone for Views {
    fn clone(&self) -> Self {
        let view_casters = boxcar::Vec::new();
        for (_, registered) in self.view_casters.iter() {
            view_casters.push(*registered);
        }
        Self { view_casters }
    }
}

/// What of a view caster is asked about when views are registered and looked up, and not when a view is
/// cast.
#[derive(Copy, Clone)]
struct ViewMeta {
    /// The concrete database type accepted by the erased function, which checked downcasts
    /// compare with. Only `persistence` downcasts a database it was not handed with its view.
    #[cfg(feature = "persistence")]
    source_type_id: TypeId,

    /// The name of the target type `dyn DbView` that we can cast to.
    type_name: &'static str,
}

/// The cast is all that every query asks, each time it runs, and each query has its own copy: what
/// describes it is out of line, so that the copy is two words and not seven.
#[derive(Copy, Clone)]
struct ViewCaster {
    /// Type-erased function pointer that downcasts to `dyn DbView`.
    cast: ErasedDatabaseDownCasterSig,

    /// What describes the cast.
    meta: fn() -> ViewMeta,
}

/// A safe view coercion. Its signature ties the view to the borrow of the concrete database,
/// so registration needs no further proof than the type system's.
type ViewCoercion<Concrete, DbView> = for<'db> fn(&'db Concrete) -> &'db DbView;

impl ViewCaster {
    fn new<Concrete: 'static, DbView: ?Sized + Any>(
        func: ViewCoercion<Concrete, DbView>,
    ) -> (ViewCaster, DatabaseDownCaster<DbView>) {
        // SAFETY: Function pointers are ABI-compatible when their arguments and returns are.
        // `RawDatabase` is a transparent `NonNull<()>`, compatible with `&Concrete` because both
        // are thin pointers, and `NonNull<DbView>` is compatible with `&DbView`. Callers pass a
        // pointer to a live `Concrete`, valid for shared access for the returned view's lifetime.
        let caster = unsafe {
            mem::transmute::<ViewCoercion<Concrete, DbView>, DatabaseDownCasterSig<DbView>>(func)
        };
        let erased = ViewCaster {
            meta: || ViewMeta {
                #[cfg(feature = "persistence")]
                source_type_id: TypeId::of::<Concrete>(),
                type_name: std::any::type_name::<DbView>(),
            },
            // SAFETY: We are type erasing for storage, taking care of unerasing before we call
            // the function pointer.
            cast: unsafe {
                mem::transmute::<DatabaseDownCasterSig<DbView>, ErasedDatabaseDownCasterSig>(caster)
            },
        };
        // The typed caster is this very cast, which is of `DbView`: said here, where both are made, and not found again by its type.
        let typed = DatabaseDownCaster(*erased.cached(), PhantomData);
        (erased, typed)
    }
}

type ErasedDatabaseDownCasterSig = unsafe fn(RawDatabase<'_>) -> NonNull<()>;
type DatabaseDownCasterSig<DbView> = unsafe fn(RawDatabase<'_>) -> NonNull<DbView>;

/// What a query ingredient caches of a [`ViewCaster`]. Only `Views` needs the target type ID and
/// name, so without `persistence` that is just the function pointer. A checked downcast compares the
/// source type too, which the metadata has, so a build with `persistence` caches that as well.
#[cfg(feature = "persistence")]
type Cached = ViewCaster;
#[cfg(not(feature = "persistence"))]
type Cached = ErasedDatabaseDownCasterSig;

impl ViewCaster {
    #[cfg(feature = "persistence")]
    fn cached(&self) -> &Cached {
        self
    }

    #[cfg(not(feature = "persistence"))]
    fn cached(&self) -> &Cached {
        &self.cast
    }

    /// This caster as the typed caster of `DbView`.
    ///
    /// # Safety
    ///
    /// The caster must have been registered for `DbView`.
    unsafe fn typed<DbView: ?Sized>(&self) -> &DatabaseDownCaster<DbView> {
        // SAFETY: `DatabaseDownCaster` is transparent over `Cached`, and the caller says what it casts to.
        unsafe { &*(self.cached() as *const Cached).cast::<DatabaseDownCaster<DbView>>() }
    }
}

/// A typed view of the cast function.
#[repr(transparent)]
pub struct DatabaseDownCaster<DbView: ?Sized>(Cached, PhantomData<fn() -> DbView>);

impl<DbView: ?Sized> Copy for DatabaseDownCaster<DbView> {}
impl<DbView: ?Sized> Clone for DatabaseDownCaster<DbView> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<DbView: ?Sized + Any> DatabaseDownCaster<DbView> {
    /// Borrow this view if `db` has the concrete type registered for this caster.
    /// The returned view cannot outlive the supplied database borrow.
    ///
    /// ```compile_fail
    /// use salsa::{Database, plumbing::DatabaseDownCaster};
    /// fn escape(caster: &DatabaseDownCaster<dyn Database>, db: &dyn Database)
    ///     -> &'static dyn Database
    /// {
    ///     caster.try_downcast(db).unwrap()
    /// }
    /// ```
    #[cfg(feature = "persistence")]
    #[inline]
    pub fn try_downcast<'db>(&self, db: &'db dyn Database) -> Option<&'db DbView> {
        if db.type_id() != (self.0.meta)().source_type_id {
            return None;
        }
        // SAFETY: The concrete source type was checked before erasing the borrow.
        // Registered coercions preserve its lifetime and provenance by their signature.
        Some(unsafe { self.downcast_unchecked(db.into()) })
    }

    /// Downcast `db` to `DbView`.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `db` is of the correct type.
    #[inline]
    pub(crate) unsafe fn downcast_unchecked<'db>(&self, db: RawDatabase<'db>) -> &'db DbView {
        // SAFETY: The caller must ensure that `db` is of the correct type.
        // The returned pointer is live for `'db` due to construction of the downcaster functions.
        unsafe { (self.unerased_downcaster())(db).as_ref() }
    }

    #[cfg(feature = "persistence")]
    #[inline]
    fn erased(&self) -> ErasedDatabaseDownCasterSig {
        self.0.cast
    }

    #[cfg(not(feature = "persistence"))]
    #[inline]
    fn erased(&self) -> ErasedDatabaseDownCasterSig {
        self.0
    }

    #[inline]
    fn unerased_downcaster(&self) -> DatabaseDownCasterSig<DbView> {
        // SAFETY: The type-erased function pointer is guaranteed to be ABI compatible for `DbView`
        unsafe {
            mem::transmute::<ErasedDatabaseDownCasterSig, DatabaseDownCasterSig<DbView>>(
                self.erased(),
            )
        }
    }
}

impl Views {
    pub(crate) fn new<Db: Database>() -> Self {
        let view_casters = boxcar::Vec::new();
        view_casters.push(Registered::new::<Db, dyn Database>(|db| db).0);
        Self { view_casters }
    }

    /// Adds the downcaster to `dyn DbView` of the database type `Concrete`, which these views were created for: said by [`ViewsOf`], the
    /// only caller.
    fn add<Concrete: 'static, DbView: ?Sized + Any>(
        &self,
        func: for<'db> fn(&'db Concrete) -> &'db DbView,
    ) -> DatabaseDownCaster<DbView> {
        if let Some(caster) = self.try_downcaster_for::<DbView>() {
            return *caster;
        }

        let (registered, caster) = Registered::new::<Concrete, DbView>(func);
        self.view_casters.push(registered);
        caster
    }

    /// The downcaster to `dyn DbView` if one has been registered, and `None` if not.
    pub fn try_downcaster_for<DbView: ?Sized + Any>(&self) -> Option<&DatabaseDownCaster<DbView>> {
        self.view_casters
            .iter()
            .find_map(|(_, registered)| registered.typed::<DbView>())
    }

    /// Retrieve an downcaster function to `dyn DbView`.
    ///
    /// # Panics
    ///
    /// If the underlying type of `db` is not the same as the database type this downcasts was created for.
    pub fn downcaster_for<DbView: ?Sized + Any>(&self) -> &DatabaseDownCaster<DbView> {
        let mut index = 0;
        while let Some(registered) = self.view_casters.get(index) {
            if let Some(caster) = registered.typed::<DbView>() {
                return caster;
            }
            index += 1;
        }

        panic!(
            "No downcaster registered for type `{}` in `Views`",
            std::any::type_name::<DbView>(),
        );
    }
}

impl std::fmt::Debug for Views {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Views")
            .field("view_casters", &self.view_casters)
            .finish()
    }
}

impl std::fmt::Debug for ViewCaster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("DynViewCaster")
            .field(&(self.meta)().type_name)
            .finish()
    }
}
