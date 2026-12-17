// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Unified diff model and parser (the `git diff` format GitHub returns for
//! `Accept: application/vnd.github.diff`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Added,
    Removed,
    /// "\ No newline at end of file"
    NoNewline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    /// Line number in the old file (context and removed lines).
    pub old_no: Option<u32>,
    /// Line number in the new file (context and added lines).
    pub new_no: Option<u32>,
    /// The line without its leading marker.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// The full "@@ -a,b +c,d @@ section" line.
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub old_path: String,
    pub new_path: String,
    pub status: FileStatus,
    pub binary: bool,
    /// File mode change ("100644 → 100755"), if any.
    pub mode_change: Option<String>,
    pub hunks: Vec<Hunk>,
}

impl FileDiff {
    /// The path to show: the new path, or the old one for deleted files.
    pub fn path(&self) -> &str {
        if self.status == FileStatus::Deleted {
            &self.old_path
        } else {
            &self.new_path
        }
    }

    pub fn additions(&self) -> u32 {
        self.count(LineKind::Added)
    }

    pub fn deletions(&self) -> u32 {
        self.count(LineKind::Removed)
    }

    fn count(&self, kind: LineKind) -> u32 {
        self.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind == kind)
            .count() as u32
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diff {
    pub files: Vec<FileDiff>,
}

impl Diff {
    pub fn additions(&self) -> u32 {
        self.files.iter().map(FileDiff::additions).sum()
    }

    pub fn deletions(&self) -> u32 {
        self.files.iter().map(FileDiff::deletions).sum()
    }
}

/// Strip the "a/" / "b/" prefix git puts on paths; "/dev/null" stays as is.
fn strip_prefix(p: &str) -> &str {
    p.strip_prefix("a/")
        .or_else(|| p.strip_prefix("b/"))
        .unwrap_or(p)
}

/// Paths from "diff --git a/x b/y". Ambiguous when paths contain " b/", so the
/// ---/+++ and rename lines override this when present.
fn paths_from_git_header(rest: &str) -> (String, String) {
    if let Some(idx) = rest.find(" b/") {
        let (a, b) = rest.split_at(idx);
        (
            strip_prefix(a).to_string(),
            strip_prefix(&b[1..]).to_string(),
        )
    } else {
        (rest.to_string(), rest.to_string())
    }
}

/// "@@ -12,7 +12,8 @@ fn x" → (12, 12)
fn hunk_starts(header: &str) -> Option<(u32, u32)> {
    let mut parts = header.split_whitespace().skip(1);
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let start = |s: &str| s.split(',').next()?.parse::<u32>().ok();
    Some((start(old)?, start(new)?))
}

pub fn parse(text: &str) -> Diff {
    let mut files: Vec<FileDiff> = Vec::new();
    // Line counters inside the current hunk.
    let (mut old_no, mut new_no) = (0u32, 0u32);
    let mut in_hunk = false;
    let mut old_mode = None::<String>;

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let (old_path, new_path) = paths_from_git_header(rest);
            files.push(FileDiff {
                old_path,
                new_path,
                status: FileStatus::Modified,
                binary: false,
                mode_change: None,
                hunks: Vec::new(),
            });
            in_hunk = false;
            old_mode = None;
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue; // preamble before the first file
        };

        if line.starts_with("@@") {
            let (o, n) = hunk_starts(line).unwrap_or((0, 0));
            old_no = o;
            new_no = n;
            in_hunk = true;
            file.hunks.push(Hunk {
                header: line.to_string(),
                lines: Vec::new(),
            });
            continue;
        }

        if in_hunk {
            let hunk = file.hunks.last_mut().expect("in_hunk implies a hunk");
            let (kind, text) = match line.as_bytes().first() {
                Some(b'+') => (LineKind::Added, &line[1..]),
                Some(b'-') => (LineKind::Removed, &line[1..]),
                Some(b' ') => (LineKind::Context, &line[1..]),
                Some(b'\\') => (LineKind::NoNewline, line),
                // Some tools drop the space of empty context lines.
                None => (LineKind::Context, ""),
                // Anything else ends the hunk (extended header of the next file).
                Some(_) => {
                    in_hunk = false;
                    continue;
                }
            };
            let (o, n) = match kind {
                LineKind::Context => (Some(old_no), Some(new_no)),
                LineKind::Added => (None, Some(new_no)),
                LineKind::Removed => (Some(old_no), None),
                LineKind::NoNewline => (None, None),
            };
            if o.is_some() {
                old_no += 1;
            }
            if n.is_some() {
                new_no += 1;
            }
            hunk.lines.push(DiffLine {
                kind,
                old_no: o,
                new_no: n,
                text: text.to_string(),
            });
            continue;
        }

