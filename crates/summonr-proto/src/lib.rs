//! Pure protocol, schema, framing, cancellation, outcome, and utility primitives
//! shared across Summonr crates (no filesystem, SQLite, or HTTP client dependencies).

pub mod cancel;
pub mod config;
pub mod efference;
pub mod ipc_frame;
pub mod outcome;
pub mod schema;
pub mod tool;
pub mod util;
pub mod window_design;
