//! FTP paths onto a drop's folder (the chroot). A command's argument may
//! be absolute (rooted at the drop folder) or relative to the session's
//! current directory, and may carry `.` and `..`.

/// The path below the drop folder that `arg` names from the current
/// directory `cwd` (itself below the folder, `""` = the folder),
/// `/`-separated (`""` = the folder itself). `..` pops within the folder;
/// `None` when it would leave it, or the path holds a control character, a
/// backslash or an in-flight upload temp name.
pub fn resolve(cwd: &str, arg: &str) -> Option<String> {
    let base = if arg.starts_with('/') { "" } else { cwd };
    let mut segments: Vec<&str> = Vec::new();
    for name in base.split('/').chain(arg.split('/')) {
        match name {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            name => {
                if has_control(name) || name.contains('\\') {
                    return None;
                }
                segments.push(name);
            }
        }
    }
    let rel = segments.join("/");
    (!crate::storage::is_temp_name(&rel)).then_some(rel)
}

/// Whether `name` holds a control character (`CR`, `LF`, …): never a
/// valid argument, never listed — a listing line could not carry it.
pub fn has_control(name: &str) -> bool {
    name.chars().any(char::is_control)
}

/// The storage path of `rel` below `folder`.
pub fn join(folder: &str, rel: &str) -> String {
    match (folder.is_empty(), rel.is_empty()) {
        (true, _) => rel.to_string(),
        (false, true) => folder.to_string(),
        (false, false) => format!("{folder}/{rel}"),
    }
}

/// The name of the last segment of `rel` (`""` for the folder itself).
pub fn file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(p: &str) -> Option<String> {
        resolve("", p)
    }

    #[test]
    fn paths_are_rooted_at_the_folder() {
        assert_eq!(rel("/").as_deref(), Some(""));
        assert_eq!(rel("/a/b.pdf").as_deref(), Some("a/b.pdf"));
        assert_eq!(rel("a/./b").as_deref(), Some("a/b"));
        assert_eq!(rel("/a/../b").as_deref(), Some("b"));
    }

    #[test]
    fn relative_paths_start_at_the_current_directory() {
        assert_eq!(resolve("batch", "p1.pdf").as_deref(), Some("batch/p1.pdf"));
        assert_eq!(resolve("batch/x", "..").as_deref(), Some("batch"));
        assert_eq!(resolve("batch", "/top.pdf").as_deref(), Some("top.pdf"));
        assert_eq!(resolve("batch", "../.."), None);
    }

    #[test]
    fn leaving_the_folder_and_odd_names_are_refused() {
        assert_eq!(rel("/.."), None);
        assert_eq!(rel("/a/../../etc/passwd"), None);
        assert_eq!(rel("../x"), None);
        assert_eq!(rel("/a\nb"), None);
        assert_eq!(rel("/a\\..\\b"), None);
        assert_eq!(rel("/.byteburrow-upload-1"), None);
        assert!(has_control("a\r\n226 x") && has_control("tab\t"));
        assert!(!has_control("scan 1.pdf"));
    }

    #[test]
    fn join_handles_the_storage_root_and_the_folder_itself() {
        assert_eq!(join("", "a"), "a");
        assert_eq!(join("scans", ""), "scans");
        assert_eq!(join("scans", "a/b"), "scans/a/b");
        assert_eq!(file_name("a/b.pdf"), "b.pdf");
        assert_eq!(file_name("b.pdf"), "b.pdf");
    }
}
