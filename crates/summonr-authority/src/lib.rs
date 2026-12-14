//! Pure authority & cryptography trusted computing base (TCB) for Summonr:
//! Ed25519 keys & PEM encryption, unified scope & meet lattice, signed org
//! charters, pure principal chain-walk & authorization decision algebra, and the
//! Biba integrity lattice with robust declassification (`biba`).
//!
//! Zero filesystem access, zero SQLite, zero HTTP client, and zero OS FFI.

pub mod biba;
pub mod charter;
pub mod keys;
pub mod principal;
pub mod scope;
