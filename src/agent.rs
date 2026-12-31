//! Lightweight reverse-tunnel Agent hub & client (`oci-pilot agent`).
//!
//! Architecture:
//! - Agents connect outbound over standard HTTP/HTTPS (long-poll + heartbeat), so they work behind
//!   NAT, firewalls, Nginx/Caddy, and Cloudflare Tunnels without exposing any inbound port on the VPS,
//!   and automatically reconnect within seconds if the VPS rotates its public IP.
//! - Provides three capabilities:
//!   1. Real-time host telemetry (CPU, RAM, disk, network bytes, uptime, public IP).
//!   2. Per-account reverse HTTP proxy: OCI API requests for an account (unless `agent_proxy_off`)
//!      are forwarded through that account's online agent (native region IP, automatic fallback to direct).
//!   3. Remote shell command execution (`POST /api/agents/{id}/exec`) for server control & SSH key repair.

use crate::api::{ApiError, ApiResult, AppState, save};
use crate::config::AgentNodeConfig;
use anyhow::{Context, Result, anyhow};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock, mpsc, oneshot};
use uuid::Uuid;

// ============================================================
// Wire types
// ============================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentMetrics {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub public_ip: Option<String>,
    pub cpu_pct: f32,
    pub mem_used_mb: u64,
    pub mem_total_mb: u64,
    pub disk_used_gb: f32,
    pub disk_total_gb: f32,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    pub uptime_sec: u64,
    pub version: String,
    /// OCID from the instance metadata service; None off OCI or with an older agent.
    #[serde(default)]
    pub instance_id: Option<String>,
    /// Started with --no-exec.
    #[serde(default)]
    pub exec_off: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentTask {
    HttpProxy {
        req_id: String,
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<String>,
    },
    Exec {
        req_id: String,
        command: String,
        timeout_sec: u64,
    },
}

