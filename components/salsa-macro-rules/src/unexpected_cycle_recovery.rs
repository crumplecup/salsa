// Macro that generates the body of the cycle recovery function
// for the case where no cycle recovery is possible. This has to be
// a macro because it can take a variadic number of arguments.
#[macro_export]
macro_rules! unexpected_cycle_recovery {
    ($db:ident, $cycle:ident, $last_provisional_value:ident, $new_value:ident, $($other_inputs:ident),*) => {{
        let (_db, _cycle, _last_provisional_value) = ($db, $cycle, $last_provisional_value);
        // Bind rather than `drop`: inputs without destructors would trigger `clippy::drop_non_drop`.
        let _ = ($($other_inputs,)*);
        $new_value
    }};
}
