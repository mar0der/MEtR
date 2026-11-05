// The CLI build (no "app" feature) uses only part of the core.
#![cfg_attr(not(feature = "app"), allow(dead_code))]

use chrono::{Datelike, Local, NaiveDate, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use uuid::Uuid;
use walkdir::WalkDir;

#[cfg(feature = "app")]
mod app;
pub mod headless;
#[cfg(feature = "app")]
pub use app::run;

const MAX_SCAN_FILES_PER_SOURCE: usize = 50_000;
const MAX_SOURCE_TOTAL_BYTES: u64 = 5 * 1024 * 1024 * 1024; // 5 GB
const MAX_LINE_LENGTH: usize = 1_048_576; // 1 MB
const MAX_JSON_DEPTH: usize = 64;
/// App and CLI version (the CLI reports and self-updates against this).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const PARSER_VERSION: &str = "0.1.12";
const KEYRING_SERVICE: &str = "com.petarpetkov.metr.sync";
const KEYRING_USERNAME: &str = "auth_token";
const OFFICIAL_SERVER_HOST: &str = "metr.petarpetkov.com";

#[derive(Clone)]
struct AppState {
    db: Arc<Mutex<Connection>>,
}

fn configure_connection(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(Duration::from_secs(30))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;",
    )?;
    Ok(())
}

#[derive(Debug, Serialize)]
struct Source {
    id: String,
    provider_id: String,
    parser_id: String,
    display_name: String,
    path: String,
    enabled: bool,
    detection_confidence: String,
    last_scan_status: Option<String>,
    last_scan_message: Option<String>,
}

#[derive(Debug, Serialize)]
struct DetectedSource {
    provider_id: String,
    parser_id: String,
    display_name: String,
    path: String,
    confidence: String,
    found_file_count: usize,
    notes: String,
}

#[derive(Debug, Deserialize)]
struct AddSourceInput {
    path: String,
    provider_id: Option<String>,
    parser_id: Option<String>,
    display_name: Option<String>,
}

#[derive(Debug, Serialize)]
struct Subscription {
    id: String,
    provider_id: String,
    product_name: String,
    monthly_amount: f64,
    currency: String,
    billing_anchor_day: i64,
    enabled: bool,
    start_date: String,
    end_date: String,
    autorenew: bool,
}

#[derive(Debug, Deserialize)]
struct SubscriptionInput {
    provider_id: String,
    product_name: String,
    monthly_amount: f64,
    currency: String,
    billing_anchor_day: i64,
    start_date: String,
    end_date: String,
    autorenew: bool,
}

#[derive(Debug, Default)]
struct SubscriptionCostResult {
    total: f64,
    by_provider: HashMap<String, f64>,
    daily_total: BTreeMap<String, f64>,
    daily_by_provider: BTreeMap<String, HashMap<String, f64>>,
}

#[derive(Debug, Serialize)]
struct SyncStatus {
    configured: bool,
    server_url: String,
    logged_in: bool,
    username: Option<String>,
    device_name: Option<String>,
    last_sync_at: Option<String>,
    last_sync_attempt_at: Option<String>,
    pending_events: i64,
    sync_error_count: i64,
    /// Events the server rejected; kept aside so they no longer block the rest.
    quarantined_count: i64,
    last_sync_error: Option<String>,
    sync_enabled: bool,
    project_root: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LoginInput {
    login: String,
    password: String,
    server_url: String,
}

#[derive(Debug, Serialize)]
struct SyncResult {
    uploaded: usize,
    batches: usize,
    subscriptions_uploaded: usize,
    /// Events the server rejected in this sync and that were set aside.
    set_aside: usize,
    errors: Vec<String>,
}

#[derive(Debug, Serialize)]
struct DashboardSummary {
    providers: Vec<ProviderSummary>,
    totals: UsageTotals,
    subscriptions_total: f64,
    api_equivalent_total: f64,
    net_savings_vs_api: f64,
    break_even_progress: Option<f64>,
    top_projects: Vec<ProjectSummary>,
    recent_sessions: Vec<SessionSummary>,
}

#[derive(Debug, Serialize, Default, Clone)]
struct UsageTotals {
    input_tokens: i64,
    output_tokens: i64,
    cached_input_tokens: i64,
    cache_write_tokens: i64,
    cache_read_tokens: i64,
    reasoning_tokens: i64,
    tool_tokens: i64,
    unknown_tokens: i64,
    total_tokens: i64,
}

#[derive(Debug, Serialize)]
struct ProviderSummary {
    provider_id: String,
    display_name: String,
    totals: UsageTotals,
    api_equivalent_cost: f64,
    subscription_amount: f64,
    net_savings_vs_api: f64,
    source_count: i64,
    last_seen: Option<String>,
}

#[derive(Debug, Serialize)]
struct ProjectSummary {
    id: String,
    provider_id: String,
    display_name: String,
    path: Option<String>,
    totals: UsageTotals,
    api_equivalent_cost: f64,
    first_seen: Option<String>,
    last_seen: Option<String>,
}

#[derive(Debug, Serialize)]
struct SessionSummary {
    id: String,
    provider_id: String,
    project_name: Option<String>,
    project_path: Option<String>,
    model: Option<String>,
    event_type: Option<String>,
    timestamp: String,
    input_tokens: i64,
    effective_input_tokens: i64,
    output_tokens: i64,
    cached_tokens: i64,
    total_tokens: i64,
    input_cost: Option<f64>,
    output_cost: Option<f64>,
    cached_cost: Option<f64>,
    other_cost: Option<f64>,
    api_equivalent_cost: Option<f64>,
    confidence: String,
}

#[derive(Debug, Clone)]
struct ParsedEvent {
    provider_id: String,
    product_id: Option<String>,
    timestamp: String,
    project_path: Option<String>,
    conversation_id: Option<String>,
    message_id: Option<String>,
    request_id: Option<String>,
    model: Option<String>,
    event_type: Option<String>,
    input_tokens: i64,
    output_tokens: i64,
    cached_input_tokens: i64,
    cache_write_tokens: i64,
    /// Subset of cache_write_tokens written with the 1-hour TTL (billed at 2x input).
    cache_write_1h_tokens: i64,
    cache_read_tokens: i64,
    reasoning_tokens: i64,
    tool_tokens: i64,
    unknown_tokens: i64,
    source_offset: Option<i64>,
    raw_record_hash: String,
    confidence: String,
    warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct Pricing {
    id: String,
    input_per_1m: Option<f64>,
    output_per_1m: Option<f64>,
    cached_input_per_1m: Option<f64>,
    cache_write_per_1m: Option<f64>,
    cache_read_per_1m: Option<f64>,
    reasoning_per_1m: Option<f64>,
    tool_per_1m: Option<f64>,
}

/// Removes a source. Auto-detected folders are remembered as dismissed so the
/// next start or rescan does not add them back.
fn remove_source_row(conn: &Connection, source_id: &str) -> Result<(), String> {
    let auto_path: Option<String> = conn
        .query_row(
            "SELECT path FROM log_sources WHERE id = ?1 AND detection_confidence = 'auto'",
            params![source_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(to_string)?;
    if let Some(path) = auto_path {
        conn.execute(
            "INSERT OR REPLACE INTO dismissed_source_paths (path_key, dismissed_at) VALUES (?1, ?2)",
            params![path_key(Path::new(&path)), now()],
        )
        .map_err(to_string)?;
    }
    conn.execute("DELETE FROM log_sources WHERE id = ?1", params![source_id])
        .map_err(to_string)?;
    Ok(())
}

fn is_dismissed_source(conn: &Connection, path: &Path) -> Result<bool, String> {
    conn.query_row(
        "SELECT 1 FROM dismissed_source_paths WHERE path_key = ?1",
        params![path_key(path)],
        |_| Ok(()),
    )
    .optional()
    .map(|found| found.is_some())
    .map_err(to_string)
}

fn project_list(state: &AppState) -> Result<Value, String> {
    let conn = state.db.blocking_lock();
    let mut stmt = conn
        .prepare(
            "SELECT p.id, p.provider_id, p.display_name, p.path, pm.custom_name, pm.merged_into_project_id
             FROM projects p
             LEFT JOIN project_management pm ON pm.id = p.id
             ORDER BY COALESCE(pm.custom_name, p.display_name) ASC, p.path ASC",
        )
        .map_err(to_string)?;
    let rows: Vec<Value> = stmt
        .query_map([], |r| {
            let id: String = r.get(0)?;
            let provider_id: String = r.get(1)?;
            let display_name: String = r.get(2)?;
            let path: Option<String> = r.get(3)?;
            let custom_name: Option<String> = r.get(4)?;
            let merged_into: Option<String> = r.get(5)?;
            Ok(serde_json::json!({
                "id": id,
                "provider_id": provider_id,
                "display_name": display_name,
                "path": path,
                "custom_name": custom_name,
                "merged_into_project_id": merged_into,
                "effective_name": custom_name.as_deref().unwrap_or(&display_name),
            }))
        })
        .map_err(to_string)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(to_string)?;
    Ok(serde_json::json!({ "projects": rows }))
}

fn validate_merge_target(conn: &Connection, target_id: &str) -> Result<(), String> {
    let merged_into: Option<String> = conn
        .query_row(
            "SELECT merged_into_project_id FROM project_management WHERE id = ?1",
            params![target_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(to_string)?;
    if merged_into.is_some() {
        return Err("Target project is itself merged into another project.".to_string());
    }
    Ok(())
}

fn validate_project_path(path: &str, state: &AppState) -> Result<PathBuf, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Path is empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Path cannot start with '-'.".to_string());
    }
    if trimmed.contains("://") || trimmed.starts_with("\\\\") {
        return Err("URL-like or network paths are not allowed.".to_string());
    }

    let expanded = expand_tilde(trimmed);
    let canonical = std::fs::canonicalize(&expanded)
        .map_err(|e| format!("Path does not exist: {}", e))?;
    if !canonical.is_dir() {
        return Err("Path is not a directory.".to_string());
    }

    let conn = state.db.blocking_lock();
    let project_root = project_root_from_conn(&conn);
    let home = dirs::home_dir();
    let allowed = match (project_root.as_deref(), home.as_deref()) {
        (Some(root), Some(h)) => canonical.starts_with(root) || canonical.starts_with(h),
        (Some(root), None) => canonical.starts_with(root),
        (None, Some(h)) => canonical.starts_with(h),
        (None, None) => false,
    };
    if !allowed {
        return Err(
            "Path is outside the configured project root or home directory.".to_string(),
        );
    }
    Ok(canonical)
}

#[derive(Debug, Serialize)]
struct RecentSessionsResult {
    sessions: Vec<SessionSummary>,
    total_count: i64,
}

fn parse_subscription_date(value: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map_err(|_| format!("Invalid date '{}', expected YYYY-MM-DD", value))
}

fn subscription_overlaps(
    conn: &Connection,
    provider_id: &str,
    product_name: &str,
    start: NaiveDate,
    end: NaiveDate,
    exclude_id: Option<&str>,
) -> Result<bool, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, start_date, end_date FROM subscriptions
             WHERE provider_id = ?1 AND product_name = ?2 AND enabled = 1",
        )
        .map_err(to_string)?;
    let rows = stmt
        .query_map(params![provider_id, product_name], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(to_string)?;
    for row in rows {
        let (id, s, e) = row.map_err(to_string)?;
        if exclude_id.map(|ex| ex == id).unwrap_or(false) {
            continue;
        }
        let s = parse_subscription_date(&s)?;
        let e = parse_subscription_date(&e)?;
        if start <= e && s <= end {
            return Ok(true);
        }
    }
    Ok(false)
}

fn validate_subscription_input(input: &SubscriptionInput) -> Result<(NaiveDate, NaiveDate), String> {
    if input.monthly_amount <= 0.0 {
        return Err("Monthly amount must be greater than zero.".to_string());
    }
    if input.billing_anchor_day < 1 || input.billing_anchor_day > 31 {
        return Err("Billing anchor day must be between 1 and 31.".to_string());
    }
    let start = parse_subscription_date(&input.start_date)?;
    let end = parse_subscription_date(&input.end_date)?;
    if end < start {
        return Err("End date cannot be before start date.".to_string());
    }
    Ok((start, end))
}

fn row_to_subscription(r: &rusqlite::Row) -> Result<Subscription, rusqlite::Error> {
    Ok(Subscription {
        id: r.get(0)?,
        provider_id: r.get(1)?,
        product_name: r.get(2)?,
        monthly_amount: r.get(3)?,
        currency: r.get(4)?,
        billing_anchor_day: r.get(5)?,
        enabled: r.get::<_, i64>(6)? == 1,
        start_date: r.get(7)?,
        end_date: r.get(8)?,
        autorenew: r.get::<_, i64>(9)? == 1,
    })
}

fn ensure_subscription_renewals(conn: &Connection) -> rusqlite::Result<()> {
    let today = Local::now().date_naive();
    let mut stmt = conn.prepare(
        "SELECT id, provider_id, product_name, monthly_amount, currency, billing_anchor_day,
         start_date, end_date
         FROM subscriptions
         WHERE enabled = 1 AND autorenew = 1 AND end_date < ?1
         ORDER BY provider_id, product_name, start_date",
    )?;
    let rows: Vec<(String, String, String, f64, String, i64, String, String)> = stmt
        .query_map(params![today.format("%Y-%m-%d").to_string()], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (id, provider_id, product_name, monthly_amount, currency, anchor_day, start_str, end_str) in rows {
        let anchor = anchor_day.clamp(1, 31) as u32;
        let mut current_end = parse_date_from_rfc3339(&end_str)
            .or_else(|| NaiveDate::parse_from_str(&end_str, "%Y-%m-%d").ok())
            .unwrap_or(today);
        let original_start = parse_date_from_rfc3339(&start_str)
            .or_else(|| NaiveDate::parse_from_str(&start_str, "%Y-%m-%d").ok())
            .unwrap_or(today);

        // Defensive: stop after many cycles to avoid runaway inserts.
        let mut safety = 0;
        while current_end < today && safety < 120 {
            safety += 1;
            let next_start = current_end + chrono::Duration::days(1);
            let next_end = billing_cycle_end(next_start, anchor);

            // Do not renew if another subscription for the same account already covers this period.
            if subscription_overlaps(
                conn,
                &provider_id,
                &product_name,
                next_start,
                next_end,
                Some(&id),
            )
            .unwrap_or(false)
            {
                break;
            }

            let new_id = Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO subscriptions
                 (id, provider_id, product_name, monthly_amount, currency, billing_anchor_day, billing_anchor_time,
                  start_date, end_date, autorenew, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, '00:00:00', ?7, ?8, 1, 1, ?9, ?9)",
                params![
                    new_id,
                    provider_id,
                    product_name,
                    monthly_amount,
                    currency,
                    anchor_day,
                    next_start.format("%Y-%m-%d").to_string(),
                    next_end.format("%Y-%m-%d").to_string(),
                    now()
                ],
            )?;
            current_end = next_end;
        }

        // If the original row ended before today but we could not create a future instance
        // (e.g. safety limit), leave autorenew on the original row. Otherwise keep it as-is.
        let _ = (id, original_start);
    }
    Ok(())
}

fn subscription_cost_for_period(
    conn: &Connection,
    from: NaiveDate,
    to: NaiveDate,
    provider_ids: Option<&HashSet<String>>,
) -> Result<SubscriptionCostResult, String> {
    let mut stmt = conn
        .prepare(
            "SELECT provider_id, monthly_amount, start_date, end_date
             FROM subscriptions
             WHERE enabled = 1 AND start_date <= ?1 AND end_date >= ?2",
        )
        .map_err(to_string)?;
    let from_str = from.format("%Y-%m-%d").to_string();
    let to_str = to.format("%Y-%m-%d").to_string();
    let rows = stmt
        .query_map(params![to_str, from_str], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(to_string)?;

    let mut result = SubscriptionCostResult::default();
    for row in rows {
        let (provider_id, monthly_amount, start_str, end_str) = row.map_err(to_string)?;
        if let Some(ids) = provider_ids {
            if !ids.contains(&provider_id) {
                continue;
            }
        }
        let start = NaiveDate::parse_from_str(&start_str, "%Y-%m-%d").map_err(to_string)?;
        let end = NaiveDate::parse_from_str(&end_str, "%Y-%m-%d").map_err(to_string)?;
        let overlap_start = from.max(start);
        let overlap_end = to.min(end);
        if overlap_start > overlap_end {
            continue;
        }
        let cycle_days = days_in_inclusive_range(start, end) as f64;
        if cycle_days <= 0.0 {
            continue;
        }
        let daily_rate = monthly_amount / cycle_days;
        let overlap_days = days_in_inclusive_range(overlap_start, overlap_end);
        let cost = overlap_days as f64 * daily_rate;
        *result.by_provider.entry(provider_id.clone()).or_insert(0.0) += cost;
        result.total += cost;

        let mut d = overlap_start;
        while d <= overlap_end {
            let key = d.format("%Y-%m-%d").to_string();
            *result.daily_total.entry(key.clone()).or_insert(0.0) += daily_rate;
            *result
                .daily_by_provider
                .entry(key.clone())
                .or_default()
                .entry(provider_id.clone())
                .or_insert(0.0) += daily_rate;
            d += chrono::Duration::days(1);
        }
    }
    Ok(result)
}

#[derive(Debug, Deserialize)]
struct AddPricingInput {
    provider_id: String,
    model: String,
    input_per_1m: Option<f64>,
    output_per_1m: Option<f64>,
    cached_input_per_1m: Option<f64>,
    cache_write_per_1m: Option<f64>,
    cache_read_per_1m: Option<f64>,
    reasoning_per_1m: Option<f64>,
    tool_per_1m: Option<f64>,
    source_url: Option<String>,
}

fn query_missing_models(conn: &Connection) -> Result<Vec<Value>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT u.provider_id, u.model, u.event_count
             FROM (
               SELECT provider_id, model, COUNT(*) as event_count
               FROM usage_events
               WHERE model IS NOT NULL AND model != ''
               GROUP BY provider_id, model
             ) u
             WHERE NOT EXISTS (
                 SELECT 1 FROM pricing_catalogs p
                 WHERE p.provider_id = u.provider_id
                   AND (lower(p.model) = lower(u.model)
                        OR EXISTS (
                          SELECT 1 FROM json_each(p.aliases_json)
                          WHERE lower(json_each.value) = lower(u.model)
                        ))
               )
             ORDER BY u.event_count DESC",
        )
        .map_err(to_string)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(serde_json::json!({
                "provider_id": r.get::<_, String>(0)?,
                "model": r.get::<_, String>(1)?,
                "event_count": r.get::<_, i64>(2)?,
            }))
        })
        .map_err(to_string)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(to_string)
}

fn ensure_sync_config(conn: &Connection) -> Result<(), String> {
    let exists: bool = conn
        .query_row("SELECT 1 FROM sync_config WHERE id = 1", [], |_| Ok(true))
        .unwrap_or(false);
    if !exists {
        let now = now();
        let default_root = default_project_root();
        conn.execute(
            "INSERT INTO sync_config (id, server_url, project_root, created_at, updated_at)
             VALUES (1, 'https://metr.petarpetkov.com', ?1, ?2, ?2)",
            params![default_root, now],
        )
        .map_err(to_string)?;
    } else {
        // Backfill the default project root for existing users who got a NULL column.
        let is_null: bool = conn
            .query_row(
                "SELECT project_root IS NULL FROM sync_config WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if is_null {
            let default_root = default_project_root();
            let _ = conn.execute(
                "UPDATE sync_config SET project_root = ?1, updated_at = ?2 WHERE id = 1",
                params![default_root, now()],
            );
        }
    }
    Ok(())
}

fn default_project_root() -> Option<String> {
    if std::env::consts::OS == "macos" {
        dirs::home_dir().map(|h| h.join("Developer").to_string_lossy().to_string())
    } else {
        None
    }
}

fn keyring_entry() -> Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USERNAME)
}

/// When set (headless CLI/daemon), the sync token lives in this 0600 file
/// instead of the OS keychain, which servers usually do not have.
static TOKEN_FILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn get_sync_token(_conn: &Connection) -> Result<Option<String>, String> {
    if let Some(path) = TOKEN_FILE.get() {
        return match fs::read_to_string(path) {
            Ok(token) if token.trim().is_empty() => Ok(None),
            Ok(token) => Ok(Some(token.trim().to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Failed to read sync token file: {e}")),
        };
    }
    match keyring_entry() {
        Ok(entry) => match entry.get_password() {
            Ok(token) if token.is_empty() => Ok(None),
            Ok(token) => Ok(Some(token)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("Failed to read sync token from keychain: {}", e)),
        },
        Err(e) => Err(format!("Failed to access keychain: {}", e)),
    }
}

fn set_sync_token(_conn: &Connection, token: &str) -> Result<(), String> {
    if let Some(path) = TOKEN_FILE.get() {
        return headless::write_private_file(path, token);
    }
    let entry = keyring_entry().map_err(|e| format!("Failed to access keychain: {}", e))?;
    entry
        .set_password(token)
        .map_err(|e| format!("Failed to store sync token in keychain: {}", e))
}

fn delete_sync_token(_conn: &Connection) -> Result<(), String> {
    if let Some(path) = TOKEN_FILE.get() {
        return match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("Failed to delete sync token file: {e}"))
            }
            _ => Ok(()),
        };
    }
    match keyring_entry() {
        Ok(entry) => match entry.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("Failed to delete sync token from keychain: {}", e)),
        },
        Err(e) => Err(format!("Failed to access keychain: {}", e)),
    }
}

fn validate_server_url(url: &str) -> Result<(String, Option<String>), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Server URL is required.".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("Invalid server URL: {}", e))?;
    if parsed.scheme() != "https" {
        return Err("Server URL must use HTTPS.".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or("Server URL must include a host.")?
        .to_lowercase();
    let warning = if host != OFFICIAL_SERVER_HOST {
        Some(format!(
            "You are connecting to an unofficial server ({}). The official server is {}.",
            host, OFFICIAL_SERVER_HOST
        ))
    } else {
        None
    };
    Ok((trimmed.to_string(), warning))
}

fn validate_source_path(path: &str) -> Result<PathBuf, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Path is empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Path cannot start with '-'.".to_string());
    }
    if trimmed.contains("://") || trimmed.starts_with("\\\\") {
        return Err("URL-like or network paths are not allowed.".to_string());
    }

    let expanded = expand_tilde(trimmed);
    let canonical = std::fs::canonicalize(&expanded)
        .map_err(|e| format!("Path does not exist: {}", e))?;
    if !canonical.is_dir() {
        return Err("Path is not a directory.".to_string());
    }

    if is_dangerous_root(&canonical) {
        return Err(format!(
            "Refusing to add protected system directory: {}",
            canonical.display()
        ));
    }
    Ok(canonical)
}

fn is_dangerous_root(path: &Path) -> bool {
    let dangerous: Vec<PathBuf> = {
        #[cfg(target_family = "unix")]
        {
            vec!["/", "/etc", "/System", "/usr", "/bin", "/sbin", "/opt", "/var", "/tmp", "/dev", "/home", "/Users"]
                .into_iter()
                .map(PathBuf::from)
                .collect()
        }
        #[cfg(target_os = "windows")]
        {
            vec![
                "C:\\",
                "C:\\Windows",
                "C:\\Program Files",
                "C:\\Program Files (x86)",
                "C:\\ProgramData",
                "C:\\Users",
            ]
            .into_iter()
            .map(PathBuf::from)
            .collect()
        }
    };
    dangerous.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|r| r == *path)
            .unwrap_or(false)
    })
}

fn get_sync_config(conn: &Connection) -> Result<SyncStatus, String> {
    ensure_sync_config(conn)?;
    let row = conn
        .query_row(
            "SELECT server_url, device_name, username, last_sync_at, sync_enabled, last_sync_error, last_sync_attempt_at, project_root
             FROM sync_config WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)? == 1,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            },
        )
        .map_err(to_string)?;
    let token = get_sync_token(conn)?;

    let pending: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM usage_events WHERE synced_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    let sync_error_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM usage_events WHERE synced_at IS NULL AND sync_error IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    let quarantined_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM usage_events WHERE synced_at IS NULL AND sync_quarantined_at IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    Ok(SyncStatus {
        configured: true,
        server_url: row.0,
        logged_in: token.is_some(),
        username: row.2,
        device_name: row.1,
        last_sync_at: row.3,
        last_sync_attempt_at: row.6,
        pending_events: pending,
        sync_error_count,
        quarantined_count,
        last_sync_error: row.5,
        sync_enabled: row.4,
        project_root: row.7,
    })
}

/// Logs in to the sync server and stores the token. `device_name` defaults
/// to `<os>-<hostname>`.
fn login_with_password(
    conn: &Connection,
    input: &LoginInput,
    device_name: Option<String>,
) -> Result<SyncStatus, String> {
    ensure_sync_config(conn)?;

    let device_name = device_name.unwrap_or_else(|| {
        format!(
            "{}-{}",
            std::env::consts::OS,
            whoami::fallible::hostname().unwrap_or_else(|_| "unknown".to_string())
        )
    });

    let (validated, _warning) = validate_server_url(&input.server_url)?;

    let client = reqwest::blocking::Client::new();
    let url = format!("{}/api/v1/auth/login", validated.trim_end_matches('/'));
    let resp = client
        .post(&url)
        .json(&serde_json::json!({
            "login": input.login,
            "password": input.password,
            "device_name": device_name,
        }))
        .send()
        .map_err(|e| format!("Login request failed: {}", e))?;

    if !resp.status().is_success() {
        let body = resp.text().unwrap_or_default();
        return Err(format!("Login failed: {}", body));
    }

    let data: Value = resp
        .json()
        .map_err(|e| format!("Invalid login response: {}", e))?;
    let token = data
        .get("token")
        .and_then(|t| t.as_str())
        .ok_or("No token in login response")?;
    let username = data
        .get("user")
        .and_then(|u| u.get("username"))
        .and_then(|u| u.as_str())
        .unwrap_or(&input.login)
        .to_string();

    let now = now();
    conn.execute(
        "UPDATE sync_config SET server_url = ?1, auth_token = NULL, username = ?2, device_name = ?3, sync_enabled = 1, updated_at = ?4 WHERE id = 1",
        params![validated, username, device_name, now],
    )
    .map_err(to_string)?;
    set_sync_token(conn, token)?;
    let _ = pull_pricing_from_server(conn);

    get_sync_config(conn)
}

/// Revokes the token on the server (best effort) and forgets it locally.
fn logout(conn: &Connection) -> Result<SyncStatus, String> {
    ensure_sync_config(conn)?;

    let server_url: String = conn
        .query_row(
            "SELECT server_url FROM sync_config WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .map_err(to_string)?;
    if let Some(token) = get_sync_token(conn)? {
        let _ = reqwest::blocking::Client::new()
            .post(format!(
                "{}/api/v1/auth/logout",
                server_url.trim_end_matches('/')
            ))
            .header("Authorization", format!("Bearer {}", token))
            .header("Accept", "application/json")
            .send();
    }

    delete_sync_token(conn)?;
    let now = now();
    conn.execute(
        "UPDATE sync_config SET auth_token = NULL, username = NULL, user_id = NULL, last_sync_at = NULL, sync_enabled = 0, updated_at = ?1 WHERE id = 1",
        params![now],
    )
    .map_err(to_string)?;

    get_sync_config(conn)
}

fn dashboard_summary(conn: &Connection) -> Result<DashboardSummary, String> {
    let mut providers = query_provider_summaries(conn)?;
    let top_projects = query_top_projects(conn)?;
    let (recent_sessions, _) = query_recent_sessions(conn, None, 0, 30)?;

    let today = Local::now().date_naive();
    let month_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1)
        .unwrap_or(today);
    let sub_costs = subscription_cost_for_period(conn, month_start, today, None)?;

    let mut subscriptions_total = 0.0;
    let mut api_equivalent_total = 0.0;
    for provider in &mut providers {
        let sub = sub_costs.by_provider.get(&provider.provider_id).copied().unwrap_or(0.0);
        provider.subscription_amount = sub;
        provider.net_savings_vs_api = provider.api_equivalent_cost - sub;
        subscriptions_total += sub;
        api_equivalent_total += provider.api_equivalent_cost;
    }

    let totals = sum_usage(&providers);
    let break_even_progress = if subscriptions_total > 0.0 {
        Some(api_equivalent_total / subscriptions_total)
    } else {
        None
    };
    Ok(DashboardSummary {
        providers,
        totals,
        subscriptions_total,
        api_equivalent_total,
        net_savings_vs_api: api_equivalent_total - subscriptions_total,
        break_even_progress,
        top_projects,
        recent_sessions,
    })
}

