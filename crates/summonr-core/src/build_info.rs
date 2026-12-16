//! The running binary's build label, as the CLI reports it (`0.6.0+1a2b3c4d5e6f`,
//! or `0.6.0-dev+1a2b3c4d5e6f.dirty`). The `summonr` binary sets it at startup
//! from what its build script recorded; anything else (tests, other embedders)
//! sees `<crate version>+unknown`.

use std::sync::OnceLock;

static LABEL: OnceLock<String> = OnceLock::new();

/// Set once, before any core or database work. Later calls are ignored.
pub fn set_label(label: String) {
    let _ = LABEL.set(label);
}

pub fn label() -> String {
    LABEL
        .get()
        .cloned()
        .unwrap_or_else(|| format!("{}+unknown", env!("CARGO_PKG_VERSION")))
}
