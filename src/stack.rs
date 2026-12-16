//! Stacked pull requests: a PR whose base branch is the head branch of another
//! open PR in the same repository ("feature-2 → feature-1 → main").

use std::collections::HashMap;

use crate::model::PullRequest;

/// Where a pull request sits in its stack. Indices refer to the slice passed
/// to [`compute`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StackInfo {
    /// The PR this one is based on.
    pub parent: Option<usize>,
    /// PRs based on this one, by PR number.
    pub children: Vec<usize>,
    /// 0 for the bottom of a stack (and for unstacked PRs).
    pub depth: usize,
    /// The bottom PR of the stack (itself when depth is 0).
    pub root: usize,
}

impl StackInfo {
    pub fn is_stacked(&self) -> bool {
        self.parent.is_some() || !self.children.is_empty()
    }
}

/// Work out the stacks among open pull requests.
pub fn compute(prs: &[PullRequest]) -> Vec<StackInfo> {
    // Head branch → PR. Only same-repository PRs can be bases: a base branch
    // always lives in the repository itself, while a fork's branch of the same
    // name does not. If two open PRs share a head branch, the first (most
    // recently updated) wins.
    let mut by_head: HashMap<&str, usize> = HashMap::new();
    for (i, pr) in prs.iter().enumerate() {
        if !pr.is_cross_repository {
            by_head.entry(pr.head_ref.as_str()).or_insert(i);
        }
    }

    let mut info: Vec<StackInfo> = (0..prs.len())
        .map(|i| StackInfo {
            parent: by_head
                .get(prs[i].base_ref.as_str())
                .copied()
                .filter(|&p| p != i),
            root: i,
            ..Default::default()
        })
        .collect();

    // Break cycles (a → b → a cannot happen on GitHub, but don't hang if it does).
    for i in 0..prs.len() {
        let mut seen = vec![false; prs.len()];
        let mut cur = i;
        seen[cur] = true;
        while let Some(p) = info[cur].parent {
            if seen[p] {
                info[cur].parent = None;
                break;
            }
            seen[p] = true;
            cur = p;
        }
    }

    for i in 0..prs.len() {
        let (mut depth, mut cur) = (0, i);
        while let Some(p) = info[cur].parent {
            depth += 1;
            cur = p;
        }
        info[i].depth = depth;
        info[i].root = cur;
        if let Some(p) = info[i].parent {
            info[p].children.push(i);
        }
    }
    for s in &mut info {
        s.children.sort_by_key(|&c| prs[c].number);
    }
    info
}

/// The PRs from the bottom of the stack up to and including `i`.
pub fn chain(info: &[StackInfo], i: usize) -> Vec<usize> {
    let mut chain = vec![i];
    let mut cur = i;
    while let Some(p) = info[cur].parent {
        chain.push(p);
        cur = p;
    }
    chain.reverse();
    chain
}

/// Display order with stacks grouped: each stack's bottom PR where it falls in
/// the input order, followed by the PRs built on it (depth first, by number).
pub fn grouped_order(info: &[StackInfo]) -> Vec<usize> {
    fn visit(info: &[StackInfo], i: usize, out: &mut Vec<usize>) {
        out.push(i);
        for &c in &info[i].children {
            visit(info, c, out);
        }
    }
    let mut out = Vec::with_capacity(info.len());
    for (i, s) in info.iter().enumerate() {
        if s.parent.is_none() {
            visit(info, i, &mut out);
        }
    }
    out
}

/// What a diff window needs to know about a stacked pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackContext {
    /// The PR this one is based on.
    pub parent_number: u64,
    /// PR numbers from the bottom of the stack up to this PR.
    pub chain: Vec<u64>,
    /// The branch the bottom PR targets, and its tip commit.
    pub root_base_ref: String,
    pub root_base_oid: String,
}

/// Stack context of PR `i`, or None when it is not based on another PR.
pub fn context(prs: &[PullRequest], info: &[StackInfo], i: usize) -> Option<StackContext> {
    let parent = info[i].parent?;
    let root = &prs[info[i].root];
    Some(StackContext {
        parent_number: prs[parent].number,
        chain: chain(info, i).iter().map(|&c| prs[c].number).collect(),
        root_base_ref: root.base_ref.clone(),
        root_base_oid: root.base_oid.clone(),
    })
}

/// The number of PRs in the stack that `i` belongs to.
pub fn stack_size(info: &[StackInfo], i: usize) -> usize {
    let root = info[i].root;
    info.iter().filter(|s| s.root == root).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(number: u64, head: &str, base: &str) -> PullRequest {
        PullRequest {
            number,
            title: String::new(),
            url: String::new(),
            author: String::new(),
            is_draft: false,
            review_decision: None,
            mergeable: String::new(),
            head_ref: head.into(),
            base_ref: base.into(),
            head_oid: String::new(),
            base_oid: String::new(),
            is_cross_repository: false,
            created_at: String::new(),
            updated_at: String::new(),
            additions: 0,
            deletions: 0,
            changed_files: 0,
            comments: 0,
            labels: Vec::new(),
            requested_reviewers: Vec::new(),
            checks: None,
        }
    }

    #[test]
    fn finds_chains_and_branches() {
        // 0: c → b, 1: unrelated, 2: b → a, 3: a → main, 4: d → a (second child of a)
        let prs = vec![
            pr(13, "c", "b"),
            pr(20, "x", "main"),
            pr(12, "b", "a"),
            pr(11, "a", "main"),
            pr(14, "d", "a"),
        ];
        let info = compute(&prs);
        assert_eq!(info[0].parent, Some(2));
        assert_eq!(info[2].parent, Some(3));
        assert_eq!(info[3].parent, None);
        assert_eq!(info[3].children, vec![2, 4]); // #12, #14
        assert_eq!((info[0].depth, info[0].root), (2, 3));
        assert!(!info[1].is_stacked());
        assert!(info[3].is_stacked());
        assert_eq!(chain(&info, 0), vec![3, 2, 0]);
        assert_eq!(grouped_order(&info), vec![1, 3, 2, 0, 4]);
        assert_eq!(stack_size(&info, 4), 4);
        let ctx = context(&prs, &info, 0).unwrap();
        assert_eq!(ctx.parent_number, 12);
        assert_eq!(ctx.chain, vec![11, 12, 13]);
        assert_eq!(ctx.root_base_ref, "main");
        assert_eq!(context(&prs, &info, 3), None);
    }

    #[test]
    fn fork_branches_are_not_bases() {
        let mut fork = pr(2, "feature", "main");
        fork.is_cross_repository = true;
        let prs = vec![pr(3, "more", "feature"), fork];
        let info = compute(&prs);
        assert_eq!(info[0].parent, None);
    }

    #[test]
    fn survives_cycles() {
        let prs = vec![pr(1, "a", "b"), pr(2, "b", "a")];
        let info = compute(&prs);
        assert!(info.iter().any(|s| s.parent.is_none()));
        assert_eq!(grouped_order(&info).len(), 2);
    }
}