/// How long a sync may wait on the server.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SyncPatience {
    /// Desktop app: it holds the database lock while syncing, so stop at the
    /// first 429/5xx (as before) and retry network errors only briefly.
    ReturnQuickly,
    /// Headless timer: nobody waits on it, so ride out rate limits.
    WaitForServer,
}

/// Posts one batch. Patient mode retries network errors and 5xx with backoff,
/// and 429 after the server's Retry-After (capped), up to 5 attempts; quick
/// mode retries only network errors, 3 attempts. Other HTTP errors are
/// returned to the caller. The server dedupes, so retrying a batch that did
/// arrive is harmless.
const SYNC_BATCH_SIZE: usize = 250;
/// More events found by splitting (the server did not name them) than this in
/// one sync points at a server-side problem, so sync stops instead.
const MAX_QUARANTINE_PER_SYNC: usize = 50;
/// Unnamed refusals in a row, with no batch accepted, before sync treats it as a server problem.
const MAX_UNPROVEN_IN_A_ROW: usize = 3;

#[derive(Debug, PartialEq)]
enum Rejection {
    /// The server named these events (index in the batch, reason); set them aside.
    Events(Vec<(usize, String)>),
    /// A single-event batch refused without naming it. Only set aside when a
    /// smaller batch succeeded in this sync, i.e. the refusal is about this event.
    Unnamed(String),
    /// The batch was refused as a whole; retry with smaller batches to find the bad event.
    Split,
    /// Not caused by the events (auth, missing endpoint, server error): stop and retry next sync.
    Stop,
}

/// Decides what to do with a batch the server refused. Laravel answers a bad
/// event with 422 and `errors` keyed `events.<index>.<field>`.
fn classify_rejection(status: u16, body: &str, batch_len: usize) -> Rejection {
    if !matches!(status, 400 | 413 | 422) {
        return Rejection::Stop;
    }
    if status == 422 {
        if let Ok(Value::Object(root)) = serde_json::from_str::<Value>(body) {
            if let Some(Value::Object(errs)) = root.get("errors") {
                let mut bad: std::collections::BTreeMap<usize, Vec<String>> = Default::default();
                for (key, messages) in errs {
                    let index = key
                        .strip_prefix("events.")
                        .and_then(|rest| rest.split('.').next())
                        .and_then(|i| i.parse::<usize>().ok())
                        .filter(|i| *i < batch_len);
                    if let Some(index) = index {
                        let text = match messages {
                            Value::Array(items) => items
                                .iter()
                                .filter_map(|m| m.as_str())
                                .collect::<Vec<_>>()
                                .join(" "),
                            other => other.to_string(),
                        };
                        bad.entry(index).or_default().push(truncate_chars(&text, 200));
                    }
                }
                if !bad.is_empty() {
                    return Rejection::Events(
                        bad.into_iter().map(|(i, reasons)| (i, reasons.join("; "))).collect(),
                    );
                }
                // Validation failed on the request itself (e.g. device_uuid), not an event.
                return Rejection::Stop;
            }
        }
    }
    if batch_len > 1 {
        Rejection::Split
    } else {
        Rejection::Unnamed(truncate_chars(body, 200))
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

fn post_with_retry(
    client: &reqwest::blocking::Client,
    base_url: &str,
    auth_header: &str,
    payload: &Value,
    event_count: usize,
    payload_bytes: usize,
    patience: SyncPatience,
) -> Result<reqwest::blocking::Response, String> {
    let patient = patience == SyncPatience::WaitForServer;
    let attempts: u32 = if patient { 5 } else { 3 };
    let mut last_error = String::new();
    for attempt in 0..attempts {
        let backoff = if patient {
            Duration::from_secs(2u64.pow(attempt + 1).min(30))
        } else {
            Duration::from_secs(2u64.pow(attempt))
        };
        match client
            .post(format!("{}/api/v1/sync/events", base_url))
            .header("Authorization", auth_header)
            .header("Accept", "application/json")
            .json(payload)
            .send()
        {
            Ok(resp) if patient && resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                let wait = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(30)
                    .clamp(1, 120);
                last_error = format!("Rate limited by the server (HTTP 429), waited {wait} s");
                eprintln!("[Sync] {last_error}");
                std::thread::sleep(Duration::from_secs(wait));
                continue;
            }
            Ok(resp) if patient && resp.status().is_server_error() && attempt + 1 < attempts => {
                last_error = format!("Server error (HTTP {})", resp.status());
                eprintln!("[Sync] {last_error}, retrying");
            }
            Ok(resp) => return Ok(resp),
            Err(e) => {
                last_error = format!(
                    "Sync request failed ({} events, ~{} bytes, attempt {}): {}",
                    event_count,
                    payload_bytes,
                    attempt + 1,
                    e
                );
                if let Some(source) = e.source() {
                    last_error.push_str(&format!(" | caused by: {}", source));
                }
            }
        }
        if attempt + 1 < attempts {
            std::thread::sleep(backoff);
        }
    }
    Err(last_error)
}

fn perform_sync<F>(
    conn: &Connection,
    force_all: bool,
    patience: SyncPatience,
    progress: F,
) -> Result<SyncResult, String>
where
    F: FnMut(usize, usize),
{
    perform_sync_limited(conn, force_all, patience, usize::MAX, progress)
}

/// Like `perform_sync`, but stops after `max_batches` uploads so a caller
/// holding the DB lock (the background pass) releases it; the rest goes next pass.
fn perform_sync_limited<F>(
    conn: &Connection,
    force_all: bool,
    patience: SyncPatience,
    max_batches: usize,
    progress: F,
) -> Result<SyncResult, String>
where
    F: FnMut(usize, usize),
{
    ensure_sync_config(conn)?;
    let token = get_sync_token(conn)?.ok_or("Not logged in. Please log in first.")?;
    perform_sync_with_token_limited(conn, &token, force_all, patience, max_batches, progress)
}

fn perform_sync_with_token<F>(
    conn: &Connection,
    token: &str,
    force_all: bool,
    patience: SyncPatience,
    progress: F,
) -> Result<SyncResult, String>
where
    F: FnMut(usize, usize),
{
    perform_sync_with_token_limited(conn, token, force_all, patience, usize::MAX, progress)
}

fn perform_sync_with_token_limited<F>(
    conn: &Connection,
    token: &str,
    force_all: bool,
    patience: SyncPatience,
    max_batches: usize,
    mut progress: F,
) -> Result<SyncResult, String>
where
    F: FnMut(usize, usize),
{
    ensure_sync_config(conn)?;

    let server_url: String = conn
        .query_row(
            "SELECT server_url FROM sync_config WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .map_err(to_string)?;
    let device_uuid: Option<String> = conn
        .query_row(
            "SELECT device_uuid FROM sync_config WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(to_string)?
        .flatten();

    let device_uuid = match device_uuid {
        Some(uuid) => uuid,
        None => {
            let uuid = Uuid::new_v4().to_string();
            conn.execute(
                "UPDATE sync_config SET device_uuid = ?1, updated_at = ?2 WHERE id = 1",
                params![uuid, now()],
            )
            .map_err(to_string)?;
            uuid
        }
    };

    let base_url = server_url.trim_end_matches('/');
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;
    let auth_header = format!("Bearer {}", token);

    let device_name = conn
        .query_row(
            "SELECT device_name FROM sync_config WHERE id = 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_else(|_| format!("{}-unknown", std::env::consts::OS));

    let os_version = {
        let d = whoami::distro();
        if d.is_empty() {
            whoami::platform().to_string()
        } else {
            d
        }
    };
    let reg_resp = client
        .post(format!("{}/api/v1/devices/register", base_url))
        .header("Authorization", &auth_header)
        .header("Accept", "application/json")
        .json(&serde_json::json!({
            "device_uuid": device_uuid,
            "display_name": device_name,
            "platform": std::env::consts::OS,
            "hostname_hash": hash(&whoami::fallible::hostname().unwrap_or_else(|_| "unknown".to_string())),
            "os_version": os_version,
            "app_version": env!("CARGO_PKG_VERSION"),
        }))
        .send()
        .map_err(|e| {
            let mut detail = format!("Device registration failed: {}", e);
            if let Some(source) = e.source() {
                detail.push_str(&format!(" | caused by: {}", source));
            }
            detail
        })?;

    if !reg_resp.status().is_success() {
        let body = reg_resp.text().unwrap_or_default();
        return Err(format!("Device registration failed: {}", body));
    }

    let mut errors = Vec::new();
    let subscriptions_uploaded = match sync_subscriptions(conn, &client, base_url, &auth_header) {
        Ok(count) => count,
        Err(error) => {
            errors.push(format!("Subscription sync failed: {error}"));
            0
        }
    };

    if force_all {
        conn.execute(
            "UPDATE usage_events
             SET synced_at = NULL, sync_batch_id = NULL, sync_error = NULL,
                 sync_quarantined_at = NULL, updated_at = ?1",
            params![now()],
        )
        .map_err(to_string)?;
    }

    // Set-aside events are retried once a day, in case a newer server accepts them.
    let retry_quarantined_before = (Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
    let total_pending: usize = conn
        .query_row(
            "SELECT COUNT(*) FROM usage_events WHERE synced_at IS NULL
               AND (sync_quarantined_at IS NULL OR sync_quarantined_at < ?1)",
            params![retry_quarantined_before],
            |r| r.get(0),
        )
        .unwrap_or(0);

    eprintln!("[Sync] Starting sync. Pending events: {}, force_all: {}", total_pending, force_all);

    let mut total_uploaded = 0usize;
    let mut batch_count = 0usize;
    let mut batch_limit = SYNC_BATCH_SIZE;
    let mut quarantined_now = 0usize;
    let mut unnamed_set_aside = 0usize;
    let mut split_batch_succeeded = false;
    // Unnamed single refusals set aside before any batch succeeded in this
    // sync: kept aside only if a later batch succeeds (then the server works
    // and these events are the problem), put back otherwise.
    let mut unproven: Vec<String> = Vec::new();

    loop {
        if batch_count >= max_batches {
            break;
        }
        let mut stmt = conn
            .prepare(
                "SELECT u.id, u.provider_id, u.timestamp, u.model,
                 u.input_tokens, u.output_tokens, u.cached_input_tokens,
                 u.cache_write_tokens, u.cache_read_tokens,
                 u.reasoning_tokens, u.tool_tokens, u.unknown_tokens,
                 u.source_hash, u.raw_record_hash, u.source_file_path, u.source_offset,
                 u.official_api_cost_usd, u.pricing_match_confidence, u.warnings_json,
                 p.path, p.display_name,
                 c.external_conversation_id, c.display_name,
                 u.created_at, u.updated_at, u.message_id, u.request_id, u.cache_write_1h_tokens
                 FROM usage_events u
                 LEFT JOIN projects p ON p.id = u.project_id
                 LEFT JOIN conversations c ON c.id = u.conversation_id
                 WHERE u.synced_at IS NULL
                   AND (u.sync_quarantined_at IS NULL OR u.sync_quarantined_at < ?1)
                 ORDER BY u.timestamp ASC
                 LIMIT ?2",
            )
            .map_err(to_string)?;

        let events: Vec<Value> = stmt
            .query_map(params![retry_quarantined_before, batch_limit as i64], |r| {
                let project_path: Option<String> = r.get(19)?;
                let project_display: Option<String> = r.get(20)?;
                let conversation_external: Option<String> = r.get(21)?;
                let conversation_display: Option<String> = r.get(22)?;
                let cost: Option<f64> = r.get(16)?;
                let pricing_match_confidence: String = r.get(17)?;
                let warnings_json: String = r.get(18)?;
                let warnings = serde_json::from_str::<Value>(&warnings_json)
                    .unwrap_or_else(|_| Value::Array(vec![]));
                Ok(serde_json::json!({
                    "source_event_id": r.get::<_, String>(0)?,
                    "source_event_hash": r.get::<_, String>(13)?,
                    "source_file_hash": r.get::<_, String>(12)?,
                    "source_offset": r.get::<_, Option<i64>>(15)?,
                    "provider_id": r.get::<_, String>(1)?,
                    "timestamp": r.get::<_, String>(2)?,
                    "model": r.get::<_, Option<String>>(3)?,
                    "project": project_path.map(|root_path| serde_json::json!({
                        "root_path": root_path,
                        "display_name": project_display,
                    })),
                    "conversation": conversation_external.map(|external_conversation_id| serde_json::json!({
                        "external_conversation_id": external_conversation_id,
                        "display_name": conversation_display,
                    })),
                    "tokens": {
                        "input": r.get::<_, i64>(4)?,
                        "output": r.get::<_, i64>(5)?,
                        "cached_input": r.get::<_, i64>(6)?,
                        "cache_write": r.get::<_, i64>(7)?,
                        "cache_write_1h": r.get::<_, i64>(27)?,
                        "cache_read": r.get::<_, i64>(8)?,
                        "reasoning": r.get::<_, i64>(9)?,
                        "tool": r.get::<_, i64>(10)?,
                        "unknown": r.get::<_, i64>(11)?,
                    },
                    "client_cost": cost.map(|official_api_cost_usd| serde_json::json!({
                        "official_api_cost_usd": official_api_cost_usd,
                        "pricing_match_confidence": pricing_match_confidence,
                    })),
                    "warnings": warnings,
                    "client_created_at": r.get::<_, String>(23)?,
                    "client_updated_at": r.get::<_, String>(24)?,
                    "message_id": r.get::<_, Option<String>>(25)?,
                    "request_id": r.get::<_, Option<String>>(26)?,
                }))
            })
            .map_err(to_string)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(to_string)?;

        if events.is_empty() {
            break;
        }

        let client_batch_id = format!("{}-{}", device_uuid, Uuid::new_v4());
        let payload = serde_json::json!({
            "device_uuid": device_uuid,
            "client_batch_id": client_batch_id,
            "events": events,
        });
        let payload_bytes = serde_json::to_string(&payload).unwrap_or_default().len();
        let resp = post_with_retry(
            &client,
            base_url,
            &auth_header,
            &payload,
            events.len(),
            payload_bytes,
            patience,
        )?;

        if resp.status().is_success() {
            let now = now();
            let event_ids: Vec<String> = events
                .iter()
                .filter_map(|e| {
                    e.get("source_event_id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .collect();

            let tx = conn.unchecked_transaction().map_err(to_string)?;
            for id in event_ids {
                tx.execute(
                    "UPDATE usage_events
                     SET synced_at = ?1, sync_batch_id = ?2, sync_error = NULL,
                         sync_quarantined_at = NULL, updated_at = ?1
                     WHERE id = ?3",
                    params![now, client_batch_id, id],
                )
                .map_err(to_string)?;
            }
            tx.commit().map_err(to_string)?;

            total_uploaded += events.len();
            batch_count += 1;
            if batch_limit < SYNC_BATCH_SIZE {
                split_batch_succeeded = true;
            }
            unproven.clear();
            batch_limit = (batch_limit * 2).min(SYNC_BATCH_SIZE);
            eprintln!("[Sync] Batch {} uploaded successfully ({} events). Total: {}/{}", batch_count, events.len(), total_uploaded, total_pending);
            progress(total_uploaded, total_pending);
        } else {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            let bad = match classify_rejection(status.as_u16(), &body, events.len()) {
                Rejection::Events(bad) => Some(bad),
                Rejection::Unnamed(reason) => {
                    if unnamed_set_aside >= MAX_QUARANTINE_PER_SYNC || unproven.len() >= MAX_UNPROVEN_IN_A_ROW {
                        let error_msg = format!(
                            "The server refused {} events in a row without naming them (HTTP {status}); this looks like a server problem, stopped: {}",
                            if unproven.len() >= MAX_UNPROVEN_IN_A_ROW { unproven.len() + 1 } else { unnamed_set_aside + 1 },
                            truncate_chars(&body, 500)
                        );
                        eprintln!("[Sync] {}", error_msg);
                        errors.push(error_msg);
                        break;
                    }
                    unnamed_set_aside += 1;
                    if !split_batch_succeeded {
                        if let Some(id) = events[0].get("source_event_id").and_then(|v| v.as_str()) {
                            unproven.push(id.to_string());
                        }
                    }
                    Some(vec![(0, reason)])
                }
                Rejection::Split => {
                    batch_limit = (events.len() / 2).max(1);
                    eprintln!("[Sync] The server refused a batch of {} (HTTP {status}); retrying in batches of {batch_limit}", events.len());
                    continue;
                }
                Rejection::Stop => None,
            };
            if let Some(bad) = bad {
                let at = now();
                let tx = conn.unchecked_transaction().map_err(to_string)?;
                for (index, reason) in &bad {
                    if let Some(id) = events[*index].get("source_event_id").and_then(|v| v.as_str()) {
                        tx.execute(
                            "UPDATE usage_events SET sync_error = ?1, sync_quarantined_at = ?2, updated_at = ?2 WHERE id = ?3",
                            params![format!("Rejected by the server (HTTP {status}): {reason}"), at, id],
                        )
                        .map_err(to_string)?;
                    }
                }
                tx.commit().map_err(to_string)?;
                quarantined_now += bad.len();
                eprintln!("[Sync] The server rejected {} event(s); set aside, continuing with the rest", bad.len());
                continue;
            }
            let error_msg = format!("Batch {} failed (HTTP {}): {}", batch_count + 1, status, body);
            eprintln!("[Sync] {}", error_msg);
            errors.push(error_msg);
            let failed_at = now();
            for event in &events {
                if let Some(id) = event.get("source_event_id").and_then(|v| v.as_str()) {
                    conn.execute(
                        "UPDATE usage_events SET sync_error = ?1, updated_at = ?2 WHERE id = ?3",
                        params![errors.last().cloned().unwrap_or_default(), failed_at, id],
                    )
                    .map_err(to_string)?;
                }
            }
            break;
        }
    }

    if !unproven.is_empty() {
        // No batch succeeded after these were refused: not proven bad, put back.
        let tx = conn.unchecked_transaction().map_err(to_string)?;
        for id in &unproven {
            tx.execute(
                "UPDATE usage_events SET sync_quarantined_at = NULL WHERE id = ?1",
                params![id],
            )
            .map_err(to_string)?;
        }
        tx.commit().map_err(to_string)?;
        quarantined_now -= unproven.len();
    }
    if quarantined_now > 0 {
        eprintln!("[Sync] {quarantined_now} event(s) were rejected by the server and set aside; retried daily and on Full Resync.");
    }

    let now = now();
    let last_error = errors.last().cloned();
    conn.execute(
        "UPDATE sync_config SET last_sync_at = ?1, last_sync_error = ?2, updated_at = ?1 WHERE id = 1",
        params![now, last_error],
    )
    .map_err(to_string)?;

    if !errors.is_empty() {
        eprintln!("[Sync] Completed with errors: {:?}", errors);
    } else {
        eprintln!("[Sync] Completed successfully. Uploaded {} events in {} batches.", total_uploaded, batch_count);
    }

    Ok(SyncResult {
        uploaded: total_uploaded,
        batches: batch_count,
        subscriptions_uploaded,
        set_aside: quarantined_now,
        errors,
    })
}

fn sync_subscriptions(
    conn: &Connection,
    client: &reqwest::blocking::Client,
    base_url: &str,
    auth_header: &str,
) -> Result<usize, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, provider_id, product_name, monthly_amount, currency,
             billing_anchor_day, enabled, start_date, end_date, autorenew, notes
             FROM subscriptions
             ORDER BY provider_id, product_name, start_date",
        )
        .map_err(to_string)?;

    let subscriptions: Vec<Value> = stmt
        .query_map([], |r| {
            let enabled: i64 = r.get(6)?;
            let autorenew: i64 = r.get(9)?;
            Ok(serde_json::json!({
                "source_subscription_id": r.get::<_, String>(0)?,
                "provider_id": r.get::<_, String>(1)?,
                "product_name": r.get::<_, String>(2)?,
                "monthly_amount": r.get::<_, f64>(3)?,
                "currency": r.get::<_, String>(4)?,
                "billing_anchor_day": r.get::<_, i64>(5)?,
                "enabled": enabled == 1,
                "started_on": r.get::<_, String>(7)?,
                "ended_on": r.get::<_, String>(8)?,
                "autorenew": autorenew == 1,
                "notes": r.get::<_, Option<String>>(10)?,
            }))
        })
        .map_err(to_string)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(to_string)?;

    if subscriptions.is_empty() {
        return Ok(0);
    }

    let subscription_count = subscriptions.len();
    let resp = client
        .post(format!("{}/api/v1/sync/subscriptions", base_url))
        .header("Authorization", auth_header)
        .header("Accept", "application/json")
        .json(&serde_json::json!({
            "subscriptions": subscriptions,
        }))
        .send()
        .map_err(|e| format!("Subscription sync request failed: {}", e))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().unwrap_or_default();
        return Err(format!("{status}: {body}"));
    }

    let data: Value = resp
        .json()
        .map_err(|e| format!("Invalid subscription sync response: {}", e))?;

    Ok(data
        .get("synced")
        .and_then(|value| value.as_u64())
        .unwrap_or(subscription_count as u64) as usize)
}

fn pull_pricing_from_server(conn: &Connection) -> Result<usize, String> {
    ensure_sync_config(conn)?;
    let server_url: String = conn
        .query_row(
            "SELECT server_url FROM sync_config WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .map_err(to_string)?;
    let token = get_sync_token(conn)?.ok_or("Not logged in. Please log in first.")?;

    let base_url = server_url.trim_end_matches('/');
    let client = reqwest::blocking::Client::new();
    let data: Value = client
        .get(format!("{}/api/v1/sync/settings", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/json")
        .send()
        .map_err(|e| format!("Pricing pull request failed: {}", e))?
        .json()
        .map_err(|e| format!("Invalid pricing pull response: {}", e))?;

    let prices = data
        .get("model_prices")
        .and_then(Value::as_array)
        .ok_or("Missing model_prices in sync settings response".to_string())?;

    if prices.is_empty() {
        // Do not delete any local server-managed pricing when the server returns an empty list.
        return Ok(0);
    }

    let mut pulled = 0usize;
    let now_ts = now();
    for item in prices {
        if upsert_server_price(conn, item, &now_ts)? {
            pulled += 1;
        }
    }

    // Delete non-user-override prices that are no longer returned by the server.
    // This keeps the catalog clean — only used models + user overrides remain.
    let mut stmt = conn
        .prepare("SELECT id FROM pricing_catalogs WHERE user_override = 0")
        .map_err(to_string)?;
    let existing_ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(to_string)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(to_string)?;
    drop(stmt);

    let mut kept_ids = std::collections::HashSet::new();
    for item in prices {
        let provider_id = item.get("provider_id").and_then(Value::as_str).unwrap_or("");
        let model = item.get("model").and_then(Value::as_str).unwrap_or("");
        if !provider_id.is_empty() && !model.is_empty() {
            kept_ids.insert(format!("{}:{}", provider_id, model.to_ascii_lowercase()));
        }
    }

    let removed: usize = existing_ids
        .iter()
        .filter(|id| !kept_ids.contains(id.as_str()))
        .filter_map(|id| {
            conn.execute("DELETE FROM pricing_catalogs WHERE id = ?1", params![id])
                .ok()
        })
        .count();

    if removed > 0 {
        eprintln!("[Pricing] Removed {} unused server prices from local catalog", removed);
    }

    // Every caller (manual pull, login, sync) needs costs repriced with the pulled catalog.
    recalculate_event_costs(conn).map_err(to_string)?;
    Ok(pulled)
}

fn upsert_server_price(conn: &Connection, item: &Value, now_ts: &str) -> Result<bool, String> {
    let provider_id = item.get("provider_id").and_then(Value::as_str).unwrap_or("");
    let model = item.get("model").and_then(Value::as_str).unwrap_or("");
    if provider_id.is_empty() || model.is_empty() {
        return Ok(false);
    }

    let aliases_json = match item.get("aliases_json") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => serde_json::to_string(arr).unwrap_or_else(|_| "[]".to_string()),
        _ => "[]".to_string(),
    };
    let source_url = item.get("source_url").and_then(Value::as_str);
    let input = json_f64(item.get("input_per_1m"));
    let output = json_f64(item.get("output_per_1m"));
    let cached = json_f64(item.get("cached_input_per_1m"));
    let cache_write = json_f64(item.get("cache_write_per_1m"));
    let cache_read = json_f64(item.get("cache_read_per_1m"));
    let reasoning = json_f64(item.get("reasoning_per_1m"));
    let tool = json_f64(item.get("tool_per_1m"));
    let catalog_version = item
        .get("catalog_version")
        .and_then(Value::as_str)
        .unwrap_or("server-sync");
    let effective_from = item
        .get("effective_from")
        .and_then(Value::as_str)
        .unwrap_or("2026-01-01");
    let id = format!("{}:{}", provider_id, model.to_ascii_lowercase());

    conn.execute(
        "INSERT INTO pricing_catalogs
         (id, provider_id, model, aliases_json, source_url, catalog_version, effective_from,
          input_per_1m, output_per_1m, cached_input_per_1m, cache_write_per_1m, cache_read_per_1m,
          reasoning_per_1m, tool_per_1m, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15)
         ON CONFLICT(id) DO UPDATE SET
           aliases_json = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.aliases_json ELSE pricing_catalogs.aliases_json END,
           source_url = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.source_url ELSE pricing_catalogs.source_url END,
           input_per_1m = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.input_per_1m ELSE COALESCE(pricing_catalogs.input_per_1m, excluded.input_per_1m) END,
           output_per_1m = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.output_per_1m ELSE COALESCE(pricing_catalogs.output_per_1m, excluded.output_per_1m) END,
           cached_input_per_1m = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.cached_input_per_1m ELSE COALESCE(pricing_catalogs.cached_input_per_1m, excluded.cached_input_per_1m) END,
           cache_write_per_1m = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.cache_write_per_1m ELSE COALESCE(pricing_catalogs.cache_write_per_1m, excluded.cache_write_per_1m) END,
           cache_read_per_1m = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.cache_read_per_1m ELSE COALESCE(pricing_catalogs.cache_read_per_1m, excluded.cache_read_per_1m) END,
           reasoning_per_1m = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.reasoning_per_1m ELSE COALESCE(pricing_catalogs.reasoning_per_1m, excluded.reasoning_per_1m) END,
           tool_per_1m = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.tool_per_1m ELSE COALESCE(pricing_catalogs.tool_per_1m, excluded.tool_per_1m) END,
           catalog_version = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.catalog_version ELSE pricing_catalogs.catalog_version END,
           effective_from = CASE WHEN pricing_catalogs.user_override = 0 THEN excluded.effective_from ELSE pricing_catalogs.effective_from END,
           updated_at = excluded.updated_at",
        params![
            id,
            provider_id,
            model,
            aliases_json,
            source_url,
            catalog_version,
            effective_from,
            input,
            output,
            cached,
            cache_write,
            cache_read,
            reasoning,
            tool,
            now_ts
        ],
    )
    .map_err(to_string)?;
    Ok(true)
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    def: &str,
) -> rusqlite::Result<()> {
    let sql = format!("ALTER TABLE {} ADD COLUMN {} {}", table, column, def);
    match conn.execute(&sql, []) {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(code, Some(msg)))
            if code.extended_code == 1 && msg.contains("duplicate column name") =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn backfill_subscription_dates(conn: &Connection) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(
        "SELECT id, created_at, billing_anchor_day FROM subscriptions WHERE start_date IS NULL OR start_date = ''",
    )?;
    let rows: Vec<(String, String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    for (id, created_at, anchor_day) in rows {
        let created = parse_date_from_rfc3339(&created_at).unwrap_or_else(|| Local::now().date_naive());
        let anchor = anchor_day.clamp(1, 31) as u32;
        let (start, end) = billing_cycle_for_date(created, anchor);
        conn.execute(
            "UPDATE subscriptions SET start_date = ?1, end_date = ?2, autorenew = 1, updated_at = ?3 WHERE id = ?4",
            params![start.format("%Y-%m-%d").to_string(), end.format("%Y-%m-%d").to_string(), now(), id],
        )?;
    }
    Ok(())
}

fn parse_date_from_rfc3339(value: &str) -> Option<NaiveDate> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.date_naive())
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
        PRAGMA foreign_keys = ON;
        CREATE TABLE IF NOT EXISTS providers (
          id TEXT PRIMARY KEY,
          display_name TEXT NOT NULL,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS log_sources (
          id TEXT PRIMARY KEY,
          provider_id TEXT NOT NULL,
          parser_id TEXT NOT NULL,
          display_name TEXT NOT NULL,
          path TEXT NOT NULL,
          enabled INTEGER NOT NULL DEFAULT 1,
          recursive INTEGER NOT NULL DEFAULT 1,
          include_patterns TEXT NOT NULL,
          exclude_patterns TEXT NOT NULL,
          detection_confidence TEXT NOT NULL,
          last_scan_started_at TEXT,
          last_scan_finished_at TEXT,
          last_scan_status TEXT,
          last_scan_message TEXT,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS projects (
          id TEXT PRIMARY KEY,
          provider_id TEXT,
          display_name TEXT NOT NULL,
          path TEXT,
          normalized_path_hash TEXT,
          first_seen_at TEXT NOT NULL,
          last_seen_at TEXT NOT NULL,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS conversations (
          id TEXT PRIMARY KEY,
          provider_id TEXT NOT NULL,
          project_id TEXT,
          external_conversation_id TEXT,
          display_name TEXT,
          first_seen_at TEXT NOT NULL,
          last_seen_at TEXT NOT NULL,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS usage_events (
          id TEXT PRIMARY KEY,
          provider_id TEXT NOT NULL,
          product_id TEXT,
          source_id TEXT NOT NULL,
          parser_id TEXT NOT NULL,
          parser_version TEXT NOT NULL,
          timestamp TEXT NOT NULL,
          project_id TEXT,
          conversation_id TEXT,
          message_id TEXT,
          request_id TEXT,
          model TEXT,
          input_tokens INTEGER NOT NULL DEFAULT 0,
          output_tokens INTEGER NOT NULL DEFAULT 0,
          cached_input_tokens INTEGER NOT NULL DEFAULT 0,
          cache_write_tokens INTEGER NOT NULL DEFAULT 0,
          cache_read_tokens INTEGER NOT NULL DEFAULT 0,
          reasoning_tokens INTEGER NOT NULL DEFAULT 0,
          tool_tokens INTEGER NOT NULL DEFAULT 0,
          unknown_tokens INTEGER NOT NULL DEFAULT 0,
          official_api_cost_usd REAL,
          pricing_catalog_id TEXT,
          pricing_match_confidence TEXT NOT NULL,
          source_file_path TEXT NOT NULL,
          source_file_modified_at TEXT NOT NULL,
          source_offset INTEGER,
          source_hash TEXT NOT NULL,
          raw_record_hash TEXT NOT NULL,
          confidence TEXT NOT NULL,
          warnings_json TEXT NOT NULL DEFAULT '[]',
          event_type TEXT,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS indexed_files (
          id TEXT PRIMARY KEY,
          source_id TEXT NOT NULL,
          path TEXT NOT NULL,
          size_bytes INTEGER NOT NULL,
          modified_at TEXT NOT NULL,
          parser_id TEXT NOT NULL,
          parser_version TEXT NOT NULL,
          last_scan_status TEXT NOT NULL,
          last_scan_message TEXT,
          last_scanned_at TEXT NOT NULL,
          UNIQUE(source_id, path)
        );
        CREATE TABLE IF NOT EXISTS pricing_catalogs (
          id TEXT PRIMARY KEY,
          provider_id TEXT NOT NULL,
          model TEXT NOT NULL,
          aliases_json TEXT NOT NULL DEFAULT '[]',
          source_url TEXT,
          catalog_version TEXT NOT NULL,
          effective_from TEXT NOT NULL,
          currency TEXT NOT NULL DEFAULT 'USD',
          unit TEXT NOT NULL DEFAULT 'per_1m_tokens',
          input_per_1m REAL,
          output_per_1m REAL,
          cached_input_per_1m REAL,
          cache_write_per_1m REAL,
          cache_read_per_1m REAL,
          reasoning_per_1m REAL,
          tool_per_1m REAL,
          reasoning_billing TEXT,
          user_override INTEGER NOT NULL DEFAULT 0,
          notes TEXT,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS subscriptions (
          id TEXT PRIMARY KEY,
          provider_id TEXT NOT NULL,
          product_name TEXT NOT NULL,
          monthly_amount REAL NOT NULL,
          currency TEXT NOT NULL DEFAULT 'USD',
          billing_anchor_day INTEGER NOT NULL,
          billing_anchor_time TEXT NOT NULL DEFAULT '00:00:00',
          start_date TEXT NOT NULL,
          end_date TEXT NOT NULL,
          autorenew INTEGER NOT NULL DEFAULT 0,
          enabled INTEGER NOT NULL DEFAULT 1,
          notes TEXT,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL,
          UNIQUE(provider_id, product_name, start_date)
        );
        CREATE TABLE IF NOT EXISTS sync_config (
          id INTEGER PRIMARY KEY CHECK (id = 1),
          server_url TEXT NOT NULL DEFAULT 'https://metr.petarpetkov.com',
          auth_token TEXT,
          user_id TEXT,
          username TEXT,
          device_uuid TEXT,
          device_name TEXT,
          last_sync_at TEXT,
          sync_enabled INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_usage_events_timestamp ON usage_events(timestamp);
        CREATE INDEX IF NOT EXISTS idx_usage_events_provider ON usage_events(provider_id);
        CREATE INDEX IF NOT EXISTS idx_usage_events_provider_request ON usage_events(provider_id, request_id);
        CREATE INDEX IF NOT EXISTS idx_usage_events_provider_raw_hash ON usage_events(provider_id, raw_record_hash);
        CREATE INDEX IF NOT EXISTS idx_usage_events_provider_timestamp ON usage_events(provider_id, timestamp);
        CREATE INDEX IF NOT EXISTS idx_usage_events_project ON usage_events(project_id);
        CREATE INDEX IF NOT EXISTS idx_usage_events_model ON usage_events(model);
        CREATE UNIQUE INDEX IF NOT EXISTS idx_usage_events_dedupe ON usage_events(id);
        CREATE INDEX IF NOT EXISTS idx_indexed_files_source_path ON indexed_files(source_id, path);
        CREATE INDEX IF NOT EXISTS idx_pricing_provider_model ON pricing_catalogs(provider_id, model);
        ",
    )?;
    add_column_if_missing(conn, "usage_events", "synced_at", "TEXT")?;
    add_column_if_missing(conn, "indexed_files", "drift_json", "TEXT")?;
    add_column_if_missing(conn, "indexed_files", "parse_state", "TEXT")?;
    add_column_if_missing(conn, "indexed_files", "head_hash", "TEXT")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS dismissed_source_paths (
           path_key TEXT PRIMARY KEY,
           dismissed_at TEXT NOT NULL
         );",
    )?;
    add_column_if_missing(conn, "log_sources", "drift_json", "TEXT")?;
    add_column_if_missing(conn, "usage_events", "sync_batch_id", "TEXT")?;
    add_column_if_missing(conn, "usage_events", "sync_error", "TEXT")?;
    add_column_if_missing(conn, "usage_events", "sync_quarantined_at", "TEXT")?;
    add_column_if_missing(conn, "usage_events", "event_type", "TEXT")?;
    add_column_if_missing(conn, "usage_events", "cache_write_1h_tokens", "INTEGER NOT NULL DEFAULT 0")?;
    add_column_if_missing(conn, "sync_config", "last_sync_error", "TEXT")?;
    add_column_if_missing(conn, "sync_config", "last_sync_attempt_at", "TEXT")?;
    add_column_if_missing(conn, "sync_config", "project_root", "TEXT")?;
    add_column_if_missing(conn, "usage_events", "source_project_path", "TEXT")?;
    add_column_if_missing(conn, "usage_events", "merged_from_project_id", "TEXT")?;
    add_column_if_missing(conn, "conversations", "merged_from_project_id", "TEXT")?;
    add_column_if_missing(conn, "subscriptions", "start_date", "TEXT")?;
    add_column_if_missing(conn, "subscriptions", "end_date", "TEXT")?;
    add_column_if_missing(conn, "subscriptions", "autorenew", "INTEGER NOT NULL DEFAULT 0")?;
    backfill_subscription_dates(conn)?;
    create_project_management_table(conn)?;
    Ok(())
}

fn create_project_management_table(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS project_management (
          id TEXT PRIMARY KEY,
          provider_id TEXT NOT NULL,
          custom_name TEXT,
          merged_into_project_id TEXT,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_project_management_merged ON project_management(merged_into_project_id);
        ",
    )
}

fn seed_defaults(conn: &Connection) -> rusqlite::Result<()> {
    for (id, name) in [
        ("openai", "OpenAI / Codex"),
        ("anthropic", "Claude"),
        ("cursor", "Cursor"),
        ("google", "Gemini"),
        ("cline", "Cline / Roo Code"),
        ("continue", "Continue"),
        ("aider", "Aider"),
        ("kimi", "Kimi / Moonshot"),
        ("ollama", "Ollama"),
        ("lmstudio", "LM Studio"),
        ("generic", "Generic JSONL"),
    ] {
        ensure_provider(conn, id, name)?;
    }
    Ok(())
}

fn cleanup_known_bad_imports(conn: &Connection) -> rusqlite::Result<()> {
    run_once(conn, "codex-rewrite-copies-2026-11", CODEX_REWRITE_COPIES_SQL)?;
    conn.execute_batch(
        "
        DELETE FROM usage_events
        WHERE replace(lower(source_file_path), '/', '\\') LIKE '%\\.codex\\tmp\\%'
           OR replace(lower(source_file_path), '/', '\\') LIKE '%\\.codex\\plugins\\%'
           OR replace(lower(source_file_path), '/', '\\') LIKE '%\\plugin-eval\\%';

        -- Codex rollouts copied by archiving or zstd compression: keep the first row.
        DELETE FROM usage_events
        WHERE parser_id = 'codex' AND id IN (
          SELECT id FROM (
            SELECT id, ROW_NUMBER() OVER (
              PARTITION BY provider_id, raw_record_hash ORDER BY created_at, id
            ) AS copy_number
            FROM usage_events
            WHERE parser_id = 'codex' AND raw_record_hash IS NOT NULL
          ) WHERE copy_number > 1
        );

        DELETE FROM conversations
        WHERE id NOT IN (
          SELECT DISTINCT conversation_id FROM usage_events WHERE conversation_id IS NOT NULL
        );

        DELETE FROM projects
        WHERE id NOT IN (
          SELECT DISTINCT project_id FROM usage_events WHERE project_id IS NOT NULL
        );
        ",
    )
}

/// Codex rewrote a rollout after it was read: the same call came back at another
/// offset with a slightly different line. Same timestamp and token counts =
/// same call; keep the first row. Import now checks this, so it runs once.
const CODEX_REWRITE_COPIES_SQL: &str = "
    DELETE FROM usage_events
    WHERE parser_id = 'codex' AND id IN (
      SELECT id FROM (
        SELECT id, ROW_NUMBER() OVER (
          PARTITION BY provider_id, timestamp, input_tokens, cached_input_tokens,
                       output_tokens, reasoning_tokens, cache_write_tokens,
                       cache_read_tokens, unknown_tokens
          ORDER BY created_at, id
        ) AS copy_number
        FROM usage_events
        WHERE parser_id = 'codex'
      ) WHERE copy_number > 1
    );";

/// Runs a one-time clean-up and records it, so later starts skip it.
fn run_once(conn: &Connection, name: &str, sql: &str) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    if first_run_of(&tx, name)? {
        tx.execute_batch(sql)?;
    }
    tx.commit()
}

/// Re-uploads once every Claude call with 1-hour cache writes: servers before 2026-10-30 stored them without the split (priced
/// as 5-minute writes), and a Full Rescan + Full Resync was needed to fix it.
fn resend_one_hour_cache_split_once(conn: &Connection) -> Result<(), String> {
    const NAME: &str = "claude-1h-split-resend-2026-11";
    if maintenance_done(conn, NAME).map_err(to_string)? {
        return Ok(());
    }
    // Parser 0.1.11 already re-parsed every file and stored the split locally;
    // what is missing is the upload.
    conn.execute(
        "UPDATE usage_events SET synced_at = NULL, sync_batch_id = NULL
         WHERE provider_id = 'anthropic' AND cache_write_1h_tokens > 0 AND synced_at IS NOT NULL",
        [],
    )
    .map_err(to_string)?;
    first_run_of(conn, NAME).map_err(to_string)?;
    Ok(())
}

fn maintenance_done(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS maintenance_done (name TEXT PRIMARY KEY, done_at TEXT NOT NULL);",
    )?;
    Ok(conn
        .query_row("SELECT 1 FROM maintenance_done WHERE name = ?1", params![name], |_| Ok(true))
        .optional()?
        .unwrap_or(false))
}

/// True the first time it is called with `name` on this database, then false.
fn first_run_of(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS maintenance_done (name TEXT PRIMARY KEY, done_at TEXT NOT NULL);",
    )?;
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO maintenance_done (name, done_at) VALUES (?1, ?2)",
        params![name, now()],
    )?;
    Ok(inserted == 1)
}

fn recalculate_event_costs(conn: &Connection) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(
        "SELECT id, provider_id, model, input_tokens, output_tokens, cached_input_tokens,
         cache_write_tokens, cache_read_tokens, reasoning_tokens, tool_tokens, unknown_tokens,
         cache_write_1h_tokens
         FROM usage_events",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            ParsedEvent {
                provider_id: r.get(1)?,
                product_id: None,
                timestamp: String::new(),
                project_path: None,
                conversation_id: None,
                message_id: None,
                request_id: None,
                model: r.get(2)?,
                event_type: None,
                input_tokens: r.get(3)?,
                output_tokens: r.get(4)?,
                cached_input_tokens: r.get(5)?,
                cache_write_tokens: r.get(6)?,
                cache_write_1h_tokens: r.get(11)?,
                cache_read_tokens: r.get(7)?,
                reasoning_tokens: r.get(8)?,
                tool_tokens: r.get(9)?,
                unknown_tokens: r.get(10)?,
                source_offset: None,
                raw_record_hash: String::new(),
                confidence: String::new(),
                warnings: vec![],
            },
        ))
    })?;
    let mut updates = Vec::new();
    for row in rows {
        let (id, provider_id, model, event) = row?;
        if let Some(pricing) = find_pricing_sql(conn, &provider_id, model.as_deref())? {
            updates.push((id, calculate_cost(&event, &pricing), pricing.id));
        }
    }
    drop(stmt);
    let tx = conn.unchecked_transaction()?;
    for (id, cost, pricing_id) in updates {
        tx.execute(
            "UPDATE usage_events
             SET official_api_cost_usd = ?1,
                 pricing_catalog_id = ?2,
                 pricing_match_confidence = 'exact',
                 updated_at = ?3
             WHERE id = ?4",
            params![cost, pricing_id, now(), id],
        )?;
    }
    tx.commit()
}

fn ensure_provider(conn: &Connection, id: &str, name: &str) -> rusqlite::Result<()> {
    let now = now();
    conn.execute(
        "INSERT OR IGNORE INTO providers (id, display_name, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
        params![id, name, now],
    )?;
    Ok(())
}

struct CandidateSource {
    provider_id: &'static str,
    parser_id: &'static str,
    display_name: &'static str,
    path: PathBuf,
}

fn claude_source_paths(home: &Path, configured_dir: Option<&str>) -> Vec<PathBuf> {
    let mut paths = vec![home.join(".claude")];
    let Some(raw) = configured_dir.map(str::trim).filter(|value| !value.is_empty()) else {
        return paths;
    };

    let configured = expand_tilde(raw);
    let configured = if configured.is_absolute() {
        configured
    } else {
        home.join(configured)
    };
    // A config dir that is only another name (symlink) for ~/.claude adds nothing.
    if !paths.iter().any(|path| path == &configured || path_key(path) == path_key(&configured)) {
        paths.push(configured);
    }
    paths
}

fn is_configured_claude_path(path: &Path) -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    let configured_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
    // The raw setting counts too: it may be a symlink alias of ~/.claude
    // that claude_source_paths drops.
    let configured = configured_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|raw| absolute_from_home(&home, raw));
    claude_source_paths(&home, configured_dir.as_deref())
        .iter()
        .chain(configured.iter())
        .any(|root| path == root || path.starts_with(root))
}

