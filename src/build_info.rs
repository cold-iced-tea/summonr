//! What this binary was built from (see `build.rs`).

/// Crate version, e.g. `0.6.0`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Full git commit SHA, or `unknown` when built outside a git checkout.
pub const SHA: &str = env!("SUMMONR_BUILD_SHA");
/// `release` or `dev`.
pub const CHANNEL: &str = env!("SUMMONR_BUILD_CHANNEL");
pub const DIRTY: bool = matches!(env!("SUMMONR_BUILD_DIRTY").as_bytes(), b"1");
/// Why this is a dev build (empty for a release build).
pub const DEV_REASON: &str = env!("SUMMONR_BUILD_DEV_REASON");
/// The source checkout this binary was built from.
pub const SOURCE_DIR: &str = env!("CARGO_MANIFEST_DIR");

/// A marker kept in the binary so `summonr doctor` can read another copy's
/// build without executing it. Fields: version, sha, channel, dirty, schema.
#[used]
pub static MARKER: &str = concat!(
    "\0summonr-build-info:",
    env!("CARGO_PKG_VERSION"),
    ";",
    env!("SUMMONR_BUILD_SHA"),
    ";",
    env!("SUMMONR_BUILD_CHANNEL"),
    ";",
    env!("SUMMONR_BUILD_DIRTY"),
    ";",
    "\0"
);

pub fn is_release() -> bool {
    CHANNEL == "release"
}

pub fn short_sha() -> &'static str {
    if SHA.len() >= 12 { &SHA[..12] } else { SHA }
}

/// The build label recorded in the database and shown in errors:
/// `0.6.0+1a2b3c4d5e6f` for a release, `0.6.0-dev+1a2b3c4d5e6f.dirty` otherwise.
pub fn label() -> String {
    let mut out = String::from(VERSION);
    if !is_release() {
        out.push_str("-dev");
    }
    out.push('+');
    out.push_str(short_sha());
    if DIRTY {
        out.push_str(".dirty");
    }
    out
}

/// `summonr --version` text.
pub fn version_line(schema: i64) -> String {
    let mut s = format!("summonr {VERSION}");
    if !is_release() {
        s.push_str("-dev");
    }
    s.push_str(&format!(" ({}", short_sha()));
    if DIRTY {
        s.push_str(", dirty");
    }
    s.push_str(&format!(", schema {schema}"));
    if !is_release() && !DEV_REASON.is_empty() {
        s.push_str(&format!("; dev build: {DEV_REASON}"));
    }
    s.push(')');
    s
}

pub fn json(schema: i64) -> serde_json::Value {
    serde_json::json!({
        "name": "summonr",
        "version": VERSION,
        "sha": SHA,
        "dirty": DIRTY,
        "channel": CHANNEL,
        "dev_reason": if DEV_REASON.is_empty() { serde_json::Value::Null } else { DEV_REASON.into() },
        "schema": schema,
        "layout": "generation",
        "build": label(),
    })
}

/// A build read from another binary's bytes (see [`MARKER`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Embedded {
    pub version: String,
    pub sha: String,
    pub channel: String,
    pub dirty: bool,
}

impl Embedded {
    pub fn label(&self) -> String {
        let mut out = self.version.clone();
        if self.channel != "release" {
            out.push_str("-dev");
        }
        out.push('+');
        out.push_str(if self.sha.len() >= 12 { &self.sha[..12] } else { &self.sha });
        if self.dirty {
            out.push_str(".dirty");
        }
        out
    }
}

/// Find the build marker in a binary's bytes. Only a well-formed marker
/// counts, so the search pattern itself (also in the binary) never matches.
pub fn find_embedded(bytes: &[u8]) -> Option<Embedded> {
    let needle = b"\0summonr-build-info:";
    let mut start = 0;
    while let Some(pos) = find(&bytes[start..], needle) {
        let from = start + pos + needle.len();
        let rest = &bytes[from..bytes.len().min(from + 160)];
        if let Some(end) = rest.iter().position(|&b| b == 0) {
            if let Some(e) = parse_marker(&rest[..end]) {
                return Some(e);
            }
        }
        start = from;
    }
    None
}

fn parse_marker(body: &[u8]) -> Option<Embedded> {
    let text = std::str::from_utf8(body).ok()?;
    let parts: Vec<&str> = text.split(';').collect();
    let [version, sha, channel, dirty, ""] = parts.as_slice() else {
        return None;
    };
    let version_ok = !version.is_empty()
        && version.split('.').count() == 3
        && version.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    let sha_ok = *sha == "unknown" || (sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()));
    let channel_ok = matches!(*channel, "release" | "dev");
    let dirty = match *dirty {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    (version_ok && sha_ok && channel_ok).then(|| Embedded {
        version: version.to_string(),
        sha: sha.to_string(),
        channel: channel.to_string(),
        dirty,
    })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_crate_version_sha_and_schema() {
        let line = version_line(21);
        assert!(line.starts_with(&format!("summonr {VERSION}")), "{line}");
        assert!(line.contains(short_sha()), "{line}");
        assert!(line.contains("schema 21"), "{line}");
        if is_release() {
            assert!(!line.contains("-dev"), "{line}");
            assert!(!line.contains("dirty"), "{line}");
        } else {
            assert!(line.contains(&format!("{VERSION}-dev")), "{line}");
        }
        if DIRTY {
            assert!(line.contains("dirty") && label().ends_with(".dirty"), "{line}");
            assert!(!is_release(), "a dirty build is never a release");
        }
        let j = json(21);
        assert_eq!(j["version"], VERSION);
        assert_eq!(j["sha"], SHA);
        assert_eq!(j["schema"], 21);
        assert_eq!(j["build"], label());
    }

    #[test]
    fn this_binary_carries_a_readable_marker() {
        let exe = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let found = find_embedded(&exe).expect("marker in test binary");
        assert_eq!(found.version, VERSION);
        assert_eq!(found.sha, SHA);
        assert_eq!(found.channel, CHANNEL);
        assert_eq!(found.dirty, DIRTY);
        assert_eq!(found.label(), label());
    }

    /// Build marker bytes at run time, so no complete marker sits in this
    /// test binary's read-only data.
    fn m(bodies: &[&str]) -> Vec<u8> {
        let mut out = b"x".to_vec();
        for body in bodies {
            out.extend_from_slice(b"\0summonr-build-info:");
            out.extend_from_slice(body.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn marker_parsing_rejects_malformed_bodies() {
        let sha = "a".repeat(40);
        let e = find_embedded(&m(&[&format!("0.6.0;{sha};release;0;")])).unwrap();
        assert_eq!(e.label(), format!("0.6.0+{}", "a".repeat(12)));
        let dev = find_embedded(&m(&["0.6.0;unknown;dev;1;"])).unwrap();
        assert_eq!(dev.label(), "0.6.0-dev+unknown.dirty");
        // The bare search pattern followed by other strings is not a marker.
        assert!(find_embedded(&m(&["", "other text"])).is_none());
        assert!(find_embedded(&m(&["0.6.0;zz;release;0;"])).is_none());
        assert!(find_embedded(&m(&["0.6.0;unknown;beta;0;"])).is_none());
        // A malformed first hit does not hide a good later one.
        let both = find_embedded(&m(&["junk", "1.2.3;unknown;dev;0;"])).unwrap();
        assert_eq!(both.version, "1.2.3");
    }
}
