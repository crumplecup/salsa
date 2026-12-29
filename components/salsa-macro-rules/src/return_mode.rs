/// Generate the expression for the return type, depending on the return mode defined in `salsa_macros::options::Options::returns`
///
/// Used when generating field getters.
#[macro_export]
macro_rules! return_mode_expression {
    (
        (copy, $maybe_default:ident),
        $field_ty:ty,
        $field_ref_expr:expr,
    ) => {
        *$field_ref_expr
    };

    (
        (clone, $maybe_default:ident),
        $field_ty:ty,
        $field_ref_expr:expr,
    ) => {
        ::core::clone::Clone::clone($field_ref_expr)
    };

    (
        (ref, $maybe_default:ident),
        $field_ty:ty,
        $field_ref_expr:expr,
    ) => {
        $field_ref_expr
    };

    (
        (deref, $maybe_default:ident),
        $field_ty:ty,
        $field_ref_expr:expr,
    ) => {
        ::core::ops::Deref::deref($field_ref_expr)
    };

    (
        (as_ref, $maybe_default:ident),
        $field_ty:ty,
        $field_ref_expr:expr,
    ) => {
        ::salsa::SalsaAsRef::as_ref($field_ref_expr)
    };

    (
        (as_deref, $maybe_default:ident),
        $field_ty:ty,
        $field_ref_expr:expr,
    ) => {
        ::salsa::SalsaAsDeref::as_deref($field_ref_expr)
    };
}

#[macro_export]
macro_rules! return_mode_ty {
    (
        (copy, $maybe_default:ident),
        $db_lt:lifetime,
        $field_ty:ty
    ) => {
        $field_ty
    };

    (
        (clone, $maybe_default:ident),
        $db_lt:lifetime,
        $field_ty:ty
    ) => {
        $field_ty
    };

    (
        (ref, $maybe_default:ident),
        $db_lt:lifetime,
        $field_ty:ty
    ) => {
        & $db_lt $field_ty
    };

    (
        (deref, $maybe_default:ident),
        $db_lt:lifetime,
        $field_ty:ty
    ) => {
        & $db_lt <$field_ty as ::core::ops::Deref>::Target
    };

    (
        (as_ref, $maybe_default:ident),
        $db_lt:lifetime,
        $field_ty:ty
    ) => {
        <$field_ty as ::salsa::SalsaAsRef>::AsRef<$db_lt>
    };

    (
        (as_deref, $maybe_default:ident),
        $db_lt:lifetime,
        $field_ty:ty
    ) => {
        <$field_ty as ::salsa::SalsaAsDeref>::AsDeref<$db_lt>
    };
}

/// What a fetch of a tracked function gives: the value as the return mode gives it, or the error.
#[macro_export]
macro_rules! fetched_ty {
    ($mode:tt, $db_lt:lifetime, $output_ty:ty) => {
        ::core::result::Result<
            $crate::return_mode_ty!($mode, $db_lt, <$output_ty as ::salsa::Fallible>::Value),
            <$output_ty as ::salsa::Fallible>::Error,
        >
    };
}

/// A fetched result, as [`fetched_ty`] says it.
#[macro_export]
macro_rules! fetched_expression {
    ($mode:tt, $output_ty:ty, $result:ident) => {
        match ::salsa::Fallible::parts($result) {
            ::core::result::Result::Ok(value) => {
                ::core::result::Result::Ok($crate::return_mode_expression!(
                    $mode,
                    <$output_ty as ::salsa::Fallible>::Value,
                    value,
                ))
            }
            ::core::result::Result::Err(error) => {
                ::core::result::Result::Err(::core::clone::Clone::clone(error))
            }
        }
    };
}
