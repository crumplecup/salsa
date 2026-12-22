#![allow(dead_code)]

use salsa::Database;


/// Various "knobs" and utilities used by tests to force
/// a certain behavior.
pub(crate) trait KnobsDatabase: Database {
    /// Signal that we are entering stage `stage`.
    fn signal(&self, stage: usize);

    /// Wait until we reach stage `stage` (no-op if we have already reached that stage).
    fn wait_for(&self, stage: usize);
}

/// Defines the database of a test: a test names what it uses, so the database is made in the test that uses them.
macro_rules! knobs {
    (jars($($jars:tt)*)) => {
    /// A database containing various "knobs" that can be used to customize how the queries
    /// behave on one specific thread. Note that this state is
    /// intentionally thread-local (apart from `signal`).
    #[salsa::db(jars($($jars)*))]
            struct Knobs {
        storage: salsa::Storage<Self>,

        /// A kind of flexible barrier used to coordinate execution across
        /// threads to ensure we reach various weird states.
        pub(crate) signal: $crate::sync::Arc<$crate::signal::Signal>,

        /// When this database is about to block, send this signal.
        signal_on_will_block: $crate::sync::Arc<$crate::sync::atomic::AtomicUsize>,

        /// When this database has set the cancellation flag, send this signal.
        signal_on_did_cancel: $crate::sync::Arc<$crate::sync::atomic::AtomicUsize>,
    }

    #[allow(dead_code)]
    impl Knobs {
        pub fn signal_on_did_cancel(&self, stage: usize) {
            self.signal_on_did_cancel.store(stage, $crate::sync::atomic::Ordering::Release);
        }

        pub fn signal_on_will_block(&self, stage: usize) {
            self.signal_on_will_block.store(stage, $crate::sync::atomic::Ordering::Release);
        }
    }

    impl Clone for Knobs {
        #[track_caller]
        fn clone(&self) -> Self {
            // To avoid mistakes, check that when we clone, we haven't customized this behavior yet
            assert_eq!(self.signal_on_will_block.load($crate::sync::atomic::Ordering::Acquire), 0);
            assert_eq!(self.signal_on_did_cancel.load($crate::sync::atomic::Ordering::Acquire), 0);
            Self {
                storage: self.storage.clone(),
                signal: self.signal.clone(),
                signal_on_will_block: self.signal_on_will_block.clone(),
                signal_on_did_cancel: self.signal_on_did_cancel.clone(),
            }
        }
    }

    impl Default for Knobs {
        fn default() -> Self {
            let signal = <$crate::sync::Arc<$crate::signal::Signal>>::default();
            let signal_on_will_block = $crate::sync::Arc::new($crate::sync::atomic::AtomicUsize::new(0));
            let signal_on_did_cancel = $crate::sync::Arc::new($crate::sync::atomic::AtomicUsize::new(0));

            Self {
                storage: salsa::Storage::new(Some(Box::new({
                    let signal = signal.clone();
                    let signal_on_will_block = signal_on_will_block.clone();
                    let signal_on_did_cancel = signal_on_did_cancel.clone();
                    move |_zalsa, event| match event.kind {
                        salsa::EventKind::WillBlockOn { .. } => {
                            signal.signal(signal_on_will_block.load($crate::sync::atomic::Ordering::Acquire));
                        }
                        salsa::EventKind::DidSetCancellationFlag => {
                            signal.signal(signal_on_did_cancel.load($crate::sync::atomic::Ordering::Acquire));
                        }
                        _ => {}
                    }
                }))),
                signal,
                signal_on_will_block,
                signal_on_did_cancel,
            }
        }
    }

    impl salsa::Database for Knobs {}

    impl $crate::setup::KnobsDatabase for Knobs {
        fn signal(&self, stage: usize) {
            self.signal.signal(stage);
        }

        fn wait_for(&self, stage: usize) {
            self.signal.wait_for(stage);
        }
    }

    };
}
pub(crate) use knobs;
