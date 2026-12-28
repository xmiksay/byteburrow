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

/// `git rev-parse HEAD`, registering `HEAD` and the refs it may resolve
/// through (a new commit or a checkout) so the commit stays current. Refs
/// live in the common dir, which differs from `--git-dir` in a worktree.
fn git_head() -> Option<String> {
    let git_dir = git(&["rev-parse", "--git-dir"])?;
    let common_dir = git(&["rev-parse", "--git-common-dir"])?;
    let (git_dir, common_dir) = (Path::new(git_dir.trim()), Path::new(common_dir.trim()));
    println!("cargo:rerun-if-changed={}", git_dir.join("HEAD").display());
    if git(&["symbolic-ref", "-q", "HEAD"]).is_some() {
        // The whole directory, so a loose ref created after a packed one is
        // noticed too; `packed-refs` only when it exists (a missing path
        // would rerun the script on every build).
        println!(
            "cargo:rerun-if-changed={}",
            common_dir.join("refs/heads").display()
        );
        let packed = common_dir.join("packed-refs");
        if packed.exists() {
            println!("cargo:rerun-if-changed={}", packed.display());
        }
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
