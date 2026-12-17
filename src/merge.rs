// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Merging pull requests: methods, repository settings and what a pull
//! request's state allows (merge now, auto-merge, update branch, or nothing).

use crate::model::PullRequest;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    pub const ALL: [MergeMethod; 3] =
        [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase];

    /// The value the REST API takes (`merge_method`).
    pub fn rest_name(self) -> &'static str {
        match self {
            MergeMethod::Merge => "merge",
            MergeMethod::Squash => "squash",
            MergeMethod::Rebase => "rebase",
        }
    }

    /// The GraphQL `PullRequestMergeMethod` value.
    pub fn graphql_name(self) -> &'static str {
        match self {
            MergeMethod::Merge => "MERGE",
            MergeMethod::Squash => "SQUASH",
            MergeMethod::Rebase => "REBASE",
        }
    }

    pub fn from_graphql(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.graphql_name() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            MergeMethod::Merge => "Create a merge commit",
            MergeMethod::Squash => "Squash and merge",
            MergeMethod::Rebase => "Rebase and merge",
        }
    }

    /// Merge and squash commits take a title and message; rebase keeps the
    /// pull request's own commits.
    pub fn has_message(self) -> bool {
        self != MergeMethod::Rebase
    }
}

/// Repository-wide merge settings and the viewer's access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeSettings {
    pub merge_allowed: bool,
    pub squash_allowed: bool,
    pub rebase_allowed: bool,
    pub auto_merge_allowed: bool,
    /// ADMIN, MAINTAIN, WRITE, TRIAGE or READ.
    pub viewer_permission: String,
    pub default_method: Option<MergeMethod>,
}

impl Default for MergeSettings {
    fn default() -> Self {
        Self {
            merge_allowed: true,
            squash_allowed: true,
            rebase_allowed: true,
            auto_merge_allowed: false,
            viewer_permission: String::new(),
            default_method: None,
        }
    }
}

impl MergeSettings {
    pub fn allowed_methods(&self) -> Vec<MergeMethod> {
        MergeMethod::ALL
            .into_iter()
            .filter(|m| match m {
                MergeMethod::Merge => self.merge_allowed,
                MergeMethod::Squash => self.squash_allowed,
                MergeMethod::Rebase => self.rebase_allowed,
            })
            .collect()
    }

    /// The method to preselect: the viewer's last one on GitHub if allowed.
    pub fn preferred_method(&self) -> Option<MergeMethod> {
        let allowed = self.allowed_methods();
        self.default_method
            .filter(|m| allowed.contains(m))
            .or(allowed.first().copied())
    }

    pub fn can_merge(&self) -> bool {
        matches!(
            self.viewer_permission.as_str(),
            "ADMIN" | "MAINTAIN" | "WRITE"
        )
    }
}

/// Auto-merge that is already enabled on a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMerge {
    pub method: Option<MergeMethod>,
    pub enabled_by: String,
}

/// What can be done about merging a pull request right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    /// Mergeable now. `warning` is set when non-required checks fail.
    Ready { warning: Option<String> },
    /// Blocked for now by things that can resolve themselves (reviews,
    /// required checks): auto-merge can wait for them.
    Waiting { reasons: Vec<String> },
    /// The base branch moved on and protection requires an up-to-date branch.
    Behind,
    /// Auto-merge is already enabled.
    AutoMergeEnabled(AutoMerge),
    /// Needs someone to act (conflicts, draft).
    Blocked { reason: String },
    /// GitHub has not worked out the state yet.
    Unknown,
}

/// Why a pull request in BLOCKED state cannot be merged yet, from what the
/// list knows about it.
fn blocked_reasons(pr: &PullRequest) -> Vec<String> {
    let mut reasons = Vec::new();
    match pr.review_decision.as_deref() {
        Some("CHANGES_REQUESTED") => reasons.push("changes requested".to_string()),
        Some("REVIEW_REQUIRED") => reasons.push("review required".to_string()),
        _ => {}
    }
    match pr.checks.as_deref() {
        Some("FAILURE") | Some("ERROR") => reasons.push("checks failing".to_string()),
        Some("PENDING") | Some("EXPECTED") => reasons.push("checks running".to_string()),
        _ => {}
    }
    if reasons.is_empty() {
        reasons.push("branch protection rules".to_string());
    }
    reasons
}

