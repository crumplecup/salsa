//! What a thread says of the query it is running: whose storage it is attached to, and its local state.
//!
//! No database is kept here, so nothing is erased: what a caller needs of the database it is given, and the thread's own state is all that
//! is looked up here. A debug print of a name, which has no database to be given, says the name's indices and not the ingredient's.
use crate::storage_layout::Jars;
use std::cell::Cell;
use std::ptr::NonNull;

use crate::nonce::Nonce;
use crate::zalsa::StorageNonce;
use crate::{Database, zalsa::Zalsa, zalsa_local::ZalsaLocal};

#[cfg(shuttle)]
crate::sync::thread_local! {
    /// The thread-local state salsa requires for a given thread
    static ATTACHED: Attached = Attached::new();
}

// shuttle's `thread_local` macro does not support const-initialization.
#[cfg(not(shuttle))]
crate::sync::thread_local! {
    /// The thread-local state salsa requires for a given thread
    static ATTACHED: Attached = const { Attached::new() }
}

#[cfg(feature = "persistence")]
std::thread_local! {
    /// The rows of the storage this thread is attached to (see [`attached_rows`]), made when the attachment is.
    static ATTACHED_ROWS: std::cell::RefCell<Option<std::sync::Arc<crate::rows::RowTable>>> =
        const { std::cell::RefCell::new(None) };
}

/// State that is specific to a single execution thread.
///
/// **Note also that all mutations to the database handle (and hence
/// to the local-state) must be undone during unwinding.**
struct Attached {
    /// The active attachment borrows the local storage of the database it is of.
    database: Cell<Option<Handle>>,
}

#[derive(Clone, Copy)]
struct Handle {
    local: NonNull<ZalsaLocal>,
    nonce: Nonce<StorageNonce>,
}

/// Clears an attachment installed on a previously empty thread.
struct RootGuard<'db>(&'db ZalsaLocal);

impl Drop for RootGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "persistence")]
        detach_root(self.0);
        #[cfg(not(feature = "persistence"))]
        {
            ATTACHED.with(|a| a.database.set(None));
            self.0.uncancel();
        }
    }
}

/// What ends an attachment that began on an empty thread, which is one copy for every query that
/// was called from outside of one.
#[cfg(feature = "persistence")]
#[inline(never)]
fn detach_root(local: &ZalsaLocal) {
    ATTACHED.with(|a| a.database.set(None));
    local.uncancel();
}

impl Attached {
    const fn new() -> Self {
        Self {
            database: Cell::new(None),
        }
    }

    /// Whether the thread is attached to the database that `local` is the storage of.
    #[cfg(feature = "persistence")]
    #[inline]
    fn is_attached_to(&self, local: &ZalsaLocal) -> bool {
        self.database
            .get()
            .is_some_and(|handle| std::ptr::eq(handle.local.as_ptr(), local))
    }

    #[inline]
    fn attach<'db, Db: Database>(
        &self,
        db: &'db Db,
        local: &'db ZalsaLocal,
    ) -> Option<RootGuard<'db>> {
        // HasStorage requires an owned Storage<Self>, and its ZalsaLocal is unique.
        // A borrowed local is never null, so one comparison covers an empty slot.
        let current = self
            .database
            .get()
            .map_or(std::ptr::null(), |handle| handle.local.as_ptr());
        if std::ptr::eq(current, local) {
            return None;
        }

        std::hint::cold_path();
        self.attach_unattached(db, local)
    }

    /// [`Self::attach`] once the thread is known not to be attached to `local`'s database: it may be
    /// attached to another, or to none.
    #[inline]
    fn attach_unattached<'db, Db: Database>(
        &self,
        db: &'db Db,
        local: &'db ZalsaLocal,
    ) -> Option<RootGuard<'db>> {
        if let Some(current) = self.database.get() {
            panic!(
                "Cannot change database mid-query. current: {:?}, new: {:?}",
                current.local,
                NonNull::from(local)
            );
        }
        self.database.set(Some(Handle {
            local: NonNull::from(local),
            nonce: db.zalsa().nonce(),
        }));
        #[cfg(feature = "persistence")]
        ATTACHED_ROWS.with(|rows| {
            rows.replace(Some(crate::rows::RowsIngredient::table_of(db.zalsa())));
        });
        Some(RootGuard(local))
    }

    #[inline]
    fn attach_allow_change<Db: Database, R>(&self, db: &Db, op: impl FnOnce() -> R) -> R {
        struct DbGuard<'s> {
            attached: &'s Attached,
            prev: Option<Handle>,
            #[cfg(feature = "persistence")]
            prev_rows: Option<std::sync::Arc<crate::rows::RowTable>>,
        }

        impl Drop for DbGuard<'_> {
            #[inline]
            fn drop(&mut self) {
                #[cfg(feature = "persistence")]
                ATTACHED_ROWS.with(|rows| rows.replace(self.prev_rows.take()));
                if let Some(current) = self.attached.database.replace(self.prev) {
                    // SAFETY: The database is borrowed for the duration of this scope.
                    unsafe { current.local.as_ref().uncancel() };
                }
            }
        }

        let local = db.zalsa_local();
        if self.is_attached_to_local(local) {
            return op();
        }

        let handle = Handle {
            local: NonNull::from(local),
            nonce: db.zalsa().nonce(),
        };
        let _guard = DbGuard {
            attached: self,
            prev: self.database.replace(Some(handle)),
            #[cfg(feature = "persistence")]
            prev_rows: ATTACHED_ROWS.with(|rows| {
                rows.replace(Some(crate::rows::RowsIngredient::table_of(db.zalsa())))
            }),
        };
        op()
    }

    #[inline]
    fn is_attached_to_local(&self, local: &ZalsaLocal) -> bool {
        self.database
            .get()
            .is_some_and(|handle| std::ptr::eq(handle.local.as_ptr(), local))
    }

    /// Access the local state of the attached database. Returns `None` if no database is attached.
    #[inline]
    fn with_local<R>(&self, op: impl FnOnce(&ZalsaLocal) -> R) -> Option<R> {
        let local = self.database.get()?.local;

        // SAFETY: We always attach the database in for the entire duration of a function,
        // so it cannot become "unattached" while this function is running.
        Some(op(unsafe { local.as_ref() }))
    }
}

