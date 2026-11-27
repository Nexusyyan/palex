//! Bounded shallow folder scanner used as a zero-index fallback backend
//! (automatically active on Windows when Everything is not running, and in tests).

use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use async_trait::async_trait;
use palex_plugin_api::{PluginError, ProviderHealth};
use tokio_util::sync::CancellationToken;

use crate::backend::{
    FileEntry, FileSearchBackend, FileSearchTestResult, file_entry_from_path_and_meta,
};

/// Maximum recursion depth below each configured root directory.
pub const FALLBACK_MAX_DEPTH: usize = 3;

/// Hard cap on total directory entries inspected per fallback query.
pub const FALLBACK_MAX_ENTRIES: usize = 2_000;

/// Bounded shallow directory scanner over common user folders (or custom test roots).
#[derive(Debug, Clone)]
pub struct FallbackDirectoryBackend {
    roots: Vec<PathBuf>,
    max_depth: usize,
    max_entries: usize,
}

impl Default for FallbackDirectoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl FallbackDirectoryBackend {
    /// Creates a fallback scanner targeting the current user's Desktop, Documents,
    /// and Downloads directories with `depth <= 3` and at most `2000` inspected entries.
    pub fn new() -> Self {
        Self::with_roots(default_fallback_roots())
    }

    /// Creates a fallback scanner over explicit root directories with default bounds.
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self::with_limits(roots, FALLBACK_MAX_DEPTH, FALLBACK_MAX_ENTRIES)
    }

    /// Creates a fallback scanner with explicit root directories, depth limit, and entry cap.
    pub fn with_limits(roots: Vec<PathBuf>, max_depth: usize, max_entries: usize) -> Self {
        Self {
            roots,
            max_depth,
            max_entries: max_entries.max(1),
        }
    }

    /// Returns the configured scan root directories.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    fn existing_roots(&self) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter(|root| root.is_dir())
            .cloned()
            .collect()
    }
}

#[async_trait]
impl FileSearchBackend for FallbackDirectoryBackend {
    fn name(&self) -> &str {
        "Quick Folder Scan"
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<FileEntry>, PluginError> {
        if cancel.is_cancelled() {
            return Err(PluginError::Cancelled);
        }
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let roots = self.roots.clone();
        let max_depth = self.max_depth;
        let max_entries = self.max_entries;
        let query_owned = trimmed.to_string();
        let cancel_worker = cancel.clone();

        let mut handle = tokio::task::spawn_blocking(move || {
            scan_roots_blocking(
                &roots,
                &query_owned,
                limit,
                max_depth,
                max_entries,
                &cancel_worker,
            )
        });

        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(PluginError::Cancelled),
            joined = &mut handle => match joined {
                Ok(result) => result,
                Err(err) => Err(PluginError::Execution(format!(
                    "fallback directory scan task failed: {err}"
                ))),
            },
        }
    }

    async fn health(&self) -> ProviderHealth {
        let existing = self.existing_roots();
        if existing.is_empty() {
            ProviderHealth::Unavailable {
                reason: "No fallback user folders found".to_string(),
            }
        } else {
            ProviderHealth::Ready {
                detail: Some(format!(
                    "Quick folder scan ({} root(s), depth <= {})",
                    existing.len(),
                    self.max_depth
                )),
            }
        }
    }

    async fn test_connection(&self) -> FileSearchTestResult {
        let started = Instant::now();
        let existing = self.existing_roots();
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        if existing.is_empty() {
            FileSearchTestResult {
                ok: false,
                backend_name: self.name().to_string(),
                version: None,
                message: "No readable user directories found for quick folder fallback".to_string(),
                latency_ms: Some(latency_ms),
            }
        } else {
            FileSearchTestResult {
                ok: true,
                backend_name: self.name().to_string(),
                version: None,
                message: format!(
                    "Scanning {} folder(s) (depth <= {}, max {} entries)",
                    existing.len(),
                    self.max_depth,
                    self.max_entries
                ),
                latency_ms: Some(latency_ms),
            }
        }
    }
}

/// Returns default user directories (`Desktop`, `Documents`, `Downloads`) for fallback scans.
pub fn default_fallback_roots() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);

    let Some(home_dir) = home else {
        return Vec::new();
    };

    ["Desktop", "Documents", "Downloads"]
        .into_iter()
        .map(|sub| home_dir.join(sub))
        .collect()
}

