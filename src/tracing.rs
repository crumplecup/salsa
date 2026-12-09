//! Wrappers around `tracing` macros.
//!
//! `DEBUG` and `TRACE` events are enabled only with the `detailed-trace` feature. This gating
//! applies only to events; spans must be gated at their call sites. The wrappers also avoid
//! inlining most tracing machinery into hot paths.

macro_rules! trace {
    ($($x:tt)*) => {{
        if cfg!(feature = "detailed-trace") {
            crate::tracing::event!(TRACE, $($x)*)
        }
    }};
}

macro_rules! warn_event {
    ($($x:tt)*) => {
        crate::tracing::event!(WARN, $($x)*)
    };
}

macro_rules! info {
    ($($x:tt)*) => {
        crate::tracing::event!(INFO, $($x)*)
    };
}

macro_rules! debug {
    ($($x:tt)*) => {{
        if cfg!(feature = "detailed-trace") {
            crate::tracing::event!(DEBUG, $($x)*)
        }
    }};
}

#[allow(unused_macros)]
macro_rules! debug_span {
    ($($x:tt)*) => {
        crate::tracing::span!(DEBUG, $($x)*)
    };
}

#[expect(unused_macros)]
macro_rules! info_span {
    ($($x:tt)*) => {
        crate::tracing::span!(INFO, $($x)*)
    };
}

macro_rules! event {
    ($level:ident, $($x:tt)*) => {{
        let event = {
            #[cold] #[inline(never)] || { ::tracing::event!(::tracing::Level::$level, $($x)*) }
        };

        if ::tracing::enabled!(::tracing::Level::$level) {
            event();
        }
    }};
}

#[allow(unused_macros)]
macro_rules! span {
    ($level:ident, $($x:tt)*) => {{
        let span = {
            #[cold] #[inline(never)] || { ::tracing::span!(::tracing::Level::$level, $($x)*) }
        };

        if ::tracing::enabled!(::tracing::Level::$level) {
            span()
        } else {
            ::tracing::Span::none()
        }
    }};
}

/// Whether diagnostic events at `$level` for `$target` are compiled in. Warnings always are.
/// Without `persistence`, the fork's other diagnostics exist only with `detailed-trace`, so that
/// upstream's events are the only ones a plain build checks for. With it, DEBUG and TRACE events
/// about salsa's own work (see `diag_of_salsa_work`) still need `detailed-trace`, as upstream's
/// do: they sit on hot paths such as making a tracked struct or backdating a memo.
macro_rules! diag_compiled {
    (WARN, $target:tt) => {
        true
    };
    (DEBUG, $target:tt) => {
        cfg!(feature = "detailed-trace")
            || (cfg!(feature = "persistence") && !crate::tracing::diag_of_salsa_work!($target))
    };
    (TRACE, $target:tt) => {
        crate::tracing::diag_compiled!(DEBUG, $target)
    };
    ($level:ident, $target:tt) => {
        cfg!(any(feature = "persistence", feature = "detailed-trace"))
    };
}

/// Whether `$target` names salsa's own work, which happens without persistence too, rather than
/// what persistence does.
macro_rules! diag_of_salsa_work {
    ("salsa::backdate") => {
        true
    };
    ("salsa::create") => {
        true
    };
    ("salsa::discard") => {
        true
    };
    ("salsa::eviction") => {
        true
    };
    ("salsa::read") => {
        true
    };
    ("salsa::write") => {
        true
    };
    ($target:tt) => {
        false
    };
}

/// Whether a subscriber wants diagnostics at `$level` for `$target`; false when they are not
/// compiled in, so that work done only to say something is left out with the saying. Only the
/// global level filter, one load, is checked inline: asking the subscriber about the target takes
/// a registered callsite, whose machinery is outlined, as an event's is.
macro_rules! diag_enabled {
    ($level:ident, target: $target:tt) => {
        crate::tracing::diag_compiled!($level, $target)
            && ::tracing::level_enabled!(::tracing::Level::$level)
            && {
                #[inline(never)]
                || ::tracing::enabled!(target: $target, ::tracing::Level::$level)
            }()
    };
}

/// A diagnostic event with a target a user can enable. As with the wrappers above, its
/// machinery is outlined and cold, so that a hot function carries only the check.
macro_rules! diag {
    ($level:ident, target: $target:tt, $($x:tt)*) => {{
        let event = {
            #[cold]
            #[inline(never)]
            || ::tracing::event!(target: $target, ::tracing::Level::$level, $($x)*)
        };
        // The event asks the subscriber about its target itself.
        if crate::tracing::diag_compiled!($level, $target)
            && ::tracing::level_enabled!(::tracing::Level::$level)
        {
            event();
        }
    }};
}

#[expect(unused_imports)]
pub(crate) use {debug, debug_span, event, info, info_span, span, trace, warn_event as warn};
pub(crate) use {diag, diag_compiled, diag_enabled, diag_of_salsa_work};