        // Extended header lines between "diff --git" and the first hunk.
        if line.starts_with("new file mode") {
            file.status = FileStatus::Added;
        } else if line.starts_with("deleted file mode") {
            file.status = FileStatus::Deleted;
        } else if let Some(p) = line.strip_prefix("rename from ") {
            file.status = FileStatus::Renamed;
            file.old_path = p.to_string();
        } else if let Some(p) = line.strip_prefix("rename to ") {
            file.status = FileStatus::Renamed;
            file.new_path = p.to_string();
        } else if let Some(m) = line.strip_prefix("old mode ") {
            old_mode = Some(m.to_string());
        } else if let Some(m) = line.strip_prefix("new mode ") {
            file.mode_change = Some(format!("{} → {}", old_mode.take().unwrap_or_default(), m));
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            file.binary = true;
        } else if let Some(p) = line.strip_prefix("--- ") {
            if p != "/dev/null" {
                file.old_path = strip_prefix(p).to_string();
            }
        } else if let Some(p) = line.strip_prefix("+++ ") {
            if p != "/dev/null" {
                file.new_path = strip_prefix(p).to_string();
            }
        }
    }
    Diff { files }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,4 +1,5 @@ mod x
 fn a() {}
-fn b() {}
+fn b() -> u32 { 1 }
+fn c() {}

 fn d() {}
\\ No newline at end of file
@@ -10,2 +11,2 @@
 x
-y
+z
diff --git a/new.txt b/new.txt
new file mode 100644
index 0000000..3333333
--- /dev/null
+++ b/new.txt
@@ -0,0 +1 @@
+hello
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 4444444..0000000
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/old name.md b/new name.md
similarity index 90%
rename from old name.md
rename to new name.md
diff --git a/run.sh b/run.sh
old mode 100644
new mode 100755
diff --git a/logo.png b/logo.png
index 5555555..6666666 100644
Binary files a/logo.png and b/logo.png differ
";

    #[test]
    fn parses_files_and_statuses() {
        let d = parse(SAMPLE);
        let summary: Vec<(&str, FileStatus, bool)> = d
            .files
            .iter()
            .map(|f| (f.path(), f.status, f.binary))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("src/lib.rs", FileStatus::Modified, false),
                ("new.txt", FileStatus::Added, false),
                ("gone.txt", FileStatus::Deleted, false),
                ("new name.md", FileStatus::Renamed, false),
                ("run.sh", FileStatus::Modified, false),
                ("logo.png", FileStatus::Modified, true),
            ]
        );
        assert_eq!(d.files[3].old_path, "old name.md");
        assert_eq!(d.files[4].mode_change.as_deref(), Some("100644 → 100755"));
        assert_eq!((d.additions(), d.deletions()), (4, 3));
    }

    #[test]
    fn numbers_lines() {
        let d = parse(SAMPLE);
        let h = &d.files[0].hunks[0];
        assert_eq!(h.header, "@@ -1,4 +1,5 @@ mod x");
        let nums: Vec<(LineKind, Option<u32>, Option<u32>)> = h
            .lines
            .iter()
            .map(|l| (l.kind, l.old_no, l.new_no))
            .collect();
        assert_eq!(
            nums,
            vec![
                (LineKind::Context, Some(1), Some(1)),
                (LineKind::Removed, Some(2), None),
                (LineKind::Added, None, Some(2)),
                (LineKind::Added, None, Some(3)),
                (LineKind::Context, Some(3), Some(4)), // empty line without space
                (LineKind::Context, Some(4), Some(5)),
                (LineKind::NoNewline, None, None),
            ]
        );
        let h2 = &d.files[0].hunks[1];
        assert_eq!(h2.lines[2].new_no, Some(12));
        assert_eq!(h2.lines[2].text, "z");
    }
}