fn scan_roots_blocking(
    roots: &[PathBuf],
    query: &str,
    limit: usize,
    max_depth: usize,
    max_entries: usize,
    cancel: &CancellationToken,
) -> Result<Vec<FileEntry>, PluginError> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|tok| !tok.is_empty())
        .collect();
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let query_lower = query.to_lowercase();
    let include_hidden = tokens.iter().any(|tok| tok.starts_with('.'));

    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    for root in roots {
        if root.is_dir() {
            queue.push_back((root.clone(), 0));
        }
    }

    let collect_cap = limit.saturating_mul(4).min(max_entries).max(1);
    let mut visited: usize = 0;
    let mut matches: Vec<FileEntry> = Vec::new();

    while let Some((dir_path, depth)) = queue.pop_front() {
        if cancel.is_cancelled() {
            return Err(PluginError::Cancelled);
        }
        if visited >= max_entries || matches.len() >= collect_cap {
            break;
        }
        if depth >= max_depth {
            continue;
        }

        let Ok(read_dir) = fs::read_dir(&dir_path) else {
            continue;
        };

        for entry_res in read_dir {
            if cancel.is_cancelled() {
                return Err(PluginError::Cancelled);
            }
            if visited >= max_entries || matches.len() >= collect_cap {
                break;
            }

            let Ok(dir_entry) = entry_res else {
                continue;
            };
            visited += 1;

            let name = dir_entry.file_name().to_string_lossy().into_owned();
            if name.is_empty() {
                continue;
            }
            if !include_hidden && name.starts_with('.') {
                continue;
            }

            let Ok(file_type) = dir_entry.file_type() else {
                continue;
            };
            let entry_path = dir_entry.path();
            let child_depth = depth + 1;

            // Never follow symlinks when recursing so cycles cannot exhaust the budget.
            if file_type.is_dir() && !file_type.is_symlink() && child_depth < max_depth {
                queue.push_back((entry_path.clone(), child_depth));
            }

            let name_lower = name.to_lowercase();
            if tokens.iter().all(|tok| name_lower.contains(tok)) {
                let meta = dir_entry.metadata().ok();
                if let Some(file_entry) = file_entry_from_path_and_meta(entry_path, meta.as_ref()) {
                    matches.push(file_entry);
                }
            }
        }
    }

    matches.sort_by(|a, b| {
        let rank_a = fallback_match_rank(&a.name, &query_lower);
        let rank_b = fallback_match_rank(&b.name, &query_lower);
        rank_a
            .cmp(&rank_b)
            .then_with(|| a.name.len().cmp(&b.name.len()))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    matches.truncate(limit);
    Ok(matches)
}

fn fallback_match_rank(name: &str, query_lower: &str) -> u8 {
    let lower = name.to_lowercase();
    if lower == query_lower {
        0
    } else if lower.starts_with(query_lower) {
        1
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    #[tokio::test]
    async fn scans_case_insensitively_and_respects_depth_and_limit() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();

        // Depth 1
        let mut f1 = File::create(root.join("Quarterly_Report.pdf")).expect("create f1");
        f1.write_all(b"hello report").expect("write f1");

        // Depth 2
        let d1 = root.join("Projects");
        fs::create_dir_all(&d1).expect("mkdir d1");
        File::create(d1.join("report_summary.md")).expect("create f2");

        // Depth 3 (included because depth <= 3)
        let d2 = d1.join("Archive");
        fs::create_dir_all(&d2).expect("mkdir d2");
        File::create(d2.join("2025_REPORT.txt")).expect("create f3");

        // Depth 4 (excluded because depth > 3)
        let d3 = d2.join("Deep");
        fs::create_dir_all(&d3).expect("mkdir d3");
        File::create(d3.join("too_deep_report.txt")).expect("create f4");

        // Hidden file skipped for normal queries
        File::create(root.join(".hidden_report")).expect("create hidden");

        let backend = FallbackDirectoryBackend::with_roots(vec![root.to_path_buf()]);
        let results = backend
            .search("REPORT", 10, CancellationToken::new())
            .await
            .expect("search succeeds");

        let names: Vec<&str> = results.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names.len(), 3, "got names: {names:?}");
        assert!(names.contains(&"Quarterly_Report.pdf"));
        assert!(names.contains(&"report_summary.md"));
        assert!(names.contains(&"2025_REPORT.txt"));
        assert!(!names.contains(&"too_deep_report.txt"));
        assert!(!names.contains(&".hidden_report"));

        let f1_entry = results
            .iter()
            .find(|e| e.name == "Quarterly_Report.pdf")
            .expect("f1 entry");
        assert!(!f1_entry.is_dir);
        assert_eq!(f1_entry.size_bytes, Some(12));
        assert!(f1_entry.modified_ms.is_some());

        // Limit cap
        let limited = backend
            .search("report", 2, CancellationToken::new())
            .await
            .expect("limited search");
        assert_eq!(limited.len(), 2);

        // Multi-token case-insensitive search
        let multi = backend
            .search("quarterly pdf", 10, CancellationToken::new())
            .await
            .expect("multi-token search");
        assert_eq!(multi.len(), 1);
        assert_eq!(multi[0].name, "Quarterly_Report.pdf");

        // Leading dot query includes hidden files
        let hidden = backend
            .search(".hidden", 10, CancellationToken::new())
            .await
            .expect("hidden search");
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].name, ".hidden_report");
    }

    #[tokio::test]
    async fn enforces_max_entries_cap_and_cancellation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for idx in 0..25 {
            File::create(tmp.path().join(format!("note_{idx:02}.txt"))).expect("create note");
        }

        let capped = FallbackDirectoryBackend::with_limits(vec![tmp.path().to_path_buf()], 2, 5);
        let found = capped
            .search("note", 20, CancellationToken::new())
            .await
            .expect("capped search");
        assert!(found.len() <= 5, "expected <= 5, got {}", found.len());

        let token = CancellationToken::new();
        token.cancel();
        let err = capped
            .search("note", 20, token)
            .await
            .expect_err("cancelled search must error");
        assert!(matches!(err, PluginError::Cancelled));
    }

    #[tokio::test]
    async fn reports_health_and_test_connection_accurately() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ready_backend = FallbackDirectoryBackend::with_roots(vec![tmp.path().to_path_buf()]);
        assert!(matches!(
            ready_backend.health().await,
            ProviderHealth::Ready { .. }
        ));
        let ok_test = ready_backend.test_connection().await;
        assert!(ok_test.ok);
        assert_eq!(ok_test.backend_name, "Quick Folder Scan");

        let missing = tmp.path().join("does-not-exist");
        let missing_backend = FallbackDirectoryBackend::with_roots(vec![missing]);
        assert!(matches!(
            missing_backend.health().await,
            ProviderHealth::Unavailable { .. }
        ));
        let fail_test = missing_backend.test_connection().await;
        assert!(!fail_test.ok);
    }
}