/// Comparable form of a folder path: resolved, `/`-separated, without the
/// Windows `\\?\` prefix or a trailing slash, case-folded where the file
/// system usually ignores case.
fn path_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).trim_end_matches('/').to_string();
    if cfg!(any(windows, target_os = "macos")) {
        text.to_lowercase()
    } else {
        text
    }
}

/// True when `path` is `ancestor` or inside it (both from `path_key`).
fn key_contains(ancestor: &str, path: &str) -> bool {
    path == ancestor || path.starts_with(&format!("{ancestor}/"))
}

/// Folders inside a Codex home that hold rollouts with token usage.
const CODEX_ROLLOUT_DIRS: [&str; 3] = ["sessions", "archived_sessions", "handoffs"];

fn is_codex_home(path: &Path) -> bool {
    CODEX_ROLLOUT_DIRS.iter().any(|dir| path.join(dir).is_dir())
}

fn absolute_from_home(home: &Path, raw: &str) -> PathBuf {
    let path = expand_tilde(raw);
    if path.is_absolute() {
        path
    } else {
        home.join(path)
    }
}

/// `~/.codex`, `$CODEX_HOME`, and extra homes used for other accounts:
/// `~/.codex-<name>` and `~/.codex-accounts/<name>`.
fn codex_source_paths(home: &Path, configured_dir: Option<&str>) -> Vec<PathBuf> {
    let mut paths = vec![home.join(".codex")];
    if let Some(raw) = configured_dir.map(str::trim).filter(|value| !value.is_empty()) {
        paths.push(absolute_from_home(home, raw));
    }
    let child_homes = |dir: &Path, prefix: &str| -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
            .map(|entry| entry.path())
            .filter(|path| is_codex_home(path))
            .collect();
        found.sort();
        found
    };
    paths.extend(child_homes(home, ".codex-"));
    paths.extend(child_homes(&home.join(".codex-accounts"), ""));
    let mut unique = Vec::new();
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique
}

fn is_configured_codex_path(path: &Path) -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    let Some(configured) = std::env::var("CODEX_HOME").ok().filter(|v| !v.trim().is_empty()) else {
        return false;
    };
    key_contains(&path_key(&absolute_from_home(&home, configured.trim())), &path_key(path))
}

fn candidate_sources() -> Vec<CandidateSource> {
    let mut candidates = Vec::new();
    if let Some(home) = dirs::home_dir() {
        let configured_codex_dir = std::env::var("CODEX_HOME").ok();
        for path in codex_source_paths(&home, configured_codex_dir.as_deref()) {
            candidates.push(CandidateSource {
                provider_id: "openai",
                parser_id: "codex",
                display_name: "Codex",
                path,
            });
        }
        candidates.extend([
            CandidateSource {
                provider_id: "google",
                parser_id: "gemini",
                display_name: "Gemini",
                path: home.join(".gemini"),
            },
            CandidateSource {
                provider_id: "continue",
                parser_id: "continue",
                display_name: "Continue",
                path: home.join(".continue"),
            },
        ]);
        let configured_claude_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
        for path in claude_source_paths(&home, configured_claude_dir.as_deref()) {
            candidates.push(CandidateSource {
                provider_id: "anthropic",
                parser_id: "claude",
                display_name: "Claude Code",
                path,
            });
        }
        if let Some(shared) = claude_shared_conversations_dir() {
            candidates.push(CandidateSource {
                provider_id: "anthropic",
                parser_id: "claude",
                display_name: "Claude Code",
                path: shared,
            });
        }
    }
    if let Some(data) = dirs::data_dir() {
        candidates.push(CandidateSource {
            provider_id: "cursor",
            parser_id: "generic_jsonl",
            display_name: "Cursor",
            path: data.join("Cursor"),
        });
        candidates.push(CandidateSource {
            provider_id: "cline",
            parser_id: "generic_jsonl",
            display_name: "VS Code Cline/Roo",
            path: data.join("Code").join("User").join("globalStorage"),
        });
        candidates.push(CandidateSource {
            provider_id: "kimi",
            parser_id: "generic_jsonl",
            display_name: "Kimi / Moonshot",
            path: data.join("Kimi"),
        });
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(CandidateSource {
            provider_id: "kimi",
            parser_id: "generic_jsonl",
            display_name: "Kimi / Moonshot",
            path: home.join(".kimi"),
        });
        candidates.push(CandidateSource {
            provider_id: "kimi",
            parser_id: "generic_jsonl",
            display_name: "Kimi / Moonshot",
            path: home.join(".moonshot"),
        });
        candidates.push(CandidateSource {
            provider_id: "ollama",
            parser_id: "generic_jsonl",
            display_name: "Ollama",
            path: home.join(".ollama"),
        });
        candidates.push(CandidateSource {
            provider_id: "lmstudio",
            parser_id: "generic_jsonl",
            display_name: "LM Studio",
            path: home.join(".lmstudio"),
        });
    }
    candidates
}

fn count_candidate_files(path: &Path) -> usize {
    WalkDir::new(path)
        .max_depth(5)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter(|e| is_candidate_file(e.path()))
        .take(5_001)
        .count()
}

fn is_zstd_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zst"))
}

/// Codex compresses old rollouts to `*.jsonl.zst`; parse them under their
/// uncompressed name so file-name based inference stays the same.
fn logical_path(path: &Path) -> PathBuf {
    if is_zstd_file(path) {
        path.with_extension("")
    } else {
        path.to_path_buf()
    }
}

fn is_candidate_file(path: &Path) -> bool {
    if is_zstd_file(path) {
        let inner = logical_path(path);
        return !is_zstd_file(&inner) && is_candidate_file(&inner);
    }
    if is_skipped_file(path) {
        return false;
    }
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "json" | "jsonl" | "log" | "txt" | "md"
    )
}

fn is_skipped_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(name.to_ascii_lowercase().as_str(), "stats-cache.json")
}

fn is_skipped_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "node_modules"
            | ".git"
            | ".tmp"
            | "tmp"
            | "temp"
            | "plugins"
            | "target"
            | "dist"
            | "build"
            | ".next"
            | "vendor"
            | "cache"
            | "caches"
            | "blob_storage"
            | "gpu_cache"
            | "code cache"
    )
}

/// `<root>/projects` may be a symlink to relocated storage. Follow it one
/// level, and only when its target stays under the Claude source root.
fn claude_projects_link(root: &Path) -> Option<PathBuf> {
    let link = root.join("projects");
    if !fs::symlink_metadata(&link).ok()?.file_type().is_symlink() {
        return None;
    }
    let target = fs::canonicalize(&link).ok()?;
    (target.is_dir() && target.starts_with(fs::canonicalize(root).ok()?)).then_some(link)
}

fn claude_shared_conversations_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("ClaudeCode").join("SharedConversations"))
}

/// Claude Code on Windows writes live transcripts under
/// `%LOCALAPPDATA%\ClaudeCode\SharedConversations`, not `~/.claude`.
fn is_claude_shared_conversations(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    text.contains("/claudecode/sharedconversations")
}

fn ensure_claude_shared_source(conn: &Connection) -> Result<(), String> {
    let Some(path) = claude_shared_conversations_dir() else {
        return Ok(());
    };
    ensure_claude_source_at(conn, &path)?;
    Ok(())
}

fn ensure_claude_source_at(conn: &Connection, path: &Path) -> Result<bool, String> {
    if !path.is_dir() {
        return Ok(false);
    }
    let path_str = path.to_string_lossy().to_string();
    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM log_sources WHERE path = ?1 AND provider_id = 'anthropic'",
            params![path_str],
            |r| r.get(0),
        )
        .optional()
        .map_err(to_string)?;
    if existing.is_some() || is_dismissed_source(conn, path)? {
        return Ok(false);
    }
    insert_auto_source(conn, "anthropic", "claude", "Claude Code", &path_str)?;
    Ok(true)
}

fn insert_auto_source(
    conn: &Connection,
    provider_id: &str,
    parser_id: &str,
    display_name: &str,
    path: &str,
) -> Result<(), String> {
    ensure_provider(conn, provider_id, provider_display_name(provider_id)).map_err(to_string)?;
    let now_ts = now();
    conn.execute(
        "INSERT INTO log_sources
        (id, provider_id, parser_id, display_name, path, enabled, recursive, include_patterns, exclude_patterns,
         detection_confidence, last_scan_status, last_scan_message, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, 1, ?6, ?7, 'auto', NULL, NULL, ?8, ?8)",
        params![
            Uuid::new_v4().to_string(),
            provider_id,
            parser_id,
            display_name,
            path,
            "*.json,*.jsonl,*.jsonl.zst,*.log,*.txt,*.md",
            "node_modules,.git,target,dist,build,.next,vendor",
            now_ts
        ],
    )
    .map_err(to_string)?;
    Ok(())
}

fn ensure_codex_sources(conn: &Connection) -> Result<usize, String> {
    let Some(home) = dirs::home_dir() else {
        return Ok(0);
    };
    let configured_dir = std::env::var("CODEX_HOME").ok();
    ensure_codex_sources_at(conn, &codex_source_paths(&home, configured_dir.as_deref()))
}

/// Registers every Codex home that holds rollouts, unless the user removed it
/// or an existing source already walks it (the same folder, or a parent that
/// is not itself a Codex home). Overlap is harmless: Codex events dedupe on
/// their raw line.
fn ensure_codex_sources_at(conn: &Connection, homes: &[PathBuf]) -> Result<usize, String> {
    let mut existing: Vec<(PathBuf, String)> = conn
        .prepare("SELECT path FROM log_sources")
        .map_err(to_string)?
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(to_string)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(to_string)?
        .into_iter()
        .map(|path| {
            let path = PathBuf::from(path);
            let key = path_key(&path);
            (path, key)
        })
        .collect();
    let mut added = 0;
    for home in homes {
        if !home.is_dir() || !is_codex_home(home) || is_dismissed_source(conn, home)? {
            continue;
        }
        let key = path_key(home);
        let walked = existing.iter().any(|(path, existing_key)| {
            key_contains(existing_key, &key)
                && (existing_key == &key
                    || !is_codex_home(path)
                    || CODEX_ROLLOUT_DIRS
                        .iter()
                        .any(|dir| key_contains(&format!("{existing_key}/{dir}"), &key)))
        });
        if walked {
            continue;
        }
        insert_auto_source(conn, "openai", "codex", "Codex", &home.to_string_lossy())?;
        existing.push((home.clone(), key));
        added += 1;
    }
    Ok(added)
}

fn infer_source(path: &Path) -> (String, String, String) {
    let text = path.to_string_lossy().to_ascii_lowercase();
    if text.contains(".claude")
        || is_claude_shared_conversations(path)
        || is_configured_claude_path(path)
    {
        ("anthropic".into(), "claude".into(), "Claude Code".into())
    } else if text.contains(".codex") || is_configured_codex_path(path) {
        ("openai".into(), "codex".into(), "Codex".into())
    } else if text.contains(".gemini") {
        ("google".into(), "gemini".into(), "Gemini".into())
    } else if text.contains(".continue") {
        ("continue".into(), "generic_jsonl".into(), "Continue".into())
    } else {
        (
            "generic".into(),
            "generic_jsonl".into(),
            "Generic JSONL".into(),
        )
    }
}

fn query_sources(conn: &Connection) -> Result<Vec<Source>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, provider_id, parser_id, display_name, path, enabled, detection_confidence,
             last_scan_status, last_scan_message FROM log_sources ORDER BY display_name, path",
        )
        .map_err(to_string)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Source {
                id: r.get(0)?,
                provider_id: r.get(1)?,
                parser_id: r.get(2)?,
                display_name: r.get(3)?,
                path: r.get(4)?,
                enabled: r.get::<_, i64>(5)? == 1,
                detection_confidence: r.get(6)?,
                last_scan_status: r.get(7)?,
                last_scan_message: r.get(8)?,
            })
        })
        .map_err(to_string)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(to_string)
}

fn query_source(conn: &Connection, id: &str) -> Result<Source, String> {
    conn.query_row(
        "SELECT id, provider_id, parser_id, display_name, path, enabled, detection_confidence,
         last_scan_status, last_scan_message FROM log_sources WHERE id = ?1",
        params![id],
        |r| {
            Ok(Source {
                id: r.get(0)?,
                provider_id: r.get(1)?,
                parser_id: r.get(2)?,
                display_name: r.get(3)?,
                path: r.get(4)?,
                enabled: r.get::<_, i64>(5)? == 1,
                detection_confidence: r.get(6)?,
                last_scan_status: r.get(7)?,
                last_scan_message: r.get(8)?,
            })
        },
    )
    .map_err(to_string)
}

