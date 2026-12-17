// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Placing review comment threads in a diff, and wrapping comment text into
//! fixed-width lines for the diff view.

use std::collections::HashMap;

use crate::diff::{Diff, LineKind};
use crate::model::ReviewThread;

/// Where each thread goes in a diff. Indices refer to `Diff::files`, hunks,
/// lines and the thread slice.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Placement {
    /// Threads shown below a diff line (file, hunk, line).
    pub at_line: HashMap<(usize, usize, usize), Vec<usize>>,
    /// Threads shown below a file's header: file-level comments, outdated
    /// threads and lines that are not in the diff.
    pub at_file: HashMap<usize, Vec<usize>>,
    /// Threads on files that are not in this diff.
    pub elsewhere: Vec<usize>,
}

impl Placement {
    pub fn count_in_file(&self, fi: usize) -> usize {
        self.at_file.get(&fi).map_or(0, Vec::len)
            + self
                .at_line
                .iter()
                .filter(|((f, _, _), _)| *f == fi)
                .map(|(_, v)| v.len())
                .sum::<usize>()
    }
}

/// `whole_stack`: the diff is against the bottom of a stack rather than this
/// PR's base, so line numbers on the old (left) side do not match.
///
/// Outdated threads always go under the file header: GitHub sometimes still
/// reports a line for them, but it refers to code that has changed since.
pub fn place(diff: &Diff, threads: &[ReviewThread], whole_stack: bool) -> Placement {
    let mut by_path: HashMap<&str, usize> = HashMap::new();
    for (fi, f) in diff.files.iter().enumerate() {
        by_path.insert(f.new_path.as_str(), fi);
        by_path.entry(f.old_path.as_str()).or_insert(fi);
    }
    let mut p = Placement::default();
    for (ti, t) in threads.iter().enumerate() {
        let Some(&fi) = by_path.get(t.path.as_str()) else {
            p.elsewhere.push(ti);
            continue;
        };
        let line = t
            .line
            .filter(|_| !t.file_level && !t.is_outdated && !(t.left_side && whole_stack));
        let found = line.and_then(|line| {
            diff.files[fi].hunks.iter().enumerate().find_map(|(hi, h)| {
                h.lines
                    .iter()
                    .position(|l| {
                        if t.left_side {
                            l.kind != LineKind::Added && l.old_no == Some(line)
                        } else {
                            l.kind != LineKind::Removed && l.new_no == Some(line)
                        }
                    })
                    .map(|li| (hi, li))
            })
        });
        match found {
            Some((hi, li)) => p.at_line.entry((fi, hi, li)).or_default().push(ti),
            None => p.at_file.entry(fi).or_default().push(ti),
        }
    }
    p
}

/// Wrap text at `width` characters, breaking at spaces where possible and
/// keeping the text's own line breaks. Tabs become four spaces.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.replace("\r\n", "\n").replace('\t', "    ").split('\n') {
        let mut rest: &str = line.trim_end();
        if rest.is_empty() {
            out.push(String::new());
            continue;
        }
        while rest.chars().count() > width {
            let cut = rest
                .char_indices()
                .nth(width)
                .map(|(i, _)| i)
                .unwrap_or(rest.len());
            // Break at the last space before the limit, if there is one.
            let at = rest[..cut].rfind(' ').filter(|&i| i > 0).unwrap_or(cut);
            out.push(rest[..at].trim_end().to_string());
            rest = rest[at..].trim_start();
        }
        out.push(rest.to_string());
    }
    // Drop trailing blank lines.
    while out.len() > 1 && out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::parse;

    const DIFF: &str = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@
 one
-two
+TWO
 three
";

    fn thread(path: &str, line: Option<u32>, left: bool) -> ReviewThread {
        ReviewThread {
            path: path.into(),
            line,
            left_side: left,
            ..ReviewThread::default()
        }
    }

    #[test]
    fn places_threads() {
        let d = parse(DIFF);
        let threads = vec![
            thread("src/a.rs", Some(2), false),  // on +TWO (new line 2)
            thread("src/a.rs", Some(2), true),   // on -two (old line 2)
            thread("src/a.rs", Some(3), false),  // on " three" (new line 3)
            thread("src/a.rs", None, false),     // outdated
            thread("src/a.rs", Some(99), false), // not in the diff
            thread("other.rs", Some(1), false),
            ReviewThread {
                is_outdated: true, // still has a line, but must not sit on it
                ..thread("src/a.rs", Some(2), false)
            },
        ];
        let p = place(&d, &threads, false);
        assert_eq!(p.at_line[&(0, 0, 2)], vec![0]);
        assert_eq!(p.at_line[&(0, 0, 1)], vec![1]);
        assert_eq!(p.at_line[&(0, 0, 3)], vec![2]);
        assert_eq!(p.at_file[&0], vec![3, 4, 6]);
        assert_eq!(p.elsewhere, vec![5]);
        assert_eq!(p.count_in_file(0), 6);

        // Whole-stack diffs: left-side line numbers don't apply.
        let p = place(&d, &threads, true);
        assert_eq!(p.at_file[&0], vec![1, 3, 4, 6]);
    }

    #[test]
    fn wraps_text() {
        assert_eq!(wrap("short", 10), vec!["short"]);
        assert_eq!(wrap("aaa bbb ccc ddd", 8), vec!["aaa bbb", "ccc ddd"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a\n\nb\n\n", 10), vec!["a", "", "b"]);
        assert_eq!(wrap("æøå æøå", 3), vec!["æøå", "æøå"]);
    }
}