pub fn readiness(pr: &PullRequest) -> Readiness {
    if let Some(auto) = &pr.auto_merge {
        return Readiness::AutoMergeEnabled(auto.clone());
    }
    if pr.is_draft {
        return Readiness::Blocked {
            reason: "draft".to_string(),
        };
    }
    if pr.mergeable == "CONFLICTING" {
        return Readiness::Blocked {
            reason: "merge conflicts".to_string(),
        };
    }
    match pr.merge_state_status.as_str() {
        "CLEAN" | "HAS_HOOKS" => Readiness::Ready { warning: None },
        "UNSTABLE" => Readiness::Ready {
            warning: Some("some checks are failing or pending".to_string()),
        },
        "BLOCKED" => Readiness::Waiting {
            reasons: blocked_reasons(pr),
        },
        "BEHIND" => Readiness::Behind,
        "DIRTY" => Readiness::Blocked {
            reason: "merge conflicts".to_string(),
        },
        "DRAFT" => Readiness::Blocked {
            reason: "draft".to_string(),
        },
        _ => Readiness::Unknown,
    }
}

/// A merge-related change to make on GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOp {
    Merge {
        number: u64,
        head_oid: String,
        method: MergeMethod,
        title: String,
        body: String,
    },
    EnableAutoMerge {
        number: u64,
        pr_id: String,
        head_oid: String,
        method: MergeMethod,
        title: String,
        body: String,
    },
    DisableAutoMerge {
        number: u64,
        pr_id: String,
    },
    /// Merge the base branch into the pull request branch.
    UpdateBranch {
        number: u64,
        head_oid: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(state: &str) -> PullRequest {
        PullRequest {
            number: 1,
            merge_state_status: state.into(),
            mergeable: "MERGEABLE".into(),
            ..PullRequest::default()
        }
    }

    #[test]
    fn classifies_merge_states() {
        assert_eq!(readiness(&pr("CLEAN")), Readiness::Ready { warning: None });
        assert!(matches!(
            readiness(&pr("UNSTABLE")),
            Readiness::Ready { warning: Some(_) }
        ));
        assert_eq!(readiness(&pr("BEHIND")), Readiness::Behind);
        assert!(matches!(readiness(&pr("DIRTY")), Readiness::Blocked { .. }));
        assert_eq!(readiness(&pr("UNKNOWN")), Readiness::Unknown);

        let mut p = pr("BLOCKED");
        p.review_decision = Some("REVIEW_REQUIRED".into());
        p.checks = Some("PENDING".into());
        assert_eq!(
            readiness(&p),
            Readiness::Waiting {
                reasons: vec!["review required".into(), "checks running".into()]
            }
        );

        let mut p = pr("CLEAN");
        p.mergeable = "CONFLICTING".into();
        assert!(matches!(readiness(&p), Readiness::Blocked { .. }));
        p.is_draft = true;
        assert_eq!(
            readiness(&p),
            Readiness::Blocked {
                reason: "draft".into()
            }
        );
        p.auto_merge = Some(AutoMerge {
            method: Some(MergeMethod::Squash),
            enabled_by: "me".into(),
        });
        assert!(matches!(readiness(&p), Readiness::AutoMergeEnabled(_)));
    }

    #[test]
    fn picks_allowed_methods() {
        let s = MergeSettings {
            merge_allowed: false,
            default_method: Some(MergeMethod::Merge),
            viewer_permission: "WRITE".into(),
            ..MergeSettings::default()
        };
        assert_eq!(
            s.allowed_methods(),
            vec![MergeMethod::Squash, MergeMethod::Rebase]
        );
        assert_eq!(s.preferred_method(), Some(MergeMethod::Squash));
        assert!(s.can_merge());
        assert!(!MergeSettings::default().can_merge());
        assert_eq!(
            MergeMethod::from_graphql("REBASE"),
            Some(MergeMethod::Rebase)
        );
    }
}