fn scan_source(conn: &Connection, source: &Source, full_scan: bool) -> Result<usize, String> {
    let started = now();
    conn.execute(
        "UPDATE log_sources SET last_scan_started_at = ?1, last_scan_status = 'scanning', last_scan_message = NULL WHERE id = ?2",
        params![started, source.id],
    )
    .map_err(to_string)?;
    let custom_root = project_root_from_conn(conn);
    let root = PathBuf::from(&source.path);
    if !root.exists() {
        conn.execute(
            "UPDATE log_sources SET last_scan_finished_at = ?1, last_scan_status = 'error', last_scan_message = 'Folder not found' WHERE id = ?2",
            params![now(), source.id],
        )
        .map_err(to_string)?;
        return Ok(0);
    }
    let mut imported = 0usize;
    let mut scanned_files = 0usize;
    let mut skipped_unchanged = 0usize;
    let mut skipped_after_limit = false;
    let mut total_bytes_scanned: u64 = 0;
    let codex_home = source.parser_id == "codex" && is_codex_home(&root);
    let mut drift = DriftReport::default();
    let mut walk_roots = vec![root.clone()];
    if source.parser_id == "claude" {
        walk_roots.extend(claude_projects_link(&root));
    }
    if codex_home {
        walk_roots = CODEX_ROLLOUT_DIRS
            .iter()
            .map(|dir| root.join(dir))
            .filter(|dir| dir.is_dir())
            .collect();
    }
    'walk: for entry in walk_roots.iter().flat_map(|walk_root| {
        WalkDir::new(walk_root)
            .max_depth(8)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| !e.file_type().is_dir() || !is_skipped_dir(e.path()))
            .filter_map(Result::ok)
    }) {
        if codex_home && entry.file_type().is_symlink() {
            *drift.unscanned_file_types.entry("(symlink)".to_string()).or_default() += 1;
            drift.note_sample(entry.path());
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        if !is_candidate_file(entry.path()) {
            if codex_home && !is_os_junk_file(entry.path()) {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                let ext = name.split_once('.').map(|(_, ext)| ext).unwrap_or("(none)");
                *drift.unscanned_file_types.entry(ext.to_string()).or_default() += 1;
                drift.note_sample(entry.path());
            }
            continue;
        }
        if scanned_files >= MAX_SCAN_FILES_PER_SOURCE {
            skipped_after_limit = true;
            break 'walk;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if total_bytes_scanned + metadata.len() > MAX_SOURCE_TOTAL_BYTES {
            skipped_after_limit = true;
            break 'walk;
        }
        total_bytes_scanned += metadata.len();
        let modified = metadata
            .modified()
            .ok()
            .map(|t| chrono::DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_else(now);
        if !full_scan
            && indexed_file_is_current(conn, source, entry.path(), metadata.len(), &modified)?
        {
            skipped_unchanged += 1;
            continue;
        }
        scanned_files += 1;
        let source_hash = hash(&format!(
            "{}|{}|{}",
            entry.path().to_string_lossy(),
            metadata.len(),
            modified
        ));
        let resume = if full_scan {
            None
        } else {
            load_resume_point(conn, source, entry.path(), metadata.len())?
        };
        let ParsedFile { events, drift: file_drift, resume } =
            match parse_file_with_drift(source, entry.path(), resume) {
            Ok(parsed) => parsed,
            Err(_) => {
                if source.parser_id == "codex" {
                    drift.unreadable_files += 1;
                    drift.note_sample(entry.path());
                }
                continue;
            }
        };
        if file_drift.incomplete && source.parser_id == "codex" {
            drift.unreadable_files += 1;
            drift.note_sample(entry.path());
        }

        // One transaction per file: far fewer WAL commits, and a failure rolls back only this file.
        // IMMEDIATE takes the write lock up front, so a concurrent writer waits on
        // the busy timeout instead of failing mid-transaction.
        let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(to_string)?;
        remove_codex_reemit_rows(&tx, &source.provider_id, &file_drift.reemit_hashes)?;
        for event in events {
            if insert_event(&tx, source, entry.path(), &modified, &source_hash, event, custom_root.as_deref())? {
                imported += 1;
            }
        }
        if file_drift.incomplete {
            // Not marked indexed, so the rest is read on the next scan.
            tx.commit().map_err(to_string)?;
            continue;
        }
        upsert_indexed_file(
            &tx,
            source,
            entry.path(),
            metadata.len(),
            &modified,
            "ok",
            Some("Indexed successfully."),
        )?;
        tx.execute(
            "UPDATE indexed_files SET drift_json = ?1, parse_state = ?2, head_hash = ?3
             WHERE source_id = ?4 AND path = ?5",
            params![
                (!file_drift.is_clean())
                    .then(|| serde_json::to_string(&file_drift).unwrap_or_default()),
                resume.and_then(|r| serde_json::to_string(&r).ok()),
                file_head_hash(entry.path()),
                source.id,
                entry.path().to_string_lossy()
            ],
        )
        .map_err(to_string)?;
        tx.commit().map_err(to_string)?;
    }
    collect_indexed_drift(conn, source, &mut drift)?;
    if codex_home {
        let outside = codex_token_files_outside_rollout_dirs(&root);
        drift.token_files_outside_rollout_dirs = outside.len();
        for path in &outside {
            drift.note_sample(path);
        }
    }
    let drift_note = if drift.is_clean() {
        String::new()
    } else {
        format!(" {}", drift.summary())
    };
    conn.execute(
        "UPDATE log_sources SET drift_json = ?1 WHERE id = ?2",
        params![
            (!drift.is_clean()).then(|| serde_json::to_string(&drift).unwrap_or_default()),
            source.id
        ],
    )
    .map_err(to_string)?;
    conn.execute(
        "UPDATE log_sources SET last_scan_finished_at = ?1, last_scan_status = 'ok', last_scan_message = ?2 WHERE id = ?3",
        params![
            now(),
            format!(
                "{} {scanned_files} file(s), imported {imported} new model calls{}{}{}.{drift_note}",
                if full_scan {
                    "Full scanned"
                } else {
                    "Scanned changed/new"
                },
                if skipped_unchanged > 0 {
                    format!(", skipped {skipped_unchanged} unchanged")
                } else {
                    String::new()
                },
                if skipped_after_limit {
                    format!(", stopped at the {MAX_SCAN_FILES_PER_SOURCE} file / {} GB safety limit",
                        MAX_SOURCE_TOTAL_BYTES / (1024 * 1024 * 1024)
                    )
                } else {
                    String::new()
                },
                if total_bytes_scanned > 0 {
                    format!(", total {} MB scanned", total_bytes_scanned / (1024 * 1024)
                    )
                } else {
                    String::new()
                }
            ),
            source.id
        ],
    )
    .map_err(to_string)?;
    Ok(imported)
}

/// Deletes rows older versions stored for Codex token_count re-emits
/// (unchanged totals), wherever the rollout lived when it was first scanned.
fn remove_codex_reemit_rows(
    conn: &Connection,
    provider_id: &str,
    reemit_hashes: &[String],
) -> Result<(), String> {
    for raw_hash in reemit_hashes {
        conn.execute(
            "DELETE FROM usage_events
             WHERE provider_id = ?1 AND raw_record_hash = ?2 AND parser_id = 'codex'",
            params![provider_id, raw_hash],
        )
        .map_err(to_string)?;
    }
    Ok(())
}

fn is_os_junk_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name.starts_with('.') || matches!(name.to_ascii_lowercase().as_str(), "thumbs.db" | "desktop.ini")
}

/// Adds format observations remembered for unchanged files, so an
/// incremental scan still reports drift found by an earlier scan.
fn collect_indexed_drift(
    conn: &Connection,
    source: &Source,
    drift: &mut DriftReport,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(
            "SELECT path, drift_json FROM indexed_files
             WHERE source_id = ?1 AND drift_json IS NOT NULL ORDER BY path",
        )
        .map_err(to_string)?;
    let rows = stmt
        .query_map(params![source.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(to_string)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(to_string)?;
    for (path, json) in rows {
        let path = PathBuf::from(path);
        if !path.exists() {
            continue;
        }
        if let Ok(file_drift) = serde_json::from_str::<FileDrift>(&json) {
            drift.add_file(&path, &file_drift);
        }
    }
    Ok(())
}

/// Timestamp of the newest model call per provider, so a scan that imports
/// nothing can show whether the logs simply have no newer calls.
fn newest_call_per_provider(conn: &Connection) -> Result<Value, String> {
    let mut stmt = conn
        .prepare("SELECT provider_id, MAX(timestamp) FROM usage_events GROUP BY provider_id")
        .map_err(to_string)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))
        .map_err(to_string)?;
    let mut newest = serde_json::Map::new();
    for row in rows {
        let (provider_id, timestamp) = row.map_err(to_string)?;
        if let Some(timestamp) = timestamp {
            newest.insert(provider_id, Value::String(timestamp));
        }
    }
    Ok(Value::Object(newest))
}

fn indexed_file_is_current(
    conn: &Connection,
    source: &Source,
    path: &Path,
    size_bytes: u64,
    modified_at: &str,
) -> Result<bool, String> {
    let path = path.to_string_lossy().to_string();
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM indexed_files
             WHERE source_id = ?1
               AND path = ?2
               AND size_bytes = ?3
               AND modified_at = ?4
               AND parser_id = ?5
               AND parser_version = ?6
             LIMIT 1",
            params![
                source.id,
                path,
                size_bytes as i64,
                modified_at,
                source.parser_id,
                PARSER_VERSION
            ],
            |r| r.get(0),
        )
        .optional()
        .map_err(to_string)?;
    Ok(exists.is_some())
}

fn upsert_indexed_file(
    conn: &Connection,
    source: &Source,
    path: &Path,
    size_bytes: u64,
    modified_at: &str,
    status: &str,
    message: Option<&str>,
) -> Result<(), String> {
    let path = path.to_string_lossy().to_string();
    let id = hash(&format!("{}|{}", source.id, path));
    conn.execute(
        "INSERT INTO indexed_files
         (id, source_id, path, size_bytes, modified_at, parser_id, parser_version,
          last_scan_status, last_scan_message, last_scanned_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(source_id, path) DO UPDATE SET
           size_bytes = excluded.size_bytes,
           modified_at = excluded.modified_at,
           parser_id = excluded.parser_id,
           parser_version = excluded.parser_version,
           last_scan_status = excluded.last_scan_status,
           last_scan_message = excluded.last_scan_message,
           last_scanned_at = excluded.last_scanned_at",
        params![
            id,
            source.id,
            path,
            size_bytes as i64,
            modified_at,
            source.parser_id,
            PARSER_VERSION,
            status,
            message,
            now()
        ],
    )
    .map_err(to_string)?;
    Ok(())
}

fn parse_content(source: &Source, path: &Path, content: &str) -> Vec<ParsedEvent> {
    let mut events = Vec::new();
    let mut offset = 0i64;
    let mut codex_context = CodexParseContext::default();
    let mut generic_context = GenericParseContext::default();
    for line in content.lines() {
        if line.len() > MAX_LINE_LENGTH {
            offset += line.len() as i64 + 1;
            continue;
        }
        let trimmed = normalize_json_line(line);
        parse_line_into_events(
            source,
            path,
            trimmed,
            Some(offset),
            &mut codex_context,
            &mut generic_context,
            &mut events,
        );
        offset += line.len() as i64 + 1;
    }
    if events.is_empty() {
        if let Ok(value) = serde_json::from_str::<Value>(content) {
            collect_json_events(source, path, &value, &mut events, 0);
        }
    }
    events
}

#[cfg(test)]
fn parse_file_streaming(source: &Source, path: &Path) -> Result<Vec<ParsedEvent>, String> {
    parse_file_with_drift(source, path, None).map(|parsed| parsed.events)
}

/// Where an append-only log was fully parsed up to, so the next scan reads
/// only what was added (`indexed_files.parse_state`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ResumePoint {
    /// File position after the last complete line (for seeking).
    byte_offset: u64,
    /// `source_offset` of the next line; lines without `\r` counted, so it
    /// differs from `byte_offset` for CRLF files and keeps event ids stable.
    line_offset: i64,
    codex: CodexParseContext,
    generic: GenericParseContext,
}

struct ParsedFile {
    events: Vec<ParsedEvent>,
    drift: FileDrift,
    /// None when the file cannot be resumed (compressed or read error).
    resume: Option<ResumePoint>,
}

fn parse_file_with_drift(
    source: &Source,
    path: &Path,
    resume: Option<ResumePoint>,
) -> Result<ParsedFile, String> {
    let mut file = fs::File::open(path).map_err(to_string)?;
    let metadata = file.metadata().map_err(to_string)?;
    let compressed = is_zstd_file(path);
    let logical = logical_path(path);
    let path = logical.as_path();
    // Only append-only JSONL logs can be resumed; whole-JSON files (Gemini,
    // Cline, Continue) are rewritten in place and must be parsed whole.
    let resumable = !compressed
        && matches!(source.parser_id.as_str(), "codex" | "claude")
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
    let resume = resume.filter(|r| resumable && r.byte_offset <= metadata.len());
    let resumed = resume.as_ref().is_some_and(|r| r.byte_offset > 0);
    let ResumePoint {
        byte_offset: mut byte_pos,
        line_offset: mut offset,
        codex: mut codex_context,
        generic: mut generic_context,
    } = resume.unwrap_or_default();
    if resumed {
        file.seek(SeekFrom::Start(byte_pos)).map_err(to_string)?;
    }
    let reader: Box<dyn BufRead> = if compressed {
        let mut decoder = zstd::stream::read::Decoder::new(file).map_err(to_string)?;
        // Accept frames written with long-distance matching (window up to 2 GB).
        decoder.window_log_max(31).map_err(to_string)?;
        Box::new(BufReader::new(decoder))
    } else {
        Box::new(BufReader::new(file))
    };
    let mut events = Vec::new();
    let mut snapshot: Option<ResumePoint> = None;

    let mut reader = reader;
    let mut buf = Vec::new();
    let mut incomplete = false;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            // A rollout still being written or compressed: keep what was read.
            Err(_) => {
                incomplete = true;
                break;
            }
        }
        if !buf.ends_with(b"\n") {
            // A last line without newline may still be growing: resume before
            // it, with the state from before it, so it is read again whole.
            snapshot = Some(ResumePoint {
                byte_offset: byte_pos,
                line_offset: offset,
                codex: codex_context.clone(),
                generic: generic_context.clone(),
            });
        }
        byte_pos += buf.len() as u64;
        // Same offsets as `BufRead::lines`: the line without `\n` / `\r\n`.
        let mut bytes = buf.as_slice();
        bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        let line_len = bytes.len() as i64;
        if bytes.len() > MAX_LINE_LENGTH {
            offset += line_len + 1;
            continue;
        }
        // One bad byte must not cost the rest of the file.
        let line = String::from_utf8_lossy(bytes);
        let trimmed = normalize_json_line(&line);
        parse_line_into_events(
            source,
            path,
            trimmed,
            Some(offset),
            &mut codex_context,
            &mut generic_context,
            &mut events,
        );
        offset += line_len + 1;
    }

    // If no JSONL events were found and the file is small enough, try parsing it as a
    // single JSON object/array. Files larger than 100 MB are not read into memory.
    // Codex rollouts are always JSONL; other JSON in a Codex home is not usage.
    if events.is_empty()
        && !resumed
        && !compressed
        && source.parser_id != "codex"
        && metadata.len() <= 100 * 1024 * 1024
    {
        if let Ok(content) = fs::read_to_string(path) {
            events.extend(parse_content(source, path, &content));
        }
    }

    let mut drift = codex_context.drift();
    drift.incomplete = incomplete;
    let resume = (resumable && !incomplete).then(|| {
        snapshot.unwrap_or(ResumePoint {
            byte_offset: byte_pos,
            line_offset: offset,
            codex: codex_context,
            generic: generic_context,
        })
    });
    Ok(ParsedFile { events, drift, resume })
}

/// Fingerprint of a file's first 4 KB: an appended log keeps it, a
/// rewritten one does not.
fn file_head_hash(path: &Path) -> Option<String> {
    let mut head = Vec::new();
    fs::File::open(path).ok()?.take(4096).read_to_end(&mut head).ok()?;
    Some(format!("{:x}", Sha256::digest(&head)))
}

/// The saved resume point, if the file only grew since it was indexed with
/// this parser version.
fn load_resume_point(
    conn: &Connection,
    source: &Source,
    path: &Path,
    size_bytes: u64,
) -> Result<Option<ResumePoint>, String> {
    let row: Option<(Option<String>, Option<String>, i64, String)> = conn
        .query_row(
            "SELECT parse_state, head_hash, size_bytes, parser_version FROM indexed_files
             WHERE source_id = ?1 AND path = ?2",
            params![source.id, path.to_string_lossy()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(to_string)?;
    let Some((Some(state), Some(head_hash), indexed_size, parser_version)) = row else {
        return Ok(None);
    };
    if parser_version != PARSER_VERSION
        || (indexed_size as u64) > size_bytes
        || file_head_hash(path).as_deref() != Some(head_hash.as_str())
    {
        return Ok(None);
    }
    Ok(serde_json::from_str::<ResumePoint>(&state)
        .ok()
        .filter(|resume| resume.byte_offset <= size_bytes))
}

/// Per-file format observations, kept in `indexed_files.drift_json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct FileDrift {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    unknown_record_types: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    usage_records_without_token_count: bool,
    /// Reading stopped early; the file is parsed again on the next scan.
    #[serde(skip)]
    incomplete: bool,
    #[serde(skip)]
    reemit_hashes: Vec<String>,
}

impl FileDrift {
    fn is_clean(&self) -> bool {
        self.unknown_record_types.is_empty() && !self.usage_records_without_token_count
    }
}

/// Signs that a tool changed its log format or layout, per source
/// (`log_sources.drift_json`). Empty means everything was understood.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct DriftReport {
    #[serde(default)]
    unreadable_files: usize,
    #[serde(default)]
    unknown_record_types: BTreeMap<String, usize>,
    #[serde(default)]
    usage_records_without_token_count: usize,
    #[serde(default)]
    unscanned_file_types: BTreeMap<String, usize>,
    #[serde(default)]
    token_files_outside_rollout_dirs: usize,
    #[serde(default)]
    samples: Vec<String>,
}

impl DriftReport {
    fn is_clean(&self) -> bool {
        self.unreadable_files == 0
            && self.unknown_record_types.is_empty()
            && self.usage_records_without_token_count == 0
            && self.unscanned_file_types.is_empty()
            && self.token_files_outside_rollout_dirs == 0
    }

    fn note_sample(&mut self, path: &Path) {
        if self.samples.len() < 5 {
            self.samples.push(path.to_string_lossy().to_string());
        }
    }

    fn add_file(&mut self, path: &Path, drift: &FileDrift) {
        for record_type in &drift.unknown_record_types {
            *self.unknown_record_types.entry(record_type.clone()).or_default() += 1;
        }
        if drift.usage_records_without_token_count {
            self.usage_records_without_token_count += 1;
        }
        self.note_sample(path);
    }

    fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.unreadable_files > 0 {
            parts.push(format!("{} unreadable file(s)", self.unreadable_files));
        }
        if !self.unknown_record_types.is_empty() {
            let types: Vec<String> = self
                .unknown_record_types
                .iter()
                .map(|(t, files)| format!("{t} ({files} file(s))"))
                .collect();
            parts.push(format!("unknown record types {}", types.join(", ")));
        }
        if self.usage_records_without_token_count > 0 {
            parts.push(format!(
                "{} rollout(s) with usage only in token_usage_record",
                self.usage_records_without_token_count
            ));
        }
        if !self.unscanned_file_types.is_empty() {
            let types: Vec<String> = self
                .unscanned_file_types
                .iter()
                .map(|(ext, files)| format!(".{ext} ({files})"))
                .collect();
            parts.push(format!("unscanned files {}", types.join(", ")));
        }
        if self.token_files_outside_rollout_dirs > 0 {
            parts.push(format!(
                "{} file(s) with token data outside sessions/archived_sessions/handoffs",
                self.token_files_outside_rollout_dirs
            ));
        }
        format!("Format drift: {}. METR may be missing usage; update the parser.", parts.join("; "))
    }
}

/// Files in a Codex home, outside the rollout folders, that look like they
/// hold token usage: a new layout we do not scan yet.
fn codex_token_files_outside_rollout_dirs(home: &Path) -> Vec<PathBuf> {
    let markers: [&[u8]; 3] = [b"\"token_count\"", b"\"last_token_usage\"", b"\"token_usage_record\""];
    WalkDir::new(home)
        .max_depth(5)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if !e.file_type().is_dir() || e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            // Rollout folders are scanned; nested Codex homes are sources of their own.
            !(e.depth() == 1 && CODEX_ROLLOUT_DIRS.contains(&name.as_ref()))
                && !is_skipped_dir(e.path())
                && !is_codex_home(e.path())
        })
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|path| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with("rollout-") {
                return true;
            }
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext != "jsonl" && ext != "json" {
                return false;
            }
            let mut head = Vec::new();
            let read = fs::File::open(path).and_then(|f| f.take(65_536).read_to_end(&mut head));
            read.is_ok() && markers.iter().any(|m| head.windows(m.len()).any(|w| w == *m))
        })
        .collect()
}

fn parse_line_into_events(
    source: &Source,
    path: &Path,
    trimmed: &str,
    offset: Option<i64>,
    codex_context: &mut CodexParseContext,
    generic_context: &mut GenericParseContext,
    events: &mut Vec<ParsedEvent>,
) {
    if trimmed.is_empty() {
        return;
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        update_codex_context(codex_context, &value);
        update_generic_context(source, generic_context, &value);
        let parsed = if source.parser_id == "codex" {
            codex_context.observe(&value);
            if codex_context.repeats_last_total(&value) {
                codex_context.reemit_hashes.push(hash(trimmed));
                return;
            }
            parse_codex_value(source, path, &value, offset, trimmed, codex_context)
        } else {
            parse_value(source, path, &value, offset, trimmed, Some(generic_context))
        };
        if let Some(event) = parsed {
            events.push(event);
        }
    }
}