impl AgentTask {
    fn req_id(&self) -> &str {
        match self {
            AgentTask::HttpProxy { req_id, .. } | AgentTask::Exec { req_id, .. } => req_id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentTaskResult {
    HttpProxy {
        status: u16,
        body: String,
        #[serde(default)]
        next_page: Option<String>,
        #[serde(default)]
        retry_after: Option<u64>,
        error: Option<String>,
    },
    Exec {
        exit_code: i32,
        stdout: String,
        stderr: String,
        duration_ms: u64,
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentView {
    pub id: String,
    pub name: String,
    pub account_id: Option<String>,
    pub account_name: Option<String>,
    pub created_at: String,
    pub online: bool,
    pub last_seen_at: Option<String>,
    pub metrics: Option<AgentMetrics>,
    pub instance_id: Option<String>,
    /// Older than this panel: 「更新」 is offered.
    pub outdated: bool,
}

// ============================================================
// Server-side AgentHub (global singleton, like cache/automation)
// ============================================================

struct LiveAgent {
    account_id: Option<String>,
    last_seen: Instant,
    last_seen_iso: String,
    metrics: AgentMetrics,
    tx: mpsc::Sender<AgentTask>,
    rx: Arc<Mutex<mpsc::Receiver<AgentTask>>>,
}

pub struct AgentHub {
    live: RwLock<HashMap<String, LiveAgent>>,
    /// req_id -> (agent that must answer, waiting caller)
    pending: Mutex<HashMap<String, (String, oneshot::Sender<AgentTaskResult>)>>,
}

static HUB: OnceLock<AgentHub> = OnceLock::new();

pub fn hub() -> &'static AgentHub {
    HUB.get_or_init(|| AgentHub {
        live: RwLock::new(HashMap::new()),
        pending: Mutex::new(HashMap::new()),
    })
}

const ONLINE_WINDOW: Duration = Duration::from_secs(35);

impl AgentHub {
    async fn upsert_heartbeat(&self, agent_id: &str, account_id: Option<String>, metrics: AgentMetrics) {
        let now = Instant::now();
        let iso = Utc::now().to_rfc3339();
        let mut map = self.live.write().await;
        if let Some(a) = map.get_mut(agent_id) {
            a.account_id = account_id;
            a.last_seen = now;
            a.last_seen_iso = iso;
            a.metrics = metrics;
        } else {
            let (tx, rx) = mpsc::channel(32);
            map.insert(
                agent_id.to_string(),
                LiveAgent {
                    account_id,
                    last_seen: now,
                    last_seen_iso: iso,
                    metrics,
                    tx,
                    rx: Arc::new(Mutex::new(rx)),
                },
            );
        }
    }

    async fn poll_receiver(&self, agent_id: &str, account_id: Option<String>) -> Arc<Mutex<mpsc::Receiver<AgentTask>>> {
        let mut map = self.live.write().await;
        let now = Instant::now();
        let iso = Utc::now().to_rfc3339();
        if let Some(a) = map.get_mut(agent_id) {
            a.last_seen = now;
            a.last_seen_iso = iso;
            return a.rx.clone();
        }
        let (tx, rx) = mpsc::channel(32);
        let rx = Arc::new(Mutex::new(rx));
        map.insert(
            agent_id.to_string(),
            LiveAgent {
                account_id,
                last_seen: now,
                last_seen_iso: iso,
                metrics: AgentMetrics::default(),
                tx,
                rx: rx.clone(),
            },
        );
        rx
    }

    async fn dispatch(&self, agent_id: &str, task: AgentTask, timeout: Duration) -> Result<AgentTaskResult> {
        struct PendingGuard<'a> {
            pending: &'a Mutex<HashMap<String, (String, oneshot::Sender<AgentTaskResult>)>>,
            req_id: Option<String>,
        }
        impl Drop for PendingGuard<'_> {
            fn drop(&mut self) {
                if let Some(id) = self.req_id.take() {
                    if let Ok(mut map) = self.pending.try_lock() {
                        map.remove(&id);
                    } else {
                        let id2 = id.clone();
                        tokio::spawn(async move {
                            hub().pending.lock().await.remove(&id2);
                        });
                    }
                }
            }
        }
        let req_id = task.req_id().to_string();
        let tx = {
            let map = self.live.read().await;
            let a = map.get(agent_id).ok_or_else(|| anyhow!("Agent 不在线"))?;
            if a.last_seen.elapsed() > ONLINE_WINDOW {
                return Err(anyhow!("Agent 已离线"));
            }
            a.tx.clone()
        };
        let (res_tx, res_rx) = oneshot::channel();
        self.pending.lock().await.insert(req_id.clone(), (agent_id.to_string(), res_tx));
        let mut guard = PendingGuard { pending: &self.pending, req_id: Some(req_id.clone()) };
        if tx.send(task).await.is_err() {
            return Err(anyhow!("发送任务到 Agent 失败"));
        }
        match tokio::time::timeout(timeout, res_rx).await {
            Ok(Ok(res)) => {
                guard.req_id = None;
                Ok(res)
            }
            Ok(Err(_)) => Err(anyhow!("Agent 连接中断")),
            Err(_) => Err(anyhow!("Agent 执行超时")),
        }
    }

    /// Deliver a result, but only from the agent the task was sent to.
    async fn complete(&self, agent_id: &str, req_id: &str, result: AgentTaskResult) {
        let mut pending = self.pending.lock().await;
        if pending.get(req_id).is_some_and(|(owner, _)| owner == agent_id)
            && let Some((_, tx)) = pending.remove(req_id)
        {
            let _ = tx.send(result);
        }
    }

    /// The online machine that carries this account's API calls: (agent id, public IP, is the chosen one).
    pub async fn exit_for(&self, account_id: &str, chosen: Option<&str>) -> Option<(String, String, bool)> {
        let map = self.live.read().await;
        let (id, a) = pick_exit(&map, account_id, chosen)?;
        let ip = a.metrics.public_ip.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "在线".into());
        Some((id.clone(), ip, chosen.is_none_or(|c| a.is(id, c))))
    }

    /// Find an online agent bound to `account_id` and forward an HTTP request through it.
    /// Returns `None` if no online agent exists for that account (caller falls back to direct).
    pub async fn proxy_for_account(
        &self,
        account_id: &str,
        chosen: Option<&str>,
        method: &str,
        url: &str,
        headers: Vec<(String, String)>,
        body: Option<String>,
    ) -> Option<Result<(u16, String, Option<String>, Option<u64>)>> {
        let agent_id = {
            let map = self.live.read().await;
            pick_exit(&map, account_id, chosen).map(|(id, _)| id.clone())
        }?;
        let req_id = Uuid::new_v4().to_string();
        let task = AgentTask::HttpProxy {
            req_id,
            method: method.to_string(),
            url: url.to_string(),
            headers,
            body,
        };
        // Reads can be repeated another way, so they do not wait long for a silent agent.
        let wait = Duration::from_secs(if method == "GET" { 12 } else { 40 });
        let started = Instant::now();
        let res = self.dispatch(&agent_id, task, wait).await;
        if res.is_err() && started.elapsed() >= wait {
            self.mark_silent(&agent_id, started).await;
        }
        match res {
            Ok(AgentTaskResult::HttpProxy { status, body, next_page, retry_after, error }) => {
                if let Some(err) = error {
                    Some(Err(anyhow!("Agent 代理请求失败: {}", err)))
                } else {
                    Some(Ok((status, body, next_page, retry_after)))
                }
            }
            Ok(_) => Some(Err(anyhow!("Agent 返回类型不匹配"))),
            Err(e) => Some(Err(e)),
        }
    }

    /// Treat an agent that did not answer as offline until it is heard from again, so that the
    /// next requests do not wait for it too.
    async fn mark_silent(&self, agent_id: &str, since: Instant) {
        if let Some(a) = self.live.write().await.get_mut(agent_id)
            && a.last_seen < since
            && let Some(t) = Instant::now().checked_sub(ONLINE_WINDOW + Duration::from_secs(1))
        {
            a.last_seen = t;
        }
    }

    pub async fn remove(&self, agent_id: &str) {
        self.live.write().await.remove(agent_id);
    }
}

// ============================================================
// Axum Routes: Public (agent-token authenticated) + Admin (panel-authenticated)
// ============================================================

pub fn agent_protocol_routes() -> Router<AppState> {
    Router::new()
        .route("/agent/heartbeat", post(agent_heartbeat))
        .route("/agent/poll", get(agent_poll))
        .route("/agent/result/{req_id}", post(agent_result))
}

pub fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/agents", get(list_agents).post(create_agent))
        .route("/agents/{id}", delete(delete_agent))
        .route("/agents/{id}/exec", post(exec_on_agent))
        .route("/agents/{id}/update", post(update_agent))
        .route("/agents/by-ip/{ip}/metrics", get(metrics_by_ip))
}

async fn authenticate_agent(state: &AppState, headers: &HeaderMap) -> Option<AgentNodeConfig> {
    let tok = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)?;
    if tok.is_empty() {
        return None;
    }
    let cfg = state.config.read().await;
    cfg.agents
        .iter()
        .find(|a| crate::crypto::constant_eq(a.token.as_bytes(), tok.as_bytes()))
        .cloned()
}

async fn agent_heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut metrics): Json<AgentMetrics>,
) -> Response {
    let Some(node) = authenticate_agent(&state, &headers).await else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "invalid agent token" }))).into_response();
    };
    // Prevent a compromised agent from claiming another node's or another account's instance_id.
    if let Some(iid) = metrics.instance_id.clone() {
        let valid_ocid = iid.starts_with("ocid1.instance.")
            && iid.len() <= 160
            && iid.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        let owner_conflict = crate::patrol::machine(&iid)
            .is_some_and(|m| node.account_id.as_deref().is_some_and(|acc| m.account_id != acc));
        let already_bound = node.instance_id.as_deref().is_some_and(|cur| cur != iid);
        if !valid_ocid || owner_conflict || already_bound {
            metrics.instance_id = node.instance_id.clone();
        } else if node.instance_id.is_none() {
            let mut cfg = state.config.write().await;
            let claimed_by_other = cfg
                .agents
                .iter()
                .any(|n| n.id != node.id && n.instance_id.as_deref() == Some(iid.as_str()));
            if claimed_by_other {
                metrics.instance_id = None;
            } else if let Some(n) = cfg.agents.iter_mut().find(|n| n.id == node.id) {
                n.instance_id = Some(iid);
                let _ = save(&state, &cfg).await;
            }
        }
    }
    crate::agent_history::record(&node.id, &metrics);
    hub().upsert_heartbeat(&node.id, node.account_id, metrics).await;
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

