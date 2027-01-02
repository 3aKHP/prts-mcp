//! Per-dataset sync attempts and retry decisions for the background workers.

use super::datasets;
use super::pair::sync_release_archive_pair_with_policy;
use super::release::sync_release_with_source_and_policy;
use super::transport::Transport;
use super::types::{SyncResult, SyncStatus};
pub use crate::config::sync::{resolve_auto_sync_interval_ms, AUTO_SYNC_DEFAULT_INTERVAL_SECONDS};
use crate::config::RuntimeConfig;
use crate::{log_err, log_info, log_warn};

fn sha_prefix(result: &SyncResult) -> String {
    result
        .commit_sha
        .as_deref()
        .map(|sha| sha.chars().take(8).collect())
        .unwrap_or_else(|| "unknown".to_string())
}

fn log_sync_result(
    label: &str,
    result: &SyncResult,
    noun: &str,
    source: &crate::config::DataSource,
) {
    let repo = source.log_label();
    let sha = sha_prefix(result);
    match result.status {
        SyncStatus::Updated => log_info(&format!(
            "{noun} updated from GitHub Release ({repo} @ {sha})."
        )),
        SyncStatus::UpToDate => log_info(&format!("{noun} is up to date ({repo} @ {sha}).")),
        SyncStatus::OfflineFallback => log_warn(&format!(
            "Network unavailable; using cached {label} ({repo} @ {sha}). Error: {}",
            result.error.clone().unwrap_or_default()
        )),
        SyncStatus::NoData => log_err(&format!(
            "{noun} sync failed for {repo} — no data. Error: {}",
            result.error.clone().unwrap_or_default()
        )),
    }
}

fn should_retry(status: SyncStatus) -> bool {
    status == SyncStatus::OfflineFallback || status == SyncStatus::NoData
}

/// `gamedataPairNeedsRetry` (#102): a commitSha mismatch alone must NOT
/// trigger dense retries — only offline_fallback / no_data do.
pub fn gamedata_pair_needs_retry(excel: SyncStatus, levels: SyncStatus) -> bool {
    should_retry(excel) || should_retry(levels)
}

pub(crate) async fn run_gamedata_sync(
    cfg: &RuntimeConfig,
    transport: &dyn Transport,
    force: bool,
) -> bool {
    if let Err(error) = super::source_guard::prepare(cfg) {
        log_err(&error);
        return true;
    }
    let excel = datasets::excel_archive_spec_with_source(&cfg.gamedata_path, &cfg.data_source);
    let levels = datasets::levels_archive_spec_with_source(&cfg.levels_path, &cfg.data_source);
    let (excel_result, levels_result) = match sync_release_archive_pair_with_policy(
        transport,
        &excel,
        &levels,
        force,
        &cfg.signature_policy,
    )
    .await
    {
        Ok(pair) => pair,
        Err(err) => {
            log_err(&format!("Startup sync threw unexpectedly: {err}"));
            return true;
        }
    };
    log_sync_result("data", &excel_result, "Data", &cfg.data_source);
    log_sync_result("level data", &levels_result, "Level data", &cfg.data_source);
    // Cache clearing (TS) corresponds here to the DataView signature swap:
    // an activation rewrites the pointer files, and the next tool call takes
    // a fresh snapshot — no in-place caches to flush in P2.
    gamedata_pair_needs_retry(excel_result.status, levels_result.status)
}

pub(crate) async fn run_story_sync(
    cfg: &RuntimeConfig,
    transport: &dyn Transport,
    force: bool,
) -> bool {
    if let Err(error) = super::source_guard::prepare(cfg) {
        log_err(&error);
        return true;
    }
    let spec = datasets::story_release_spec_with_source(&cfg.storyjson_zip, &cfg.data_source);
    let result = sync_release_with_source_and_policy(
        transport,
        &spec,
        force,
        &cfg.data_source,
        &cfg.signature_policy,
    )
    .await;
    log_sync_result("storyjson", &result, "Storyjson", &cfg.data_source);
    should_retry(result.status)
}

/// One images cycle: full baseline/delta chain, ORIGINAL_IMAGE picks the
/// shard set; offline/no_data arm the dense retry chain like the others.
pub(crate) async fn run_images_sync(
    cfg: &RuntimeConfig,
    transport: &dyn Transport,
    force: bool,
) -> bool {
    let result = super::images_sync::sync_images_with_policy(
        &cfg.images_path,
        transport,
        super::images_sync::ImagesSyncOpts {
            include_original: cfg.original_image,
            force_check: force,
        },
        &cfg.data_source,
        &cfg.signature_policy,
    )
    .await;
    let repo = cfg.data_source.log_label();
    let sha = sha_prefix(&result);
    match result.status {
        SyncStatus::Updated => {
            log_info(&format!(
                "Images updated from GitHub Release ({repo} @ {sha})."
            ));
        }
        SyncStatus::UpToDate => {
            log_info(&format!("Images are up to date ({repo} @ {sha})."));
        }
        SyncStatus::OfflineFallback => {
            log_warn(&format!(
                "Network unavailable; using cached images ({repo} @ {sha}). Error: {}",
                result.error.unwrap_or_default()
            ));
        }
        SyncStatus::NoData => {
            log_warn(&format!(
                "Images sync failed — no data. Error: {}",
                result.error.unwrap_or_default()
            ));
        }
    }
    matches!(
        result.status,
        SyncStatus::OfflineFallback | SyncStatus::NoData
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha_prefix_counts_characters() {
        let result = SyncResult::new(SyncStatus::Updated, Some("版本号🦀12345".into()), None);
        assert_eq!(sha_prefix(&result), "版本号🦀1234");
    }

    #[test]
    fn interval_parsing_matches_the_oracle() {
        assert_eq!(resolve_auto_sync_interval_ms(None), 3_600_000);
        assert_eq!(resolve_auto_sync_interval_ms(Some("3600")), 3_600_000);
        assert_eq!(resolve_auto_sync_interval_ms(Some(" 60 ")), 60_000);
        assert_eq!(resolve_auto_sync_interval_ms(Some("+604800")), 604_800_000);
        assert_eq!(resolve_auto_sync_interval_ms(Some("0")), 0);
        // Invalid spellings and out-of-range values fall back to the default.
        for raw in [
            "", "abc", "1.5", "1e3", "-5", "30", "604801", "0x10", "１０",
        ] {
            assert_eq!(resolve_auto_sync_interval_ms(Some(raw)), 3_600_000, "{raw}");
        }
        // Huge integers stay integers in JS and fall to the range check.
        assert_eq!(
            resolve_auto_sync_interval_ms(Some("999999999999999999999")),
            3_600_000
        );
    }

    #[test]
    fn pair_retry_rule_ignores_generation_mismatch() {
        assert!(gamedata_pair_needs_retry(
            SyncStatus::NoData,
            SyncStatus::UpToDate
        ));
        assert!(gamedata_pair_needs_retry(
            SyncStatus::UpToDate,
            SyncStatus::OfflineFallback
        ));
        assert!(!gamedata_pair_needs_retry(
            SyncStatus::UpToDate,
            SyncStatus::Updated
        ));
    }
}