fn normalize_json_line(line: &str) -> &str {
    line.trim().trim_start_matches('\u{feff}').trim_start()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CodexParseContext {
    cwd: Option<String>,
    session_id: Option<String>,
    model: Option<String>,
    last_total: Option<Value>,
    unknown_record_types: BTreeSet<String>,
    token_counts: usize,
    usage_records: usize,
    /// Raw hashes of skipped re-emits; older versions stored them as events.
    #[serde(skip)]
    reemit_hashes: Vec<String>,
}

/// Top-level `type` values seen in Codex rollouts. Anything else means the
/// format moved and the parser needs a look.
const KNOWN_CODEX_RECORD_TYPES: [&str; 8] = [
    "session_meta",
    "turn_context",
    "event_msg",
    "response_item",
    "world_state",
    "token_usage_record",
    "compacted",
    // Seen 2026-10-29: `{"trigger_turn": bool}`, no usage.
    "inter_agent_communication_metadata",
];

impl CodexParseContext {
    fn observe(&mut self, value: &Value) {
        let record_type = value.get("type").and_then(Value::as_str).unwrap_or("<none>");
        if !KNOWN_CODEX_RECORD_TYPES.contains(&record_type) {
            self.unknown_record_types.insert(record_type.to_string());
        }
        if record_type == "token_usage_record" {
            self.usage_records += 1;
        }
        if value.pointer("/payload/info/last_token_usage").is_some() {
            self.token_counts += 1;
        }
    }

    fn drift(&self) -> FileDrift {
        FileDrift {
            unknown_record_types: self.unknown_record_types.clone(),
            usage_records_without_token_count: self.usage_records > 0 && self.token_counts == 0,
            incomplete: false,
            reemit_hashes: self.reemit_hashes.clone(),
        }
    }

    /// Codex re-emits token_count (e.g. on rate-limit updates) with unchanged
    /// totals; counting its last_token_usage again would double count.
    fn repeats_last_total(&mut self, value: &Value) -> bool {
        let Some(total) = value.pointer("/payload/info/total_token_usage") else {
            return false;
        };
        let repeated = self.last_total.as_ref() == Some(total);
        self.last_total = Some(total.clone());
        repeated
    }
}

fn update_codex_context(context: &mut CodexParseContext, value: &Value) {
    if let Some(cwd) = value.pointer("/payload/cwd").and_then(Value::as_str) {
        context.cwd = Some(cwd.to_string());
    }
    // Only session_meta names the session; other records carry item ids.
    let is_session_meta = value.get("type").and_then(Value::as_str) == Some("session_meta");
    if is_session_meta || context.session_id.is_none() {
        if let Some(id) = value.pointer("/payload/id").and_then(Value::as_str) {
            context.session_id = Some(id.to_string());
        }
    }
    if let Some(cwd) = value
        .pointer("/payload/turn_context/cwd")
        .and_then(Value::as_str)
    {
        context.cwd = Some(cwd.to_string());
    }
    if let Some(model) = value.pointer("/payload/model").and_then(Value::as_str) {
        context.model = Some(model.to_string());
    }
    if let Some(model) = value
        .pointer("/payload/turn_context/model")
        .and_then(Value::as_str)
    {
        context.model = Some(model.to_string());
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GenericParseContext {
    cwd: Option<String>,
    session_id: Option<String>,
    model: Option<String>,
}

fn update_generic_context(_source: &Source, context: &mut GenericParseContext, value: &Value) {
    if let Some(payload) = value.get("payload") {
        if let Some(next_model) = str_field(payload, &["model"]) {
            context.model = Some(next_model);
        }
        if let Some(next_cwd) = str_field(payload, &["cwd"]) {
            context.cwd = Some(next_cwd);
        }
        if let Some(next_session) = str_field(payload, &["id", "session_id", "sessionId"]) {
            context.session_id = Some(next_session);
        }
    }
    if let Some(next_model) = str_field(value, &["model", "model_name", "modelName"]) {
        context.model = Some(next_model);
    }
    if let Some(next_cwd) = str_field(value, &["cwd", "working_directory", "workingDirectory"]) {
        context.cwd = Some(next_cwd);
    }
}

fn default_model_for_source(source: &Source) -> Option<String> {
    match source.provider_id.as_str() {
        "kimi" => Some("kimi-for-coding".to_string()),
        _ => None,
    }
}

fn parse_codex_value(
    source: &Source,
    path: &Path,
    value: &Value,
    source_offset: Option<i64>,
    raw: &str,
    context: &CodexParseContext,
) -> Option<ParsedEvent> {
    let usage = value.pointer("/payload/info/last_token_usage")?;
    let input = int_field(usage, &["input_tokens", "prompt_tokens"]);
    let output = int_field(usage, &["output_tokens", "completion_tokens"]);
    // Look for cached tokens at top level or nested in details objects
    let cached = {
        let v = int_field(usage, &["cached_input_tokens", "cached_tokens"]);
        if v > 0 {
            v
        } else {
            usage.pointer("/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0)
        }
    };
    let cache_write = int_field(usage, &["cache_creation_input_tokens", "cache_write_tokens", "cache_write_input_tokens"]);
    let cache_read = int_field(usage, &["cache_read_input_tokens", "cache_read_tokens"]);
    let reasoning = int_field(usage, &["reasoning_output_tokens", "reasoning_tokens"]);
    let total = int_field(usage, &["total_tokens"]);
    let known = input + output + cached + cache_write + cache_read + reasoning;
    let unknown = if known == 0 { total } else { 0 };
    if known == 0 && unknown == 0 {
        return None;
    }
    let detected_provider = str_field(value, &["provider", "provider_id", "providerId", "source", "source_type", "sourceType", "app", "client"])
        .or_else(|| str_field(usage, &["provider", "provider_id", "providerId", "source"]));
    let event_type = str_field(value.get("message").unwrap_or(&Value::Null), &["type"])
        .or_else(|| str_field(value, &["type", "event_type", "eventType", "kind"]))
        .or_else(|| str_field(value.get("payload").unwrap_or(&Value::Null), &["type", "event_type", "eventType", "kind"]));
    Some(ParsedEvent {
        provider_id: detected_provider.unwrap_or_else(|| source.provider_id.clone()),
        product_id: None,
        timestamp: timestamp_field(value, &["timestamp"]).unwrap_or_else(now),
        project_path: context
            .cwd
            .clone()
            .or_else(|| infer_project_from_path(path))
            .or_else(|| path.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string())),
        conversation_id: context.session_id.clone(),
        message_id: str_field(value, &["id"]),
        request_id: None,
        model: context.model.clone().or_else(|| {
            value
                .pointer("/payload/rate_limits/limit_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        }),
        event_type,
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: cached,
        cache_write_tokens: cache_write,
        cache_write_1h_tokens: 0,
        cache_read_tokens: cache_read,
        reasoning_tokens: reasoning,
        tool_tokens: 0,
        unknown_tokens: unknown,
        source_offset,
        raw_record_hash: hash(raw),
        confidence: if unknown > 0 { "low" } else { "high" }.to_string(),
        warnings: if unknown > 0 {
            vec!["Only total tokens were available.".to_string()]
        } else {
            vec![]
        },
    })
}

fn collect_json_events(
    source: &Source,
    path: &Path,
    value: &Value,
    events: &mut Vec<ParsedEvent>,
    depth: usize,
) {
    if depth > MAX_JSON_DEPTH {
        return;
    }
    if let Some(event) = parse_value(source, path, value, None, &value.to_string(), None) {
        events.push(event);
    }
    match value {
        Value::Array(items) => {
            for item in items {
                collect_json_events(source, path, item, events, depth + 1);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                if item.is_array() || item.is_object() {
                    collect_json_events(source, path, item, events, depth + 1);
                }
            }
        }
        _ => {}
    }
}

fn parse_value(
    source: &Source,
    path: &Path,
    value: &Value,
    source_offset: Option<i64>,
    raw: &str,
    context: Option<&GenericParseContext>,
) -> Option<ParsedEvent> {
    // Look for usage in various nested locations
    let usage = value.get("usage")
        .or_else(|| value.get("token_usage"))
        .or_else(|| value.get("api_usage"))
        .or_else(|| value.get("tokens"))
        .or_else(|| value.get("usage_stats"))
        .or_else(|| value.pointer("/message/usage"))
        .or_else(|| value.pointer("/message/payload/token_usage"))
        .or_else(|| value.pointer("/payload/token_usage"))
        .unwrap_or(value);
    let input = int_field(
        usage,
        &[
            "input_tokens",
            "prompt_tokens",
            "inputTokens",
            "promptTokens",
            "input_other",
            "prompt_eval_count",
            "prompt_eval_tokens",
            "num_prompt_tokens",
        ],
    );
    let output = int_field(
        usage,
        &[
            "output_tokens",
            "completion_tokens",
            "outputTokens",
            "completionTokens",
            "output",
            "eval_count",
            "eval_tokens",
            "num_completion_tokens",
        ],
    );
    let cached = int_field(
        usage,
        &["cached_input_tokens", "cached_tokens", "cachedInputTokens"],
    );
    let cache_write = int_field(
        usage,
        &[
            "cache_creation_input_tokens",
            "cache_write_tokens",
            "cacheWriteTokens",
            "input_cache_creation",
        ],
    )
    .max(nested_cache_creation_tokens(usage));
    let cache_read = int_field(
        usage,
        &[
            "cache_read_input_tokens",
            "cache_read_tokens",
            "cacheReadTokens",
            "input_cache_read",
        ],
    )
    .max(nested_cache_read_tokens(usage));
    let reasoning = int_field(usage, &["reasoning_tokens", "reasoningTokens"]);
    let tool = int_field(usage, &["tool_tokens", "toolTokens"]);
    let total = int_field(usage, &["total_tokens", "totalTokens"]);
    let known = input + output + cached + cache_write + cache_read + reasoning + tool;
    let unknown = if known == 0 { total } else { 0 };
    if known == 0 && unknown == 0 {
        return None;
    }
    let timestamp = timestamp_field(
        value,
        &["timestamp", "created_at", "createdAt", "time", "date", "start_time", "startTime", "started_at", "startedAt", "end_time", "endTime", "ended_at", "endedAt"],
    )
    .or_else(|| timestamp_field(usage, &["timestamp", "created_at", "createdAt", "start_time", "startTime"]))
    .unwrap_or_else(now);
    let model = str_field(value, &["model", "model_name", "modelName", "model_id", "modelId", "model_version", "modelVersion"])
        .or_else(|| str_field(usage, &["model", "model_id", "modelId"]))
        .or_else(|| str_field(value.get("message").unwrap_or(&Value::Null), &["model"]))
        .or_else(|| str_field(value.get("payload").unwrap_or(&Value::Null), &["model"]))
        .or_else(|| context.and_then(|c| c.model.clone()))
        .or_else(|| default_model_for_source(source));
    let event_type = str_field(value.get("message").unwrap_or(&Value::Null), &["type"])
        .or_else(|| str_field(value, &["type", "event_type", "eventType", "kind"]))
        .or_else(|| str_field(value.get("payload").unwrap_or(&Value::Null), &["type", "event_type", "eventType", "kind"]));
    let project_path = str_field(
        value,
        &[
            "cwd",
            "working_directory",
            "workingDirectory",
            "project_path",
            "projectPath",
            "work_dir",
            "workDir",
            "directory",
            "dir",
            "folder",
            "workspace",
            "workspace_path",
            "workspacePath",
        ],
    )
    .or_else(|| str_field(value.get("payload").unwrap_or(&Value::Null), &["cwd"]))
    .or_else(|| context.and_then(|c| c.cwd.clone()))
    .or_else(|| infer_project_from_path(path));
    Some(ParsedEvent {
        provider_id: source.provider_id.clone(),
        product_id: None,
        timestamp,
        project_path,
        conversation_id: str_field(
            value,
            &[
                "conversation_id",
                "conversationId",
                "session_id",
                "sessionId",
                "chat_id",
            ],
        )
        .or_else(|| str_field(value.get("payload").unwrap_or(&Value::Null), &["id", "session_id", "sessionId"]))
        .or_else(|| context.and_then(|c| c.session_id.clone())),
        message_id: message_id_field(value),
        request_id: str_field(value, &["request_id", "requestId"]),
        model,
        event_type,
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: cached,
        cache_write_tokens: cache_write,
        cache_write_1h_tokens: nested_cache_write_1h_tokens(usage).min(cache_write),
        cache_read_tokens: cache_read,
        reasoning_tokens: reasoning,
        tool_tokens: tool,
        unknown_tokens: unknown,
        source_offset,
        raw_record_hash: hash(raw),
        confidence: if unknown > 0 { "low" } else { "medium" }.to_string(),
        warnings: if unknown > 0 {
            vec!["Only total tokens were available.".to_string()]
        } else {
            vec![]
        },
    })
}

fn insert_event(
    conn: &Connection,
    source: &Source,
    file_path: &Path,
    modified: &str,
    source_hash: &str,
    event: ParsedEvent,
    custom_root: Option<&Path>,
) -> Result<bool, String> {
    ensure_provider(conn, &event.provider_id, provider_display_name(&event.provider_id))
        .map_err(to_string)?;

    // Resolve project path, honoring a user-configured project root.
    let project_path = resolve_event_project_path(&event, file_path, custom_root);
    let project_id = match project_path {
        Some(path) => Some(upsert_project(
            conn,
            &event.provider_id,
            &path,
            &event.timestamp,
        )?),
        None => None,
    };
    let conversation_id = upsert_conversation(conn, &event, project_id.as_deref())?;
    let pricing = find_pricing(conn, &event.provider_id, event.model.as_deref())?;
    let (cost, pricing_id, pricing_match) = if let Some(p) = pricing {
        (
            Some(calculate_cost(&event, &p)),
            Some(p.id),
            "exact".to_string(),
        )
    } else {
        (None, None, "missing".to_string())
    };
    // Deduplicate: when request_id or message_id is present, use them as the
    // stable key instead of raw_record_hash. This prevents duplicate events
    // when a provider logs the same API call multiple times with different
    // content (e.g. Claude Code text + tool_use split across two JSONL lines).
    let id = if event.request_id.is_some() || event.message_id.is_some() {
        hash(&format!(
            "{}|{}|{:?}|{:?}",
            source.provider_id,
            file_path.to_string_lossy(),
            event.request_id,
            event.message_id,
        ))
    } else {
        hash(&format!(
            "{}|{}|{:?}|{:?}|{:?}|{}",
            source.provider_id,
            file_path.to_string_lossy(),
            event.source_offset,
            event.request_id,
            event.message_id,
            event.raw_record_hash
        ))
    };
    let legacy_id = find_legacy_event_id(conn, source, file_path, &event, &id)?;
    if source.parser_id == "codex" && legacy_id.is_some() {
        // Same rollout line already stored from another copy: keep that row as is.
        return Ok(false);
    }
    if let Some(legacy_id) = legacy_id {
        let now = now();
        conn.execute(
            "UPDATE usage_events SET
             product_id = ?1, source_id = ?2, parser_id = ?3, parser_version = ?4,
             timestamp = ?5, project_id = ?6, conversation_id = ?7, message_id = ?8,
             request_id = ?9, model = ?10, event_type = ?11, input_tokens = ?12,
             output_tokens = ?13, cached_input_tokens = ?14, cache_write_tokens = ?15,
             cache_read_tokens = ?16, reasoning_tokens = ?17, tool_tokens = ?18,
             unknown_tokens = ?19, official_api_cost_usd = ?20, pricing_catalog_id = ?21,
             pricing_match_confidence = ?22, source_file_modified_at = ?23,
             source_offset = ?24, source_hash = ?25, raw_record_hash = ?26,
             source_project_path = ?27, confidence = ?28, warnings_json = ?29,
             updated_at = ?30, cache_write_1h_tokens = ?33,
             -- A new 1-hour split must reach the server too (SET reads the old values).
             synced_at = CASE WHEN cache_write_1h_tokens != ?33 THEN NULL ELSE synced_at END,
             sync_batch_id = CASE WHEN cache_write_1h_tokens != ?33 THEN NULL ELSE sync_batch_id END,
             source_file_path = CASE WHEN source_file_path LIKE '%--claude-worktrees-%'
                                     THEN ?32 ELSE source_file_path END
             WHERE id = ?31
               -- A Claude worktree copy never overrides the main project file's row.
               AND NOT (?32 LIKE '%--claude-worktrees-%'
                        AND source_file_path NOT LIKE '%--claude-worktrees-%')",
            params![
                event.product_id,
                source.id,
                source.parser_id,
                PARSER_VERSION,
                event.timestamp,
                project_id,
                conversation_id,
                event.message_id,
                event.request_id,
                event.model,
                event.event_type,
                event.input_tokens,
                event.output_tokens,
                event.cached_input_tokens,
                event.cache_write_tokens,
                event.cache_read_tokens,
                event.reasoning_tokens,
                event.tool_tokens,
                event.unknown_tokens,
                cost,
                pricing_id,
                pricing_match,
                modified,
                event.source_offset,
                source_hash,
                event.raw_record_hash,
                event.project_path.as_deref(),
                event.confidence,
                serde_json::to_string(&event.warnings).unwrap_or_else(|_| "[]".into()),
                now,
                legacy_id,
                file_path.to_string_lossy(),
                event.cache_write_1h_tokens,
            ],
        )
        .map_err(to_string)?;
        return Ok(false);
    }
    let now = now();
    let changed = conn
        .execute(
            "INSERT OR IGNORE INTO usage_events
            (id, provider_id, product_id, source_id, parser_id, parser_version, timestamp, project_id, conversation_id,
             message_id, request_id, model, event_type, input_tokens, output_tokens, cached_input_tokens, cache_write_tokens,
             cache_read_tokens, reasoning_tokens, tool_tokens, unknown_tokens, official_api_cost_usd, pricing_catalog_id,
             pricing_match_confidence, source_file_path, source_file_modified_at, source_offset, source_hash,
             raw_record_hash, source_project_path, confidence, warnings_json, created_at, updated_at,
             cache_write_1h_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
             ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?33, ?34)",
            params![
                id,
                event.provider_id,
                event.product_id,
                source.id,
                source.parser_id,
                PARSER_VERSION,
                event.timestamp,
                project_id,
                conversation_id,
                event.message_id,
                event.request_id,
                event.model,
                event.event_type,
                event.input_tokens,
                event.output_tokens,
                event.cached_input_tokens,
                event.cache_write_tokens,
                event.cache_read_tokens,
                event.reasoning_tokens,
                event.tool_tokens,
                event.unknown_tokens,
                cost,
                pricing_id,
                pricing_match,
                file_path.to_string_lossy(),
                modified,
                event.source_offset,
                source_hash,
                event.raw_record_hash,
                event.project_path.as_deref(),
                event.confidence,
                serde_json::to_string(&event.warnings).unwrap_or_else(|_| "[]".into()),
                now,
                event.cache_write_1h_tokens
            ],
        )
        .map_err(to_string)?;
    if changed == 0 && source.parser_id == "codex" {
        // Older versions took the session id from item ids.
        conn.execute(
            "UPDATE usage_events SET conversation_id = ?1 WHERE id = ?2 AND conversation_id IS NOT ?1",
            params![conversation_id, id],
        )
        .map_err(to_string)?;
    }
    if changed == 0 {
        // Already stored: a re-parse may still bring the 1-hour cache write
        // split. Upload the row again so the server prices it too.
        conn.execute(
            "UPDATE usage_events SET cache_write_1h_tokens = ?1, official_api_cost_usd = ?2,
                    synced_at = NULL, sync_batch_id = NULL
             WHERE id = ?3 AND cache_write_1h_tokens != ?1",
            params![event.cache_write_1h_tokens, cost, id],
        )
        .map_err(to_string)?;
    }
    Ok(changed > 0)
}

const CODEX_LEGACY_EVENT_SQL: &str = "SELECT id FROM usage_events
     WHERE provider_id = ?1 AND raw_record_hash = ?2 AND id != ?3 AND parser_id = 'codex'
     ORDER BY created_at, id
     LIMIT 1";

/// The same Codex call after a rollout rewrite: a different line, but the same
/// timestamp and token counts.
const CODEX_SAME_CALL_SQL: &str = "SELECT id FROM usage_events
     WHERE provider_id = ?1 AND timestamp = ?2 AND input_tokens = ?3 AND cached_input_tokens = ?4
       AND output_tokens = ?5 AND reasoning_tokens = ?6 AND cache_write_tokens = ?7
       AND cache_read_tokens = ?8 AND unknown_tokens = ?9 AND id != ?10 AND parser_id = 'codex'
     ORDER BY created_at, id
     LIMIT 1";

const CLAUDE_LEGACY_EVENT_SQL: &str = "SELECT id FROM usage_events
     WHERE provider_id = ?1 AND request_id = ?2
     ORDER BY CASE WHEN source_file_path LIKE '%--claude-worktrees-%' THEN 1 ELSE 0 END,
              source_file_path, source_offset
     LIMIT 1";

fn find_legacy_event_id(
    conn: &Connection,
    source: &Source,
    file_path: &Path,
    event: &ParsedEvent,
    id: &str,
) -> Result<Option<String>, String> {
    if source.parser_id == "codex" {
        // The same rollout line reappears when Codex archives a session or
        // compresses it to `.jsonl.zst`, and when two Codex homes overlap.
        let same_line: Option<String> = conn
            .query_row(
                CODEX_LEGACY_EVENT_SQL,
                params![event.provider_id, event.raw_record_hash, id],
                |row| row.get(0),
            )
            .optional()
            .map_err(to_string)?;
        if same_line.is_some() {
            return Ok(same_line);
        }
        return conn
            .query_row(
                CODEX_SAME_CALL_SQL,
                params![
                    event.provider_id,
                    event.timestamp,
                    event.input_tokens,
                    event.cached_input_tokens,
                    event.output_tokens,
                    event.reasoning_tokens,
                    event.cache_write_tokens,
                    event.cache_read_tokens,
                    event.unknown_tokens,
                    id
                ],
                |row| row.get(0),
            )
            .optional()
            .map_err(to_string);
    }
    if source.parser_id == "claude" {
        if let Some(request_id) = event.request_id.as_deref() {
            return conn
                .query_row(
                    CLAUDE_LEGACY_EVENT_SQL,
                    params![source.provider_id, request_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(to_string);
        }
    }
    if event.message_id.is_none() {
        return Ok(None);
    }
    let path = file_path.to_string_lossy().to_string();
    let id = if event.request_id.is_some() {
        conn.query_row(
            "SELECT id FROM usage_events
             WHERE provider_id = ?1 AND source_id = ?2 AND source_file_path = ?3
               AND request_id = ?4 AND message_id IS NULL
             ORDER BY source_offset LIMIT 1",
            params![source.provider_id, source.id, path, event.request_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(to_string)?
    } else if event.source_offset.is_some() {
        conn.query_row(
            "SELECT id FROM usage_events
             WHERE provider_id = ?1 AND source_id = ?2 AND source_file_path = ?3
               AND source_offset = ?4 AND message_id IS NULL
             LIMIT 1",
            params![source.provider_id, source.id, path, event.source_offset],
            |row| row.get(0),
        )
        .optional()
        .map_err(to_string)?
    } else {
        None
    };
    Ok(id)
}

fn upsert_project(
    conn: &Connection,
    provider_id: &str,
    path: &str,
    timestamp: &str,
) -> Result<String, String> {
    let id = hash(&format!("{provider_id}|{}", path.to_ascii_lowercase()));
    let auto_display = Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string();
    let display: String = conn
        .query_row(
            "SELECT custom_name FROM project_management WHERE id = ?1 AND custom_name IS NOT NULL",
            params![id],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or(auto_display);
    let now = now();
    conn.execute(
        "INSERT INTO projects (id, provider_id, display_name, path, normalized_path_hash, first_seen_at, last_seen_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?1, ?5, ?5, ?6, ?6)
         ON CONFLICT(id) DO UPDATE SET display_name = CASE WHEN excluded.display_name != display_name THEN excluded.display_name ELSE display_name END,
                                          last_seen_at = MAX(last_seen_at, excluded.last_seen_at), updated_at = excluded.updated_at",
        params![id, provider_id, display, path, timestamp, now],
    )
    .map_err(to_string)?;
    Ok(id)
}

fn apply_project_management(conn: &Connection) -> rusqlite::Result<()> {
    // Apply custom names to projects table.
    conn.execute(
        "UPDATE projects
         SET display_name = (
             SELECT pm.custom_name FROM project_management pm
             WHERE pm.id = projects.id AND pm.custom_name IS NOT NULL
         )
         WHERE id IN (
             SELECT id FROM project_management WHERE custom_name IS NOT NULL
         )",
        [],
    )?;

    // Apply merges: redirect events and conversations to the target project.
    // Keep the source project row intact so unmerge can restore it.
    let mut stmt = conn.prepare(
        "SELECT id, merged_into_project_id FROM project_management
         WHERE merged_into_project_id IS NOT NULL"
    )?;
    let merges: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (source_id, target_id) in merges {
        conn.execute(
            "UPDATE usage_events SET project_id = ?1, merged_from_project_id = COALESCE(merged_from_project_id, ?2) WHERE project_id = ?2",
            params![target_id, source_id],
        )?;
        conn.execute(
            "UPDATE conversations SET project_id = ?1, merged_from_project_id = COALESCE(merged_from_project_id, ?2) WHERE project_id = ?2",
            params![target_id, source_id],
        )?;
        // Do not delete the source project row; unmerge relies on its existence.
    }

    Ok(())
}

fn upsert_conversation(
    conn: &Connection,
    event: &ParsedEvent,
    project_id: Option<&str>,
) -> Result<Option<String>, String> {
    let external = event.conversation_id.clone().unwrap_or_else(|| {
        hash(&format!(
            "{}|{}|{:?}",
            event.provider_id, event.timestamp, event.source_offset
        ))
    });
    let id = hash(&format!("{}|{}", event.provider_id, external));
    let now = now();
    conn.execute(
        "INSERT INTO conversations (id, provider_id, project_id, external_conversation_id, display_name, first_seen_at, last_seen_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?5, ?6, ?6)
         ON CONFLICT(id) DO UPDATE SET last_seen_at = MAX(last_seen_at, excluded.last_seen_at), updated_at = excluded.updated_at",
        params![id, event.provider_id, project_id, external, event.timestamp, now],
    )
    .map_err(to_string)?;
    Ok(Some(id))
}

fn find_pricing(
    conn: &Connection,
    provider_id: &str,
    model: Option<&str>,
) -> Result<Option<Pricing>, String> {
    find_pricing_sql(conn, provider_id, model).map_err(to_string)
}

fn find_pricing_sql(
    conn: &Connection,
    provider_id: &str,
    model: Option<&str>,
) -> rusqlite::Result<Option<Pricing>> {
    let Some(model) = model else {
        return Ok(None);
    };
    let exact = conn
        .query_row(
            "SELECT id, input_per_1m, output_per_1m, cached_input_per_1m, cache_write_per_1m, cache_read_per_1m, reasoning_per_1m, tool_per_1m
             FROM pricing_catalogs WHERE provider_id = ?1 AND lower(model) = lower(?2) LIMIT 1",
            params![provider_id, model],
            row_to_pricing,
        )
        .optional()
        ?;
    if exact.is_some() {
        return Ok(exact);
    }
    let mut stmt = conn
        .prepare(
            "SELECT id, input_per_1m, output_per_1m, cached_input_per_1m, cache_write_per_1m, cache_read_per_1m, reasoning_per_1m, tool_per_1m, aliases_json
             FROM pricing_catalogs WHERE provider_id = ?1",
        )
        ?;
    let mut rows = stmt.query(params![provider_id])?;
    while let Some(row) = rows.next()? {
        let aliases_json: String = row.get(8)?;
        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
        if aliases.iter().any(|a| a.eq_ignore_ascii_case(model)) {
            return Ok(Some(Pricing {
                id: row.get(0)?,
                input_per_1m: row.get(1)?,
                output_per_1m: row.get(2)?,
                cached_input_per_1m: row.get(3)?,
                cache_write_per_1m: row.get(4)?,
                cache_read_per_1m: row.get(5)?,
                reasoning_per_1m: row.get(6)?,
                tool_per_1m: row.get(7)?,
            }));
        }
    }
    Ok(None)
}

fn row_to_pricing(row: &rusqlite::Row<'_>) -> rusqlite::Result<Pricing> {
    Ok(Pricing {
        id: row.get(0)?,
        input_per_1m: row.get(1)?,
        output_per_1m: row.get(2)?,
        cached_input_per_1m: row.get(3)?,
        cache_write_per_1m: row.get(4)?,
        cache_read_per_1m: row.get(5)?,
        reasoning_per_1m: row.get(6)?,
        tool_per_1m: row.get(7)?,
    })
}

fn calculate_cost(event: &ParsedEvent, pricing: &Pricing) -> f64 {
    let parts = calculate_cost_parts(event, pricing);
    parts.0 + parts.1 + parts.2 + parts.3
}

fn calculate_cost_parts(event: &ParsedEvent, pricing: &Pricing) -> (f64, f64, f64, f64) {
    let million = 1_000_000.0;

    // Provider-specific token counting semantics:
    //
    // Anthropic / Claude:
    //   - input_tokens = ONLY uncached/new tokens (disjoint from cache)
    //   - cache_read_input_tokens and cache_creation_input_tokens are separate
    //   → NO subtraction needed
    //
    // OpenAI, Kimi/Moonshot, Gemini, DeepSeek, and most OpenAI-compatible APIs:
    //   - prompt_tokens / input_tokens = TOTAL including cached subset
    //   - cached_tokens / cachedContentTokenCount = subset of input
    //   → MUST subtract cached from input to avoid double-counting
    //
    // Heuristic: if we see Anthropic-style cache_read/cache_write fields,
    // assume input is already uncached. Otherwise, if cached_input_tokens > 0,
    // subtract it from input_tokens.
    let has_anthropic_style_cache =
        event.cache_read_tokens > 0 || event.cache_write_tokens > 0;
    let effective_input = if !has_anthropic_style_cache && event.cached_input_tokens > 0 {
        (event.input_tokens - event.cached_input_tokens).max(0)
    } else {
        event.input_tokens
    };

    let input_cost = (effective_input as f64 / million) * pricing.input_per_1m.unwrap_or(0.0);
    let cache_write_5m_rate = pricing
        .cache_write_per_1m
        .unwrap_or(pricing.input_per_1m.unwrap_or(0.0));
    // Anthropic bills 1-hour cache writes at 2x the input price; the catalog has no column for it.
    let cache_write_1h_rate = pricing.input_per_1m.map_or(cache_write_5m_rate, |input| input * 2.0);
    let output_cost = (event.output_tokens as f64 / million) * pricing.output_per_1m.unwrap_or(0.0);
    let cached_cost = (event.cached_input_tokens as f64 / million)
        * pricing
            .cached_input_per_1m
            .unwrap_or(pricing.input_per_1m.unwrap_or(0.0))
        + ((event.cache_write_tokens - event.cache_write_1h_tokens) as f64 / million) * cache_write_5m_rate
        + (event.cache_write_1h_tokens as f64 / million) * cache_write_1h_rate
        + (event.cache_read_tokens as f64 / million)
            * pricing
                .cache_read_per_1m
                .unwrap_or(pricing.cached_input_per_1m.unwrap_or(0.0));
    let other_cost = (event.reasoning_tokens as f64 / million)
        * pricing
            .reasoning_per_1m
            .unwrap_or(pricing.output_per_1m.unwrap_or(0.0))
        + (event.tool_tokens as f64 / million)
            * pricing
                .tool_per_1m
                .unwrap_or(pricing.input_per_1m.unwrap_or(0.0));

    (input_cost, output_cost, cached_cost, other_cost)
}

fn query_provider_summaries(conn: &Connection) -> Result<Vec<ProviderSummary>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT p.id, p.display_name,
              COALESCE(SUM(u.input_tokens),0), COALESCE(SUM(u.output_tokens),0), COALESCE(SUM(u.cached_input_tokens),0),
              COALESCE(SUM(u.cache_write_tokens),0), COALESCE(SUM(u.cache_read_tokens),0), COALESCE(SUM(u.reasoning_tokens),0),
              COALESCE(SUM(u.tool_tokens),0), COALESCE(SUM(u.unknown_tokens),0), COALESCE(SUM(u.official_api_cost_usd),0),
              0.0,
              (SELECT COUNT(*) FROM log_sources ls WHERE ls.provider_id = p.id),
              MAX(u.timestamp)
             FROM providers p
             LEFT JOIN usage_events u ON u.provider_id = p.id
             WHERE EXISTS (SELECT 1 FROM log_sources ls WHERE ls.provider_id = p.id)
                OR EXISTS (SELECT 1 FROM usage_events ue WHERE ue.provider_id = p.id)
                OR EXISTS (SELECT 1 FROM subscriptions s WHERE s.provider_id = p.id)
             GROUP BY p.id, p.display_name
             ORDER BY p.display_name",
        )
        .map_err(to_string)?;
    let rows = stmt
        .query_map([], |r| {
            let totals = UsageTotals {
                input_tokens: r.get(2)?,
                output_tokens: r.get(3)?,
                cached_input_tokens: r.get(4)?,
                cache_write_tokens: r.get(5)?,
                cache_read_tokens: r.get(6)?,
                reasoning_tokens: r.get(7)?,
                tool_tokens: r.get(8)?,
                unknown_tokens: r.get(9)?,
                total_tokens: 0,
            }
            .with_total();
            let api = r.get::<_, f64>(10)?;
            let sub = r.get::<_, f64>(11)?;
            Ok(ProviderSummary {
                provider_id: r.get(0)?,
                display_name: r.get(1)?,
                totals,
                api_equivalent_cost: api,
                subscription_amount: sub,
                net_savings_vs_api: api - sub,
                source_count: r.get(12)?,
                last_seen: r.get(13)?,
            })
        })
        .map_err(to_string)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(to_string)
}

fn query_top_projects(conn: &Connection) -> Result<Vec<ProjectSummary>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT pr.id, COALESCE(pr.provider_id, u.provider_id), pr.display_name, pr.path,
              COALESCE(SUM(u.input_tokens),0), COALESCE(SUM(u.output_tokens),0), COALESCE(SUM(u.cached_input_tokens),0),
              COALESCE(SUM(u.cache_write_tokens),0), COALESCE(SUM(u.cache_read_tokens),0), COALESCE(SUM(u.reasoning_tokens),0),
              COALESCE(SUM(u.tool_tokens),0), COALESCE(SUM(u.unknown_tokens),0), COALESCE(SUM(u.official_api_cost_usd),0),
             MIN(u.timestamp), MAX(u.timestamp)
             FROM projects pr JOIN usage_events u ON u.project_id = pr.id
             GROUP BY pr.id ORDER BY COALESCE(SUM(u.official_api_cost_usd),0) DESC, MAX(u.timestamp) DESC LIMIT 20",
        )
        .map_err(to_string)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(ProjectSummary {
                id: r.get(0)?,
                provider_id: r.get(1)?,
                display_name: r.get(2)?,
                path: r.get(3)?,
                totals: UsageTotals {
                    input_tokens: r.get(4)?,
                    output_tokens: r.get(5)?,
                    cached_input_tokens: r.get(6)?,
                    cache_write_tokens: r.get(7)?,
                    cache_read_tokens: r.get(8)?,
                    reasoning_tokens: r.get(9)?,
                    tool_tokens: r.get(10)?,
                    unknown_tokens: r.get(11)?,
                    total_tokens: 0,
                }
                .with_total(),
                api_equivalent_cost: r.get(12)?,
                first_seen: r.get(13)?,
                last_seen: r.get(14)?,
            })
        })
        .map_err(to_string)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(to_string)
}

fn query_recent_sessions(conn: &Connection, provider_filter: Option<&str>, offset: usize, limit: usize) -> Result<(Vec<SessionSummary>, i64), String> {
    let where_clause = if provider_filter.is_some() { "WHERE u.provider_id = ?1" } else { "" };
    let count_sql = format!(
        "SELECT COUNT(*) FROM usage_events u {}",
        where_clause
    );
    let total_count: i64 = if let Some(pid) = provider_filter {
        conn.query_row(&count_sql, [pid], |r| r.get(0))
    } else {
        conn.query_row(&count_sql, [], |r| r.get(0))
    }.map_err(to_string)?;

    let sql = format!(
        "SELECT u.id, u.provider_id, pr.display_name, pr.path, u.model, u.event_type, u.timestamp,
         u.input_tokens, (u.input_tokens - u.cached_input_tokens), u.output_tokens,
         (u.cached_input_tokens + u.cache_write_tokens + u.cache_read_tokens),
         ((CASE WHEN u.cache_read_tokens > 0 OR u.cache_write_tokens > 0 THEN u.input_tokens ELSE max(u.input_tokens - u.cached_input_tokens, 0) END) + u.output_tokens + u.cached_input_tokens + u.cache_write_tokens + u.cache_read_tokens + u.reasoning_tokens + u.tool_tokens + u.unknown_tokens),
         u.official_api_cost_usd, u.confidence,
         u.cached_input_tokens, u.cache_write_tokens, u.cache_read_tokens, u.reasoning_tokens, u.tool_tokens, u.unknown_tokens,
         u.cache_write_1h_tokens
         FROM usage_events u LEFT JOIN projects pr ON pr.id = u.project_id
         {}
         ORDER BY u.timestamp DESC LIMIT ?{} OFFSET ?{}",
        where_clause,
        if provider_filter.is_some() { 2 } else { 1 },
        if provider_filter.is_some() { 3 } else { 2 }
    );
    let mut stmt = conn.prepare(&sql).map_err(to_string)?;
    let map_row = |r: &rusqlite::Row| -> rusqlite::Result<SessionSummary> {
        let provider_id: String = r.get(1)?;
        let model: Option<String> = r.get(4)?;
        let event = ParsedEvent {
            provider_id: provider_id.clone(),
            product_id: None,
            timestamp: r.get(6)?,
            project_path: None,
            conversation_id: None,
            message_id: None,
            request_id: None,
            model: model.clone(),
            event_type: r.get(5)?,
            input_tokens: r.get(7)?,
            output_tokens: r.get(9)?,
            cached_input_tokens: r.get(14)?,
            cache_write_tokens: r.get(15)?,
            cache_write_1h_tokens: r.get(20)?,
            cache_read_tokens: r.get(16)?,
            reasoning_tokens: r.get(17)?,
            tool_tokens: r.get(18)?,
            unknown_tokens: r.get(19)?,
            source_offset: None,
            raw_record_hash: String::new(),
            confidence: String::new(),
            warnings: vec![],
        };
        let cost_parts = find_pricing_sql(conn, &provider_id, model.as_deref())
            .ok()
            .flatten()
            .map(|pricing| calculate_cost_parts(&event, &pricing));
        Ok(SessionSummary {
            id: r.get(0)?,
            provider_id,
            project_name: r.get(2)?,
            project_path: r.get(3)?,
            model,
            event_type: r.get(5)?,
            timestamp: r.get(6)?,
            input_tokens: r.get(7)?,
            effective_input_tokens: (event.input_tokens
                - if event.cache_read_tokens > 0 || event.cache_write_tokens > 0 { 0 } else { event.cached_input_tokens })
                .max(0),
            output_tokens: r.get(9)?,
            cached_tokens: r.get(10)?,
            total_tokens: r.get(11)?,
            input_cost: cost_parts.map(|parts| parts.0),
            output_cost: cost_parts.map(|parts| parts.1),
            cached_cost: cost_parts.map(|parts| parts.2),
            other_cost: cost_parts.map(|parts| parts.3),
            api_equivalent_cost: r.get(12)?,
            confidence: r.get(13)?,
        })
    };
    let rows = if let Some(pid) = provider_filter {
        stmt.query_map(rusqlite::params![pid, limit as i64, offset as i64], map_row)
    } else {
        stmt.query_map(rusqlite::params![limit as i64, offset as i64], map_row)
    }.map_err(to_string)?;
    let sessions = rows.collect::<Result<Vec<_>, _>>().map_err(to_string)?;
    Ok((sessions, total_count))
}

fn sum_usage(providers: &[ProviderSummary]) -> UsageTotals {
    let mut totals = UsageTotals::default();
    for p in providers {
        totals.input_tokens += p.totals.input_tokens;
        totals.output_tokens += p.totals.output_tokens;
        totals.cached_input_tokens += p.totals.cached_input_tokens;
        totals.cache_write_tokens += p.totals.cache_write_tokens;
        totals.cache_read_tokens += p.totals.cache_read_tokens;
        totals.reasoning_tokens += p.totals.reasoning_tokens;
        totals.tool_tokens += p.totals.tool_tokens;
        totals.unknown_tokens += p.totals.unknown_tokens;
    }
    totals.with_total()
}

impl UsageTotals {
    fn with_total(mut self) -> Self {
        self.total_tokens = (self.input_tokens - self.cached_input_tokens).max(0)
            + self.output_tokens
            + self.cached_input_tokens
            + self.cache_write_tokens
            + self.cache_read_tokens
            + self.reasoning_tokens
            + self.tool_tokens
            + self.unknown_tokens;
        self
    }
}

fn int_field(value: &Value, names: &[&str]) -> i64 {
    for name in names {
        if let Some(number) = value.get(*name).and_then(|v| v.as_i64()) {
            return number;
        }
        if let Some(number) = value.get(*name).and_then(|v| v.as_u64()) {
            return number.min(i64::MAX as u64) as i64;
        }
    }
    0
}

fn nested_cache_creation_tokens(usage: &Value) -> i64 {
    let Some(cache_creation) = usage.get("cache_creation") else {
        return 0;
    };
    let split_total = int_field(cache_creation, &["ephemeral_5m_input_tokens"])
        .saturating_add(int_field(cache_creation, &["ephemeral_1h_input_tokens"]));
    if split_total > 0 {
        split_total
    } else {
        int_field(cache_creation, &["input_tokens", "total_tokens", "tokens"])
    }
}

fn nested_cache_write_1h_tokens(usage: &Value) -> i64 {
    usage
        .get("cache_creation")
        .map(|cache_creation| int_field(cache_creation, &["ephemeral_1h_input_tokens"]))
        .unwrap_or(0)
}

fn nested_cache_read_tokens(usage: &Value) -> i64 {
    usage
        .get("cache_read")
        .map(|cache_read| int_field(cache_read, &["input_tokens", "tokens", "total_tokens"]))
        .unwrap_or(0)
}

fn message_id_field(value: &Value) -> Option<String> {
    str_field(value, &["message_id", "messageId", "id"]).or_else(|| {
        value
            .get("message")
            .and_then(|message| str_field(message, &["message_id", "messageId", "id"]))
    })
}

fn str_field(value: &Value, names: &[&str]) -> Option<String> {
    for name in names {
        if let Some(text) = value.get(*name).and_then(|v| v.as_str()) {
            return Some(text.to_string());
        }
    }
    None
}

fn timestamp_field(value: &Value, names: &[&str]) -> Option<String> {
    for name in names {
        let Some(field) = value.get(*name) else {
            continue;
        };
        match field {
            Value::String(text) => {
                if let Some(timestamp) = parse_unix_timestamp(text.parse::<f64>().ok()) {
                    return Some(timestamp);
                }
                if !text.trim().is_empty() {
                    return Some(text.to_string());
                }
            }
            Value::Number(number) => {
                if let Some(timestamp) = parse_unix_timestamp(number.as_f64()) {
                    return Some(timestamp);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_unix_timestamp(value: Option<f64>) -> Option<String> {
    let mut seconds = value?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    if seconds > 1_000_000_000_000_000.0 {
        seconds /= 1_000_000.0;
    } else if seconds > 1_000_000_000_000.0 {
        seconds /= 1000.0;
    }

    let mut whole_seconds = seconds.floor() as i64;
    let mut nanos = (((seconds - whole_seconds as f64) * 1_000_000.0).round() as u32) * 1000;
    if nanos >= 1_000_000_000 {
        whole_seconds += 1;
        nanos = 0;
    }

    Utc.timestamp_opt(whole_seconds, nanos)
        .single()
        .map(|timestamp| timestamp.to_rfc3339())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stats_cache_json_is_not_a_candidate_file() {
        assert!(!is_candidate_file(Path::new(
            "/Users/petar/.claude/stats-cache.json"
        )));
        assert!(is_candidate_file(Path::new(
            "/Users/petar/.claude/projects/foo/bar.jsonl"
        )));
    }

    fn claude_usage_line(request_id: &str) -> String {
        json!({
            "type": "assistant",
            "timestamp": "2026-09-22T08:00:00Z",
            "sessionId": "session-1",
            "requestId": request_id,
            "message": {
                "id": format!("message-{request_id}"),
                "model": "claude-opus-5",
                "usage": {"input_tokens": 10, "output_tokens": 20}
            }
        })
        .to_string()
    }

    fn scan_test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        seed_defaults(&conn).unwrap();
        conn
    }

    #[test]
    fn claude_legacy_event_lookup_uses_request_index() {
        let conn = scan_test_conn();
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {CLAUDE_LEGACY_EVENT_SQL}"))
            .unwrap()
            .query_map(params!["anthropic", "req-1"], |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|d| d.contains("idx_usage_events_provider_request")),
            "{plan:?}"
        );
    }

    #[test]
    fn missing_models_excludes_priced_and_aliased_models() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        for (model, aliases) in [("priced", "[]"), ("canonical", r#"["Aliased"]"#)] {
            conn.execute(
                "INSERT INTO pricing_catalogs (id, provider_id, model, aliases_json, catalog_version, effective_from, created_at, updated_at)
                 VALUES (?1, 'p', ?1, ?2, 'v', 'now', 'now', 'now')",
                params![model, aliases],
            )
            .unwrap();
        }
        for (i, model) in ["priced", "aliased", "unpriced", "unpriced", "Unpriced"].iter().enumerate() {
            conn.execute(
                "INSERT INTO usage_events (id, provider_id, source_id, parser_id, parser_version, timestamp, model,
                   pricing_match_confidence, source_file_path, source_file_modified_at, source_hash, raw_record_hash,
                   confidence, created_at, updated_at)
                 VALUES (?1, 'p', 's', 'x', '1', 'now', ?2, 'none', 'f', 'now', 'h', 'h', 'high', 'now', 'now')",
                params![i.to_string(), model],
            )
            .unwrap();
        }
        assert_eq!(
            query_missing_models(&conn).unwrap(),
            vec![
                json!({"provider_id": "p", "model": "unpriced", "event_count": 2}),
                json!({"provider_id": "p", "model": "Unpriced", "event_count": 1}),
            ]
        );
    }

    #[test]
    fn newest_call_per_provider_reports_latest_timestamp() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        assert_eq!(newest_call_per_provider(&conn).unwrap(), json!({}));
        for (id, provider, ts) in [
            ("a1", "anthropic", "2026-10-29T06:23:22.716Z"),
            ("a2", "anthropic", "2026-10-28T09:00:00.000Z"),
            ("o1", "openai", "2026-10-14T06:43:08.347Z"),
        ] {
            conn.execute(
                "INSERT INTO usage_events (id, provider_id, source_id, parser_id, parser_version, timestamp, model,
                   pricing_match_confidence, source_file_path, source_file_modified_at, source_hash, raw_record_hash,
                   confidence, created_at, updated_at)
                 VALUES (?1, ?2, 's', 'p', '1', ?3, 'm', 'exact', 'f', 'now', ?1, ?1, 'high', 'now', 'now')",
                params![id, provider, ts],
            )
            .unwrap();
        }
        assert_eq!(
            newest_call_per_provider(&conn).unwrap(),
            json!({ "anthropic": "2026-10-29T06:23:22.716Z", "openai": "2026-10-14T06:43:08.347Z" })
        );
    }

    #[test]
    fn one_hour_split_rows_are_resent_once() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        for (id, provider, h1) in [("a1", "anthropic", 900), ("a2", "anthropic", 0), ("o1", "openai", 0)] {
            conn.execute(
                "INSERT INTO usage_events (id, provider_id, source_id, parser_id, parser_version, timestamp, model,
                   pricing_match_confidence, source_file_path, source_file_modified_at, source_hash, raw_record_hash,
                   confidence, created_at, updated_at, cache_write_tokens, cache_write_1h_tokens, synced_at)
                 VALUES (?1, ?2, 's', 'p', '1', '2026-10-01T00:00:00Z', 'm', 'exact', 'f', 'now', ?1, ?1, 'high', 'now', 'now', 1000, ?3, 'synced')",
                params![id, provider, h1],
            )
            .unwrap();
        }
        let unsynced = |conn: &Connection| -> Vec<String> {
            conn.prepare("SELECT id FROM usage_events WHERE synced_at IS NULL ORDER BY id")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        resend_one_hour_cache_split_once(&conn).unwrap();
        assert_eq!(unsynced(&conn), vec!["a1".to_string()]);
        conn.execute("UPDATE usage_events SET synced_at = 'again'", []).unwrap();
        resend_one_hour_cache_split_once(&conn).unwrap();
        assert!(unsynced(&conn).is_empty());
    }

    #[test]
    fn server_pull_fills_missing_prices_on_user_override() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.execute(
            "INSERT INTO pricing_catalogs (id, provider_id, model, catalog_version, effective_from,
               input_per_1m, output_per_1m, user_override, created_at, updated_at)
             VALUES ('anthropic:claude-opus-5-5', 'anthropic', 'claude-opus-5-5', 'user', 'now', 4, 20, 1, 'now', 'now')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events (id, provider_id, source_id, parser_id, parser_version, timestamp, model,
               input_tokens, output_tokens, cache_write_tokens, cache_read_tokens,
               pricing_match_confidence, source_file_path, source_file_modified_at, source_hash, raw_record_hash,
               confidence, created_at, updated_at)
             VALUES ('e1', 'anthropic', 's', 'claude', '1', 'now', 'claude-opus-5-5', 2, 450, 1346, 292859,
               'exact', 'f', 'now', 'h', 'h', 'high', 'now', 'now')",
            [],
        )
        .unwrap();
        // The user's input/output prices win; the server only fills what the user left empty.
        let server_row = json!({
            "provider_id": "anthropic", "model": "claude-opus-5-5",
            "input_per_1m": 99, "output_per_1m": 99,
            "cache_write_per_1m": 5, "cache_read_per_1m": 0.2
        });

        assert!(upsert_server_price(&conn, &server_row, "now").unwrap());
        recalculate_event_costs(&conn).unwrap();

        let prices: (f64, f64, f64, f64, i64) = conn
            .query_row(
                "SELECT input_per_1m, output_per_1m, cache_write_per_1m, cache_read_per_1m, user_override
                 FROM pricing_catalogs WHERE id = 'anthropic:claude-opus-5-5'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(prices, (4.0, 20.0, 5.0, 0.2, 1));
        let cost: f64 = conn
            .query_row("SELECT official_api_cost_usd FROM usage_events WHERE id = 'e1'", [], |r| r.get(0))
            .unwrap();
        assert!((cost - 0.0743098).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn claude_usage_splits_one_hour_cache_writes() {
        let source = claude_test_source();
        let value = json!({
            "type": "assistant",
            "requestId": "request-1",
            "message": {
                "id": "message-1",
                "model": "claude-opus-5-5",
                "usage": {
                    "input_tokens": 2,
                    "output_tokens": 1346,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 100,
                        "ephemeral_1h_input_tokens": 448
                    }
                }
            }
        });
        let event = parse_value(
            &source,
            Path::new("/Users/petar/.claude/projects/metr/session.jsonl"),
            &value,
            Some(0),
            &value.to_string(),
            None,
        )
        .unwrap();
        assert_eq!(event.cache_write_tokens, 548);
        assert_eq!(event.cache_write_1h_tokens, 448);
    }

    #[test]
    fn one_hour_cache_writes_are_priced_at_twice_input() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.execute(
            "INSERT INTO pricing_catalogs (id, provider_id, model, catalog_version, effective_from,
               input_per_1m, output_per_1m, cache_write_per_1m, cache_read_per_1m, created_at, updated_at)
             VALUES ('anthropic:claude-opus-5-5', 'anthropic', 'claude-opus-5-5', 'v', 'now', 4, 20, 5, 0.2, 'now', 'now')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events (id, provider_id, source_id, parser_id, parser_version, timestamp, model,
               input_tokens, output_tokens, cache_write_tokens, cache_write_1h_tokens, cache_read_tokens,
               pricing_match_confidence, source_file_path, source_file_modified_at, source_hash, raw_record_hash,
               confidence, created_at, updated_at)
             VALUES ('e1', 'anthropic', 's', 'claude', '1', 'now', 'claude-opus-5-5', 2, 1346, 448, 448, 275260,
               'exact', 'f', 'now', 'h', 'h', 'high', 'now', 'now')",
            [],
        )
        .unwrap();

        recalculate_event_costs(&conn).unwrap();

        let cost: f64 = conn
            .query_row("SELECT official_api_cost_usd FROM usage_events WHERE id = 'e1'", [], |r| r.get(0))
            .unwrap();
        assert!((cost - 0.085564).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn reparse_fills_one_hour_cache_writes_on_existing_rows() {
        let conn = scan_test_conn();
        let root = scan_test_root("claude-1h");
        let file = root.join("projects").join("-Users-petar-Developer-App").join("session.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let line = |request_id: Option<&str>, message_id: &str| {
            let mut v = json!({
                "type": "assistant",
                "timestamp": "2026-09-22T08:00:00Z",
                "message": {
                    "id": message_id,
                    "model": "claude-opus-5-5",
                    "usage": {
                        "input_tokens": 2,
                        "output_tokens": 10,
                        "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 448}
                    }
                }
            });
            if let Some(id) = request_id {
                v["requestId"] = json!(id);
            }
            v.to_string()
        };
        // One event takes the request_id UPDATE path, the other the INSERT OR IGNORE path.
        std::fs::write(&file, format!("{}\n{}\n", line(Some("req-1"), "msg-1"), line(None, "msg-2"))).unwrap();
        let mut source = claude_test_source();
        source.path = root.to_string_lossy().to_string();
        scan_source(&conn, &source, false).unwrap();
        // Simulate rows and an index written by the previous parser version.
        conn.execute_batch(
            "UPDATE usage_events SET cache_write_1h_tokens = 0, synced_at = 'uploaded';
             UPDATE indexed_files SET parser_version = '0.1.10';",
        )
        .unwrap();

        scan_source(&conn, &source, false).unwrap();
        // Both rows go to the server again with their new split.
        let unsynced: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_events WHERE synced_at IS NULL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(unsynced, 2);
        // A further scan with the same values does not re-mark them.
        conn.execute("UPDATE usage_events SET synced_at = 'uploaded'", []).unwrap();
        conn.execute("UPDATE indexed_files SET parser_version = '0.1.10'", []).unwrap();
        scan_source(&conn, &source, false).unwrap();
        let unsynced: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_events WHERE synced_at IS NULL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(unsynced, 0);

        let rows: Vec<i64> = conn
            .prepare("SELECT cache_write_1h_tokens FROM usage_events ORDER BY message_id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, [448, 448]);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn scan_test_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("metr-{name}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_jsonl(path: &Path, request_ids: &[&str]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lines: Vec<String> = request_ids.iter().map(|id| claude_usage_line(id)).collect();
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    fn event_paths(conn: &Connection) -> Vec<(String, String)> {
        let mut stmt = conn
            .prepare("SELECT request_id, source_file_path FROM usage_events ORDER BY request_id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    #[test]
    fn claude_worktree_sessions_are_scanned_without_duplicating_request_ids() {
        let conn = scan_test_conn();
        let root = scan_test_root("claude-worktree");
        let projects = root.join("projects");
        let main_dir = projects.join("-Users-petar-Developer-App");
        let worktree_dir = projects.join("-Users-petar-Developer-App--claude-worktrees-audit");
        write_jsonl(&worktree_dir.join("session.jsonl"), &["req-shared", "req-worktree"]);
        write_jsonl(&main_dir.join("session.jsonl"), &["req-shared"]);
        write_jsonl(
            &worktree_dir.join("session").join("subagents").join("agent-a1.jsonl"),
            &["req-shared", "req-agent"],
        );
        let mut source = claude_test_source();
        source.path = root.to_string_lossy().to_string();

        scan_source(&conn, &source, true).unwrap();

        let events = event_paths(&conn);
        let ids: Vec<&str> = events.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["req-agent", "req-shared", "req-worktree"]);
        assert_eq!(
            PathBuf::from(&events[1].1),
            main_dir.join("session.jsonl"),
            "shared request should keep the non-worktree copy"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn claude_windows_worktree_copy_defers_to_main_project_file() {
        let conn = scan_test_conn();
        let source = claude_test_source();
        let worktree_file = Path::new(
            r"C:\Users\Petar\.claude\projects\C--Users-Petar-Developer-MEtR--claude-worktrees-audit\session.jsonl",
        );
        let main_file =
            Path::new(r"C:\Users\Petar\.claude\projects\C--Users-Petar-Developer-MEtR\session.jsonl");
        let value: Value = serde_json::from_str(&claude_usage_line("req-win")).unwrap();
        for file in [worktree_file, main_file, worktree_file] {
            let event = parse_value(&source, file, &value, Some(0), &value.to_string(), None).unwrap();
            insert_event(&conn, &source, file, "2026-09-22T08:00:00Z", "hash", event, None).unwrap();
        }

        let events = event_paths(&conn);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].1, main_file.to_string_lossy());
    }

    #[cfg(unix)]
    #[test]
    fn claude_projects_symlink_is_followed_only_inside_source_root() {
        let conn = scan_test_conn();
        let root = scan_test_root("claude-link");
        let outside = scan_test_root("claude-link-outside");
        let store = root.join("store");
        write_jsonl(&store.join("-Users-petar-App").join("session.jsonl"), &["req-inside"]);
        write_jsonl(&outside.join("-Users-petar-App").join("session.jsonl"), &["req-outside"]);
        std::os::unix::fs::symlink(&store, root.join("projects")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("elsewhere")).unwrap();
        let mut source = claude_test_source();
        source.path = root.to_string_lossy().to_string();

        scan_source(&conn, &source, true).unwrap();

        let linked_file = root
            .join("projects")
            .join("-Users-petar-App")
            .join("session.jsonl")
            .to_string_lossy()
            .to_string();
        let linked_indexed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM indexed_files WHERE path = ?1",
                params![linked_file],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(linked_indexed, 1);
        let ids: Vec<String> = event_paths(&conn).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, ["req-inside"]);

        std::fs::remove_file(root.join("projects")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("projects")).unwrap();
        scan_source(&conn, &source, true).unwrap();
        let ids: Vec<String> = event_paths(&conn).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, ["req-inside"], "projects link outside the root must not be followed");

        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    /// Mac account switcher: `~/.claude-accounts/account-N/projects` are
    /// symlinks to `~/.claude/projects`. Scanning the account dirs (as
    /// CLAUDE_CONFIG_DIR sources or one parent source) must not double count.
    #[cfg(unix)]
    #[test]
    fn claude_account_symlinks_are_not_double_counted() {
        let conn = scan_test_conn();
        let home = scan_test_root("claude-accounts");
        let main = home.join(".claude");
        write_jsonl(&main.join("projects/-Users-petar-Developer-App/session.jsonl"), &["req-1", "req-2"]);
        let accounts = home.join(".claude-accounts");
        for n in 1..=3 {
            let account = accounts.join(format!("account-{n}"));
            std::fs::create_dir_all(&account).unwrap();
            std::os::unix::fs::symlink(main.join("projects"), account.join("projects")).unwrap();
        }
        // Account 2 also keeps one transcript of its own.
        write_jsonl(&accounts.join("account-2/transcripts/own.jsonl"), &["req-3", "req-1"]);

        let mut roots = vec![main.clone(), accounts.clone()];
        roots.extend((1..=3).map(|n| accounts.join(format!("account-{n}"))));
        for (i, root) in roots.iter().enumerate() {
            let mut source = claude_test_source();
            source.id = format!("claude-{i}");
            source.path = root.to_string_lossy().to_string();
            scan_source(&conn, &source, true).unwrap();
        }

        let ids: Vec<String> = event_paths(&conn).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, ["req-1", "req-2", "req-3"]);
        std::fs::remove_dir_all(home).unwrap();
    }

    fn claude_test_source() -> Source {
        Source {
            id: "claude-test".to_string(),
            provider_id: "anthropic".to_string(),
            parser_id: "claude".to_string(),
            display_name: "Claude Code".to_string(),
            path: "/Users/petar/.claude".to_string(),
            enabled: true,
            detection_confidence: "high".to_string(),
            last_scan_status: None,
            last_scan_message: None,
        }
    }

    #[test]
    fn claude_message_usage_supports_nested_ids_and_cache_fields() {
        let source = claude_test_source();
        let value = json!({
            "type": "assistant",
            "timestamp": "2026-09-18T08:00:00Z",
            "cwd": r"C:\Users\Petar\Developer\MEtR",
            "sessionId": "session-1",
            "requestId": "request-1",
            "message": {
                "id": "message-1",
                "model": "claude-opus-5",
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 20,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 3,
                        "ephemeral_1h_input_tokens": 4
                    },
                    "cache_read": {"input_tokens": 5}
                }
            }
        });

        let event = parse_value(
            &source,
            Path::new(r"C:\Users\Petar\.claude\projects\metr\session.jsonl"),
            &value,
            Some(0),
            &value.to_string(),
            None,
        )
        .expect("Claude usage record should parse");

        assert_eq!(event.message_id.as_deref(), Some("message-1"));
        assert_eq!(event.request_id.as_deref(), Some("request-1"));
        assert_eq!(event.model.as_deref(), Some("claude-opus-5"));
        assert_eq!(event.project_path.as_deref(), Some(r"C:\Users\Petar\Developer\MEtR"));
        assert_eq!(event.cache_write_tokens, 7);
        assert_eq!(event.cache_read_tokens, 5);
    }

    #[test]
    fn claude_jsonl_accepts_bom_and_crlf() {
        let source = claude_test_source();
        let value = json!({
            "type": "assistant",
            "message": {
                "id": "message-1",
                "usage": {"input_tokens": 1, "output_tokens": 2}
            }
        });
        let content = format!("\u{feff}\r\n{}\r\n", value);

        let events = parse_content(
            &source,
            Path::new(r"C:\Users\Petar\.claude\projects\metr\session.jsonl"),
            &content,
        );

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].message_id.as_deref(), Some("message-1"));
    }

    #[test]
    fn windows_shared_conversations_register_and_scan() {
        let conn = scan_test_conn();
        let root = scan_test_root("claude-shared");
        let shared = root.join("ClaudeCode").join("SharedConversations");
        let session = shared
            .join("projects")
            .join("D--Work--worktrees-opus")
            .join("5c1937d5-4ff6-4fa3-ab59-8d3fc0953043.jsonl");
        write_jsonl(&session, &["req-shared-opus"]);

        assert!(ensure_claude_source_at(&conn, &shared).unwrap());
        assert!(!ensure_claude_source_at(&conn, &shared).unwrap());

        let source = query_sources(&conn)
            .unwrap()
            .into_iter()
            .find(|source| source.path == shared.to_string_lossy())
            .expect("shared conversations source");
        assert_eq!(source.parser_id, "claude");
        assert!(source.enabled);
        scan_source(&conn, &source, true).unwrap();

        let ids: Vec<String> = event_paths(&conn).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, ["req-shared-opus"]);
        assert!(is_claude_shared_conversations(Path::new(
            r"C:\Users\ppetkov\AppData\Local\ClaudeCode\SharedConversations"
        )));
        assert!(!is_claude_shared_conversations(Path::new(
            r"C:\Users\ppetkov\AppData\Local\ClaudeCode\ConversationBackups"
        )));
        let (provider, parser, _) = infer_source(Path::new(
            r"C:\Users\ppetkov\AppData\Local\ClaudeCode\SharedConversations",
        ));
        assert_eq!(provider, "anthropic");
        assert_eq!(parser, "claude");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn claude_config_dir_is_added_without_replacing_standard_path() {
        let home = Path::new("/Users/petar");
        let paths = claude_source_paths(home, Some("custom-claude"));

        assert_eq!(
            paths,
            vec![home.join(".claude"), home.join("custom-claude")]
        );
    }

    #[test]
    fn classify_rejection_finds_bad_events_or_splits() {
        let body = r#"{"message":"bad","errors":{"events.3.timestamp":["The events.3.timestamp field must be a valid date."],"events.3.model":["x"],"events.7.tokens.input":["min"],"events.900.x":["out of range"],"device_uuid":["?"]}}"#;
        assert_eq!(
            classify_rejection(422, body, 10),
            Rejection::Events(vec![
                (3, "x; The events.3.timestamp field must be a valid date.".into()),
                (7, "min".into()),
            ])
        );
        // Validation failed on the request, not an event: stop.
        assert_eq!(classify_rejection(422, r#"{"errors":{"device_uuid":["?"]}}"#, 10), Rejection::Stop);
        // Refused without a reason per event: split; a single one is "unnamed".
        assert_eq!(classify_rejection(413, "too large", 250), Rejection::Split);
        assert_eq!(classify_rejection(422, "not json", 250), Rejection::Split);
        assert_eq!(classify_rejection(400, "nope", 1), Rejection::Unnamed("nope".into()));
        // Not the events' fault: stop.
        for status in [401, 403, 404, 419, 429, 500, 503] {
            assert_eq!(classify_rejection(status, body, 10), Rejection::Stop, "{status}");
        }
    }

    /// Fake sync server: register/subscriptions OK; event batches containing
    /// `poison` are refused (422 naming the index, or 400 for the whole batch).
    fn fake_sync_server(whole_batch_400: bool) -> (String, std::sync::Arc<std::sync::Mutex<Vec<usize>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let batches = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = batches.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0u8; length];
                reader.read_exact(&mut body).unwrap();
                let (status, reply) = if request_line.contains("/sync/events") {
                    let payload: Value = serde_json::from_slice(&body).unwrap();
                    let events = payload["events"].as_array().unwrap();
                    seen.lock().unwrap().push(events.len());
                    match events.iter().position(|e| e["source_event_id"].as_str().unwrap().contains("poison")) {
                        Some(_) if whole_batch_400 => ("400 Bad Request", r#"{"message":"bad batch"}"#.to_string()),
                        Some(i) => (
                            "422 Unprocessable Content",
                            format!(r#"{{"message":"invalid","errors":{{"events.{i}.timestamp":["must be a valid date"]}}}}"#),
                        ),
                        None => ("200 OK", format!(r#"{{"inserted":{}}}"#, events.len())),
                    }
                } else if request_line.contains("/sync/subscriptions") {
                    ("200 OK", r#"{"synced":0}"#.to_string())
                } else {
                    ("200 OK", "{}".to_string())
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (address, batches)
    }

    fn sync_test_conn(server: &str, ids: &[&str]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        ensure_sync_config(&conn).unwrap();
        conn.execute("UPDATE sync_config SET server_url = ?1", params![server]).unwrap();
        for (n, id) in ids.iter().enumerate() {
            conn.execute(
                "INSERT INTO usage_events (id, provider_id, source_id, parser_id, parser_version, timestamp, model,
                   pricing_match_confidence, source_file_path, source_file_modified_at, source_hash, raw_record_hash,
                   confidence, created_at, updated_at)
                 VALUES (?1, 'anthropic', 's', 'p', '1', ?2, 'm', 'exact', 'f', 'now', ?1, ?1, 'high', 'now', 'now')",
                params![id, format!("2026-11-05T00:{:02}:{:02}Z", n / 60, n % 60)],
            )
            .unwrap();
        }
        conn
    }

    fn unsynced(conn: &Connection) -> Vec<(String, bool)> {
        let mut stmt = conn
            .prepare("SELECT id, sync_quarantined_at IS NOT NULL FROM usage_events WHERE synced_at IS NULL ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn rejected_event_is_set_aside_and_the_rest_uploads() {
        let (server, batches) = fake_sync_server(false);
        let mut ids: Vec<String> = (0..300).map(|n| format!("e{n:03}")).collect();
        ids[10] = "e010-poison".into();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let conn = sync_test_conn(&server, &refs);

        let result = perform_sync_with_token(&conn, "test-token", false, SyncPatience::ReturnQuickly, |_, _| {}).unwrap();
        assert_eq!(result.uploaded, 299);
        assert_eq!(unsynced(&conn), vec![("e010-poison".to_string(), true)]);
        assert_eq!(result.set_aside, 1);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        // 250 refused (one bad event set aside), then 250 + 49 uploaded.
        assert_eq!(*batches.lock().unwrap(), vec![250, 250, 49]);
        let status = get_sync_config(&conn).unwrap();
        assert_eq!(status.quarantined_count, 1);

        // The next sync does not resend it (until a day has passed).
        let again = perform_sync_with_token(&conn, "test-token", false, SyncPatience::ReturnQuickly, |_, _| {}).unwrap();
        assert_eq!(again.uploaded, 0);
        assert_eq!(batches.lock().unwrap().len(), 3);

        // Full resync clears the set-aside mark and tries it again.
        perform_sync_with_token(&conn, "test-token", true, SyncPatience::ReturnQuickly, |_, _| {}).unwrap();
        assert_eq!(unsynced(&conn), vec![("e010-poison".to_string(), true)]);
    }

    #[test]
    fn whole_batch_refusal_splits_down_to_the_bad_event() {
        let (server, batches) = fake_sync_server(true);
        let mut ids: Vec<String> = (0..20).map(|n| format!("e{n:03}")).collect();
        ids[13] = "e013-poison".into();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let conn = sync_test_conn(&server, &refs);

        let result = perform_sync_with_token(&conn, "test-token", false, SyncPatience::ReturnQuickly, |_, _| {}).unwrap();
        assert_eq!(result.uploaded, 19);
        assert_eq!(unsynced(&conn), vec![("e013-poison".to_string(), true)]);
        // 20 refused → 10 ok → 10 refused → 5 refused → 2 ok → 3 refused → 1 ok → 2 refused → 1 bad → rest.
        let sent = batches.lock().unwrap().clone();
        assert!(sent.len() < 15, "{sent:?}");
    }

    #[test]
    fn oldest_bad_event_unnamed_is_set_aside_once_others_upload() {
        let (server, _) = fake_sync_server(true);
        let mut ids: Vec<String> = (0..20).map(|n| format!("e{n:03}")).collect();
        ids[0] = "e000-poison".into();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let conn = sync_test_conn(&server, &refs);

        let result = perform_sync_with_token(&conn, "test-token", false, SyncPatience::ReturnQuickly, |_, _| {}).unwrap();
        assert_eq!(result.uploaded, 19);
        assert_eq!(result.set_aside, 1);
        assert_eq!(unsynced(&conn), vec![("e000-poison".to_string(), true)]);
    }

    #[test]
    fn refusal_unrelated_to_events_sets_nothing_aside() {
        // Every batch refused without naming events, and no smaller batch ever
        // succeeds: a proxy/server problem, not bad events. Stop, keep all pending.
        let (server, _) = fake_sync_server(true);
        let ids: Vec<String> = (0..80).map(|n| format!("e{n:03}-poison")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let conn = sync_test_conn(&server, &refs);

        let result = perform_sync_with_token(&conn, "test-token", false, SyncPatience::ReturnQuickly, |_, _| {}).unwrap();
        assert_eq!(result.uploaded, 0);
        assert_eq!(result.set_aside, 0);
        assert_eq!(unsynced(&conn).iter().filter(|(_, q)| *q).count(), 0);
        assert!(result.errors.iter().any(|e| e.contains("HTTP 400")), "{:?}", result.errors);
    }

    #[test]
    fn events_named_by_the_server_are_all_set_aside() {
        // More than the cap, but each named by the server: all set aside, the rest uploads.
        let (server, _) = fake_sync_server(false);
        let ids: Vec<String> = (0..120).map(|n| if n < 80 { format!("e{n:03}-poison") } else { format!("e{n:03}") }).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let conn = sync_test_conn(&server, &refs);

        let result = perform_sync_with_token(&conn, "test-token", false, SyncPatience::ReturnQuickly, |_, _| {}).unwrap();
        assert_eq!(result.uploaded, 40);
        assert_eq!(result.set_aside, 80);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    }

    #[test]
    fn sync_post_retries_rate_limits_and_server_errors() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let replies = [
                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\n\r\n",
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            ];
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 65536];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        let client = reqwest::blocking::Client::new();
        let started = std::time::Instant::now();
        let resp = post_with_retry(
            &client,
            &format!("http://{address}"),
            "Bearer test",
            &json!({"events": []}),
            0,
            0,
            SyncPatience::WaitForServer,
        )
        .unwrap();
        assert!(resp.status().is_success());
        // 1 s Retry-After + 4 s backoff after the 503 (attempt 2).
        assert!(started.elapsed() >= std::time::Duration::from_secs(5));
        server.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn claude_config_dir_alias_of_dot_claude_is_dropped() {
        let home = scan_test_root("claude-alias");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::os::unix::fs::symlink(home.join(".claude"), home.join("claude-link")).unwrap();
        assert_eq!(claude_source_paths(&home, Some("claude-link")), vec![home.join(".claude")]);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn timestamp_field_accepts_unix_seconds_with_fraction() {
        let value = json!({"timestamp": 1777317104.005388});

        let timestamp = timestamp_field(&value, &["timestamp"]).unwrap();

        assert!(timestamp.starts_with("2026-04-27T19:11:44.005388"));
    }

    #[test]
    fn timestamp_field_accepts_unix_milliseconds() {
        let value = json!({"timestamp": 1777317104005.0});

        assert_eq!(
            timestamp_field(&value, &["timestamp"]),
            Some("2026-04-27T19:11:44.005+00:00".to_string())
        );
    }

    #[test]
    fn billing_cycle_end_for_anchor_first_day() {
        let start = NaiveDate::from_ymd_opt(2026, 5, 1).unwrap();
        let end = billing_cycle_end(start, 1);
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 5, 31).unwrap());
    }

    #[test]
    fn billing_cycle_end_for_anchor_fifteenth() {
        let start = NaiveDate::from_ymd_opt(2026, 5, 15).unwrap();
        let end = billing_cycle_end(start, 15);
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 6, 14).unwrap());
    }

    #[test]
    fn billing_cycle_end_for_anchor_thirty_first() {
        let start = NaiveDate::from_ymd_opt(2026, 3, 31).unwrap();
        let end = billing_cycle_end(start, 31);
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 4, 29).unwrap());
    }

    #[test]
    fn subscription_renewal_creates_next_instance() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        seed_defaults(&conn).unwrap();

        let id = Uuid::new_v4().to_string();
        let now = "2026-01-01T00:00:00+00:00";
        conn.execute(
            "INSERT INTO subscriptions
             (id, provider_id, product_name, monthly_amount, currency, billing_anchor_day,
              start_date, end_date, autorenew, enabled, created_at, updated_at)
             VALUES (?1, 'openai', 'Plus', 20.0, 'USD', 1, '2026-01-01', '2026-01-31', 1, 1, ?2, ?2)",
            params![id, now],
        )
        .unwrap();

        ensure_subscription_renewals(&conn).unwrap();

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM subscriptions WHERE provider_id = 'openai' AND product_name = 'Plus'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(count >= 2, "expected at least original + renewed instance, got {}", count);
    }

    #[test]
    fn subscription_cost_prorates_partial_cycle() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        seed_defaults(&conn).unwrap();

        let id = Uuid::new_v4().to_string();
        let now = "2026-02-01T00:00:00+00:00";
        conn.execute(
            "INSERT INTO subscriptions
             (id, provider_id, product_name, monthly_amount, currency, billing_anchor_day,
              start_date, end_date, autorenew, enabled, created_at, updated_at)
             VALUES (?1, 'anthropic', 'Pro', 28.0, 'USD', 1, '2026-02-01', '2026-02-28', 0, 1, ?2, ?2)",
            params![id, now],
        )
        .unwrap();

        let from = NaiveDate::from_ymd_opt(2026, 2, 10).unwrap();
        let to = NaiveDate::from_ymd_opt(2026, 2, 14).unwrap();
        let result = subscription_cost_for_period(&conn, from, to, None).unwrap();

        assert!((result.total - 5.0).abs() < 0.001, "expected 5.0, got {}", result.total);
    }
}

fn infer_project_from_path(path: &Path) -> Option<String> {
    // For Kimi: session folder name is MD5 of working directory
    if let Some(project) = kimi_project_from_path(path) {
        return Some(project);
    }
    if let Some(project) = project_root_from_path(path) {
        return Some(project);
    }
    let parts: Vec<_> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    for marker in ["projects", "project", "workspaces", "workspace"] {
        if let Some(index) = parts.iter().position(|p| p.eq_ignore_ascii_case(marker)) {
            if let Some(name) = parts.get(index + 1) {
                return Some(name.clone());
            }
        }
    }
    // Don't return raw parent paths for dot-tool dirs — they produce UUIDs or junk names
    let path_str = path.to_string_lossy();
    if path_str.contains("/.kimi/") || path_str.contains("/.codex/") || path_str.contains("/.claude/") {
        return None;
    }
    path.parent()
        .and_then(|p| p.to_str())
        .map(|s| s.to_string())
}

/// Kimi stores sessions at ~/.kimi/sessions/<md5(workdir)>/<conv>/wire.jsonl
/// Read ~/.kimi/kimi.json work_dirs and map session hash -> project name.
fn kimi_project_from_path(path: &Path) -> Option<String> {
    let path_str = path.to_string_lossy();
    if !path_str.contains("/.kimi/sessions/") {
        return None;
    }
    // Extract session hash from path: .../.kimi/sessions/<hash>/...
    let parts: Vec<&str> = path_str.split('/').collect();
    let session_idx = parts.iter().position(|p| *p == ".kimi")?;
    let sessions_idx = parts.get(session_idx + 1)?;
    if *sessions_idx != "sessions" {
        return None;
    }
    let session_hash = parts.get(session_idx + 2)?;
    let work_dirs = kimi_work_dirs()?;
    for work_dir in work_dirs {
        let hash = format!("{:x}", md5::compute(&work_dir));
        if hash == *session_hash {
            return project_root_from_path(Path::new(&work_dir));
        }
    }
    None
}

fn kimi_work_dirs() -> Option<Vec<String>> {
    let home = dirs::home_dir()?;
    let config_path = home.join(".kimi").join("kimi.json");
    let content = std::fs::read_to_string(config_path).ok()?;
    let value: Value = serde_json::from_str(&content).ok()?;
    let mut dirs = Vec::new();
    if let Some(work_dirs) = value.get("work_dirs").and_then(|v| v.as_array()) {
        for entry in work_dirs {
            if let Some(path) = entry.get("path").and_then(|v| v.as_str()) {
                dirs.push(path.to_string());
            }
        }
    }
    if dirs.is_empty() {
        None
    } else {
        Some(dirs)
    }
}

fn find_project_root_by_markers(start_path: &Path) -> Option<String> {
    const MARKERS: &[&str] = &[
        ".git",
        "package.json",
        "Cargo.toml",
        "pyproject.toml",
        "composer.json",
        "go.mod",
        "pom.xml",
        "build.gradle",
        "tsconfig.json",
    ];
    let mut current = Some(start_path);
    while let Some(dir) = current {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        if let Some(name) = entry.file_name().to_str() {
                            if MARKERS.contains(&name) {
                                return dir.to_str().map(|s| s.to_string());
                            }
                        }
                    }
                }
            }
        }
        current = dir.parent();
    }
    None
}

