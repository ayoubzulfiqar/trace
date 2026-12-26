use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;
use trace::daemon::check_binary_sha_mismatch;
use trace::guardrails;

#[test]
fn daemon_emits_stale_binary_warning_without_exiting() {
    let dir = TempDir::new().unwrap();
    let fake_bin = dir.path().join("fake-trace");
    std::fs::write(&fake_bin, "#!/bin/sh\necho 'trace 3.0.1 (bbb)'\n").unwrap();
    let mut perms = std::fs::metadata(&fake_bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_bin, perms).unwrap();

    // Matching SHA produces no warning.
    assert!(check_binary_sha_mismatch(dir.path(), "bbb", &fake_bin).is_none());

    // Mismatched SHA emits exact warning and persists it to trace://guardrails/status.
    let warning = check_binary_sha_mismatch(dir.path(), "aaa", &fake_bin)
        .expect("expected stale-binary mismatch warning");
    assert_eq!(
        warning,
        "Daemon started with aaa, on-disk is bbb. Restart trace to pick up new tools."
    );

    let status = guardrails::load_status(dir.path());
    assert_eq!(status.verdict, "warn");
    assert!(
        status.warnings.iter().any(|w| w == &warning),
        "expected warning in guardrail_status.json: {status:?}"
    );
}