static SHUTDOWN: OnceLock<tokio::sync::watch::Sender<bool>> = OnceLock::new();

fn shutdown_tx() -> &'static tokio::sync::watch::Sender<bool> {
    SHUTDOWN.get_or_init(|| tokio::sync::watch::channel(false).0)
}

/// Wake all in-flight 25s agent long-polls immediately so graceful shutdown finishes within Docker's stop window.
pub fn begin_shutdown() {
    // send_replace updates the stored value even when zero receivers are currently subscribed,
    // so a poll arriving during the initial flush immediately observes true instead of hanging 25s.
    shutdown_tx().send_replace(true);
}

async fn agent_poll(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(node) = authenticate_agent(&state, &headers).await else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "invalid agent token" }))).into_response();
    };
    let mut shut = shutdown_tx().subscribe();
    if *shut.borrow() {
        return StatusCode::NO_CONTENT.into_response();
    }
    let rx = hub().poll_receiver(&node.id, node.account_id).await;
    let mut guard = rx.lock().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    loop {
        tokio::select! {
            _ = shut.changed() => return StatusCode::NO_CONTENT.into_response(),
            res = tokio::time::timeout_at(deadline, guard.recv()) => match res {
                // A task whose caller already gave up (timed out) must not run late: a queued
                // `reboot` or proxied LaunchInstance executing minutes afterwards is worse than none.
                Ok(Some(task)) if !hub().pending.lock().await.contains_key(task.req_id()) => continue,
                Ok(Some(task)) => return (StatusCode::OK, Json(task)).into_response(),
                _ => return StatusCode::NO_CONTENT.into_response(),
            }
        }
    }
}

async fn agent_result(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(req_id): Path<String>,
    Json(result): Json<AgentTaskResult>,
) -> Response {
    let Some(node) = authenticate_agent(&state, &headers).await else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "invalid agent token" }))).into_response();
    };
    hub().complete(&node.id, &req_id, result).await;
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

