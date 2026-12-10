//! Pure authority & cryptography trusted computing base (TCB) for Summonr:
//! Ed25519 keys & PEM encryption, unified scope & meet lattice, signed org
//! charters, and pure principal chain-walk & authorization decision algebra.
//!
//! Zero filesystem access, zero SQLite, zero HTTP client, and zero OS FFI.

pub mod charter;
pub mod keys;
pub mod principal;
pub mod scope;
