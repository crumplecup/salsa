/// What a query gives, asked of a database that may be cancelled: the cancellation is the error. The keys are structs of the
/// database, which the session admits.
macro_rules! ask_cancellable {
    ($outside:expr, $db:expr, $query:ident $(, $key:expr)*) => {
        // The value is taken once the session says it was not cancelled: a cancelled read gives an error.
        $outside.session($db, |session| {
            $query::in_session(session $(, session.attach($key).unwrap())*)
                .map(|value| value.to_owned())
        })
        .map(|got| got.unwrap())
    };
}

/// What a query gives, asked of a database. A thread that is cancelled, or that blocked on a query that panicked, unwinds as the
/// query does.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident $(, $key:expr)*) => {
        match ask_cancellable!($outside, $db, $query $(, $key)*) {
            Ok(value) => value,
            Err(cancelled) => std::panic::resume_unwind(Box::new(cancelled)),
        }
    };
}

/// A new struct, as the database holds it.
macro_rules! make {
    ($outside:expr, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

#[path = "../common/process.rs"]
mod process;
mod setup;
mod signal;

mod cancellation_in_fixpoint;
mod cancellation_token_cycle_nested;
mod cancellation_token_multi_blocked;
mod cancellation_token_recomputes;
mod cycle_a_t1_b_t2;
mod cycle_a_t1_b_t2_fallback;
mod cycle_ab_peeping_c;
mod cycle_iteration_mismatch;
mod cycle_merge_after_panic;
mod cycle_nested_deep;
mod cycle_nested_deep_conditional;
mod cycle_nested_deep_conditional_changed;
mod cycle_nested_deep_panic;
mod cycle_nested_three_threads;
mod cycle_nested_three_threads_changed;
mod cycle_panic;
mod cycle_provisional_depending_on_itself;
mod cycle_transfer_owner_panic;
mod lru_eviction_cancels_cycle;
mod memo_table_first_insert;
mod memo_table_promotion;

#[cfg(not(shuttle))]
pub(crate) mod sync {
    pub use std::sync::*;
    pub use std::thread;

    pub fn check(f: impl Fn() + Send + Sync + 'static) {
        f();
    }
}

#[cfg(shuttle)]
pub(crate) mod sync {
    pub use shuttle::sync::*;
    pub use shuttle::thread;

    pub fn check(f: impl Fn() + Send + Sync + 'static) {
        let mut config = shuttle::Config::default();
        config.stack_size = 1024 * 1024;
        let scheduler = shuttle::scheduler::PctScheduler::new(50, 2500);
        shuttle::Runner::new(scheduler, config).run(f);
    }
}

pub(crate) use setup::*;