/// Attach the database to the current thread and execute `op`.
/// Panics if a different database has already been attached.
#[inline]
pub fn attach<R, Db: Database>(db: &Db, op: impl FnOnce() -> R) -> R {
    let _guard = ATTACHED.with(|a| a.attach(db, db.zalsa_local()));
    op()
}

/// Attach a tracked function using the storage references needed by the query.
#[cfg(not(feature = "persistence"))]
#[inline(always)]
pub fn attach_query<'db, R, Db: Database>(
    db: &'db Db,
    op: impl FnOnce(&'db Zalsa<Db>, &'db ZalsaLocal) -> R,
) -> R {
    let (zalsa, local) = db.zalsas();
    let _guard = ATTACHED.with(|a| a.attach(db, local));
    op(zalsa, local)
}

/// Attach a tracked function using the storage references needed by the query.
///
/// Within a query the database is attached already, which is all that is looked at here: the rest is
/// out of line, so that it is not copied into every tracked function.
#[cfg(feature = "persistence")]
#[inline(always)]
pub fn attach_query<'db, R, Db: Database>(
    db: &'db Db,
    op: impl FnOnce(&'db Zalsa<Db>, &'db ZalsaLocal) -> R,
) -> R {
    let (zalsa, local) = db.zalsas();
    // The thread-local is read once: `attach_root` is given what was read.
    let _guard = ATTACHED.with(|a| {
        if a.is_attached_to(local) {
            None
        } else {
            attach_root(a, db, local)
        }
    });
    op(zalsa, local)
}

/// Attaches a thread that has no database.
#[cfg(feature = "persistence")]
#[inline(never)]
fn attach_root<'db, Db: Database>(
    attached: &Attached,
    db: &'db Db,
    local: &'db ZalsaLocal,
) -> Option<RootGuard<'db>> {
    attached.attach_unattached(db, local)
}

/// Attach the database to the current thread and execute `op`.
/// Allows a different database than currently attached. The original database
/// will be restored on return.
///
/// **Note:** Switching databases can cause bugs. If you do not intend to switch
/// databases, prefer [`attach`] which will panic if you accidentally do.
#[inline]
pub fn attach_allow_change<R, Db: Database>(db: &Db, op: impl FnOnce() -> R) -> R {
    ATTACHED.with(
        #[inline]
        |a| a.attach_allow_change(db, op),
    )
}

/// Access the local state of the database that is attached to this thread: the queries it is running. `None` if no database is attached.
#[inline]
pub fn with_attached_local<R>(op: impl FnOnce(&ZalsaLocal) -> R) -> Option<R> {
    ATTACHED.with(
        #[inline]
        |a| a.with_local(op),
    )
}

/// The nonce of the storage that is attached to this thread, if one is.
#[inline]
pub fn attached_nonce() -> Option<Nonce<StorageNonce>> {
    ATTACHED.with(
        #[inline]
        |a| a.database.get().map(|handle| handle.nonce),
    )
}

/// The rows of the storage that is attached to this thread, if one is: where a value that is decoded when it is read finds the rows it names.
#[cfg(feature = "persistence")]
pub(crate) fn attached_rows() -> Option<std::sync::Arc<crate::rows::RowTable>> {
    ATTACHED_ROWS.with(|rows| rows.borrow().clone())
}