async fn list_agents(State(state): State<AppState>) -> ApiResult<Vec<AgentView>> {
    let (nodes, acc_names): (Vec<AgentNodeConfig>, HashMap<String, String>) = {
        let cfg = state.config.read().await;
        let names = cfg.accounts.iter().map(|a| (a.id.clone(), a.label())).collect();
        (cfg.agents.clone(), names)
    };
    let live = hub().live.read().await;
    let out = nodes
        .into_iter()
        .map(|n| {
            let l = live.get(&n.id);
            let seen_id = n.id.clone();
            let online = l.map(|x| x.last_seen.elapsed() <= ONLINE_WINDOW).unwrap_or(false);
            AgentView {
                id: n.id,
                name: n.name,
                account_name: n.account_id.as_ref().and_then(|id| acc_names.get(id).cloned()),
                account_id: n.account_id,
                created_at: n.created_at,
                instance_id: l.and_then(|x| x.metrics.instance_id.clone()).or(n.instance_id),
                online,
                outdated: l.is_some_and(|x| outdated(&x.metrics)),
                // Remembered across panel restarts.
                last_seen_at: l.map(|x| x.last_seen_iso.clone()).or_else(|| {
                    let t = crate::patrol::read(|m| m.agents.get(&seen_id).map(|a| a.seen)).filter(|t| *t > 0)?;
                    chrono::DateTime::from_timestamp(t, 0).map(|d| d.to_rfc3339())
                }),
                metrics: l.map(|x| x.metrics.clone()),
            }
        })
        .collect();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct CreateAgentReq {
    name: String,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    server_url: Option<String>,
    /// Install on this instance: reuses its node instead of adding another.
    #[serde(default)]
    instance_id: Option<String>,
    /// false = the agent is installed with --no-exec (no remote shell from the panel)
    #[serde(default = "yes")]
    allow_exec: bool,
}

fn yes() -> bool {
    true
}

/// Fetch the program (this panel's version if it is released, else the latest) and swap it in only
/// after it has proved to run. Expects $ARCH.
fn download_script() -> String {
    format!(
        r#"R=https://github.com/xirichuyi/oci-pilot/releases
T=$(mktemp -d /tmp/oci-pilot-XXXXXX)
curl -fsSL "$R/download/v{version}/oci-pilot-linux-$ARCH.tar.gz" -o "$T/p.tgz" || curl -fsSL "$R/latest/download/oci-pilot-linux-$ARCH.tar.gz" -o "$T/p.tgz"
tar -xzf "$T/p.tgz" -C "$T" oci-pilot
chmod 755 "$T/oci-pilot"
"$T/oci-pilot" --version
mv -f "$T/oci-pilot" /usr/local/bin/oci-pilot
rm -f "$T/p.tgz"; rmdir "$T"
"#,
        version = env!("CARGO_PKG_VERSION")
    )
}

/// Replace the program of a running agent. The restart is left to systemd a moment later, because it
/// also ends the shell this runs in.
fn update_script() -> String {
    format!(
        r#"set -e
ARCH=$(uname -m | sed 's/x86_64/amd64/;s/aarch64/arm64/')
{}systemd-run --collect --on-active=2 systemctl restart oci-pilot-agent
echo OCIPILOT_UPDATED
"#,
        download_script()
    )
}

/// Stop and remove an agent whose node was deleted, so it does not knock forever.
const UNINSTALL: &str = "systemd-run --collect --on-active=2 sh -c 'systemctl disable --now oci-pilot-agent; rm -f /etc/systemd/system/oci-pilot-agent.service; systemctl daemon-reload'";

fn outdated(m: &AgentMetrics) -> bool {
    !m.version.is_empty() && crate::updater::is_newer(env!("CARGO_PKG_VERSION"), &m.version)
}

/// Agents online now that run an older version: (id, accepts commands).
pub async fn outdated_agents() -> Vec<String> {
    let live = hub().live.read().await;
    live.iter().filter(|(_, a)| a.last_seen.elapsed() <= ONLINE_WINDOW && outdated(&a.metrics)).map(|(id, _)| id.clone()).collect()
}

async fn update_agent(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let node = state.config.read().await.agents.iter().find(|a| a.id == id).cloned().ok_or_else(|| anyhow!("节点不存在"))?;
    let (exec_off, before) = match hub().live.read().await.get(&id) {
        Some(a) if a.last_seen.elapsed() <= ONLINE_WINDOW => (a.metrics.exec_off, a.metrics.version.clone()),
        _ => return Err(ApiError(anyhow!("「{}」不在线，上线后才能更新", node.name))),
    };
    if exec_off {
        return Err(ApiError(anyhow!("「{}」安装时关闭了远程命令，不能从面板更新；请在机器上重新运行一次安装命令", node.name)));
    }
    let (code, out, err) = hub().exec(&id, &update_script(), 75).await?;
    if code != 0 || !out.contains("OCIPILOT_UPDATED") {
        return Err(ApiError(anyhow!("更新没有成功（退出码 {}）：{}", code, crate::remote::tail(&format!("{}\n{}", out, err), 300))));
    }
    Ok(Json(json!({ "ok": true, "from": before })))
}

/// Shell script that installs the agent binary and a systemd unit, then starts it (run as root).
pub fn install_script(server: &str, token: &str, allow_exec: bool) -> String {
    let no_exec = if allow_exec { "" } else { " --no-exec" };
    let download = download_script();
    format!(
        r#"set -e
need() {{ command -v "$1" >/dev/null 2>&1; }}
if ! need curl || ! need tar; then
  if need apt-get; then apt-get update -qq && apt-get install -y -qq curl tar >/dev/null
  elif need dnf; then dnf install -y -q curl tar
  elif need yum; then yum install -y -q curl tar
  elif need apk; then apk add --no-cache curl tar
  fi
fi
ARCH=$(uname -m | sed 's/x86_64/amd64/;s/aarch64/arm64/')
{download}cat >/etc/systemd/system/oci-pilot-agent.service <<'UNIT'
[Unit]
Description=OCI Pilot Agent
After=network-online.target
Wants=network-online.target
[Service]
ExecStart=/usr/local/bin/oci-pilot agent --server {server} --token {token}{no_exec}
Restart=always
RestartSec=5
[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload
systemctl enable oci-pilot-agent >/dev/null 2>&1
systemctl restart oci-pilot-agent
echo "agent installed"
"#
    )
}

/// Check that a panel URL is syntactically safe for shell/systemd interpolation.
fn safe_panel_url(raw: &str) -> Result<String> {
    let s = raw.trim().trim_end_matches('/');
    anyhow::ensure!(!s.is_empty(), "缺少面板地址");
    anyhow::ensure!(s.len() <= 200, "面板地址过长");
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .ok_or_else(|| anyhow!("面板地址要以 http:// 或 https:// 开头"))?;
    anyhow::ensure!(!rest.is_empty(), "面板地址缺少主机名");
    anyhow::ensure!(
        rest.bytes().all(|b| b.is_ascii_alphanumeric() || b".:-/_[]".contains(&b)) && !rest.starts_with('/'),
        "面板地址包含非法字符"
    );
    Ok(s.to_string())
}

/// The panel URL an agent should call home to; refuses addresses a remote machine cannot reach.
pub fn public_server_url(raw: Option<&str>) -> Result<String> {
    let s = safe_panel_url(raw.unwrap_or(""))?;
    let host = s.split("://").nth(1).unwrap_or("").split(['/', ':']).next().unwrap_or("");
    let private = host.is_empty()
        || host == "localhost"
        || host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
        || (host.starts_with("172.") && host.split('.').nth(1).and_then(|x| x.parse::<u8>().ok()).is_some_and(|x| (16..=31).contains(&x)));
    anyhow::ensure!(!private, "当前用内网地址（{}）打开面板，服务器连不回来；请用公网地址打开面板后再操作", s);
    Ok(s)
}

/// Reuse the node that last reported from `ip` (so a reinstalled machine keeps its entry),
/// otherwise register a new one bound to `account_id`.
pub async fn ensure_node(state: &AppState, name: &str, account_id: &str, instance_id: &str, ip: &str) -> Result<AgentNodeConfig> {
    let live = hub().live.read().await.iter().find(|(_, a)| a.runs_on(instance_id, ip)).map(|(id, _)| id.clone());
    let mut cfg = state.config.write().await;
    let at = cfg
        .agents
        .iter()
        .position(|n| live.as_ref() == Some(&n.id))
        .or_else(|| cfg.agents.iter().position(|n| n.instance_id.as_deref() == Some(instance_id)));
    let node = match at {
        Some(i) => {
            cfg.agents[i].instance_id = Some(instance_id.to_string());
            cfg.agents[i].account_id.get_or_insert_with(|| account_id.to_string());
            cfg.agents[i].clone()
        }
        None => {
            let n = AgentNodeConfig {
                id: Uuid::new_v4().to_string(),
                name: name.to_string(),
                account_id: Some(account_id.to_string()),
                token: hex::encode(crate::crypto::random_bytes::<24>()),
                created_at: Utc::now().to_rfc3339(),
                instance_id: Some(instance_id.to_string()),
            };
            cfg.agents.push(n.clone());
            n
        }
    };
    save(state, &cfg).await?;
    Ok(node)
}

/// The chosen machine if it is online, else another online one of the same account. Always the
/// same one for the same set, so that an account does not keep changing its IP.
fn pick_exit<'a>(map: &'a HashMap<String, LiveAgent>, account_id: &str, chosen: Option<&str>) -> Option<(&'a String, &'a LiveAgent)> {
    map.iter()
        .filter(|(_, a)| a.account_id.as_deref() == Some(account_id) && a.last_seen.elapsed() <= ONLINE_WINDOW)
        .min_by_key(|(id, a)| (!chosen.is_some_and(|c| a.is(id, c)), id.as_str()))
}

impl LiveAgent {
    /// Is it the machine meant by `exit_via` (an instance OCID or an agent id)?
    fn is(&self, id: &str, chosen: &str) -> bool {
        id == chosen || self.metrics.instance_id.as_deref() == Some(chosen)
    }

    /// Is this the agent on that instance? The OCID it reports decides; the public IP is only
    /// used for agents that report none, since IPs move between machines.
    fn runs_on(&self, instance_id: &str, ip: &str) -> bool {
        match self.metrics.instance_id.as_deref() {
            Some(i) => i == instance_id,
            None => !ip.is_empty() && self.metrics.public_ip.as_deref() == Some(ip),
        }
    }
}

impl AgentHub {
    /// Online agent on this instance.
    pub async fn online_for(&self, instance_id: &str, ip: &str) -> Option<String> {
        let map = self.live.read().await;
        map.iter().find(|(_, a)| a.runs_on(instance_id, ip) && a.last_seen.elapsed() <= ONLINE_WINDOW).map(|(id, _)| id.clone())
    }

    /// Same, but only one that accepts commands.
    pub async fn exec_agent_for(&self, instance_id: &str, ip: &str) -> Option<String> {
        let map = self.live.read().await;
        map.iter()
            .find(|(_, a)| !a.metrics.exec_off && a.runs_on(instance_id, ip) && a.last_seen.elapsed() <= ONLINE_WINDOW)
            .map(|(id, _)| id.clone())
    }

    pub async fn is_online(&self, agent_id: &str) -> bool {
        self.live.read().await.get(agent_id).is_some_and(|a| a.last_seen.elapsed() <= ONLINE_WINDOW)
    }

    /// Run a shell command as root on an agent: (exit code, stdout, stderr).
    pub async fn exec(&self, agent_id: &str, command: &str, timeout_sec: u64) -> Result<(i32, String, String)> {
        let task = AgentTask::Exec { req_id: Uuid::new_v4().to_string(), command: command.to_string(), timeout_sec };
        match self.dispatch(agent_id, task, Duration::from_secs(timeout_sec + 10)).await? {
            AgentTaskResult::Exec { error: Some(e), .. } => Err(anyhow!(e)),
            AgentTaskResult::Exec { exit_code, stdout, stderr, .. } => Ok((exit_code, stdout, stderr)),
            _ => Err(anyhow!("Agent 返回类型错误")),
        }
    }
}

#[derive(Deserialize)]
struct MetricsQ {
    #[serde(default)]
    instance: String,
    #[serde(default = "d_range")]
    range: String,
}
fn d_range() -> String {
    "24h".into()
}

/// Monitoring for an instance from the agent on it (matched by OCID, or by public IP for agents that report none): live values,
/// history, and the 7-day P95 that Oracle's idle reclaim rule looks at.
async fn metrics_by_ip(State(state): State<AppState>, Path(ip): Path<String>, Query(q): Query<MetricsQ>) -> ApiResult<Value> {
    let (id, online, last_seen, m) = {
        let live = hub().live.read().await;
        match live.iter().filter(|(_, a)| a.runs_on(&q.instance, &ip)).max_by_key(|(_, a)| a.last_seen) {
            Some((id, a)) => (id.clone(), a.last_seen.elapsed() <= ONLINE_WINDOW, a.last_seen_iso.clone(), a.metrics.clone()),
            None => return Ok(Json(json!({ "agent": null }))),
        }
    };
    let name = state.config.read().await.agents.iter().find(|n| n.id == id).map(|n| n.name.clone()).unwrap_or_default();
    let (secs, step) = match q.range.as_str() {
        "1h" => (3600, 60),
        "6h" => (6 * 3600, 60),
        "7d" | "30d" => (7 * 86400, 1800),
        _ => (86400, 300),
    };
    let now = Utc::now().timestamp();
    let pts = crate::agent_history::query(&id, now - secs, step);
    let week = crate::agent_history::query(&id, now - 7 * 86400, 60);
    let mut cpu: Vec<f32> = week.iter().map(|s| s.cpu).collect();
    let mut mem: Vec<f32> = week.iter().map(|s| s.mem).collect();
    let line = |f: fn(&crate::agent_history::Sample) -> f64| pts.iter().map(|s| json!([s.t, f(s)])).collect::<Vec<_>>();
    Ok(Json(json!({
        "agent": { "id": id, "name": name, "online": online, "last_seen_at": last_seen, "metrics": m },
        "interval_sec": step,
        "cpu": line(|s| s.cpu as f64),
        "memory": line(|s| s.mem as f64),
        "disk": line(|s| s.disk as f64),
        "net_in": line(|s| s.rx),
        "net_out": line(|s| s.tx),
        "week": {
            "hours": week.len() as f64 / 60.0,
            "cpu_p95": crate::agent_history::p95(&mut cpu),
            "mem_p95": crate::agent_history::p95(&mut mem),
        },
    })))
}

async fn create_agent(State(state): State<AppState>, Json(req): Json<CreateAgentReq>) -> ApiResult<Value> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError(anyhow!("节点名称不能为空")));
    }
    let account_id = req.account_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let node = match (&req.instance_id, &account_id) {
        (Some(iid), Some(acc)) if iid.starts_with("ocid1.instance.") => ensure_node(&state, &name, acc, iid, "").await?,
        _ => {
            let n = AgentNodeConfig {
                id: Uuid::new_v4().to_string(),
                name: name.clone(),
                account_id: account_id.clone(),
                token: hex::encode(crate::crypto::random_bytes::<24>()),
                created_at: Utc::now().to_rfc3339(),
                instance_id: None,
            };
            let mut cfg = state.config.write().await;
            cfg.agents.push(n.clone());
            save(&state, &cfg).await?;
            n
        }
    };
    let token = node.token.clone();
    let srv_owned = match req.server_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => safe_panel_url(raw)?,
        None => "https://YOUR_PANEL_URL".to_string(),
    };
    let srv = srv_owned.as_str();
    let no_exec = if req.allow_exec { "" } else { " --no-exec" };
    let run_cmd = format!("oci-pilot agent --server '{}' --token '{}'{}", srv, token, no_exec);
    let install_cmd = format!("bash <<'OCIPILOT'\n{}OCIPILOT", install_script(srv, &token, req.allow_exec));
    let cloud_init = format!("#!/bin/bash\n{}", install_script(srv, &token, req.allow_exec));
    Ok(Json(json!({
        "id": node.id,
        "name": node.name,
        "account_id": node.account_id,
        "token": token,
        "run_cmd": run_cmd,
        "install_cmd": install_cmd,
        "cloud_init": cloud_init,
    })))
}

