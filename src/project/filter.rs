//! Fuzzy project filtering for the picker.
//!
//! Matching is case-insensitive subsequence matching that rewards consecutive
//! characters, word boundaries and matches near the start.

use super::model::Project;

/// Fuzzy subsequence match. Higher is better; `None` means no match.
///
/// Matching is case-insensitive and rewards consecutive characters, word
/// boundaries and matches near the start.
pub fn fuzzy_score(needle: &str, haystack: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let needle: Vec<char> = needle.to_lowercase().chars().collect();
    fuzzy_score_prepared(&needle, haystack)
}

fn fuzzy_score_prepared(needle: &[char], haystack: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let mut score = 0i32;
    let mut needle_idx = 0usize;
    let mut hay_idx = 0usize;
    let mut prev_char: Option<char> = None;
    let mut previous_match: Option<usize> = None;
    for raw_ch in haystack.chars() {
        for ch in raw_ch.to_lowercase() {
            if ch == needle[needle_idx] {
                score += 10;
                if hay_idx == 0 {
                    score += 30;
                }
                if prev_char.is_some_and(|p| matches!(p, '/' | '-' | '_' | '.' | ' ')) {
                    score += 20;
                }
                if previous_match == Some(hay_idx.saturating_sub(1)) {
                    score += 30;
                }
                score -=
                    (hay_idx.saturating_sub(previous_match.map(|p| p + 1).unwrap_or(0))) as i32;
                previous_match = Some(hay_idx);
                needle_idx += 1;
                if needle_idx == needle.len() {
                    return Some(score);
                }
            }
            prev_char = Some(ch);
            hay_idx += 1;
        }
    }
    None
}

/// Case-insensitive comparison without allocating temporary lowercase `String`s.
fn cmp_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    let mut a_chars = a.chars().flat_map(char::to_lowercase);
    let mut b_chars = b.chars().flat_map(char::to_lowercase);
    loop {
        match (a_chars.next(), b_chars.next()) {
            (Some(ac), Some(bc)) if ac == bc => continue,
            (Some(ac), Some(bc)) => return ac.cmp(&bc),
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, None) => return std::cmp::Ordering::Equal,
        }
    }
}

/// Filter indices of `projects` by `query`, preserving recency for empty
/// queries and ranking by fuzzy score otherwise.
pub fn filter_projects(projects: &[Project], query: &str) -> Vec<usize> {
    let query = query.trim();
    if query.is_empty() {
        let mut indices: Vec<usize> = (0..projects.len()).collect();
        indices.sort_by(|&a, &b| {
            projects[b]
                .last_opened
                .cmp(&projects[a].last_opened)
                .then_with(|| cmp_case_insensitive(&projects[a].name, &projects[b].name))
        });
        return indices;
    }

    let needle: Vec<char> = query.to_lowercase().chars().collect();
    let mut scored: Vec<(usize, i32)> = projects
        .iter()
        .enumerate()
        .filter_map(|(i, project)| {
            let name = fuzzy_score_prepared(&needle, &project.name);
            let path = fuzzy_score_prepared(&needle, &project.path.to_string_lossy());
            match (name, path) {
                (Some(a), Some(b)) => Some((i, a.max(b) + 25)),
                (Some(a), None) => Some((i, a + 25)),
                (None, Some(b)) => Some((i, b)),
                (None, None) => None,
            }
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.into_iter().map(|(i, _)| i).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{GitSummary, Project};
    use chrono::Utc;
    use std::path::PathBuf;

    #[test]
    fn fuzzy_matches_subsequences_and_ranks_boundaries() {
        assert!(fuzzy_score("hgn", "hegn-tui").is_some());
        assert!(fuzzy_score("tui", "hegn-tui").is_some());
        assert!(fuzzy_score("xyz", "hegn-tui").is_none());
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        let boundary = fuzzy_score("tui", "hegn-tui").unwrap();
        let scattered = fuzzy_score("tui", "t-u-i").unwrap();
        assert!(boundary > scattered);
    }

    #[test]
    fn filters_and_orders_by_recency() {
        let now = Utc::now();
        let projects = vec![
            Project {
                name: "alpha".into(),
                path: PathBuf::from("/p/alpha"),
                git: GitSummary::default(),
                last_opened: None,
            },
            Project {
                name: "hegn-tui".into(),
                path: PathBuf::from("/p/hegn-tui"),
                git: GitSummary::default(),
                last_opened: Some(now),
            },
        ];
        let filtered = filter_projects(&projects, "");
        assert_eq!(filtered[0], 1);
        let filtered = filter_projects(&projects, "hgn");
        assert_eq!(filtered[0], 1);
        assert!(filter_projects(&projects, "zzz").is_empty());
    }

    #[test]
    fn fuzzy_score_handles_empty_long_and_prefixed_needles() {
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        assert_eq!(fuzzy_score("longer-than-haystack", "short"), None);
        assert!(fuzzy_score("ALPHA", "alpha").is_some());

        let prefix = fuzzy_score("al", "alpha").unwrap();
        let middle = fuzzy_score("al", "xalpha").unwrap();
        assert!(prefix > middle, "prefix {prefix} <= middle {middle}");
    }

    #[test]
    fn filter_projects_ranks_name_matches_and_keeps_input_order_for_ties() {
        let project = |name: &str, path: &str| Project {
            name: name.into(),
            path: PathBuf::from(path),
            git: GitSummary::default(),
            last_opened: None,
        };
        let projects = vec![
            project("alpha", "/work/alpha"),
            project("beta", "/work/beta"),
            project("workbench", "/p/zzz"),
        ];

        // A name match outranks path-only matches.
        let filtered = filter_projects(&projects, "work");
        assert_eq!(filtered[0], 2);
        assert_eq!(filtered.len(), 3);

        // Equal scores keep the original order.
        let path_only = filter_projects(&projects[..2], "work");
        assert_eq!(path_only, vec![0, 1]);

        // Whitespace-only queries behave like an empty query (name order here).
        let blank = filter_projects(&projects, "   ");
        assert_eq!(blank, vec![0, 1, 2]);
    }
}
