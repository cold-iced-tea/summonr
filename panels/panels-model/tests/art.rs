use panels_model::{seal, seal_with_initial};
use std::path::PathBuf;

fn golden(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn golden_seal_lilith() {
    let motif = [
        " ▲ ▲ ▲ ".to_string(),
        " ╰─☾─╯ ".to_string(),
        "  ╱ ╲  ".to_string(),
    ];
    let rendered = seal(Some(&motif)).join("\n");
    assert_eq!(rendered, golden("seal_lilith.txt"));
}

#[test]
fn golden_seal_plain_initial() {
    let rendered = seal_with_initial(None, 'A').join("\n");
    assert_eq!(rendered, golden("seal_plain_initial.txt"));
    // `seal(None)` also produces a valid 13x5 frame.
    let default_plain = seal(None);
    assert!(default_plain.iter().all(|row| row.chars().count() == 13));
}

#[test]
fn golden_core_torus_frame0_mark_q() {
    assert_eq!(
        panels_model::core_torus(0, '?'),
        golden("core_torus_frame0_mark_q.txt")
    );
}
