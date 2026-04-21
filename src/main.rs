use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::prelude::*;
use ratatui::widgets::*;
use serde::{Deserialize, Serialize};

const GITHUB_BASE_URL: &str = "https://github.com";
const GITHUB_API_BASE_URL: &str = "https://api.github.com";
const GITHUB_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const GITHUB_APP_SCOPES: &str = "read:user";
const API_VERSION: &str = "2025-04-01";
const USER_AGENT: &str = "GitHubCopilotChat/0.26.7";
const EDITOR_PLUGIN_VERSION: &str = "copilot-chat/0.26.7";
const EDITOR_VERSION: &str = "vscode/1.99.3";

#[derive(Serialize, Deserialize, Clone)]
struct Account {
    name: String,
    token: String,
    added_at: String,
}

#[derive(Serialize, Deserialize, Default)]
struct AccountStore {
    accounts: Vec<Account>,
    active: Option<String>,
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[allow(dead_code)]
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct AccessTokenResponse {
    access_token: Option<String>,
}

#[derive(Clone, Deserialize)]
struct QuotaDetail {
    entitlement: u64,
    percent_remaining: f64,
    remaining: u64,
    unlimited: bool,
}

#[derive(Clone, Deserialize)]
struct QuotaSnapshots {
    chat: QuotaDetail,
    completions: QuotaDetail,
    premium_interactions: QuotaDetail,
}

#[derive(Clone, Deserialize)]
struct UsageResponse {
    copilot_plan: String,
    quota_reset_date: String,
    quota_snapshots: QuotaSnapshots,
}

fn data_dir() -> PathBuf {
    dirs::home_dir()
        .expect("Cannot determine home directory")
        .join(".local/share/copilot-api")
}

fn accounts_path() -> PathBuf {
    data_dir().join("accounts.json")
}

fn token_path() -> PathBuf {
    data_dir().join("github_token")
}

fn load_store() -> AccountStore {
    let path = accounts_path();
    if path.exists() {
        let data = fs::read_to_string(&path).unwrap_or_default();
        serde_json::from_str(&data).unwrap_or_default()
    } else {
        AccountStore::default()
    }
}

fn save_store(store: &AccountStore) {
    let path = accounts_path();
    fs::create_dir_all(path.parent().unwrap()).ok();
    let data = serde_json::to_string_pretty(store).expect("Failed to serialize");
    fs::write(&path, data).expect("Failed to write accounts.json");
}

fn write_token(token: &str) {
    let path = token_path();
    fs::create_dir_all(path.parent().unwrap()).ok();
    fs::write(&path, token).expect("Failed to write github_token");
}

async fn request_device_code(client: &reqwest::Client) -> Result<DeviceCodeResponse, String> {
    let resp = client
        .post(format!("{}/login/device/code", GITHUB_BASE_URL))
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .json(&serde_json::json!({
            "client_id": GITHUB_CLIENT_ID,
            "scope": GITHUB_APP_SCOPES,
        }))
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub returned {}", resp.status()));
    }

    resp.json().await.map_err(|e| format!("Parse failed: {}", e))
}

