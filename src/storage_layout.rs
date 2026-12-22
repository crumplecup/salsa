//! The ingredients of a database as a type: what the database names, in the order of their indices.
//!
//! A [`Jars`] is a struct of the typed ingredients of the jars a database names. Nothing is erased: an index that is data is
//! resolved by a `match` that the layout's macro writes, and what a type fixes (a jar's place) is a constant.

/// The ingredients of one database, as the types they are.
pub trait Jars: Send + Sync + Sized + 'static {}