/// Forget everything kept in memory and on disk about a node that is no longer in the config.
pub async fn drop_node(id: &str) {
    hub().remove(id).await;
    crate::agent_history::forget(id);
    crate::patrol::update(|m| m.agents.remove(id));
}

async fn delete_agent(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    // While it still answers, let it take itself off the machine.
    let exec = hub().live.read().await.get(&id).is_some_and(|a| !a.metrics.exec_off && a.last_seen.elapsed() <= ONLINE_WINDOW);
    let uninstalled = exec && matches!(hub().exec(&id, UNINSTALL, 10).await, Ok((0, ..)));
    {
        let mut cfg = state.config.write().await;
        cfg.agents.retain(|a| a.id != id);
        for a in cfg.accounts.iter_mut().filter(|a| a.exit_via.as_deref() == Some(id.as_str())) {
            a.exit_via = None;
        }
        save(&state, &cfg).await?;
    }
    drop_node(&id).await;
    Ok(Json(json!({ "ok": true, "uninstalled": uninstalled })))
}

#[derive(Deserialize)]
struct ExecReq {
    command: String,
    #[serde(default = "default_exec_timeout")]
    timeout_sec: u64,
}
fn default_exec_timeout() -> u64 {
    30
}

async fn exec_on_agent(Path(id): Path<String>, Json(req): Json<ExecReq>) -> ApiResult<Value> {
    let cmd = req.command.trim().to_string();
    if cmd.is_empty() {
        return Err(ApiError(anyhow!("命令不能为空")));
    }
    let timeout_sec = req.timeout_sec.clamp(3, 180);
    let task = AgentTask::Exec {
        req_id: Uuid::new_v4().to_string(),
        command: cmd,
        timeout_sec,
    };
    match hub().dispatch(&id, task, Duration::from_secs(timeout_sec + 10)).await? {
        AgentTaskResult::Exec {
            exit_code,
            stdout,
            stderr,
            duration_ms,
            error,
        } => Ok(Json(json!({
            "exit_code": exit_code,
            "stdout": stdout,
            "stderr": stderr,
            "duration_ms": duration_ms,
            "error": error,
        }))),
        _ => Err(ApiError(anyhow!("Agent 返回类型错误"))),
    }
}

