//! Offline ritual language: parser, validator, expression/template engine,
//! pure standard library (`data.*`), and `touchstone` eligibility checks.
//!
//! Zero filesystem access in production code, zero SQLite, zero HTTP client,
//! and zero runtime/config dependencies.

pub mod diff_scan;
pub mod ritual;
pub mod stdlib;
pub mod touchstone;
