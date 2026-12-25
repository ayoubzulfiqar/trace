use std::path::Path;
use std::process::Command;

fn main() {
    let sha = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());

    println!("cargo:rustc-env=TRACE_GIT_SHA={sha}");

    if Path::new(".git/HEAD").exists() {
        println!("cargo:rerun-if-changed=.git/HEAD");
        if let Ok(head) = std::fs::read_to_string(".git/HEAD") {
            if let Some(ref_path) = head.trim().strip_prefix("ref: ") {
                let full_ref = format!(".git/{ref_path}");
                if Path::new(&full_ref).exists() {
                    println!("cargo:rerun-if-changed={full_ref}");
                } else if Path::new(".git/packed-refs").exists() {
                    println!("cargo:rerun-if-changed=.git/packed-refs");
                }
            }
        }
    }
}
