use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use clap::Parser;
use http_body_util::BodyExt;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch, Mutex};

use copilot_account_manager::{fetch_usage, load_store, premium_used, save_store, write_token};

// ─── CLI ─────────────────────────────────────────────────────────────────────

#[derive(Parser, Debug)]
#[command(name = "copilot-bridge-watch")]
#[command(about = "Auto-switching proxy for copilot-bridge")]
struct Args {
    /// External port that Claude Code connects to
    #[arg(long, default_value = "50041")]
    port: u16,

    /// Host address passed to the bridge process
    #[arg(long, default_value = "0.0.0.0")]
    host: String,

    /// Extra arguments forwarded to the bridge (e.g. --model)
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    extra_args: Vec<String>,
}

// ─── Constants ───────────────────────────────────────────────────────────────

const RATE_LIMIT_WINDOW_SECS: i64 = 5 * 3600;
const PREMIUM_USED_THRESHOLD: u64 = 297;
const BRIDGE_READY_TIMEOUT_SECS: u64 = 60;

// ─── Shared watchdog state ────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct RateLimitRecord {
    #[allow(dead_code)]
    limited_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

/// All mutable watchdog state behind a single async Mutex.
struct WatchdogState {
    rate_limits: HashMap<String, RateLimitRecord>,
    current_account: Option<String>,
    bridge_port: u16,
    host: String,
    extra_args: Vec<String>,
    bridge_ready_tx: watch::Sender<bool>,
    /// Kept here so restart_bridge can hand the same sender to a new monitor.
    event_tx: mpsc::Sender<RateLimitSignal>,
    /// Current bridge child process, used to kill it before restarting.
    bridge_child: Option<Child>,
}

type SharedState = Arc<Mutex<WatchdogState>>;

// ─── Event type ───────────────────────────────────────────────────────────────

/// Sent by the bridge monitor to the controller when a rate-limit is detected.
struct RateLimitSignal;

// ─── Bridge spawning ──────────────────────────────────────────────────────────

async fn spawn_bridge(bridge_port: u16, host: &str, extra_args: &[String]) -> Child {
    use std::process::Stdio;

    let mut cmd = Command::new("npx");
    cmd.args(["-y", "betahi-copilot-bridge@latest", "start"])
        .args(["--port", &bridge_port.to_string()])
        .args(["--host", host])
        .args(extra_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    cmd.spawn().expect("Failed to spawn bridge process")
}

// ─── Bridge monitor ───────────────────────────────────────────────────────────
// Waits for the bridge to start, checks it is still alive, then polls until
// it exits and signals bridge_ready=false.

async fn monitor_bridge_output(
    state: SharedState,
    bridge_ready_tx: watch::Sender<bool>,
    _event_tx: mpsc::Sender<RateLimitSignal>,
) {
    // Give bridge time to start up (npx download + init can take 10-15s)
    tokio::time::sleep(Duration::from_secs(15)).await;

    // Only signal ready if the child is still alive
    {
        let mut s = state.lock().await;
        if let Some(ref mut child) = s.bridge_child {
            match child.try_wait() {
                Ok(None) => {
                    let _ = bridge_ready_tx.send(true); // still running
                }
                _ => {
                    eprintln!("[watchdog] Bridge failed to start (already exited)");
                    let _ = bridge_ready_tx.send(false);
                    return;
                }
            }
        } else {
            // child was taken away (switching accounts), stop this monitor
            return;
        }
    }

    // Poll until the process exits or the child is taken away for a restart
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut s = state.lock().await;
        if let Some(ref mut child) = s.bridge_child {
            if let Ok(Some(_)) = child.try_wait() {
                eprintln!("[watchdog] Bridge process exited");
                let _ = bridge_ready_tx.send(false);
                return;
            }
        } else {
            // child was taken away by handle_rate_limit; let the new monitor take over
            return;
        }
    }
}

// ─── Controller ───────────────────────────────────────────────────────────────
// Single long-running task. Handles one event at a time — sequential, no cycle.

async fn run_controller(state: SharedState, mut event_rx: mpsc::Receiver<RateLimitSignal>) {
    while event_rx.recv().await.is_some() {
        handle_rate_limit(Arc::clone(&state)).await;
    }
}

