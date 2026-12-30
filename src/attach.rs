//! What a thread says of the query it is running: whose storage it is attached to.
//!
//! No database and no state is kept here, so nothing is erased and nothing aliases what a query holds: a number that says which handle is
//! attached is all there is. A debug print of a name, which has no database to be given, says the name's indices and not the ingredient's.
use crate::zalsa_local::{CancellationToken, Local};
use std::cell::Cell;

use crate::{Database, zalsa::Zalsa};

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

/// Which database handle the thread is attached to.
///
/// **Note also that all mutations to the database handle (and hence
/// to the local-state) must be undone during unwinding.**
struct Attached {
    /// The identity of the handle that is attached (its cancellation token's), which is nothing that can be read through.
    database: Cell<Option<usize>>,
}

/// Clears an attachment installed on a previously empty thread.
struct RootGuard<'db>(&'db CancellationToken);

impl Drop for RootGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "persistence")]
        detach_root(self.0);
        #[cfg(not(feature = "persistence"))]
        {
            ATTACHED.with(|a| a.database.set(None));
            self.0.reset();
        }
    }
}

/// What ends an attachment that began on an empty thread, which is one copy for every query that
/// was called from outside of one.
#[cfg(feature = "persistence")]
#[inline(never)]
fn detach_root(token: &CancellationToken) {
    ATTACHED.with(|a| a.database.set(None));
    token.reset();
}

impl Attached {
    const fn new() -> Self {
        Self {
            database: Cell::new(None),
        }
    }

    /// Whether the thread is attached to the handle that `token` is of.
    #[inline]
    fn is_attached_to(&self, token: &CancellationToken) -> bool {
        self.database.get() == Some(token.identity())
    }

    #[inline]
    fn attach<'db>(&self, token: &'db CancellationToken) -> Option<RootGuard<'db>> {
        if self.is_attached_to(token) {
            return None;
        }

        std::hint::cold_path();
        self.attach_unattached(token)
    }

    /// [`Self::attach`] once the thread is known not to be attached to `token`'s handle: it may be
    /// attached to another, or to none.
    #[inline]
    fn attach_unattached<'db>(&self, token: &'db CancellationToken) -> Option<RootGuard<'db>> {
        if let Some(current) = self.database.get() {
            panic!(
                "Cannot change database mid-query. current: {current:#x}, new: {:#x}",
                token.identity()
            );
        }
        self.database.set(Some(token.identity()));
        Some(RootGuard(token))
    }

    #[inline]
    fn attach_allow_change<R>(&self, token: &CancellationToken, op: impl FnOnce() -> R) -> R {
        struct DbGuard<'s> {
            attached: &'s Attached,
            token: &'s CancellationToken,
            prev: Option<usize>,
        }

        impl Drop for DbGuard<'_> {
            #[inline]
            fn drop(&mut self) {
                self.attached.database.set(self.prev);
                self.token.reset();
            }
        }

        if self.is_attached_to(token) {
            return op();
        }

        let _guard = DbGuard {
            attached: self,
            token,
            prev: self.database.replace(Some(token.identity())),
        };
        op()
    }
}

/// Attach the database to the current thread and execute `op`.
/// Panics if a different database has already been attached.
#[inline]
pub fn attach<R, Db: Database>(db: &Db, op: impl FnOnce() -> R) -> R {
    let _guard = ATTACHED.with(|a| a.attach(db.zalsa_local().cancelled()));
    op()
}

/// Attach a tracked function using the storage references needed by the query.
#[cfg(not(feature = "persistence"))]
#[inline(always)]
pub fn attach_query<'db, R, Db: Database>(
    db: &'db Db,
    op: impl FnOnce(&'db Zalsa<Db>, Local<'db, Db>) -> R,
) -> R {
    let (zalsa, local) = db.zalsas();
    let _guard = ATTACHED.with(|a| a.attach(local.cancelled()));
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
    op: impl FnOnce(&'db Zalsa<Db>, Local<'db, Db>) -> R,
) -> R {
    let (zalsa, local) = db.zalsas();
    // The thread-local is read once: `attach_root` is given what was read.
    let _guard = ATTACHED.with(|a| {
        if a.is_attached_to(local.cancelled()) {
            None
        } else {
            attach_root(a, local.cancelled())
        }
    });
    op(zalsa, local)
}

/// Attaches a thread that has no database.
#[cfg(feature = "persistence")]
#[inline(never)]
fn attach_root<'db>(attached: &Attached, token: &'db CancellationToken) -> Option<RootGuard<'db>> {
    attached.attach_unattached(token)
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
        |a| a.attach_allow_change(db.zalsa_local().cancelled(), op),
    )
}