fn is_dot_tool_dir(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        ".nvm" | ".cargo" | ".rustup" | ".npm" | ".yarn" | ".pnpm" | ".composer" | ".gem" | ".rbenv" | ".pyenv" | ".venv" | ".virtualenvs" | ".local" | ".config" | ".cache" | ".docker" | ".kube" | ".aws" | ".ssh" | ".gnupg" | ".m2" | ".gradle" | ".android" | ".cocoapods" | ".fastlane" | ".homebrew" | ".oh-my-zsh" | ".tldr" | ".tmux" | ".vim" | ".nvim" | ".emacs.d" | ".vscode" | ".cursor"
    )
}

fn project_root_from_path(path: &Path) -> Option<String> {
    // Reject paths that contain spaces (usually shell command fragments)
    if path.to_string_lossy().contains(' ') {
        return None;
    }

    // First: try marker-based detection for true project root
    if let Some(root) = find_project_root_by_markers(path) {
        let root_path = Path::new(&root);
        // Reject dot-tool directories like ~/.nvm
        if let Some(file_name) = root_path.file_name().and_then(|s| s.to_str()) {
            if is_dot_tool_dir(file_name) {
                return None;
            }
        }
        return Some(root);
    }
    // Fallback to heuristic path component analysis
    let parts: Vec<_> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    if parts.iter().any(|p| {
        p.eq_ignore_ascii_case(".kimi")
            || p.eq_ignore_ascii_case(".codex")
            || p.eq_ignore_ascii_case(".claude")
    }) {
        return None;
    }
    for marker in [
        "Developer",
        "iDeveloper",
        "projects",
        "project",
        "workspaces",
        "workspace",
    ] {
        if let Some(index) = parts.iter().position(|p| p.eq_ignore_ascii_case(marker)) {
            if parts.get(index + 1).is_some() {
                return Some(join_path_parts(&parts[..=index + 1]));
            }
        }
    }
    if parts.len() >= 4 && parts[1] == "Users" {
        let first = &parts[3];
        if !first.starts_with('.') && first != "Library" && first != "Downloads" && !is_dot_tool_dir(first) {
            return Some(join_path_parts(&parts[..=3]));
        }
    }
    None
}