// handle_rate_limit is called ONLY from run_controller.
// It does NOT spawn run_controller — that's what breaks the cycle.
async fn handle_rate_limit(state: SharedState) {
    let (bridge_port, host, extra_args, current_account, bridge_ready_tx, event_tx) = {
        let s = state.lock().await;
        (
            s.bridge_port,
            s.host.clone(),
            s.extra_args.clone(),
            s.current_account.clone(),
            s.bridge_ready_tx.clone(),
            s.event_tx.clone(),
        )
    };

    // Signal bridge is not ready while we switch
    let _ = bridge_ready_tx.send(false);

    // Record rate limit for current account
    if let Some(ref name) = current_account {
        let now = Utc::now();
        let record = RateLimitRecord {
            limited_at: now,
            expires_at: now + chrono::Duration::seconds(RATE_LIMIT_WINDOW_SECS),
        };
        eprintln!(
            "[watchdog] Marking '{}' as rate limited until {}",
            name,
            record.expires_at.format("%H:%M UTC")
        );
        state.lock().await.rate_limits.insert(name.clone(), record);
    }

    match find_best_account(&state).await {
        Some(account_name) => {
            eprintln!("[watchdog] Switching to account: {}", account_name);
            let store = load_store();
            if let Some(acc) = store.accounts.iter().find(|a| a.name == account_name) {
                write_token(&acc.token);
                let mut new_store = store;
                new_store.active = Some(account_name.clone());
                save_store(&new_store);
            }
            state.lock().await.current_account = Some(account_name);

            // Kill old bridge before starting a new one (prevents EADDRINUSE)
            let old_child = state.lock().await.bridge_child.take();
            if let Some(mut child) = old_child {
                let _ = child.kill().await;
                let _ = child.wait().await; // reap to avoid zombie
            }

            let child = spawn_bridge(bridge_port, &host, &extra_args).await;
            eprintln!("[watchdog] Bridge restarted on port {}", bridge_port);
            state.lock().await.bridge_child = Some(child);

            // Spawn a new monitor that watches via shared state
            tokio::spawn(monitor_bridge_output(Arc::clone(&state), bridge_ready_tx, event_tx));
        }
        None => {
            eprintln!("[watchdog] All accounts rate limited — returning friendly 429 to clients");
            // bridge_ready stays false; proxy returns friendly error
        }
    }
}

// ─── Account selection ────────────────────────────────────────────────────────

