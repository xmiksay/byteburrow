use std::process::Command;

/// Embed the current commit as `GIT_COMMIT`. A `GIT_COMMIT` environment
/// variable wins (the `cross` build containers have no git, the Makefile
/// and the release workflow pass it in); without either it is `unknown`.
fn main() {
    let commit = std::env::var("GIT_COMMIT")
        .ok()
        .filter(|c| !c.trim().is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| String::from_utf8(out.stdout).ok())
        })
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=GIT_COMMIT={}", commit.trim());
}