// ============================================================
// Agent Client (`oci-pilot agent --server <URL> --token <TOKEN>`)
// ============================================================

pub async fn run_agent(server: String, token: String, no_exec: bool) -> Result<()> {
    let base = server.trim().trim_end_matches('/').to_string();
    let auth = format!("Bearer {}", token.trim());
    let poll_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(35))
        .build()
        .context("build agent poll client")?;
    let proxy_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("build agent proxy client")?;

    tracing::info!("OCI Pilot Agent starting -> {}", base);

    // 1. Heartbeat loop
    {
        let base = base.clone();
        let auth = auth.clone();
        let http = proxy_http.clone();
        tokio::spawn(async move {
            let mut cached_ip: Option<String> = None;
            let mut ip_tick: u64 = 0;
            let mut instance_id: Option<String> = None;
            loop {
                if instance_id.is_none() && ip_tick < 5 {
                    instance_id = own_instance_id().await;
                }
                if (ip_tick.is_multiple_of(30) || cached_ip.is_none())
                    && let Ok(r) = http.get("https://api.ipify.org").timeout(Duration::from_secs(5)).send().await
                    && let Ok(ip) = r.text().await
                    && !ip.trim().is_empty()
                {
                    cached_ip = Some(ip.trim().to_string());
                }
                ip_tick = ip_tick.wrapping_add(1);
                let metrics = AgentMetrics { instance_id: instance_id.clone(), exec_off: no_exec, ..collect_metrics(cached_ip.clone()).await };
                let _ = http
                    .post(format!("{}/api/agent/heartbeat", base))
                    .header("Authorization", &auth)
                    .json(&metrics)
                    .send()
                    .await;
                tokio::time::sleep(Duration::from_secs(8)).await;
            }
        });
    }

    // 2. Long-poll task loop
    loop {
        let resp = poll_http
            .get(format!("{}/api/agent/poll", base))
            .header("Authorization", &auth)
            .send()
            .await;
        match resp {
            Ok(r) if r.status() == StatusCode::NO_CONTENT => continue,
            Ok(r) if r.status() == StatusCode::UNAUTHORIZED => {
                tracing::error!("Agent token rejected (HTTP 401); retrying in 15s");
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
            Ok(r) if r.status().is_success() => {
                if let Ok(task) = r.json::<AgentTask>().await {
                    let base = base.clone();
                    let auth = auth.clone();
                    let http = proxy_http.clone();
                    tokio::spawn(async move {
                        let (req_id, result) = execute_task(&http, task, no_exec).await;
                        let _ = http
                            .post(format!("{}/api/agent/result/{}", base, req_id))
                            .header("Authorization", &auth)
                            .json(&result)
                            .send()
                            .await;
                    });
                }
            }
            Ok(r) => {
                tracing::warn!("Agent poll HTTP {}; retrying in 5s", r.status());
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            Err(e) => {
                tracing::warn!("Agent poll error: {}; reconnecting in 5s", e);
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

/// Only allow the agent proxy to forward HTTPS calls to official Oracle Cloud API endpoints.
fn allowed_proxy_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    authority.ends_with(".oraclecloud.com")
        && authority.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && !authority.contains("..")
}

const MAX_PROXY_BODY_BYTES: usize = 32 * 1024 * 1024;

async fn execute_task(http: &reqwest::Client, task: AgentTask, no_exec: bool) -> (String, AgentTaskResult) {
    match task {
        AgentTask::Exec { req_id, .. } if no_exec => (
            req_id,
            AgentTaskResult::Exec {
                exit_code: -1,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 0,
                error: Some("这台机器的 Agent 以 --no-exec 启动，已关闭远程命令".into()),
            },
        ),
        AgentTask::HttpProxy {
            req_id,
            method,
            url,
            headers,
            body,
        } => {
            if !allowed_proxy_url(&url) {
                return (
                    req_id,
                    AgentTaskResult::HttpProxy {
                        status: 0,
                        body: String::new(),
                        next_page: None,
                        retry_after: None,
                        error: Some("拒绝代理非 Oracle Cloud HTTPS 地址".into()),
                    },
                );
            }
            let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
            let mut rb = http.request(m, &url);
            for (k, v) in headers {
                if !k.eq_ignore_ascii_case("host") && !k.eq_ignore_ascii_case("content-length") {
                    rb = rb.header(k, v);
                }
            }
            if let Some(b) = body {
                rb = rb.body(b);
            }
            let res = match rb.send().await {
                Ok(mut r) => {
                    let status = r.status().as_u16();
                    let next_page = r.headers().get("opc-next-page").and_then(|v| v.to_str().ok()).map(String::from);
                    let retry_after = crate::oci::parse_retry_after(r.headers());
                    let mut buf = Vec::new();
                    let mut too_big = false;
                    let mut read_err = None;
                    while let Some(chunk) = match r.chunk().await {
                        Ok(c) => c,
                        Err(e) => {
                            read_err = Some(e.to_string());
                            None
                        }
                    } {
                        if buf.len().saturating_add(chunk.len()) > MAX_PROXY_BODY_BYTES {
                            too_big = true;
                            break;
                        }
                        buf.extend_from_slice(&chunk);
                    }
                    if let Some(e) = read_err {
                        AgentTaskResult::HttpProxy { status: 0, body: String::new(), next_page: None, retry_after: None, error: Some(e) }
                    } else if too_big {
                        AgentTaskResult::HttpProxy { status: 0, body: String::new(), next_page: None, retry_after: None, error: Some("代理响应体超过 32 MB 限制".into()) }
                    } else {
                        AgentTaskResult::HttpProxy {
                            status,
                            body: String::from_utf8_lossy(&buf).into_owned(),
                            next_page,
                            retry_after,
                            error: None,
                        }
                    }
                }
                Err(e) => AgentTaskResult::HttpProxy {
                    status: 0,
                    body: String::new(),
                    next_page: None,
                    retry_after: None,
                    error: Some(e.to_string()),
                },
            };
            (req_id, res)
        }
        AgentTask::Exec {
            req_id,
            command,
            timeout_sec,
        } => {
            let start = Instant::now();
            let child = tokio::process::Command::new("sh")
                .arg("-c")
                .arg(&command)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn();
            let res = match child {
                Err(e) => AgentTaskResult::Exec {
                    exit_code: -1,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: start.elapsed().as_millis() as u64,
                    error: Some(e.to_string()),
                },
                Ok(child) => match tokio::time::timeout(Duration::from_secs(timeout_sec), child.wait_with_output()).await {
                    Ok(Ok(out)) => AgentTaskResult::Exec {
                        exit_code: out.status.code().unwrap_or(-1),
                        stdout: String::from_utf8_lossy(&out.stdout).chars().take(16000).collect(),
                        stderr: String::from_utf8_lossy(&out.stderr).chars().take(8000).collect(),
                        duration_ms: start.elapsed().as_millis() as u64,
                        error: None,
                    },
                    Ok(Err(e)) => AgentTaskResult::Exec {
                        exit_code: -1,
                        stdout: String::new(),
                        stderr: String::new(),
                        duration_ms: start.elapsed().as_millis() as u64,
                        error: Some(e.to_string()),
                    },
                    Err(_) => AgentTaskResult::Exec {
                        exit_code: -1,
                        stdout: String::new(),
                        stderr: String::new(),
                        duration_ms: start.elapsed().as_millis() as u64,
                        error: Some(format!("命令执行超时（>{}s）", timeout_sec)),
                    },
                },
            };
            (req_id, res)
        }
    }
}

/// OCID of the instance this runs on, from Oracle's metadata service.
async fn own_instance_id() -> Option<String> {
    let http = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(3)).build().ok()?;
    let r = http.get("http://169.254.169.254/opc/v2/instance/id").header("Authorization", "Bearer Oracle").send().await.ok()?;
    let id = r.error_for_status().ok()?.text().await.ok()?.trim().to_string();
    id.starts_with("ocid1.instance.").then_some(id)
}

async fn collect_metrics(public_ip: Option<String>) -> AgentMetrics {
    let cpu_pct = sample_cpu_pct().await;
    let (mem_used_mb, mem_total_mb) = read_mem_mb();
    let (disk_used_gb, disk_total_gb) = read_root_disk_gb().await;
    let (net_rx_bytes, net_tx_bytes) = read_net_bytes();
    let uptime_sec = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|v| v as u64)
        .unwrap_or(0);
    let hostname = std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    AgentMetrics {
        hostname,
        os: std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())))
            .unwrap_or_else(|| std::env::consts::OS.to_string()),
        arch: std::env::consts::ARCH.to_string(),
        public_ip,
        cpu_pct,
        mem_used_mb,
        mem_total_mb,
        disk_used_gb,
        disk_total_gb,
        net_rx_bytes,
        net_tx_bytes,
        uptime_sec,
        version: env!("CARGO_PKG_VERSION").to_string(),
        ..Default::default()
    }
}

