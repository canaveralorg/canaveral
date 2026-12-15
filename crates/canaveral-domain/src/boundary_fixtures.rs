//! Negative-compile fixtures for the crate's module boundaries.
//!
//! This module exists only under `cfg(doctest)` and holds doc comments only.
//! Each fixture is a `compile_fail` block that reaches a private path, paired
//! with a twin plain block that reaches the permitted path. Stable rustdoc
//! does not check error codes, so the twin proves that the failure comes from
//! privacy and not from a typo or a missing item.
//!
//! Later owner units add their fixtures here, one heading per boundary, in the
//! same shape.
//!
//! # Persistence facade
//!
//! Storage reaches the record layout through the persistence facade, never
//! through the private `apply` module.
//!
//! ```compile_fail
//! use canaveral_domain::apply::Transaction;
//! ```
//!
//! ```
//! use canaveral_domain::persistence::Transaction;
//! ```
//!
//! # Record layout at the crate root
//!
//! The crate root does not re-export the record layout. Code outside the
//! domain names it through the persistence facade.
//!
//! ```compile_fail
//! use canaveral_domain::RecordKey;
//! ```
//!
//! ```
//! use canaveral_domain::persistence::RecordKey;
//! ```
