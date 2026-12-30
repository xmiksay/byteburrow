//! FTP paths onto a drop's folder (the chroot). libunftp hands the backend
//! `cwd.join(argument)`, so a path may be absolute, relative or carry `.`
//! and `..`; it is always read as rooted at the drop folder.

use std::path::{Component, Path};

/// The path below the drop folder that `ftp_path` names, `/`-separated
/// (`""` = the folder itself). `..` pops within the folder; `None` when it
/// would leave it, or the path holds a control character, a backslash, a
/// non-UTF-8 name or an in-flight upload temp name.
pub fn relative(ftp_path: &Path) -> Option<String> {
    let mut segments: Vec<&str> = Vec::new();
    for comp in ftp_path.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                segments.pop()?;
            }
            Component::Normal(name) => {
                let name = name.to_str()?;
                if name.chars().any(|c| c.is_control() || c == '\\') {
                    return None;
                }
                segments.push(name);
            }
            Component::Prefix(_) => return None,
        }
    }
    let rel = segments.join("/");
    (!crate::storage::is_temp_name(&rel)).then_some(rel)
}

/// The storage path of `rel` below `folder`.
pub fn join(folder: &str, rel: &str) -> String {
    match (folder.is_empty(), rel.is_empty()) {
        (true, _) => rel.to_string(),
        (false, true) => folder.to_string(),
        (false, false) => format!("{folder}/{rel}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(p: &str) -> Option<String> {
        relative(Path::new(p))
    }

    #[test]
    fn paths_are_rooted_at_the_folder() {
        assert_eq!(rel("/").as_deref(), Some(""));
        assert_eq!(rel("/a/b.pdf").as_deref(), Some("a/b.pdf"));
        assert_eq!(rel("a/./b").as_deref(), Some("a/b"));
        assert_eq!(rel("/a/../b").as_deref(), Some("b"));
    }

    #[test]
    fn leaving_the_folder_and_odd_names_are_refused() {
        assert_eq!(rel("/.."), None);
        assert_eq!(rel("/a/../../etc/passwd"), None);
        assert_eq!(rel("../x"), None);
        assert_eq!(rel("/a\nb"), None);
        assert_eq!(rel("/a\\..\\b"), None);
        assert_eq!(rel("/.byteburrow-upload-1"), None);
    }

    #[test]
    fn join_handles_the_storage_root_and_the_folder_itself() {
        assert_eq!(join("", "a"), "a");
        assert_eq!(join("scans", ""), "scans");
        assert_eq!(join("scans", "a/b"), "scans/a/b");
    }
}
