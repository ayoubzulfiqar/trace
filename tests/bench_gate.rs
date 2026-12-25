use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use tempfile::TempDir;

fn setup_fake_repo(dir: &std::path::Path) -> String {
    let scripts_dir = dir.join("scripts");
    let src_dir = dir.join("src");
    let rel_dir = dir.join("target/release");
    std::fs::create_dir_all(&scripts_dir).unwrap();
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&rel_dir).unwrap();

    let script_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts/bench_discovery.sh");
    let script_dst = scripts_dir.join("bench_discovery.sh");
    std::fs::copy(script_src, &script_dst).unwrap();
    std::fs::set_permissions(&script_dst, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(src_dir.join("lib.rs"), "pub fn demo() {}\n").unwrap();

    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success());

    let out = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn write_stub_binary(path: &std::path::Path, version_line: &str) {
    std::fs::write(path, format!("#!/usr/bin/env bash\necho '{version_line}'\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn bench_discovery_fails_when_binary_is_older_than_src() {
    let tmp = TempDir::new().unwrap();
    let sha = setup_fake_repo(tmp.path());
    let bin = tmp.path().join("target/release/trace");
    write_stub_binary(&bin, &format!("trace 3.0.1 ({sha})"));

    // Make a Rust file strictly newer than target/release/trace.
    let rs = tmp.path().join("src/lib.rs");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(&rs, "pub fn demo() { let _ = 1; }\n").unwrap();

    let output = Command::new("bash")
        .arg(tmp.path().join("scripts/bench_discovery.sh"))
        .current_dir(tmp.path())
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "expected non-zero exit for stale binary; stdout={}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("stale"),
        "expected stale-binary error message, got: {stderr}"
    );
}

#[test]
fn bench_discovery_fails_when_binary_sha_mismatches_head() {
    let tmp = TempDir::new().unwrap();
    let _sha = setup_fake_repo(tmp.path());
    let bin = tmp.path().join("target/release/trace");
    // Ensure binary is newer than src/lib.rs so only the SHA check fails.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    write_stub_binary(&bin, "trace 3.0.1 (deadbee)");

    let output = Command::new("bash")
        .arg(tmp.path().join("scripts/bench_discovery.sh"))
        .current_dir(tmp.path())
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "expected non-zero exit for SHA mismatch; stdout={}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("HEAD SHA"),
        "expected SHA mismatch message, got: {stderr}"
    );
}