fn expand_tilde(path: &str) -> PathBuf {
    if path.starts_with("~/") || path.starts_with("~\\") || path == "~" {
        dirs::home_dir()
            .map(|h| if path == "~" { h } else { h.join(&path[2..]) })
            .unwrap_or_else(|| PathBuf::from(path))
    } else {
        PathBuf::from(path)
    }
}

fn project_root_from_conn(conn: &Connection) -> Option<PathBuf> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT project_root FROM sync_config WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .ok()?;
    let stored = stored?;
    if stored.trim().is_empty() {
        return None;
    }
    Some(expand_tilde(&stored))
}

fn project_under_root(path: &Path, root: &Path) -> Option<String> {
    let stripped = path.strip_prefix(root).ok()?;
    let first = stripped.components().next()?;
    let name = first.as_os_str().to_string_lossy().to_string();
    if name.is_empty() || name.starts_with('.') {
        return None;
    }
    Some(root.join(&name).to_string_lossy().to_string())
}

fn resolve_event_project_path(
    event: &ParsedEvent,
    file_path: &Path,
    custom_root: Option<&Path>,
) -> Option<String> {
    let candidate = event
        .project_path
        .clone()
        .map(|p| expand_tilde(&p).to_string_lossy().to_string())
        .or_else(|| infer_project_from_path(file_path));

    if let Some(root) = custom_root {
        // If the candidate is inside the configured root, truncate to root/<first_dir>.
        if let Some(c) = candidate.as_deref().and_then(|p| project_under_root(Path::new(p), root)) {
            return Some(c);
        }
        // Otherwise try to derive directly from the file path under the root.
        if let Some(p) = project_under_root(file_path, root) {
            return Some(p);
        }
    }

    candidate
}

fn join_path_parts(parts: &[String]) -> String {
    if parts.first().is_some_and(|p| p == "/") {
        format!("/{}", parts[1..].join("/"))
    } else {
        parts.join("/")
    }
}

fn provider_display_name(provider_id: &str) -> &str {
    match provider_id {
        "openai" => "OpenAI / Codex",
        "anthropic" => "Claude",
        "cursor" => "Cursor",
        "google" => "Gemini",
        "cline" => "Cline / Roo Code",
        "continue" => "Continue",
        "aider" => "Aider",
        "kimi" => "Kimi / Moonshot",
        "ollama" => "Ollama",
        "lmstudio" => "LM Studio",
        _ => "Generic JSONL",
    }
}

#[allow(dead_code)]
fn current_cycle(anchor_day: u32) -> (String, String) {
    let today = Local::now().date_naive();
    let (start, end) = billing_cycle_for_date(today, anchor_day);
    (
        Local
            .from_local_datetime(&start.and_hms_opt(0, 0, 0).unwrap())
            .unwrap()
            .to_rfc3339(),
        Local
            .from_local_datetime(&end.and_hms_opt(0, 0, 0).unwrap())
            .unwrap()
            .to_rfc3339(),
    )
}

fn billing_cycle_for_date(date: NaiveDate, anchor_day: u32) -> (NaiveDate, NaiveDate) {
    let mut start = cycle_date(date.year(), date.month(), anchor_day);
    if date < start {
        let (year, month) = previous_month(date.year(), date.month());
        start = cycle_date(year, month, anchor_day);
    }
    let end = billing_cycle_end(start, anchor_day);
    (start, end)
}

fn billing_cycle_end(start: NaiveDate, anchor_day: u32) -> NaiveDate {
    let (ny, nm) = next_month(start.year(), start.month());
    let next_start = cycle_date(ny, nm, anchor_day);
    next_start - chrono::Duration::days(1)
}

fn days_in_inclusive_range(from: NaiveDate, to: NaiveDate) -> i64 {
    if from > to {
        0
    } else {
        (to - from).num_days() + 1
    }
}

fn cycle_date(year: i32, month: u32, anchor_day: u32) -> NaiveDate {
    let last = last_day_of_month(year, month);
    NaiveDate::from_ymd_opt(year, month, anchor_day.min(last)).unwrap()
}

fn last_day_of_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = next_month(year, month);
    (NaiveDate::from_ymd_opt(ny, nm, 1).unwrap() - chrono::Duration::days(1)).day()
}

fn next_month(year: i32, month: u32) -> (i32, u32) {
    if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    }
}

fn previous_month(year: i32, month: u32) -> (i32, u32) {
    if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    }
}

