use serde::{Deserialize, Serialize};

/// A repository the user wants to monitor, as persisted in the config file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoEntry {
    /// GitHub host, e.g. `github.com` or a GitHub Enterprise hostname.
    pub host: String,
    pub owner: String,
    pub name: String,
    /// Optional path to a local clone, used for branch/dirty/ahead-behind info.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
}

impl RepoEntry {
    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.host, self.owner, self.name)
    }

    pub fn display_name(&self) -> String {
        if self.host == "github.com" {
            format!("{}/{}", self.owner, self.name)
        } else {
            format!("{}:{}/{}", self.host, self.owner, self.name)
        }
    }

    pub fn web_url(&self, suffix: &str) -> String {
        format!("https://{}/{}/{}{}", self.host, self.owner, self.name, suffix)
    }
}

/// Counts by severity. `unknown` collects anything that does not map to the four buckets.
#[derive(Debug, Clone, Default)]
pub struct SeverityCounts {
    pub critical: u32,
    pub high: u32,
    pub medium: u32,
    pub low: u32,
    pub unknown: u32,
}

impl SeverityCounts {
    pub fn add(&mut self, severity: &str) {
        match severity.to_ascii_lowercase().as_str() {
            "critical" => self.critical += 1,
            "high" | "error" => self.high += 1,
            "medium" | "moderate" | "warning" => self.medium += 1,
            "low" | "note" => self.low += 1,
            _ => self.unknown += 1,
        }
    }

    pub fn total(&self) -> u32 {
        self.critical + self.high + self.medium + self.low + self.unknown
    }
}

/// Result of a single section fetch; security endpoints are often unavailable
/// (feature disabled, missing token scope, no admin rights) and that should not
/// hide the rest of the row.
pub type Section<T> = Result<T, String>;

#[derive(Debug, Clone, Default)]
pub struct IssueSummary {
    pub open: u32,
    pub unassigned: u32,
}

#[derive(Debug, Clone, Default)]
pub struct PrSummary {
    pub open: u32,
    pub draft: u32,
    pub approved: u32,
    pub changes_requested: u32,
    pub review_required: u32,
}

#[derive(Debug, Clone, Default)]
pub struct LocalSummary {
    pub branch: String,
    pub dirty_files: u32,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Debug, Clone)]
pub struct RepoStatus {
    pub issues: Section<IssueSummary>,
    pub prs: Section<PrSummary>,
    pub dependabot: Section<SeverityCounts>,
    pub code_scanning: Section<SeverityCounts>,
    pub secret_scanning: Section<u32>,
    pub local: Option<Section<LocalSummary>>,
    pub fetched_at: std::time::SystemTime,
}