async fn poll_access_token(
    client: &reqwest::Client,
    device: &DeviceCodeResponse,
) -> Result<String, String> {
    let interval = Duration::from_secs(device.interval + 1);

    loop {
        tokio::time::sleep(interval).await;

        let resp = client
            .post(format!("{}/login/oauth/access_token", GITHUB_BASE_URL))
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .json(&serde_json::json!({
                "client_id": GITHUB_CLIENT_ID,
                "device_code": device.device_code,
                "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            }))
            .send()
            .await
            .map_err(|e| format!("Poll failed: {}", e))?;

        if !resp.status().is_success() {
            continue;
        }

        let body: AccessTokenResponse = resp.json().await.map_err(|e| format!("Parse: {}", e))?;

        if let Some(token) = body.access_token {
            if !token.is_empty() {
                return Ok(token);
            }
        }
    }
}

async fn fetch_usage(client: &reqwest::Client, token: &str) -> Result<UsageResponse, String> {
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

#[derive(Clone)]
enum AuthState {
    Idle,
    WaitingForCode,
    ShowingCode {
        user_code: String,
        verification_uri: String,
    },
    GotToken(String),
    Failed(String),
}

#[derive(Clone)]
enum UsageState {
    Idle,
    Loading { account_name: String },
    Loaded { account_name: String, usage: UsageResponse },
    Failed { account_name: String, error: String },
}

enum InputMode {
    Normal,
    Auth,
    ConfirmDelete,
}

struct App {
    store: AccountStore,
    selected: usize,
    input_mode: InputMode,
    auth_state: Arc<Mutex<AuthState>>,
    usage_state: Arc<Mutex<UsageState>>,
    auth_name_input: String,
    message: Option<String>,
    last_usage_account: Option<String>,
}

impl App {
    fn new() -> Self {
        let store = load_store();
        Self {
            store,
            selected: 0,
            input_mode: InputMode::Normal,
            auth_state: Arc::new(Mutex::new(AuthState::Idle)),
            usage_state: Arc::new(Mutex::new(UsageState::Idle)),
            auth_name_input: String::new(),
            message: None,
            last_usage_account: None,
        }
    }

    fn selected_account(&self) -> Option<&Account> {
        self.store.accounts.get(self.selected)
    }

    fn switch_account(&mut self) {
        if let Some(acc) = self.store.accounts.get(self.selected) {
            write_token(&acc.token);
            self.store.active = Some(acc.name.clone());
            save_store(&self.store);
            self.message = Some(format!("Switched to: {}", acc.name));
        }
    }

    fn finish_add_account(&mut self, token: String, name: String) {
        if self.store.accounts.iter().any(|a| a.name == name) {
            self.message = Some(format!("Account '{}' already exists", name));
            return;
        }

        self.store.accounts.push(Account {
            name: name.clone(),
            token: token.clone(),
            added_at: Utc::now().to_rfc3339(),
        });
        write_token(&token);
        self.store.active = Some(name.clone());
        save_store(&self.store);
        self.selected = self.store.accounts.len().saturating_sub(1);
        self.last_usage_account = None;
        self.message = Some(format!("Added account: {}", name));
    }

    fn delete_account(&mut self) {
        if self.store.accounts.is_empty() {
            return;
        }
        let removed = self.store.accounts.remove(self.selected);
        if self.store.active.as_deref() == Some(&removed.name) {
            self.store.active = self.store.accounts.first().map(|a| a.name.clone());
        }
        if self.selected > 0 && self.selected >= self.store.accounts.len() {
            self.selected = self.store.accounts.len().saturating_sub(1);
        }
        save_store(&self.store);
        self.last_usage_account = None;
        self.message = Some(format!("Deleted: {}", removed.name));
    }

    fn start_auth(&mut self) {
        self.input_mode = InputMode::Auth;
        self.auth_name_input.clear();
        *self.auth_state.lock().unwrap() = AuthState::WaitingForCode;
        self.message = None;

        let state = Arc::clone(&self.auth_state);
        tokio::spawn(async move {
            let client = reqwest::Client::new();
            let device = match request_device_code(&client).await {
                Ok(d) => d,
                Err(e) => {
                    *state.lock().unwrap() = AuthState::Failed(e);
                    return;
                }
            };

            let _ = open::that(&device.verification_uri);

            *state.lock().unwrap() = AuthState::ShowingCode {
                user_code: device.user_code.clone(),
                verification_uri: device.verification_uri.clone(),
            };

            match poll_access_token(&client, &device).await {
                Ok(token) => {
                    *state.lock().unwrap() = AuthState::GotToken(token);
                }
                Err(e) => {
                    *state.lock().unwrap() = AuthState::Failed(e);
                }
            }
        });
    }

    fn refresh_usage(&mut self) {
        let Some(account) = self.selected_account().cloned() else {
            *self.usage_state.lock().unwrap() = UsageState::Idle;
            self.last_usage_account = None;
            return;
        };

        self.last_usage_account = Some(account.name.clone());
        *self.usage_state.lock().unwrap() = UsageState::Loading {
            account_name: account.name.clone(),
        };

        let usage_state = Arc::clone(&self.usage_state);
        tokio::spawn(async move {
            let client = reqwest::Client::new();
            match fetch_usage(&client, &account.token).await {
                Ok(usage) => {
                    *usage_state.lock().unwrap() = UsageState::Loaded {
                        account_name: account.name,
                        usage,
                    };
                }
                Err(error) => {
                    *usage_state.lock().unwrap() = UsageState::Failed {
                        account_name: account.name,
                        error,
                    };
                }
            }
        });
    }

    fn ensure_usage_loaded(&mut self) {
        let selected_name = self.selected_account().map(|account| account.name.clone());
        if selected_name.is_none() {
            *self.usage_state.lock().unwrap() = UsageState::Idle;
            self.last_usage_account = None;
            return;
        }

        if self.last_usage_account != selected_name {
            self.refresh_usage();
        }
    }
}

fn format_quota(name: &str, quota: &QuotaDetail) -> String {
    if quota.unlimited {
        return format!("{}: unlimited", name);
    }

    let used = quota.entitlement.saturating_sub(quota.remaining);
    format!(
        "{}: {}/{} used ({:.1}% remaining)",
        name, used, quota.entitlement, quota.percent_remaining
    )
}

fn render_usage_panel(frame: &mut Frame, area: Rect, app: &App) {
    let usage_state = app.usage_state.lock().unwrap().clone();
    let lines: Vec<Line> = match usage_state {
        UsageState::Idle => vec![Line::from("No account selected")],
        UsageState::Loading { account_name } => vec![
            Line::from(format!("Account: {}", account_name)),
            Line::from(""),
            Line::from("Loading usage..."),
        ],
        UsageState::Loaded { account_name, usage } => vec![
            Line::from(format!("Account: {}", account_name)),
            Line::from(format!("Plan: {}", usage.copilot_plan)),
            Line::from(format!("Reset: {}", usage.quota_reset_date)),
            Line::from(""),
            Line::from(format_quota("Premium", &usage.quota_snapshots.premium_interactions)),
            Line::from(format_quota("Chat", &usage.quota_snapshots.chat)),
            Line::from(format_quota("Completions", &usage.quota_snapshots.completions)),
        ],
        UsageState::Failed {
            account_name,
            error,
        } => vec![
            Line::from(format!("Account: {}", account_name)),
            Line::from(""),
            Line::from("Failed to load usage"),
            Line::from(error),
        ],
    };

    let paragraph = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(" Usage "))
        .wrap(Wrap { trim: true });
    frame.render_widget(paragraph, area);
}

fn ui(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(frame.area());

    let title = Paragraph::new(" Copilot Account Manager")
        .style(Style::default().fg(Color::Cyan).bold())
        .block(Block::default().borders(Borders::BOTTOM));
    frame.render_widget(title, chunks[0]);

    let body_chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(chunks[1]);

    let items: Vec<ListItem> = app
        .store
        .accounts
        .iter()
        .enumerate()
        .map(|(i, acc)| {
            let is_active = app.store.active.as_deref() == Some(&acc.name);
            let marker = if is_active { " ● " } else { "   " };
            let token_preview = if acc.token.len() > 8 {
                format!(
                    "{}...{}",
                    &acc.token[..4],
                    &acc.token[acc.token.len() - 4..]
                )
            } else {
                acc.token.clone()
            };
            let line = format!("{}{} ({})", marker, acc.name, token_preview);
            let style = if i == app.selected {
                Style::default().fg(Color::Yellow).bold()
            } else if is_active {
                Style::default().fg(Color::Green)
            } else {
                Style::default()
            };
            ListItem::new(line).style(style)
        })
        .collect();

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(" Accounts "))
        .highlight_style(Style::default().bg(Color::DarkGray));
    frame.render_widget(list, body_chunks[0]);

    render_usage_panel(frame, body_chunks[1], app);

    let auth_state = app.auth_state.lock().unwrap().clone();
    let help_text = match (&app.input_mode, &auth_state) {
        (InputMode::Normal, _) => {
            " ↑/↓ Navigate │ Enter/s Switch │ a Auth & Add │ d Delete │ r Refresh usage │ q Quit"
                .to_string()
        }
        (InputMode::Auth, AuthState::WaitingForCode) => {
            " Requesting device code from GitHub...".to_string()
        }
        (
            InputMode::Auth,
            AuthState::ShowingCode {
                user_code,
                verification_uri,
            },
        ) => {
            format!(
                " Open {} and enter code: {}  (Esc to cancel)",
                verification_uri, user_code
            )
        }
        (InputMode::Auth, AuthState::GotToken(_)) => {
            format!(
                " Authorized! Enter account name: {}█  (Enter to save, Esc to cancel)",
                app.auth_name_input
            )
        }
        (InputMode::Auth, AuthState::Failed(e)) => {
            format!(" Auth failed: {}  (press any key)", e)
        }
        (InputMode::Auth, AuthState::Idle) => " ".to_string(),
        (InputMode::ConfirmDelete, _) => {
            let name = app
                .store
                .accounts
                .get(app.selected)
                .map(|a| a.name.as_str())
                .unwrap_or("?");
            format!(" Delete '{}'? y/n", name)
        }
    };
    let help = Paragraph::new(help_text)
        .style(Style::default().fg(Color::Gray))
        .block(Block::default().borders(Borders::TOP));
    frame.render_widget(help, chunks[2]);

    if let Some(msg) = &app.message {
        let msg_widget =
            Paragraph::new(format!(" {}", msg)).style(Style::default().fg(Color::Magenta));
        frame.render_widget(msg_widget, chunks[3]);
    }
}

#[tokio::main]
async fn main() -> io::Result<()> {
    enable_raw_mode()?;
    io::stdout().execute(EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;

    let mut app = App::new();

    loop {
        app.ensure_usage_loaded();
        terminal.draw(|f| ui(f, &app))?;

        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match &app.input_mode {
                    InputMode::Normal => match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => break,
                        KeyCode::Up | KeyCode::Char('k') => {
                            if app.selected > 0 {
                                app.selected -= 1;
                            }
                            app.message = None;
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if app.selected + 1 < app.store.accounts.len() {
                                app.selected += 1;
                            }
                            app.message = None;
                        }
                        KeyCode::Enter | KeyCode::Char('s') => {
                            app.switch_account();
                        }
                        KeyCode::Char('a') => {
                            app.start_auth();
                        }
                        KeyCode::Char('d') => {
                            if !app.store.accounts.is_empty() {
                                app.input_mode = InputMode::ConfirmDelete;
                                app.message = None;
                            }
                        }
                        KeyCode::Char('r') => {
                            app.refresh_usage();
                            app.message = Some("Refreshing usage".into());
                        }
                        _ => {}
                    },
                    InputMode::Auth => {
                        let current_auth = app.auth_state.lock().unwrap().clone();
                        match current_auth {
                            AuthState::GotToken(_) => match key.code {
                                KeyCode::Enter => {
                                    let name = app.auth_name_input.trim().to_string();
                                    let token = if let AuthState::GotToken(ref t) =
                                        *app.auth_state.lock().unwrap()
                                    {
                                        Some(t.clone())
                                    } else {
                                        None
                                    };
                                    if !name.is_empty() {
                                        if let Some(token) = token {
                                            app.finish_add_account(token, name);
                                        }
                                    } else {
                                        app.message = Some("Name cannot be empty".into());
                                    }
                                    *app.auth_state.lock().unwrap() = AuthState::Idle;
                                    app.input_mode = InputMode::Normal;
                                }
                                KeyCode::Esc => {
                                    *app.auth_state.lock().unwrap() = AuthState::Idle;
                                    app.input_mode = InputMode::Normal;
                                    app.message = Some("Auth cancelled".into());
                                }
                                KeyCode::Backspace => {
                                    app.auth_name_input.pop();
                                }
                                KeyCode::Char(c) => {
                                    app.auth_name_input.push(c);
                                }
                                _ => {}
                            },
                            AuthState::Failed(_) => {
                                *app.auth_state.lock().unwrap() = AuthState::Idle;
                                app.input_mode = InputMode::Normal;
                            }
                            _ => {
                                if key.code == KeyCode::Esc {
                                    *app.auth_state.lock().unwrap() = AuthState::Idle;
                                    app.input_mode = InputMode::Normal;
                                    app.message = Some("Auth cancelled".into());
                                }
                            }
                        }
                    }
                    InputMode::ConfirmDelete => match key.code {
                        KeyCode::Char('y') => {
                            app.delete_account();
                            app.input_mode = InputMode::Normal;
                        }
                        _ => {
                            app.input_mode = InputMode::Normal;
                            app.message = Some("Delete cancelled".into());
                        }
                    },
                }
            }
        }
    }

    disable_raw_mode()?;
    io::stdout().execute(LeaveAlternateScreen)?;
    Ok(())
}
