use super::*;

#[test]
fn detects_systemd_supervisor_and_unit_from_env_and_cgroup() {
    let user_mgr_cg = Some("0::/user.slice/user-1000.slice/user@1000.service/init.scope\n");

    // Without INVOCATION_ID or NOTIFY_SOCKET, never claims systemd even with a .service cgroup.
    assert_eq!(
        detect_supervisor_from(
            None,
            None,
            Some("0::/system.slice/summonr-core.service\n"),
            1,
            Some("systemd\n"),
            None,
        ),
        None
    );
    // Any Type=simple system service unit (regardless of name) with INVOCATION_ID and ppid == 1.
    let sys = detect_supervisor_from(
        Some("abc123"),
        None,
        Some("0::/system.slice/my-core.service\n"),
        1,
        Some("systemd\n"),
        None,
    )
    .unwrap();
    assert_eq!(sys.kind, "systemd");
    assert_eq!(sys.unit, "my-core.service");
    assert!(!sys.user_unit);
    assert_eq!(sys.restart_command(), "sudo systemctl restart my-core");
    assert_eq!(sys.stop_command(), "sudo systemctl stop my-core");

    // User service unit whose parent is the systemd --user manager.
    let usr = detect_supervisor_from(
        Some("abc123"),
        None,
        Some("0::/user.slice/user-1000.slice/user@1000.service/app.slice/summonr-core.service\n"),
        1001,
        Some("systemd\n"),
        user_mgr_cg,
    )
    .unwrap();
    assert_eq!(usr.kind, "systemd");
    assert!(usr.user_unit);
    assert_eq!(usr.unit, "summonr-core.service");
    assert_eq!(usr.restart_command(), "systemctl --user restart summonr-core");
    assert_eq!(usr.stop_command(), "systemctl --user stop summonr-core");

    // A desktop scope under user@1000.service must never match user@1000.service
    // and reports `unknown`, not `systemd`.
    let desktop = detect_supervisor_from(
        Some("leaked-id"),
        None,
        Some("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-kitty-1234.scope\n"),
        4242,
        Some("bash\n"),
        Some("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-kitty-1234.scope\n"),
    )
    .unwrap();
    assert_eq!(desktop.kind, "unknown");
    assert_eq!(desktop.unit, "app-kitty-1234.scope");

    // The user@1000.service manager cgroup itself is never treated as a supervised service unit.
    let mgr = detect_supervisor_from(
        Some("leaked-id"),
        None,
        Some("0::/user.slice/user-1000.slice/user@1000.service\n"),
        1001,
        Some("systemd\n"),
        user_mgr_cg,
    )
    .unwrap();
    assert_eq!(mgr.kind, "unknown");
    assert_eq!(mgr.unit, "user@1000.service");

    // A child process spawned inside another service (e.g. a shell under sshd.service,
    // where ppid is not PID 1) is not the unit's main process and reports `unknown`.
    let ssh = detect_supervisor_from(
        Some("leaked-id"),
        None,
        Some("0::/system.slice/sshd.service\n"),
        4242,
        Some("sshd\n"),
        Some("0::/system.slice/sshd.service\n"),
    )
    .unwrap();
    assert_eq!(ssh.kind, "unknown");
    assert_eq!(ssh.unit, "sshd.service");
}
