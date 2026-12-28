use std::path::Path;
use std::process::Command;

/// Embed the current commit as `GIT_COMMIT`. A `GIT_COMMIT` environment
/// variable wins (the `cross` build containers have no git, the Makefile
/// and the release workflow pass it in); without either it is `unknown`.
fn main() {
    println!("cargo:rerun-if-env-changed=GIT_COMMIT");
    // Any `rerun-if-*` replaces cargo's default "rerun on any package file
    // change". That only concerns this script: the crate is still rebuilt
    // from its own dep-info on every `src` change, and the script's output
    // depends on nothing but `GIT_COMMIT` and the git HEAD registered here.
    println!("cargo:rerun-if-changed=build.rs");
    let commit = std::env::var("GIT_COMMIT")
        .ok()
        .filter(|c| !c.trim().is_empty())
        .or_else(git_head)
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=GIT_COMMIT={}", commit.trim());
}

/// `git rev-parse HEAD`, registering `.git/HEAD` and the branch ref it
/// points to (a new commit or a checkout) so the commit stays current.
fn git_head() -> Option<String> {
    let git_dir = git(&["rev-parse", "--git-dir"])?;
    let git_dir = Path::new(git_dir.trim());
    println!("cargo:rerun-if-changed={}", git_dir.join("HEAD").display());
    if let Some(head_ref) = git(&["symbolic-ref", "-q", "HEAD"]) {
        let ref_path = git_dir.join(head_ref.trim());
        // A packed ref has no file of its own; `packed-refs` holds it.
        if ref_path.exists() {
            println!("cargo:rerun-if-changed={}", ref_path.display());
        }
        println!(
            "cargo:rerun-if-changed={}",
            git_dir.join("packed-refs").display()
        );
    }
    git(&["rev-parse", "HEAD"])
}

fn git(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
}