async fn find_best_account(state: &SharedState) -> Option<String> {
    let store = load_store();
    if store.accounts.is_empty() {
        return None;
    }

    let now = Utc::now();
    let (rate_limits, current) = {
        let s = state.lock().await;
        (s.rate_limits.clone(), s.current_account.clone())
    };

    let candidates: Vec<_> = store
        .accounts
        .iter()
        .filter(|acc| {
            if current.as_deref() == Some(&acc.name) {
                return false;
            }
            if let Some(record) = rate_limits.get(&acc.name) {
                if now < record.expires_at {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();

    if candidates.is_empty() {
        return None;
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    let mut handles = Vec::new();
    for acc in candidates {
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            let result = fetch_usage(&c, &acc.token).await;
            (acc, result)
        }));
    }

    let mut best_name: Option<String> = None;
    let mut best_remaining: u64 = 0;

    for handle in handles {
        if let Ok((acc, Ok(usage))) = handle.await {
            let prem = &usage.quota_snapshots.premium_interactions;
            let used = premium_used(prem);
            if used <= PREMIUM_USED_THRESHOLD && prem.remaining > best_remaining {
                best_remaining = prem.remaining;
                best_name = Some(acc.name.clone());
            }
        }
    }

    best_name
}

// ─── Friendly 429 response ────────────────────────────────────────────────────

fn all_rate_limited_response(state_snapshot: &WatchdogState) -> Response<Body> {
    let now = Utc::now();

    let mut records: Vec<(&String, &RateLimitRecord)> =
        state_snapshot.rate_limits.iter().collect();
    records.sort_by_key(|(_, r)| r.expires_at);

    let mut lines: Vec<String> = Vec::new();

    if let Some((name, record)) = records.first() {
        let secs_left = (record.expires_at - now).num_seconds().max(0);
        let h = secs_left / 3600;
        let m = (secs_left % 3600) / 60;
        let reset_time = record.expires_at.format("%H:%M UTC");
        lines.push(format!(
            "Next available: {} in {}h {}m (resets at {})",
            name, h, m, reset_time
        ));
    }

    let others: Vec<String> = records
        .iter()
        .skip(1)
        .map(|(name, record)| {
            let secs_left = (record.expires_at - now).num_seconds().max(0);
            let h = secs_left / 3600;
            let m = (secs_left % 3600) / 60;
            format!("{} in {}h {}m", name, h, m)
        })
        .collect();

    if !others.is_empty() {
        lines.push(format!("Other accounts: {}", others.join(", ")));
    }

    let detail = if lines.is_empty() {
        "No accounts configured.".to_string()
    } else {
        lines.join("\n")
    };

    let body = serde_json::json!({
        "type": "error",
        "error": {
            "type": "rate_limit_error",
            "message": format!("All Copilot accounts are rate limited.\n{}", detail)
        }
    });

    Response::builder()
        .status(StatusCode::TOO_MANY_REQUESTS)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

// ─── HTTP proxy handler ───────────────────────────────────────────────────────

#[derive(Clone)]
struct ProxyState {
    state: SharedState,
    bridge_ready_rx: watch::Receiver<bool>,
    event_tx: mpsc::Sender<RateLimitSignal>,
    proxy_client: reqwest::Client,
}

async fn handle_proxy(State(proxy): State<ProxyState>, req: Request<Body>) -> Response<Body> {
    let state = &proxy.state;

    // Pre-flight: if current account is locally rate-limited, check if all are
    {
        let s = state.lock().await;
        let now = Utc::now();
        let store = load_store();

        if let Some(ref name) = s.current_account {
            if let Some(record) = s.rate_limits.get(name) {
                if now < record.expires_at {
                    let all_limited = store.accounts.iter().all(|acc| {
                        s.rate_limits
                            .get(&acc.name)
                            .map(|r| now < r.expires_at)
                            .unwrap_or(false)
                    });
                    if all_limited {
                        return all_rate_limited_response(&s);
                    }
                    // A switch may be in progress — fall through to wait for bridge
                }
            }
        } else {
            return all_rate_limited_response(&s);
        }
    }

    // Wait for bridge to become ready
    let mut rx = proxy.bridge_ready_rx.clone();
    let ready = tokio::time::timeout(
        Duration::from_secs(BRIDGE_READY_TIMEOUT_SECS),
        async {
            loop {
                if *rx.borrow() {
                    return true;
                }
                if rx.changed().await.is_err() {
                    return false;
                }
                if *rx.borrow() {
                    return true;
                }
            }
        },
    )
    .await;

    match ready {
        Err(_) | Ok(false) => {
            let s = state.lock().await;
            let store = load_store();
            let now = Utc::now();
            let all_limited = store.accounts.iter().all(|acc| {
                s.rate_limits
                    .get(&acc.name)
                    .map(|r| now < r.expires_at)
                    .unwrap_or(false)
            });
            if all_limited {
                return all_rate_limited_response(&s);
            }
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"type":"error","error":{"type":"overloaded_error","message":"Bridge is restarting, please retry in a moment"}}"#,
                ))
                .unwrap();
        }
        Ok(true) => {}
    }

    // Forward request to bridge
    let bridge_port = state.lock().await.bridge_port;
    let (parts, body) = req.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let target_url = format!("http://127.0.0.1:{}{}", bridge_port, path_and_query);

    let body_bytes: Bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => Bytes::new(),
    };

    let mut req_builder = proxy
        .proxy_client
        .request(parts.method.clone(), &target_url);

    for (name, value) in parts.headers.iter() {
        if name == "host" {
            continue;
        }
        req_builder = req_builder.header(name, value);
    }
    req_builder = req_builder.body(body_bytes);

    let upstream_resp = match req_builder.send().await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[watchdog] Proxy forward error: {}", e);
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .body(Body::from(format!("Bridge unreachable: {}", e)))
                .unwrap();
        }
    };

    let status = upstream_resp.status();
    let resp_headers = upstream_resp.headers().clone();

    // 429: buffer to inspect body, then trigger account switch
    if status == StatusCode::TOO_MANY_REQUESTS {
        let resp_bytes = upstream_resp.bytes().await.unwrap_or_default();
        let body_str = std::str::from_utf8(&resp_bytes).unwrap_or_default();
        if body_str.contains("user_global_rate_limited") || body_str.contains("session limits") {
            eprintln!("[watchdog] 429 detected in response body, triggering account switch");
            // Use try_send: if the channel is already full a switch is in progress — discard duplicate
            let _ = proxy.event_tx.try_send(RateLimitSignal);
        }
        let mut builder = Response::builder().status(status);
        for (k, v) in &resp_headers {
            builder = builder.header(k, v);
        }
        return builder.body(Body::from(resp_bytes)).unwrap();
    }

    // For all other responses: stream back to client without buffering
    let stream = upstream_resp.bytes_stream();
    let mut builder = Response::builder().status(status);
    for (k, v) in &resp_headers {
        builder = builder.header(k, v);
    }
    builder
        .body(Body::from_stream(stream))
        .unwrap()
}