fn hash(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

fn to_string<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

/// Parse a serde_json::Value as f64, handling both numbers and numeric strings.
fn json_f64(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod codex_tests {
    use super::*;

    const FIXTURE_DIR: &str = "../fixtures/codex/rollout-2026-10";

    fn conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        seed_defaults(&conn).unwrap();
        conn
    }

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("metr-{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn fixture(ext: &str) -> PathBuf {
        fs::read_dir(FIXTURE_DIR)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.to_string_lossy().ends_with(ext))
            .unwrap()
    }

    fn codex_source(path: &Path) -> Source {
        Source {
            id: format!("codex-{}", Uuid::new_v4()),
            provider_id: "openai".to_string(),
            parser_id: "codex".to_string(),
            display_name: "Codex".to_string(),
            path: path.to_string_lossy().to_string(),
            enabled: true,
            detection_confidence: "auto".to_string(),
            last_scan_status: None,
            last_scan_message: None,
        }
    }

    fn token_rows(conn: &Connection) -> Vec<(String, i64, i64, i64)> {
        conn.prepare(
            "SELECT timestamp, input_tokens, cached_input_tokens, output_tokens
             FROM usage_events ORDER BY timestamp",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    fn copy_fixture(to: &Path, ext: &str) {
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(fixture(ext), to).unwrap();
    }

    const ROLLOUT: &str = "rollout-2026-10-29T10-00-00-fixture.jsonl";

    #[test]
    fn zst_rollout_parses_like_plain_rollout() {
        let source = codex_source(Path::new(FIXTURE_DIR));
        let plain = parse_file_streaming(&source, &fixture(".jsonl")).unwrap();
        let compressed = parse_file_streaming(&source, &fixture(".jsonl.zst")).unwrap();
        assert_eq!(plain.len(), 2, "repeated token_count totals must not count twice");
        let summary = |events: &[ParsedEvent]| -> Vec<_> {
            events
                .iter()
                .map(|e| {
                    (
                        e.timestamp.clone(),
                        e.input_tokens,
                        e.cached_input_tokens,
                        e.output_tokens,
                        e.reasoning_tokens,
                        e.model.clone(),
                        e.project_path.clone(),
                        e.source_offset,
                        e.raw_record_hash.clone(),
                    )
                })
                .collect()
        };
        assert_eq!(summary(&plain), summary(&compressed));
        assert_eq!(plain[0].input_tokens, 12000);
        assert_eq!(plain[1].input_tokens, 13000);
        assert_eq!(plain[0].model.as_deref(), Some("gpt-6.1-terra"));
        assert_eq!(
            plain[0].conversation_id.as_deref(),
            Some("0199f000-0000-7000-8000-00000000f107"),
            "item ids must not replace the session id"
        );
        assert_eq!(plain[0].project_path.as_deref(), Some("/home/dev/Projects/fixture-app"));
    }

    #[test]
    fn zst_candidates_require_a_supported_inner_extension() {
        assert!(is_candidate_file(Path::new("/h/.codex/sessions/rollout-a.jsonl.zst")));
        assert!(is_candidate_file(Path::new("/h/.codex/sessions/rollout-a.JSONL.ZST")));
        assert!(!is_candidate_file(Path::new("/h/.codex/sessions/rollout-a.zst")));
        assert!(!is_candidate_file(Path::new("/h/.codex/sessions/backup.tar.zst")));
        assert!(!is_candidate_file(Path::new("/h/.codex/sessions/a.jsonl.zst.zst")));
    }

    #[test]
    fn compressing_or_archiving_a_rollout_adds_no_events() {
        let conn = conn();
        let home = temp_root("codex-zst");
        let live = home.join("sessions/2026/10/29").join(ROLLOUT);
        copy_fixture(&live, ".jsonl");
        let source = codex_source(&home);

        scan_source(&conn, &source, false).unwrap();
        let before = token_rows(&conn);
        assert_eq!(before.len(), 2);

        // Codex compresses the rollout in place, then archives it.
        fs::remove_file(&live).unwrap();
        copy_fixture(&live.with_extension("jsonl.zst"), ".jsonl.zst");
        scan_source(&conn, &source, false).unwrap();
        assert_eq!(token_rows(&conn), before);

        copy_fixture(&home.join("archived_sessions").join(format!("{ROLLOUT}.zst")), ".jsonl.zst");
        scan_source(&conn, &source, true).unwrap();
        assert_eq!(token_rows(&conn), before);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn overlapping_codex_homes_do_not_double_count() {
        let conn = conn();
        let root = temp_root("codex-overlap");
        let a = root.join(".codex-acct2");
        let b = root.join(".codex-accounts/acct2");
        copy_fixture(&a.join("sessions").join(ROLLOUT), ".jsonl");
        copy_fixture(&b.join("sessions").join(format!("{ROLLOUT}.zst")), ".jsonl.zst");
        scan_source(&conn, &codex_source(&a), false).unwrap();
        scan_source(&conn, &codex_source(&b), false).unwrap();
        assert_eq!(token_rows(&conn).len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_home_scans_only_rollout_folders() {
        let conn = conn();
        let home = temp_root("codex-dirs");
        copy_fixture(&home.join("handoffs/h1").join(ROLLOUT), ".jsonl");
        // Same token lines in a log folder must be ignored inside a Codex home.
        let other = fs::read_to_string(fixture(".jsonl"))
            .unwrap()
            .replace("2026-10-29T10:00:0", "2026-10-28T10:00:0");
        fs::create_dir_all(home.join("log")).unwrap();
        fs::write(home.join("log/codex.log"), other).unwrap();
        scan_source(&conn, &codex_source(&home), false).unwrap();
        let rows = token_rows(&conn);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.0.starts_with("2026-10-29")));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn existing_codex_duplicates_are_cleaned_up() {
        let conn = conn();
        let home = temp_root("codex-cleanup");
        copy_fixture(&home.join("sessions").join(ROLLOUT), ".jsonl");
        scan_source(&conn, &codex_source(&home), false).unwrap();
        // Simulate rows written by older versions for an archived copy.
        conn.execute(
            "INSERT INTO usage_events (id, provider_id, source_id, parser_id, parser_version, timestamp,
               input_tokens, output_tokens, pricing_match_confidence, source_file_path,
               source_file_modified_at, source_hash, raw_record_hash, confidence, warnings_json,
               created_at, updated_at)
             SELECT id || '-copy', provider_id, source_id, parser_id, parser_version, timestamp,
               input_tokens, output_tokens, pricing_match_confidence, 'archived_sessions/' || source_file_path,
               source_file_modified_at, source_hash, raw_record_hash, confidence, warnings_json,
               '9999-01-01', updated_at
             FROM usage_events",
            [],
        )
        .unwrap();
        assert_eq!(token_rows(&conn).len(), 4);
        cleanup_known_bad_imports(&conn).unwrap();
        let ids: Vec<String> = conn
            .prepare("SELECT id FROM usage_events")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.iter().all(|id| !id.ends_with("-copy")), "keeps the original rows");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_legacy_event_lookup_uses_raw_hash_index() {
        let conn = conn();
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {CODEX_LEGACY_EVENT_SQL}"))
            .unwrap()
            .query_map(params!["openai", "hash", "id"], |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter().any(|d| d.contains("idx_usage_events_provider_raw_hash")),
            "{plan:?}"
        );
    }

    #[test]
    fn codex_homes_include_env_and_account_homes() {
        let home = temp_root("codex-homes");
        for dir in [
            ".codex/sessions",
            ".codex-acct2/sessions",
            ".codex-accounts/acct2/archived_sessions",
            ".codex-accounts/acct1",
            ".codex-empty",
            "work/codex-home/sessions",
        ] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }
        fs::write(home.join(".codex-accounts/acct1/auth.json"), "{}").unwrap();
        fs::write(home.join(".codex-notes"), "").unwrap();

        let paths = codex_source_paths(&home, Some("work/codex-home"));
        assert_eq!(
            paths,
            vec![
                home.join(".codex"),
                home.join("work/codex-home"),
                home.join(".codex-acct2"),
                home.join(".codex-accounts/acct2"),
            ]
        );
        assert_eq!(codex_source_paths(&home, Some("  ")), {
            let mut expected = paths.clone();
            expected.remove(1);
            expected
        });
        fs::remove_dir_all(home).unwrap();
    }

    #[derive(Deserialize)]
    struct ExpectedTotals {
        events: usize,
        input_tokens: i64,
        cached_input_tokens: i64,
        output_tokens: i64,
        reasoning_tokens: i64,
    }

    /// One folder per known Codex rollout format; each holds rollouts (plain
    /// and/or .zst) and `expected.json`. Add a folder for every new format.
    #[test]
    fn every_known_codex_format_parses_to_its_expected_totals() {
        let mut formats = 0;
        for dir in fs::read_dir("../fixtures/codex").unwrap() {
            let dir = dir.unwrap().path();
            let expected_path = dir.join("expected.json");
            if !expected_path.is_file() {
                continue;
            }
            formats += 1;
            let expected: ExpectedTotals =
                serde_json::from_str(&fs::read_to_string(&expected_path).unwrap()).unwrap();
            let source = codex_source(&dir);
            let mut rollouts = 0;
            for file in fs::read_dir(&dir).unwrap() {
                let file = file.unwrap().path();
                let name = file.file_name().unwrap().to_string_lossy().to_string();
                if !name.starts_with("rollout-") {
                    continue;
                }
                rollouts += 1;
                let ParsedFile { events, drift, .. } = parse_file_with_drift(&source, &file, None).unwrap();
                let sum = |f: fn(&ParsedEvent) -> i64| events.iter().map(f).sum::<i64>();
                assert_eq!(events.len(), expected.events, "{name}");
                assert_eq!(sum(|e| e.input_tokens), expected.input_tokens, "{name}");
                assert_eq!(sum(|e| e.cached_input_tokens), expected.cached_input_tokens, "{name}");
                assert_eq!(sum(|e| e.output_tokens), expected.output_tokens, "{name}");
                assert_eq!(sum(|e| e.reasoning_tokens), expected.reasoning_tokens, "{name}");
                assert!(drift.is_clean(), "{name}: {drift:?}");
            }
            assert!(rollouts > 0, "{}", dir.display());
        }
        assert!(formats >= 1);
    }

    fn registered_codex_source(conn: &Connection, path: &Path) -> Source {
        insert_auto_source(conn, "openai", "codex", "Codex", &path.to_string_lossy()).unwrap();
        query_sources(conn)
            .unwrap()
            .into_iter()
            .find(|s| s.path == path.to_string_lossy())
            .unwrap()
    }

    fn drift_of(conn: &Connection, source: &Source) -> (Option<DriftReport>, String) {
        conn.query_row(
            "SELECT drift_json, last_scan_message FROM log_sources WHERE id = ?1",
            params![source.id],
            |r| {
                let json: Option<String> = r.get(0)?;
                Ok((json.map(|j| serde_json::from_str(&j).unwrap()), r.get(1)?))
            },
        )
        .unwrap()
    }

    #[test]
    fn known_layout_reports_no_drift() {
        let conn = conn();
        let home = temp_root("codex-drift-clean");
        copy_fixture(&home.join("sessions/2026/10/29").join(ROLLOUT), ".jsonl");
        copy_fixture(&home.join("archived_sessions").join(format!("{ROLLOUT}.zst")), ".jsonl.zst");
        fs::create_dir_all(home.join("log")).unwrap();
        fs::write(home.join("log/codex-tui.log"), "plain text log").unwrap();
        fs::write(home.join("history.jsonl"), "{\"session_id\":\"s\",\"text\":\"hi\"}\n").unwrap();
        let source = registered_codex_source(&conn, &home);
        scan_source(&conn, &source, false).unwrap();
        let (report, message) = drift_of(&conn, &source);
        assert_eq!(report, None);
        assert!(!message.contains("drift"), "{message}");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn format_and_layout_changes_are_reported_and_remembered() {
        let conn = conn();
        let home = temp_root("codex-drift");
        let day = home.join("sessions/2026/10/30");
        // A rollout with a new record type.
        let renamed = fs::read_to_string(fixture(".jsonl"))
            .unwrap()
            .replace("\"type\":\"turn_context\"", "\"type\":\"turn_context_v2\"");
        fs::create_dir_all(&day).unwrap();
        fs::write(day.join("rollout-a.jsonl"), renamed).unwrap();
        // A rollout whose usage only comes as token_usage_record.
        let usage_only: String = fs::read_to_string(fixture(".jsonl"))
            .unwrap()
            .lines()
            .filter(|l| !l.contains("\"token_count\""))
            .map(|l| format!("{l}\n"))
            .collect();
        fs::write(day.join("rollout-b.jsonl"), usage_only).unwrap();
        // A corrupt compressed rollout and a new compression format.
        fs::write(day.join("rollout-c.jsonl.zst"), b"not zstd").unwrap();
        fs::write(day.join("rollout-d.jsonl.gz"), b"gzip?").unwrap();
        // Token data in a folder we do not scan.
        copy_fixture(&home.join("rollouts_v2").join("thread.jsonl"), ".jsonl");

        let source = registered_codex_source(&conn, &home);
        scan_source(&conn, &source, false).unwrap();
        let (report, message) = drift_of(&conn, &source);
        let report = report.expect("drift expected");
        assert_eq!(report.unreadable_files, 1);
        assert_eq!(report.unknown_record_types.get("turn_context_v2"), Some(&1));
        assert_eq!(report.usage_records_without_token_count, 1);
        assert_eq!(report.unscanned_file_types.get("jsonl.gz"), Some(&1));
        assert_eq!(report.token_files_outside_rollout_dirs, 1);
        assert!(message.contains("Format drift"), "{message}");

        // An incremental scan with nothing changed still reports it.
        scan_source(&conn, &source, false).unwrap();
        assert_eq!(drift_of(&conn, &source).0, Some(report));

        // Once the odd files are gone the report clears.
        for f in ["rollout-a.jsonl", "rollout-b.jsonl", "rollout-c.jsonl.zst", "rollout-d.jsonl.gz"] {
            fs::remove_file(day.join(f)).unwrap();
        }
        fs::remove_dir_all(home.join("rollouts_v2")).unwrap();
        scan_source(&conn, &source, false).unwrap();
        assert_eq!(drift_of(&conn, &source).0, None);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn invalid_utf8_in_one_line_keeps_the_rest_of_the_rollout() {
        let mut bytes = fs::read(fixture(".jsonl")).unwrap();
        let at = bytes.windows(14).position(|w| w == b"fixture prompt").unwrap();
        bytes.splice(at..at + 7, b"\xff\xfe\xc3(xx".iter().copied());
        let home = temp_root("codex-utf8");
        let file = home.join("sessions").join(ROLLOUT);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        let ParsedFile { events, drift, .. } =
            parse_file_with_drift(&codex_source(&home), &file, None).unwrap();
        assert_eq!(events.len(), 2);
        assert!(!drift.incomplete);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn plain_offsets_match_line_reader_offsets() {
        // Event ids include the offset; it must match what older versions stored.
        let source = codex_source(Path::new(FIXTURE_DIR));
        let text = fs::read_to_string(fixture(".jsonl")).unwrap();
        let crlf = text.replace('\n', "\r\n");
        let home = temp_root("codex-offsets");
        let file = home.join(ROLLOUT);
        fs::write(&file, &crlf).unwrap();
        let events = parse_file_streaming(&source, &file).unwrap();
        let mut expected = Vec::new();
        let mut offset = 0i64;
        for line in crlf.lines() {
            if line.contains("\"last_token_usage\"") {
                expected.push(offset);
            }
            offset += line.len() as i64 + 1;
        }
        expected.remove(1); // the re-emit
        let got: Vec<i64> = events.iter().map(|e| e.source_offset.unwrap()).collect();
        assert_eq!(got, expected);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn stray_json_in_a_codex_home_is_not_usage() {
        let conn = conn();
        let home = temp_root("codex-stray-json");
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::write(
            home.join("sessions/index.json"),
            "{\n  \"sessions\": [{\"id\": \"s\", \"usage\": {\"input_tokens\": 999, \"output_tokens\": 9}}]\n}\n",
        )
        .unwrap();
        scan_source(&conn, &codex_source(&home), false).unwrap();
        assert!(token_rows(&conn).is_empty());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn truncated_zst_keeps_read_events_and_retries_next_scan() {
        let conn = conn();
        let home = temp_root("codex-partial");
        let mut bytes = fs::read(fixture(".jsonl.zst")).unwrap();
        bytes.extend_from_slice(b"\x28\xb5\x2f\xfd garbage frame");
        let file = home.join("sessions").join(format!("{ROLLOUT}.zst"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        let source = registered_codex_source(&conn, &home);
        scan_source(&conn, &source, false).unwrap();
        assert_eq!(token_rows(&conn).len(), 2);
        let indexed: i64 = conn
            .query_row("SELECT COUNT(*) FROM indexed_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(indexed, 0, "a partly read file is read again next scan");
        assert_eq!(drift_of(&conn, &source).0.unwrap().unreadable_files, 1);
        scan_source(&conn, &source, false).unwrap();
        assert_eq!(token_rows(&conn).len(), 2);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reparse_removes_rows_older_versions_counted_twice() {
        let conn = conn();
        let home = temp_root("codex-stale");
        let file = home.join("sessions").join(ROLLOUT);
        copy_fixture(&file, ".jsonl");
        let source = codex_source(&home);
        scan_source(&conn, &source, false).unwrap();
        // Older parser stored the token_count re-emit as its own row, back when
        // the rollout lived elsewhere.
        let text = fs::read_to_string(fixture(".jsonl")).unwrap();
        let reemit_line = text.lines().find(|l| l.contains("\"ordinal\":7")).unwrap();
        conn.execute(
            "INSERT INTO usage_events (id, provider_id, source_id, parser_id, parser_version, timestamp,
               input_tokens, output_tokens, pricing_match_confidence, source_file_path,
               source_file_modified_at, source_hash, raw_record_hash, confidence, warnings_json,
               created_at, updated_at)
             SELECT 'old-reemit', provider_id, source_id, parser_id, '0.1.11', timestamp,
               input_tokens, output_tokens, pricing_match_confidence,
               'old/sessions/' || source_file_path,
               source_file_modified_at, source_hash, ?1, confidence, warnings_json,
               created_at, updated_at
             FROM usage_events LIMIT 1",
            params![hash(reemit_line.trim())],
        )
        .unwrap();
        conn.execute("UPDATE indexed_files SET parser_version = '0.1.11'", []).unwrap();
        assert_eq!(token_rows(&conn).len(), 3);
        // The version bump makes the next incremental scan re-parse the file.
        scan_source(&conn, &source, false).unwrap();
        assert_eq!(token_rows(&conn).len(), 2);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn zst_twin_reparse_keeps_rows_of_the_longer_plain_file() {
        let conn = conn();
        let home = temp_root("codex-twins");
        let plain = home.join("sessions").join(ROLLOUT);
        let mut text = fs::read_to_string(fixture(".jsonl")).unwrap();
        // The plain twin has one more turn than the compressed copy.
        text.push_str(&text.lines().nth(9).unwrap().replace("25000", "26000").replace("09.100Z", "20.000Z"));
        text.push('\n');
        fs::create_dir_all(plain.parent().unwrap()).unwrap();
        fs::write(&plain, &text).unwrap();
        copy_fixture(&plain.with_extension("jsonl.zst"), ".jsonl.zst");
        let source = codex_source(&home);
        for _ in 0..2 {
            scan_source(&conn, &source, true).unwrap();
            assert_eq!(token_rows(&conn).len(), 3);
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn rewritten_rollout_does_not_import_the_same_calls_again() {
        let conn = conn();
        let home = temp_root("codex-rewrite");
        let plain = home.join("sessions").join(ROLLOUT);
        fs::create_dir_all(plain.parent().unwrap()).unwrap();
        let text = fs::read_to_string(fixture(".jsonl")).unwrap();
        fs::write(&plain, &text).unwrap();
        let source = codex_source(&home);
        scan_source(&conn, &source, true).unwrap();
        let first = token_rows(&conn);
        assert_eq!(first.len(), 2);

        // Codex rewrites the file: an extra record up front shifts every offset,
        // and the token_count lines gain a field (new raw hash), same calls.
        let rewritten = format!(
            "{{\"timestamp\":\"2026-04-01T00:00:00.000Z\",\"type\":\"world_state\",\"payload\":{{}}}}\n{}",
            text.lines()
                .map(|l| if l.contains("\"token_count\"") { l.replacen("{\"timestamp\"", "{\"rewritten\":true,\"timestamp\"", 1) } else { l.to_string() })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n"
        );
        assert_ne!(rewritten, text);
        fs::write(&plain, &rewritten).unwrap();
        scan_source(&conn, &source, true).unwrap();
        assert_eq!(token_rows(&conn).len(), 2);

        // Copies already stored by an older version are removed at startup.
        let id: String = conn
            .query_row("SELECT id FROM usage_events ORDER BY timestamp LIMIT 1", [], |r| r.get(0))
            .unwrap();
        conn.execute(
            "CREATE TEMP TABLE copy AS SELECT * FROM usage_events WHERE id = ?1",
            params![id],
        )
        .unwrap();
        conn.execute_batch(
            "UPDATE copy SET id = 'old-copy', raw_record_hash = 'other-hash', source_offset = 999999,
                             created_at = '2999-01-01T00:00:00+00:00';
             INSERT INTO usage_events SELECT * FROM copy;",
        )
        .unwrap();
        assert_eq!(token_rows(&conn).len(), 3);
        cleanup_known_bad_imports(&conn).unwrap();
        assert_eq!(token_rows(&conn).len(), 2);
        // Done once: later starts skip the job (import already prevents copies).
        conn.execute_batch("INSERT INTO usage_events SELECT * FROM copy;").unwrap();
        cleanup_known_bad_imports(&conn).unwrap();
        assert_eq!(token_rows(&conn).len(), 3);
        conn.execute("DELETE FROM usage_events WHERE id = 'old-copy'", []).unwrap();

        // A real new call appended (new total and timestamp) is still imported,
        // also by an incremental scan.
        let next = text.lines().nth(9).unwrap().replace("25000", "26000").replace("09.100Z", "20.000Z");
        fs::write(&plain, format!("{rewritten}{next}\n")).unwrap();
        scan_source(&conn, &source, false).unwrap();
        assert_eq!(token_rows(&conn).len(), 3);
        let kept: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_events WHERE id = 'old-copy'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, 0);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn nested_codex_home_is_registered_beside_the_default_home() {
        let conn = conn();
        let home = temp_root("codex-nested");
        fs::create_dir_all(home.join(".codex/sessions")).unwrap();
        fs::create_dir_all(home.join(".codex/profile2/sessions")).unwrap();
        fs::create_dir_all(home.join(".codex/sessions/x/sessions")).unwrap();
        let homes = vec![
            home.join(".codex"),
            home.join(".codex/profile2"),
            home.join(".codex/sessions/x"), // inside a walked rollout folder
        ];
        assert_eq!(ensure_codex_sources_at(&conn, &homes).unwrap(), 2);
        // The nested home is not reported as "token data outside" ~/.codex.
        copy_fixture(&home.join(".codex/profile2/sessions").join(ROLLOUT), ".jsonl");
        assert!(codex_token_files_outside_rollout_dirs(&home.join(".codex")).is_empty());
        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_home_alias_is_not_a_second_source() {
        let conn = conn();
        let home = temp_root("codex-alias");
        fs::create_dir_all(home.join(".codex/sessions")).unwrap();
        std::os::unix::fs::symlink(home.join(".codex"), home.join(".codex-alias")).unwrap();
        let homes = codex_source_paths(&home, Some(&format!("{}/", home.join(".codex").display())));
        assert_eq!(ensure_codex_sources_at(&conn, &homes).unwrap(), 1);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn removed_auto_sources_stay_removed_until_added_by_hand() {
        let conn = conn();
        let home = temp_root("codex-dismiss");
        fs::create_dir_all(home.join(".codex-work/sessions")).unwrap();
        let homes = vec![home.join(".codex-work")];
        assert_eq!(ensure_codex_sources_at(&conn, &homes).unwrap(), 1);
        let id = query_sources(&conn).unwrap()[0].id.clone();
        remove_source_row(&conn, &id).unwrap();
        assert_eq!(ensure_codex_sources_at(&conn, &homes).unwrap(), 0);
        assert!(query_sources(&conn).unwrap().is_empty());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn symlinks_and_os_junk_in_rollout_folders() {
        let conn = conn();
        let home = temp_root("codex-junk");
        let day = home.join("sessions/2026/10/29");
        copy_fixture(&day.join(ROLLOUT), ".jsonl");
        fs::write(day.join(".DS_Store"), b"junk").unwrap();
        fs::write(day.join("Thumbs.db"), b"junk").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(day.join(ROLLOUT), day.join("rollout-link.jsonl")).unwrap();
        let source = registered_codex_source(&conn, &home);
        scan_source(&conn, &source, false).unwrap();
        let report = drift_of(&conn, &source).0;
        #[cfg(unix)]
        assert_eq!(
            report.unwrap().unscanned_file_types,
            BTreeMap::from([("(symlink)".to_string(), 1)])
        );
        #[cfg(not(unix))]
        assert_eq!(report, None);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn path_keys_ignore_trailing_slashes_and_windows_prefixes() {
        assert_eq!(path_key(Path::new("/no/such/dir/")), path_key(Path::new("/no/such/dir")));
        assert!(key_contains("/a/b", "/a/b/c"));
        assert!(!key_contains("/a/b", "/a/bc"));
    }

    fn fixture_lines() -> Vec<String> {
        fs::read_to_string(fixture(".jsonl")).unwrap().lines().map(str::to_string).collect()
    }

    fn event_ids(conn: &Connection) -> Vec<(String, Option<i64>)> {
        // Path-independent identity: the runs below use different folders.
        conn.prepare("SELECT raw_record_hash, source_offset FROM usage_events ORDER BY source_offset")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn resume_offset(conn: &Connection) -> u64 {
        let state: String = conn
            .query_row("SELECT parse_state FROM indexed_files", [], |r| r.get(0))
            .unwrap();
        serde_json::from_str::<ResumePoint>(&state).unwrap().byte_offset
    }

    /// Scans a file grown in steps and returns the stored events, so it can be
    /// compared with one full scan of the final file.
    fn grow_and_scan(name: &str, steps: &[String], line_end: &str) -> (Vec<(String, Option<i64>)>, usize) {
        let conn = conn();
        let home = temp_root(name);
        let file = home.join("sessions").join(ROLLOUT);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let source = codex_source(&home);
        let mut text = String::new();
        for step in steps {
            text.push_str(&step.replace('\n', line_end));
            fs::write(&file, &text).unwrap();
            scan_source(&conn, &source, false).unwrap();
        }
        let ids = event_ids(&conn);
        let rows = token_rows(&conn).len();
        fs::remove_dir_all(home).unwrap();
        (ids, rows)
    }

    #[test]
    fn appended_lines_are_read_incrementally_with_full_scan_ids() {
        let lines = fixture_lines();
        let all = lines.join("\n") + "\n";
        for line_end in ["\n", "\r\n"] {
            let full = grow_and_scan("codex-full", &[all.clone()], line_end);
            // Grow in three steps, the middle one ending inside a line (no newline yet).
            let cut = all.find("\"ordinal\":9").unwrap();
            let steps = vec![
                lines[..7].join("\n") + "\n",
                all[lines[..7].join("\n").len() + 1..cut].to_string(),
                all[cut..].to_string(),
            ];
            let grown = grow_and_scan("codex-grow", &steps, line_end);
            assert_eq!(grown, full, "line end {line_end:?}");
            assert_eq!(grown.1, 2);
        }
    }

    #[test]
    fn unterminated_token_count_is_not_mistaken_for_a_reemit() {
        // The second usage line arrives without its newline first.
        let lines = fixture_lines();
        let reemit_free: Vec<&String> = lines.iter().filter(|l| !l.contains("\"ordinal\":7")).collect();
        let head = reemit_free[..reemit_free.len() - 2].iter().map(|l| format!("{l}\n")).collect::<String>();
        let usage = reemit_free[reemit_free.len() - 2].to_string();
        let tail = format!("\n{}\n", reemit_free[reemit_free.len() - 1]);
        let (_, rows) = grow_and_scan("codex-tail", &[head + &usage, tail], "\n");
        assert_eq!(rows, 2);
    }

    #[test]
    fn growing_whole_json_files_are_reparsed_not_resumed() {
        // Gemini/Cline style: one pretty-printed JSON document rewritten in place.
        let conn = conn();
        let root = temp_root("whole-json");
        let file = root.join("chats").join("session-1.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let message = |id: &str, input: i64| {
            json!({"id": id, "timestamp": "2026-10-29T10:00:00Z", "model": "gemini-3-pro",
                   "usage": {"input_tokens": input, "output_tokens": 1}})
        };
        let mut source = codex_source(&root);
        source.parser_id = "gemini".to_string();
        source.provider_id = "google".to_string();
        let input_sum = |conn: &Connection| -> i64 {
            conn.query_row("SELECT COALESCE(SUM(input_tokens), 0) FROM usage_events", [], |r| r.get(0))
                .unwrap()
        };
        let pad = "x".repeat(5000); // keep the first 4 KB identical across rewrites
        let doc = |messages: Vec<Value>| {
            serde_json::to_string_pretty(&json!({"padding": pad, "messages": messages})).unwrap()
        };
        fs::write(&file, doc(vec![message("m1", 100)])).unwrap();
        scan_source(&conn, &source, false).unwrap();
        let first = input_sum(&conn);
        assert!(first >= 100, "{first}");
        fs::write(&file, doc(vec![message("m1", 100), message("m2", 1000)])).unwrap();
        scan_source(&conn, &source, false).unwrap();
        assert!(input_sum(&conn) >= first + 1000, "second message must be imported");
        let state: Option<String> = conn
            .query_row("SELECT parse_state FROM indexed_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(state, None, "whole-JSON files keep no resume point");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rewritten_files_are_parsed_from_the_start() {
        let conn = conn();
        let home = temp_root("codex-rewrite");
        let file = home.join("sessions").join(ROLLOUT);
        copy_fixture(&file, ".jsonl");
        let source = codex_source(&home);
        scan_source(&conn, &source, false).unwrap();
        let full_length = fs::metadata(&file).unwrap().len();
        assert_eq!(resume_offset(&conn), full_length);
        // Same size or larger but different first bytes: not an append.
        let text = fs::read_to_string(&file).unwrap().replace("fixture-app", "fixture-apq");
        fs::write(&file, text + "\n").unwrap();
        assert!(load_resume_point(&conn, &source, &file, full_length + 1).unwrap().is_none());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn drift_is_kept_across_incremental_scans() {
        let conn = conn();
        let home = temp_root("codex-grow-drift");
        let file = home.join("sessions").join(ROLLOUT);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let source = registered_codex_source(&conn, &home);
        let lines = fixture_lines();
        fs::write(&file, format!("{}\n{{\"type\":\"brand_new\"}}\n", lines[..3].join("\n"))).unwrap();
        scan_source(&conn, &source, false).unwrap();
        let mut more = fs::read_to_string(&file).unwrap();
        more.push_str(&(lines[3..].join("\n") + "\n"));
        fs::write(&file, more).unwrap();
        scan_source(&conn, &source, false).unwrap();
        let report = drift_of(&conn, &source).0.unwrap();
        assert_eq!(report.unknown_record_types.get("brand_new"), Some(&1));
        assert_eq!(token_rows(&conn).len(), 2);
        fs::remove_dir_all(home).unwrap();
    }

    /// Smoke check against this machine's real Codex homes (prints counts only):
    /// `cargo test --lib real_codex_homes -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_codex_homes_smoke() {
        let conn = conn();
        let home = dirs::home_dir().unwrap();
        let configured = std::env::var("CODEX_HOME").ok();
        let homes = codex_source_paths(&home, configured.as_deref());
        ensure_codex_sources_at(&conn, &homes).unwrap();
        for source in query_sources(&conn).unwrap() {
            let imported = scan_source(&conn, &source, true).unwrap();
            let (drift, _) = drift_of(&conn, &source);
            println!(
                "{}: imported {imported}, drift: {}",
                source.path,
                drift.map(|d| d.summary()).unwrap_or_else(|| "none".to_string())
            );
        }
        let (events, input, output): (i64, i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0) FROM usage_events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        println!("total events {events}, input {input}, output {output}");
        if let Ok(cutoff) = std::env::var("METR_SMOKE_CUTOFF") {
            let stable: (i64, i64, i64) = conn
                .query_row(
                    "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0)
                     FROM usage_events WHERE source_file_modified_at < ?1",
                    params![cutoff],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            println!("files modified before {cutoff}: {stable:?}");
        }
    }

    /// Compares a real rollout with a zstd copy of it (prints counts only):
    /// `METR_SMOKE_PLAIN=a.jsonl METR_SMOKE_ZST=a.jsonl.zst cargo test --lib real_zst -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_zst_pair_smoke() {
        let plain = PathBuf::from(std::env::var("METR_SMOKE_PLAIN").unwrap());
        let compressed = PathBuf::from(std::env::var("METR_SMOKE_ZST").unwrap());
        let source = codex_source(plain.parent().unwrap());
        let a = parse_file_streaming(&source, &plain).unwrap();
        let b = parse_file_streaming(&source, &compressed).unwrap();
        let hashes = |events: &[ParsedEvent]| -> Vec<String> {
            events.iter().map(|e| e.raw_record_hash.clone()).collect()
        };
        println!("plain {} events, zst {} events", a.len(), b.len());
        assert_eq!(hashes(&a), hashes(&b));
    }

    #[test]
    fn codex_homes_are_registered_once_and_respect_existing_sources() {
        let conn = conn();
        let home = temp_root("codex-register");
        for dir in [".codex/sessions", ".codex-acct2/sessions", ".codex-x/sessions"] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }
        // A manual source inside .codex-x does not stop the home (archived
        // sessions and handoffs live beside sessions/); overlap dedupes.
        insert_auto_source(
            &conn,
            "openai",
            "codex",
            "Codex",
            &home.join(".codex-x/sessions").to_string_lossy(),
        )
        .unwrap();
        let homes = codex_source_paths(&home, None);

        assert_eq!(ensure_codex_sources_at(&conn, &homes).unwrap(), 3);
        assert_eq!(ensure_codex_sources_at(&conn, &homes).unwrap(), 0);
        let mut paths: Vec<String> = query_sources(&conn)
            .unwrap()
            .into_iter()
            .map(|s| {
                assert_eq!((s.provider_id.as_str(), s.parser_id.as_str()), ("openai", "codex"));
                s.path
            })
            .collect();
        paths.sort();
        let mut expected: Vec<String> = [".codex", ".codex-acct2", ".codex-x", ".codex-x/sessions"]
            .iter()
            .map(|d| home.join(d).to_string_lossy().to_string())
            .collect();
        expected.sort();
        assert_eq!(paths, expected);
        fs::remove_dir_all(home).unwrap();
    }
}
