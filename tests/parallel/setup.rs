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

/// The sink of the knobs database: it signals the stages that the events mark.
pub(crate) struct Signals {
    pub(crate) signal: crate::sync::Arc<crate::signal::Signal>,
    pub(crate) on_will_block: crate::sync::Arc<crate::sync::atomic::AtomicUsize>,
    pub(crate) on_did_cancel: crate::sync::Arc<crate::sync::atomic::AtomicUsize>,
}

impl<Db> salsa::EventSink<Db> for Signals {
    fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: Database,
    {
        match event.kind {
            salsa::EventKind::WillBlockOn { .. } => {
                self.signal.signal(
                    self.on_will_block
                        .load(crate::sync::atomic::Ordering::Acquire),
                );
            }
            salsa::EventKind::DidSetCancellationFlag => {
                self.signal.signal(
                    self.on_did_cancel
                        .load(crate::sync::atomic::Ordering::Acquire),
                );
            }
            _ => {}
        }
    }
}

/// Defines the database of a test: a test names what it uses, so the database is made in the test that uses them.
macro_rules! knobs {
    (jars($($jars:tt)*)) => {
    /// A database containing various "knobs" that can be used to customize how the queries
    /// behave on one specific thread. Note that this state is
    /// intentionally thread-local (apart from `signal`).
    #[salsa::db(jars($($jars)*), events($crate::setup::Signals))]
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

    impl Knobs {
        pub(crate) fn open() -> (Self, salsa::Outside<Self>) {
            let signal = <$crate::sync::Arc<$crate::signal::Signal>>::default();
            let signal_on_will_block = $crate::sync::Arc::new($crate::sync::atomic::AtomicUsize::new(0));
            let signal_on_did_cancel = $crate::sync::Arc::new($crate::sync::atomic::AtomicUsize::new(0));

            let (storage, outside) = salsa::Storage::open_with($crate::setup::Signals {
                signal: signal.clone(),
                on_will_block: signal_on_will_block.clone(),
                on_did_cancel: signal_on_did_cancel.clone(),
            });
            let db = Self {
                storage,
                signal,
                signal_on_will_block,
                signal_on_did_cancel,
            };
            (db, outside)
        }
    }

    impl Default for Knobs {
        fn default() -> Self {
            Self::open().0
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