// ─── Main ─────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let args = Args::parse();

    let external_port = args.port;
    let bridge_port = external_port + 1;
    let host = args.host.clone();
    let extra_args = args.extra_args.clone();

    eprintln!(
        "[watchdog] Starting — external port: {}, bridge port: {}",
        external_port, bridge_port
    );

    let store = load_store();
    if store.accounts.is_empty() {
        eprintln!(
            "[watchdog] No accounts configured. Add accounts with `copilot-accounts` first."
        );
        std::process::exit(1);
    }

    let (bridge_ready_tx, bridge_ready_rx) = watch::channel(false);
    // capacity=1: if a switch is already queued, extra 429 signals are dropped
    let (event_tx, event_rx) = mpsc::channel::<RateLimitSignal>(1);

    let watchdog_state = Arc::new(Mutex::new(WatchdogState {
        rate_limits: HashMap::new(),
        current_account: store.active.clone(),
        bridge_port,
        host: host.clone(),
        extra_args: extra_args.clone(),
        bridge_ready_tx: bridge_ready_tx.clone(),
        event_tx: event_tx.clone(),
        bridge_child: None,
    }));

    // Pick best account at startup
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    let mut best_account = store.active.clone();
    let mut best_remaining: u64 = 0;

    for acc in &store.accounts {
        match fetch_usage(&client, &acc.token).await {
            Ok(usage) => {
                let prem = &usage.quota_snapshots.premium_interactions;
                let used = premium_used(prem);
                eprintln!(
                    "[watchdog] Account {}: premium {}/{} used",
                    acc.name, used, prem.entitlement
                );
                if used <= PREMIUM_USED_THRESHOLD && prem.remaining > best_remaining {
                    best_remaining = prem.remaining;
                    best_account = Some(acc.name.clone());
                }
            }
            Err(e) => eprintln!("[watchdog] Could not fetch usage for {}: {}", acc.name, e),
        }
    }

    if let Some(ref name) = best_account {
        if let Some(acc) = store.accounts.iter().find(|a| &a.name == name) {
            write_token(&acc.token);
            let mut new_store = load_store();
            new_store.active = Some(name.clone());
            save_store(&new_store);
            eprintln!("[watchdog] Starting with account: {}", name);
        }
        watchdog_state.lock().await.current_account = best_account.clone();
    } else {
        eprintln!("[watchdog] Warning: no account found under threshold, starting anyway.");
    }

    // Spawn bridge and store the child handle in state
    let child = spawn_bridge(bridge_port, &host, &extra_args).await;
    watchdog_state.lock().await.bridge_child = Some(child);

    // Start single controller (runs for the lifetime of the process)
    let state_for_ctrl = Arc::clone(&watchdog_state);
    tokio::spawn(run_controller(state_for_ctrl, event_rx));

    // Start bridge monitor (watches via shared state, no child arg needed)
    tokio::spawn(monitor_bridge_output(Arc::clone(&watchdog_state), bridge_ready_tx, event_tx.clone()));

    // Build proxy
    let proxy_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .expect("Failed to build proxy HTTP client");

    let proxy_state = ProxyState {
        state: Arc::clone(&watchdog_state),
        bridge_ready_rx,
        event_tx,
        proxy_client,
    };

    let app = Router::new()
        .route("/", any(handle_proxy))
        .route("/*path", any(handle_proxy))
        .with_state(proxy_state);

    let bind_addr = format!("0.0.0.0:{}", external_port);
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .expect("Failed to bind proxy listener");

    eprintln!(
        "[watchdog] Proxy listening on http://{} → bridge on http://127.0.0.1:{}",
        bind_addr, bridge_port
    );
    eprintln!(
        "[watchdog] Set ANTHROPIC_BASE_URL=http://127.0.0.1:{} in Claude Code",
        external_port
    );

    axum::serve(listener, app).await.expect("Proxy server error");
}