fn read_cpu_ticks() -> Option<(u64, u64)> {
    let line = std::fs::read_to_string("/proc/stat").ok()?.lines().next()?.to_string();
    let nums: Vec<u64> = line.split_whitespace().skip(1).filter_map(|s| s.parse().ok()).collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    let total: u64 = nums.iter().sum();
    Some((idle, total))
}

async fn sample_cpu_pct() -> f32 {
    let Some((i1, t1)) = read_cpu_ticks() else { return 0.0 };
    tokio::time::sleep(Duration::from_millis(250)).await;
    let Some((i2, t2)) = read_cpu_ticks() else { return 0.0 };
    let dt = t2.saturating_sub(t1);
    let di = i2.saturating_sub(i1);
    if dt == 0 {
        0.0
    } else {
        (((dt - di) as f64 / dt as f64) * 1000.0).round() as f32 / 10.0
    }
}

fn read_mem_mb() -> (u64, u64) {
    let Ok(txt) = std::fs::read_to_string("/proc/meminfo") else { return (0, 0) };
    let mut total = 0u64;
    let mut avail = 0u64;
    for line in txt.lines() {
        if let Some(v) = line.strip_prefix("MemTotal:") {
            total = v.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("MemAvailable:") {
            avail = v.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }
    (total.saturating_sub(avail) / 1024, total / 1024)
}

async fn read_root_disk_gb() -> (f32, f32) {
    let Ok(out) = tokio::process::Command::new("df").args(["-B1", "/"]).output().await else {
        return (0.0, 0.0);
    };
    let txt = String::from_utf8_lossy(&out.stdout);
    let Some(line) = txt.lines().nth(1) else { return (0.0, 0.0) };
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 4 {
        return (0.0, 0.0);
    }
    let total = cols[1].parse::<f64>().unwrap_or(0.0) / 1e9;
    let used = cols[2].parse::<f64>().unwrap_or(0.0) / 1e9;
    (((used * 10.0).round() / 10.0) as f32, ((total * 10.0).round() / 10.0) as f32)
}

fn read_net_bytes() -> (u64, u64) {
    let Ok(txt) = std::fs::read_to_string("/proc/net/dev") else { return (0, 0) };
    let mut rx = 0u64;
    let mut tx = 0u64;
    for line in txt.lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else { continue };
        if iface.trim() == "lo" {
            continue;
        }
        let cols: Vec<u64> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        if cols.len() >= 9 {
            rx = rx.saturating_add(cols[0]);
            tx = tx.saturating_add(cols[8]);
        }
    }
    (rx, tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chosen_machine_carries_the_account() {
        let live = |acc: &str, inst: Option<&str>, online: bool| {
            let (tx, rx) = mpsc::channel(1);
            let old = Instant::now().checked_sub(ONLINE_WINDOW + Duration::from_secs(5)).unwrap();
            LiveAgent {
                account_id: Some(acc.into()),
                last_seen: if online { Instant::now() } else { old },
                last_seen_iso: String::new(),
                metrics: AgentMetrics { instance_id: inst.map(String::from), ..Default::default() },
                tx,
                rx: Arc::new(Mutex::new(rx)),
            }
        };
        let mut m = HashMap::from([
            ("a1".to_string(), live("x", Some("ocid.1"), true)),
            ("a2".to_string(), live("x", Some("ocid.2"), true)),
            ("a3".to_string(), live("x", None, true)),
            ("b1".to_string(), live("y", Some("ocid.9"), true)),
        ]);
        let pick = |m: &HashMap<String, LiveAgent>, c| pick_exit(m, "x", c).map(|(id, _)| id.clone());
        assert_eq!(pick(&m, None).as_deref(), Some("a1")); // always the same one
        assert_eq!(pick(&m, Some("ocid.2")).as_deref(), Some("a2"));
        assert_eq!(pick(&m, Some("a3")).as_deref(), Some("a3"));
        assert_eq!(pick(&m, Some("ocid.9")).as_deref(), Some("a1")); // never another account's
        m.insert("a2".into(), live("x", Some("ocid.2"), false));
        assert_eq!(pick(&m, Some("ocid.2")).as_deref(), Some("a1")); // offline: another of this account
        m.clear();
        assert_eq!(pick(&m, None), None);
    }

    #[tokio::test]
    async fn results_only_from_the_agent_that_got_the_task() {
        let hub = AgentHub { live: RwLock::new(HashMap::new()), pending: Mutex::new(HashMap::new()) };
        let (tx, mut rx) = oneshot::channel();
        hub.pending.lock().await.insert("r1".into(), ("a".into(), tx));
        let res = || AgentTaskResult::Exec { exit_code: 0, stdout: "x".into(), stderr: String::new(), duration_ms: 1, error: None };
        hub.complete("b", "r1", res()).await;
        assert!(rx.try_recv().is_err(), "another agent must not answer");
        assert!(hub.pending.lock().await.contains_key("r1"));
        hub.complete("a", "r1", res()).await;
        assert!(matches!(rx.try_recv(), Ok(AgentTaskResult::Exec { exit_code: 0, .. })));
    }

    #[tokio::test]
    async fn agents_are_matched_by_instance_before_ip() {
        let hub = AgentHub { live: RwLock::new(HashMap::new()), pending: Mutex::new(HashMap::new()) };
        let m = |iid: Option<&str>, ip: &str, off| AgentMetrics { instance_id: iid.map(String::from), public_ip: Some(ip.into()), exec_off: off, ..Default::default() };
        hub.upsert_heartbeat("new", None, m(Some("ocid1.instance.a"), "1.1.1.1", true)).await;
        hub.upsert_heartbeat("old", None, m(None, "2.2.2.2", false)).await;
        // a changed IP does not lose the machine
        assert_eq!(hub.online_for("ocid1.instance.a", "9.9.9.9").await.as_deref(), Some("new"));
        // another instance that got its old IP is not mistaken for it
        assert_eq!(hub.online_for("ocid1.instance.b", "1.1.1.1").await, None);
        // agents that report no OCID still match by IP
        assert_eq!(hub.online_for("ocid1.instance.c", "2.2.2.2").await.as_deref(), Some("old"));
        assert_eq!(hub.online_for("ocid1.instance.c", "").await, None);
        // --no-exec agents are not used to run things
        assert_eq!(hub.exec_agent_for("ocid1.instance.a", "").await, None);
    }

    #[test]
    fn server_url_must_be_reachable() {
        assert_eq!(public_server_url(Some("https://oci.example.com/")).unwrap(), "https://oci.example.com");
        for bad in ["http://127.0.0.1:8088", "http://localhost", "http://192.168.1.5", "http://172.20.0.1", "ftp://x", ""] {
            assert!(public_server_url(Some(bad)).is_err(), "{bad}");
        }
        assert!(public_server_url(Some("http://172.32.0.1")).is_ok());
    }

    #[tokio::test]
    async fn no_exec_agent_refuses_commands() {
        let http = reqwest::Client::new();
        let task = AgentTask::Exec { req_id: "r".into(), command: "touch /tmp/should-not-exist".into(), timeout_sec: 3 };
        let (id, r) = execute_task(&http, task, true).await;
        assert_eq!(id, "r");
        assert!(matches!(r, AgentTaskResult::Exec { exit_code: -1, error: Some(_), .. }));
    }
}
