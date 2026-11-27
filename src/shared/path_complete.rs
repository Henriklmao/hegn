//! Dependency-free path completion for directory inputs.
//!
//! The completion is deliberately small: expand `~`, list one directory, keep
//! only directories whose name starts with the typed segment, and return the
//! longest common prefix for a one-key extension. zoxide is an optional
//! addition; when it is not installed the caller shows a hint instead.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::paths::expand_tilde;

/// Candidates for one input prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completion {
    /// Matching directories as absolute (tilde-expanded) paths.
    pub items: Vec<PathBuf>,
    /// Longest common prefix of [`Completion::items`], or empty without matches.
    pub common: String,
}

/// Complete directories from `input`, returning at most `limit` candidates.
///
/// A trailing slash lists the directory itself. Without one, the last segment
/// is used as a name prefix. Hidden entries are only listed when that prefix
/// starts with a dot. Unreadable or missing directories yield no candidates.
pub fn complete_dirs(input: &str, limit: usize) -> Completion {
    let limit = limit.max(1);
    let input = input.trim_end_matches('\0');
    let expanded = expand_tilde(Path::new(input));

    let (parent, prefix) = if input.is_empty() {
        (PathBuf::from("."), String::new())
    } else if input == "~" || input.ends_with('/') {
        (expanded, String::new())
    } else if let Some(directory) = input.strip_suffix("/.") {
        // Path::components drops a trailing `.`, so handle the "show hidden"
        // form explicitly instead of completing the directory itself.
        (expand_tilde(Path::new(directory)), ".".to_string())
    } else if input == "." {
        (PathBuf::from("."), ".".to_string())
    } else {
        let parent = expanded
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let prefix = expanded
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        (parent, prefix)
    };

    let show_hidden = prefix.starts_with('.');
    let Ok(entries) = std::fs::read_dir(&parent) else {
        return Completion::default();
    };
    let mut items: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                return false;
            }
            name.starts_with(&prefix)
        })
        .map(|entry| entry.path())
        .collect();
    items.sort();
    items.truncate(limit);

    let common = common_prefix(&items);
    Completion { items, common }
}

fn common_prefix(items: &[PathBuf]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.to_string_lossy().chars().collect();
    for item in &items[1..] {
        let text = item.to_string_lossy();
        let mut index = 0;
        for (left, right) in prefix.iter().zip(text.chars()) {
            if *left != right {
                break;
            }
            index += 1;
        }
        prefix.truncate(index);
        if prefix.is_empty() {
            break;
        }
    }
    prefix.into_iter().collect()
}

/// Query zoxide's directory database, filtered by a substring of the path.
///
/// Returns `None` when the binary is unavailable, so callers can show an
/// "not installed" hint instead of treating it as an error.
pub fn zoxide_dirs(query: &str, limit: usize) -> Option<Vec<PathBuf>> {
    let output = Command::new("zoxide").args(["query", "-l"]).output().ok()?;
    if !output.status.success() {
        return Some(Vec::new());
    }
    Some(parse_zoxide_output(
        &String::from_utf8_lossy(&output.stdout),
        query,
        limit,
    ))
}

fn parse_zoxide_output(text: &str, query: &str, limit: usize) -> Vec<PathBuf> {
    let query = query.to_lowercase();
    let mut items: Vec<PathBuf> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| line.to_lowercase().contains(&query))
        .map(PathBuf::from)
        .take(limit.max(1))
        .collect();
    items.dedup();
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(root: &Path, names: &[&str]) {
        for name in names {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
    }

    #[test]
    fn completes_a_unique_prefix_and_common_prefix() {
        let root = tempfile::tempdir().unwrap();
        dirs(root.path(), &["alpha", "alpine", "beta", "not-a-dir"]);
        std::fs::write(root.path().join("alpha-file"), "x").unwrap();

        let base = root.path().to_string_lossy();
        let completion = complete_dirs(&format!("{base}/al"), 8);
        let names: Vec<String> = completion
            .items
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["alpha", "alpine"]);
        assert_eq!(completion.common, root.path().join("alp").to_string_lossy());
        assert!(complete_dirs(&format!("{base}/z"), 8).items.is_empty());
    }

    #[test]
    fn expands_tilde_and_lists_a_directory_with_a_trailing_slash() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let completion = complete_dirs("~/", 8);
        assert!(
            completion.items.iter().all(|path| path.starts_with(&home)),
            "{:?}",
            completion.items
        );
    }

    #[test]
    fn hidden_entries_only_appear_for_a_dot_prefix() {
        let root = tempfile::tempdir().unwrap();
        dirs(root.path(), &[".config", "visible"]);
        let base = root.path().to_string_lossy();
        let visible = complete_dirs(&format!("{base}/"), 8);
        assert!(
            visible.items.iter().all(|path| !path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with('.'))
        );
        let hidden = complete_dirs(&format!("{base}/."), 8);
        assert!(
            hidden
                .items
                .iter()
                .any(|path| { path.file_name().unwrap().to_string_lossy() == ".config" }),
            "{:?}",
            hidden.items
        );
        assert!(
            hidden
                .items
                .iter()
                .all(|path| { path.file_name().unwrap().to_string_lossy().starts_with('.') })
        );
    }

    #[test]
    fn respects_the_limit_and_missing_directories() {
        let root = tempfile::tempdir().unwrap();
        dirs(root.path(), &["one", "two", "three", "four"]);
        let base = root.path().to_string_lossy();
        assert_eq!(complete_dirs(&format!("{base}/"), 2).items.len(), 2);
        assert!(
            complete_dirs("/definitely/missing/hegn", 8)
                .items
                .is_empty()
        );
        assert_eq!(
            complete_dirs("", 0).items.len(),
            1,
            "a zero limit is clamped to one candidate"
        );
    }

    #[test]
    fn zoxide_output_is_filtered_and_limited() {
        let text = "/home/u/Projects/hegn\n/home/u/code/rust\n/tmp/rust-build\n";
        assert_eq!(
            parse_zoxide_output(text, "rust", 8),
            vec![
                PathBuf::from("/home/u/code/rust"),
                PathBuf::from("/tmp/rust-build")
            ]
        );
        assert_eq!(parse_zoxide_output(text, "", 2).len(), 2);
        assert!(parse_zoxide_output(text, "missing", 8).is_empty());
    }

    #[test]
    fn missing_zoxide_binary_returns_none() {
        // An empty PATH guarantees `zoxide` cannot be resolved.
        let old = std::env::var_os("PATH");
        // Safety: this test only manipulates its own process environment.
        unsafe { std::env::set_var("PATH", "") };
        let result = zoxide_dirs("", 8);
        match old {
            Some(value) => unsafe { std::env::set_var("PATH", value) },
            None => unsafe { std::env::remove_var("PATH") },
        }
        assert_eq!(result, None);
    }
}
