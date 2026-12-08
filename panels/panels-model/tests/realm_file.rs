use panels_model::{load_realm, parse_realm};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/realm")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn parses_pandaemonium_fixture() {
    let realm = parse_realm(&fixture("pandaemonium.yaml")).expect("valid realm fixture");
    assert_eq!(realm.name, "Pandæmonium");
    assert_eq!(realm.offices.len(), 7);
    let names: Vec<&str> = realm.offices.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Lilith",
            "Seere",
            "Marbas",
            "Foras",
            "Andromalius",
            "Murmur",
            "Vassago"
        ]
    );
    assert_eq!(realm.offices[0].familiar, "lilith");
    assert_eq!(realm.offices[0].twin, "draws sigils");
    assert_eq!(realm.offices[0].motif, [" ▲ ▲ ▲ ", " ╰─☾─╯ ", "  ╱ ╲  "]);
    let adv = realm.adversary.expect("adversary");
    assert_eq!(adv.name, "Shaitan");
    assert_eq!(adv.twin, "the adversary");
}

#[test]
fn motif_rows_must_be_seven_chars() {
    let err = parse_realm(&fixture("bad-motif.yaml")).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("Lilith"), "should name office: {msg}");
    assert!(
        msg.contains("row 2") || msg.contains("row 1"),
        "should name row: {msg}"
    );

    // Multibyte UTF-8 characters (7 chars, >7 bytes) must pass.
    let unicode_ok = r#"
realm: UnicodeOk
offices:
  - name: Moon
    twin: watches
    familiar: moon
    motif: [" ╰─☾─╯ ", " ◂━╋━▸ ", " ╘═══╛ "]
"#;
    assert!(parse_realm(unicode_ok).is_ok());
}

#[test]
fn unknown_key_is_an_error() {
    let err = parse_realm(&fixture("unknown-key.yaml")).unwrap_err();
    assert!(
        err.to_string().contains("extra_field") || err.to_string().contains("unknown field"),
        "{err}"
    );
}

#[test]
fn duplicate_office_name_is_an_error() {
    let err = parse_realm(&fixture("duplicate.yaml")).unwrap_err();
    assert!(err.to_string().contains("Lilith"), "{err}");
}

#[test]
fn duplicate_familiar_is_an_error() {
    let yaml = r#"
realm: DupFam
offices:
  - name: One
    twin: first
    familiar: shared
    motif: ["   ┃   ", " ◂━╋━▸ ", "   ▾   "]
  - name: Two
    twin: second
    familiar: shared
    motif: [" ═════ ", " ≡≡≡≡≡ ", " ═════ "]
"#;
    let err = parse_realm(yaml).unwrap_err();
    assert!(err.to_string().contains("shared"), "{err}");
}

#[test]
fn absent_file_is_none() {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "panels-model-absent-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir).unwrap();
    assert!(load_realm(&dir).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}
