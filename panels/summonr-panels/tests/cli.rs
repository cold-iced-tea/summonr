use std::process::Command;

#[test]
fn no_args_and_wrong_panel_exit_2_with_usage() {
    for args in [&[][..], &["unknown"][..], &["circle", "--bogus"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_summonr-panels"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("usage: summonr-panels <circle|petitions|strand [RUN_ID]> [--demo]"),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn circle_without_display_exits_cleanly_without_panic() {
    let out = Command::new(env!("CARGO_BIN_EXE_summonr-panels"))
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .args(["circle"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no graphical display"),
        "expected clear display message: {stderr}"
    );
    assert!(
        !stderr.contains("panicked"),
        "must not panic without a display: {stderr}"
    );
}
