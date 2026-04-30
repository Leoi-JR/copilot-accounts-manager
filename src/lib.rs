use std::fs;
use std::path::PathBuf;

use chrono::Utc;
use serde::{Deserialize, Serialize};

pub const GITHUB_API_BASE_URL: &str = "https://api.github.com";
pub const API_VERSION: &str = "2025-04-01";
pub const USER_AGENT: &str = "GitHubCopilotChat/0.26.7";
pub const EDITOR_PLUGIN_VERSION: &str = "copilot-chat/0.26.7";
pub const EDITOR_VERSION: &str = "vscode/1.99.3";

#[derive(Serialize, Deserialize, Clone)]
pub struct Account {
    pub name: String,
    pub token: String,
    pub added_at: String,
}

#[derive(Serialize, Deserialize, Default)]
pub struct AccountStore {
    pub accounts: Vec<Account>,
    pub active: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct QuotaDetail {
    pub entitlement: u64,
    pub percent_remaining: f64,
    pub remaining: u64,
    pub unlimited: bool,
}

#[derive(Clone, Deserialize)]
pub struct QuotaSnapshots {
    pub chat: QuotaDetail,
    pub completions: QuotaDetail,
    pub premium_interactions: QuotaDetail,
}

#[derive(Clone, Deserialize)]
pub struct UsageResponse {
    pub copilot_plan: String,
    pub quota_reset_date: String,
    pub quota_snapshots: QuotaSnapshots,
}

pub fn data_dir() -> PathBuf {
    dirs::home_dir()
        .expect("Cannot determine home directory")
        .join(".local/share/copilot-api")
}

/// The directory used by copilot-bridge (npx betahi-copilot-bridge)
pub fn bridge_data_dir() -> PathBuf {
    dirs::home_dir()
        .expect("Cannot determine home directory")
        .join(".local/share/copilot-bridge")
}

pub fn accounts_path() -> PathBuf {
    data_dir().join("accounts.json")
}

pub fn token_path() -> PathBuf {
    data_dir().join("github_token")
}

/// Token path read by copilot-bridge
pub fn bridge_token_path() -> PathBuf {
    bridge_data_dir().join("github_token")
}

pub fn load_store() -> AccountStore {
    let path = accounts_path();
    if path.exists() {
        let data = fs::read_to_string(&path).unwrap_or_default();
        serde_json::from_str(&data).unwrap_or_default()
    } else {
        AccountStore::default()
    }
}

pub fn save_store(store: &AccountStore) {
    let path = accounts_path();
    fs::create_dir_all(path.parent().unwrap()).ok();
    let data = serde_json::to_string_pretty(store).expect("Failed to serialize");
    fs::write(&path, data).expect("Failed to write accounts.json");
}

pub fn write_token(token: &str) {
    // Write to copilot-api path (used by this tool)
    let path = token_path();
    fs::create_dir_all(path.parent().unwrap()).ok();
    fs::write(&path, token).expect("Failed to write github_token");

    // Write to copilot-bridge path (read by npx betahi-copilot-bridge)
    let bridge_path = bridge_token_path();
    fs::create_dir_all(bridge_path.parent().unwrap()).ok();
    fs::write(&bridge_path, format!("{}\n", token.trim()))
        .expect("Failed to write bridge github_token");
}

pub fn switch_active_account(store: &mut AccountStore, name: &str) {
    if let Some(acc) = store.accounts.iter().find(|a| a.name == name) {
        write_token(&acc.token.clone());
        store.active = Some(name.to_string());
        save_store(store);
    }
}

pub async fn fetch_usage(client: &reqwest::Client, token: &str) -> Result<UsageResponse, String> {
    let resp = client
        .get(format!("{}/copilot_internal/user", GITHUB_API_BASE_URL))
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header("authorization", format!("token {}", token))
        .header("editor-version", EDITOR_VERSION)
        .header("editor-plugin-version", EDITOR_PLUGIN_VERSION)
        .header("user-agent", USER_AGENT)
        .header("x-github-api-version", API_VERSION)
        .header("x-vscode-user-agent-library-version", "electron-fetch")
        .send()
        .await
        .map_err(|e| format!("Usage request failed: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let detail = body.trim();
        if detail.is_empty() {
            return Err(format!("Usage request returned {}", status));
        }
        return Err(format!("Usage request returned {}: {}", status, detail));
    }

    resp.json().await.map_err(|e| format!("Usage parse failed: {}", e))
}

/// 计算账号的 premium 已使用量
pub fn premium_used(quota: &QuotaDetail) -> u64 {
    quota.entitlement.saturating_sub(quota.remaining)
}

/// 格式化配额显示
pub fn format_quota(name: &str, quota: &QuotaDetail) -> String {
    if quota.unlimited {
        return format!("{}: unlimited", name);
    }
    let used = premium_used(quota);
    format!(
        "{}: {}/{} used ({:.1}% remaining)",
        name, used, quota.entitlement, quota.percent_remaining
    )
}

/// 获取当前 UTC 时间（方便测试时替换）
pub fn now_utc() -> chrono::DateTime<Utc> {
    Utc::now()
}
