use crate::config::{
    AccountConfig, AccountSummary, AppConfig, NotifyConfig, StoredToken, load_config, parse_oci_ini, save_config,
};
use crate::crypto;
use crate::grabber::{GrabRequest, GrabberManager};
use crate::notify::{self, Msg};
use crate::{lifecycle, patrol};
use crate::sshkeys;
use crate::oci::{OciClient, compute, governance, identity, network, publicip, storage};
use crate::tasks::{HuntParams, TaskManager};
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};
use tokio::task::JoinSet;
use tower_http::services::{ServeDir, ServeFile};

#[derive(Clone)]
pub struct AppState {
    pub config_path: PathBuf,
    pub config: Arc<RwLock<AppConfig>>,
    pub grabber: GrabberManager,
    pub tasks: TaskManager,
    /// TOTP secret awaiting confirmation
    pub pending_totp: Arc<Mutex<Option<String>>>,
    /// Tiered TTL response cache backed by data/cache.json
    pub cache: crate::cache::ApiCache,
    /// Per-account health probe history backed by data/health_history.json
    pub health_history: crate::health_history::HealthHistoryStore,
}

pub(crate) struct ApiError(pub(crate) anyhow::Error);

/// `ensure!` for handlers returning ApiResult.
macro_rules! ensure {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err(ApiError(anyhow::anyhow!($($arg)+)));
        }
    };
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let msg = format!("{:#}", self.0);
        // Preserve upstream transient status codes so cache_middleware never caches 429 / 5xx /
        // transient network errors for 10 minutes under HTTP 400.
        let status = if msg.contains("HTTP 429") || msg.contains("TooManyRequests") || msg.contains("限流冷却中") {
            StatusCode::TOO_MANY_REQUESTS
        } else if msg.contains("HTTP 500")
            || msg.contains("HTTP 502")
            || msg.contains("HTTP 503")
            || msg.contains("HTTP 504")
            || msg.contains("InternalError")
            || msg.contains("error sending request")
            || msg.contains("timed out")
            || msg.contains("dns error")
            || msg.contains("connection reset")
            || msg.contains("网络请求失败")
            || msg.contains("OCI 响应读取中断")
            || msg.contains("Agent 代理请求失败")
        {
            StatusCode::BAD_GATEWAY
        } else {
            StatusCode::BAD_REQUEST
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}

pub(crate) type ApiResult<T> = Result<Json<T>, ApiError>;

#[derive(Deserialize, Default)]
pub(crate) struct RegionQ {
    pub(crate) region: Option<String>,
}

pub fn build_router(state: AppState) -> Router {
    let public_auth = Router::new()
        .route("/auth/status", get(auth_status))
        .route("/auth/login", post(auth_login))
        .route("/auth/setup", post(auth_setup))
        // One-time quick-import endpoints, reached from Cloud Shell / the console page (token-gated).
        .merge(crate::quick_import::public_routes());

    let api = Router::new()
        .route("/auth/logout", post(auth_logout))
        // Fleet
        .route("/fleet/overview", get(fleet_overview))
        .route("/fleet/instances", get(fleet_instances))
        .route("/fleet/usage", get(fleet_usage))
        .route("/fleet/grab", post(fleet_batch_grab))
        .route("/fleet/open-all-ports", post(fleet_batch_open_ports))
        // Cache
        .route("/cache/stats", get(cache_stats))
        .route("/cache/clear", post(cache_clear))
        // Accounts
        .route("/accounts", get(list_accounts).post(add_account))
        .route("/accounts/batch", post(batch_add_accounts))
        .route("/accounts/batch-group", post(batch_set_group))
        .route("/accounts/batch-proxy", post(batch_set_proxy))
        .route("/accounts/batch-sync", post(batch_sync_accounts))
        .route("/accounts/{id}", delete(delete_account).patch(update_account))
        .route("/accounts/{id}/sync", post(sync_account))
        .route("/accounts/{id}/regions", get(account_regions))
        .route("/accounts/{id}/api-keys", get(list_api_keys))
        .route("/accounts/{id}/api-keys/{fp}", delete(delete_api_key))
        .route("/health", get(health_all))
        .route("/accounts/{id}/health", get(health_one))
        .route("/accounts/{id}/health-history", get(account_health_history))
        .route("/accounts/{id}/audit", get(audit_account))
        .route("/accounts/{id}/usage", get(account_usage))
        // Governance
        .route("/accounts/{id}/limits", get(account_limits))
        .route("/accounts/{id}/limit-services", get(limit_services))
        .route("/accounts/{id}/limits/usage", get(account_limit_usage))
        .route("/accounts/{id}/audit-events", get(account_audit_events))
        // Compute
        .route("/accounts/{id}/instances", get(list_instances).post(create_instance))
        .route("/accounts/{id}/availability-domains", get(list_ads))
        .route("/accounts/{id}/images", get(list_images))
        .route("/accounts/{id}/shapes", get(list_shapes))
        .route("/accounts/{id}/operating-systems", get(list_os))
        .route("/accounts/{id}/instances/{inst_id}/action", post(instance_action))
        .route("/accounts/{id}/instances/{inst_id}/resize", put(resize_instance))
        .route("/accounts/{id}/instances/{inst_id}/change-ip", post(change_ip))
        .route("/accounts/{id}/instances/{inst_id}/enable-ipv6", post(enable_ipv6))
        .route("/accounts/{id}/instances/{inst_id}/console", post(create_console))
        .route("/accounts/{id}/instances/{inst_id}", delete(terminate_instance))
        // Network
        .route("/accounts/{id}/subnets", get(list_subnets))
        .route("/accounts/{id}/security-lists", get(list_security_lists))
        .route("/accounts/{id}/security-lists/{sl_id}/open-all", post(open_all_ports))
        .route("/accounts/{id}/security-lists/{sl_id}/add-port", post(add_port_rule))
        .route("/accounts/{id}/security-lists/{sl_id}/rules", put(replace_rules))
        .route("/accounts/{id}/network/init", post(init_network))
        .route("/accounts/{id}/public-ips", get(list_public_ips).post(create_public_ip))
        .route("/accounts/{id}/public-ips/{ip_id}", delete(delete_public_ip))
        .route("/accounts/{id}/public-ips/{ip_id}/assign", post(assign_public_ip))
        .route("/accounts/{id}/public-ips/{ip_id}/unassign", post(unassign_public_ip))
        // Storage
        .route("/accounts/{id}/boot-volumes", get(list_boot_volumes))
        .route("/accounts/{id}/boot-volumes/{bv_id}/resize", put(resize_boot_volume))
        .route("/accounts/{id}/boot-volumes/{bv_id}", delete(delete_boot_volume))
        .route("/accounts/{id}/boot-volumes/{bv_id}/backup", post(backup_boot_volume))
        // Grabber & tasks
        .route("/grabber/jobs", get(list_grab_jobs).post(start_grab_job))
        .route("/grabber/jobs/{job_id}/stop", post(stop_grab_job))
        .route("/grabber/jobs/{job_id}/rerun", post(rerun_grab_job))
        .route("/grabber/jobs/{job_id}", delete(delete_grab_job))
        .route("/tasks", get(list_tasks))
        .route("/tasks/ip-hunt", post(start_ip_hunt))
        .route("/tasks/{task_id}/stop", post(stop_task))
        .route("/tasks/{task_id}", delete(delete_task))
        // Settings
        .route("/notify", get(get_notify).put(update_notify))
        .route("/notify/test", post(test_notify))
        .route("/settings/system", get(get_system_settings).put(update_system_settings))
        .route("/settings/security", get(get_security))
        .route("/settings/security/totp/setup", post(totp_setup))
        .route("/settings/security/totp/enable", post(totp_enable))
        .route("/settings/security/totp/disable", post(totp_disable))
        .route("/settings/security/tokens", post(create_api_token))
        .route("/settings/security/tokens/{token_id}", delete(revoke_token))
        .route("/settings/security/sessions/revoke-others", post(revoke_other_sessions))
        .route("/settings/backups", get(list_backups).post(run_backup_now))
        .route("/system/update", get(update_info))
        .route("/system/update/check", post(update_check))
        .route("/system/update/apply", post(update_apply))
        .route("/system/update/auto", put(update_auto))
        .route("/system/update/rollback", post(update_rollback))
        .route("/settings/security/rotate-key", post(rotate_master_key))
        .route("/backup/export", post(backup_export))
        .route("/backup/import", post(backup_import))
        .merge(crate::api_ext::routes())
        .merge(crate::quick_import::routes())
        .merge(crate::sshkeys::routes())
        .merge(crate::proxypool::routes())
        .merge(crate::reinstall::routes())
        .merge(crate::logins::routes())
        .merge(crate::keyinject::routes())
        .merge(lifecycle::routes())
        .merge(crate::inbox::routes())
        .merge(crate::todo::routes())
        .merge(crate::agent::admin_routes())
        .layer(middleware::from_fn_with_state(state.clone(), crate::cache::cache_middleware));
    // AI agents bring their own token; mcp.rs decides what they may call.
    // (The tests of mcp.rs put a made-up API in its place.)
    if !cfg!(test) {
        crate::mcp::init(api.clone().with_state(state.clone()));
    }
    // Outside of what an AI could ever reach.
    let api = api.merge(crate::mcp::admin_routes()).layer(middleware::from_fn_with_state(state.clone(), auth_middleware));

    let web_dist = PathBuf::from("web/dist");
    let spa = ServeDir::new(&web_dist).not_found_service(ServeFile::new(web_dist.join("index.html")));

    Router::new()
        .nest("/api", public_auth.merge(crate::agent::agent_protocol_routes()).merge(crate::mcp::public_routes()).merge(api))
        .fallback_service(spa)
        .layer(middleware::from_fn(browser_cache))
        .layer(tower_http::compression::CompressionLayer::new())
        .with_state(state)
}

/// File names under /assets carry a hash of their content: keep them. index.html names them: ask every time.
async fn browser_cache(req: Request, next: middleware::Next) -> Response {
    let path = req.uri().path().to_string();
    let mut res = next.run(req).await;
    if !path.starts_with("/api") && res.status().is_success() {
        let v = if path.starts_with("/assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
        res.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static(v));
    }
    res
}

pub(crate) async fn find_account(state: &AppState, account_id: &str) -> anyhow::Result<AccountConfig> {
    let cfg = state.config.read().await;
    cfg.accounts
        .iter()
        .find(|a| a.id == account_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", account_id))
}

pub(crate) async fn get_client(state: &AppState, account_id: &str) -> anyhow::Result<OciClient> {
    OciClient::new(find_account(state, account_id).await?)
}

/// Client for a specific region (`None`/empty = the account's configured region).
pub(crate) async fn client_in(state: &AppState, account_id: &str, region: &Option<String>) -> anyhow::Result<OciClient> {
    let c = get_client(state, account_id).await?;
    match region.as_deref().filter(|r| !r.is_empty() && *r != "all") {
        Some(r) => c.try_with_region(r),
        None => Ok(c),
    }
}

pub(crate) async fn save(state: &AppState, cfg: &AppConfig) -> anyhow::Result<()> {
    save_config(&state.config_path, cfg)
}

// ============================================================
// Accounts
// ============================================================

async fn list_accounts(State(state): State<AppState>) -> ApiResult<Vec<AccountSummary>> {
    let (mut out, nodes): (Vec<AccountSummary>, HashMap<String, String>) = {
        let cfg = state.config.read().await;
        (cfg.accounts.iter().map(AccountConfig::redacted).collect(), cfg.agents.iter().map(|a| (a.id.clone(), a.name.clone())).collect())
    };
    for a in &mut out {
        if let Some((id, ip, chosen)) = crate::agent::hub().exit_for(&a.id, a.exit_via.as_deref()).await {
            a.exit_name = nodes.get(&id).cloned();
            a.agent_online_ip = Some(ip);
            a.exit_fallback = !chosen;
        }
        a.egress = crate::oci::last_egress(&a.id);
    }
    Ok(Json(out))
}

struct Enrich {
    ident: identity::AccountIdentity,
    regions: Vec<governance::RegionSubscription>,
    plan: governance::Plan,
}

async fn enrich(acc: &AccountConfig) -> Option<Enrich> {
    let client = OciClient::new(acc.clone()).ok()?;
    let (ident, regions, plan) = tokio::join!(
        identity::fetch_account_identity(&client),
        governance::region_subscriptions(&client),
        governance::account_plan(&client)
    );
    Some(Enrich { ident, regions: regions.unwrap_or_default(), plan })
}

fn apply_plan(acc: &mut AccountConfig, p: governance::Plan) {
    if p.kind != "UNKNOWN" {
        acc.account_type = Some(p.kind.into());
        acc.trial_ends_at = p.trial_ends_at;
        acc.plan_checked_at = Some(chrono::Utc::now().to_rfc3339());
    }
}

/// Trials end and accounts get upgraded: read each account's plan again once a day.
pub async fn refresh_plans(state: &AppState) {
    let day_ago = chrono::Utc::now() - chrono::Duration::hours(24);
    let fresh = |a: &AccountConfig| {
        a.plan_checked_at.as_deref().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).is_some_and(|t| t > day_ago)
    };
    let due: Vec<AccountConfig> = state.config.read().await.accounts.iter().filter(|a| !fresh(a)).cloned().collect();
    for acc in due {
        if patrol::given_up(&acc.id) {
            continue;
        }
        let Ok(client) = OciClient::new(acc.clone()) else { continue };
        let plan = governance::account_plan(&client).await;
        if plan.kind != "UNKNOWN" {
            let mut cfg = state.config.write().await;
            if let Some(a) = cfg.accounts.iter_mut().find(|a| a.id == acc.id) {
                apply_plan(a, plan);
                let _ = save(state, &cfg).await;
            }
        }
        // Not every account at the same moment.
        tokio::time::sleep(std::time::Duration::from_millis(rand::random_range(1000..3000))).await;
    }
}

fn apply_enrich(acc: &mut AccountConfig, e: Enrich) {
    if e.ident.tenancy_name.is_some() {
        acc.tenancy_name = e.ident.tenancy_name;
    }
    if e.ident.user_email.is_some() {
        acc.user_email = e.ident.user_email;
    }
    if e.ident.created_at.is_some() {
        acc.created_at = e.ident.created_at;
    }
    if !e.regions.is_empty() {
        acc.home_region = e.regions.iter().find(|r| r.is_home).map(|r| r.region.clone());
        acc.subscribed_regions = e.regions.iter().filter(|r| r.status == "READY" || r.status.is_empty()).map(|r| r.region.clone()).collect();
    }
    apply_plan(acc, e.plan);
    if acc.name.trim().is_empty() {
        acc.name = acc.tenancy_name.clone().or_else(|| acc.user_email.clone()).unwrap_or_else(|| acc.region.clone());
    }
}

#[derive(Deserialize)]
struct AddAccountReq {
    #[serde(default)]
    name: Option<String>,
    ini_config: String,
    private_key_pem: String,
    default_ssh_pub_key: Option<String>,
    #[serde(default)]
    proxy: Option<String>,
}

/// The same Oracle user, whatever API key it signs with.
fn same_user(a: &AccountConfig, b: &AccountConfig) -> bool {
    a.tenancy == b.tenancy && a.user == b.user
}

/// Give a stored account the credentials of `new`, keeping its id and with it every binding,
/// job and setting.
fn rekey(slot: &mut AccountConfig, new: &AccountConfig) {
    slot.user = new.user.clone();
    slot.fingerprint = new.fingerprint.clone();
    slot.private_key_pem = new.private_key_pem.clone();
    slot.user_email = new.user_email.clone().or(slot.user_email.take());
}

/// After an account got a working key again: what stopped because of the old one goes on.
async fn after_rekey(state: &AppState, acc: &AccountConfig) -> usize {
    patrol::update(|m| m.refused.remove(&acc.id));
    state.cache.drop_account(&acc.id).await;
    state.grabber.revive_rejected(acc).await
}

fn same_identity(a: &AccountConfig, b: &AccountConfig) -> bool {
    a.tenancy == b.tenancy && a.user == b.user && a.fingerprint.eq_ignore_ascii_case(&b.fingerprint)
}

async fn build_account(req: AddAccountReq) -> anyhow::Result<AccountConfig> {
    let provided = req.name.unwrap_or_default().trim().to_string();
    if let Some(k) = &req.default_ssh_pub_key {
        sshkeys::check_public(k)?;
    }
    let mut acc = parse_oci_ini(provided, &req.ini_config, req.private_key_pem, req.default_ssh_pub_key.filter(|s| !s.trim().is_empty()))?;
    acc.proxy = req.proxy.filter(|p| !p.trim().is_empty());
    let client = OciClient::new(acc.clone())?;
    // Verify the key actually authenticates before storing it.
    let h = identity::health_check(&client).await;
    if h.status == "AUTH_FAILED" {
        anyhow::bail!("密钥验证失败（HTTP {}）：请检查 fingerprint 与私钥是否匹配，或账号已被停用", h.http_status);
    }
    if let Some(e) = enrich(&acc).await {
        apply_enrich(&mut acc, e);
    }
    Ok(acc)
}

async fn add_account(State(state): State<AppState>, Json(req): Json<AddAccountReq>) -> ApiResult<Value> {
    let (acc, updated) = store_new_account(&state, req).await?;
    let mut v = serde_json::to_value(acc)?;
    v["updated"] = json!(updated);
    Ok(Json(v))
}

/// Returns the account and whether it was already there and only got a new key.
async fn store_new_account(state: &AppState, mut req: AddAccountReq) -> anyhow::Result<(AccountSummary, bool)> {
    // No proxy given: take the least used one from the pool, so even the very first API call
    // (the check below) does not come from the panel's own IP.
    if req.proxy.as_deref().is_none_or(|p| p.trim().is_empty()) {
        req.proxy = crate::proxypool::pick(&*state.config.read().await);
    }
    let acc = build_account(req).await?;
    let mut cfg = state.config.write().await;
    if cfg.accounts.iter().any(|a| same_identity(a, &acc)) {
        anyhow::bail!("这个账号（同一用户与密钥）已经导入过了");
    }
    if let Some(slot) = cfg.accounts.iter_mut().find(|a| same_user(a, &acc)) {
        rekey(slot, &acc);
        let now = slot.clone();
        save(state, &cfg).await?;
        drop(cfg);
        after_rekey(state, &now).await;
        return Ok((now.redacted(), true));
    }
    let summary = acc.redacted();
    cfg.accounts.push(acc);
    save(state, &cfg).await?;
    Ok((summary, false))
}

/// Verify and store an account from a config + private key (used by quick import).
pub(crate) async fn import_account(state: &AppState, ini_config: String, private_key_pem: String, name: Option<String>) -> anyhow::Result<AccountSummary> {
    store_new_account(state, AddAccountReq { name, ini_config, private_key_pem, default_ssh_pub_key: None, proxy: None }).await.map(|r| r.0)
}

#[derive(Deserialize)]
struct UpdateAccountReq {
    name: Option<String>,
    default_ssh_pub_key: Option<String>,
    /// "" clears the proxy; a redacted value ("***") keeps the stored one
    proxy: Option<String>,
    compartment_id: Option<String>,
    note: Option<String>,
    /// "" removes the account from its group
    group: Option<String>,
    use_agent_proxy: Option<bool>,
    /// Instance OCID or node id that carries the API calls; "" = any online one.
    exit_via: Option<String>,
    /// Give it the least used entry of the proxy pool.
    #[serde(default)]
    proxy_from_pool: bool,
    /// A new API key for this account: the config snippet Oracle shows, and the private key.
    ini_config: Option<String>,
    private_key_pem: Option<String>,
}

async fn update_account(State(state): State<AppState>, Path(id): Path<String>, Json(mut req): Json<UpdateAccountReq>) -> ApiResult<Value> {
    let mut acc = find_account(&state, &id).await?;
    if let Some(n) = req.name.filter(|n| !n.trim().is_empty()) {
        acc.name = n.trim().to_string();
    }
    if let Some(k) = req.default_ssh_pub_key {
        sshkeys::check_public(&k)?;
        acc.default_ssh_pub_key = Some(k.trim().to_string()).filter(|s| !s.is_empty());
    }
    if let Some(c) = req.compartment_id {
        acc.compartment_id = Some(c.trim().to_string()).filter(|s| !s.is_empty());
    }
    if let Some(n) = req.note {
        acc.note = Some(n.trim().to_string()).filter(|s| !s.is_empty());
    }
    if let Some(g) = req.group {
        acc.group = Some(g.trim().to_string()).filter(|s| !s.is_empty());
    }
    if let Some(on) = req.use_agent_proxy {
        acc.agent_proxy_off = !on;
    }
    if let Some(m) = req.exit_via {
        acc.exit_via = Some(m.trim().to_string()).filter(|s| !s.is_empty());
    }
    if req.proxy_from_pool {
        let p = crate::proxypool::pick(&*state.config.read().await);
        req.proxy = Some(p.ok_or_else(|| anyhow::anyhow!("代理池还是空的，请先添加代理"))?);
    }
    let mut health = None;
    if let Some(p) = req.proxy
        && !p.contains("***") {
            let p = p.trim().to_string();
            acc.proxy = Some(p.clone()).filter(|s| !s.is_empty());
            // Validate the proxy by probing through it before saving.
            let client = OciClient::new(acc.clone())?;
            let h = identity::health_check(&client).await;
            if !p.is_empty() && h.status == "ERROR" && h.http_status == 0 {
                return Err(anyhow::anyhow!("通过代理连接 OCI 失败：{}", h.message).into());
            }
            health = Some(h);
        }
    let mut rekeyed = false;
    if let (Some(ini), Some(pem)) = (req.ini_config.filter(|s| !s.trim().is_empty()), req.private_key_pem.filter(|s| !s.trim().is_empty())) {
        // Verified against Oracle through the same proxy before anything is stored.
        let new = build_account(AddAccountReq { name: None, ini_config: ini, private_key_pem: pem, default_ssh_pub_key: None, proxy: acc.proxy.clone() }).await?;
        ensure!(new.tenancy == acc.tenancy, "这把密钥属于另一个租户，不能用来替换；请改为导入新账号");
        rekey(&mut acc, &new);
        rekeyed = true;
        health = Some(identity::health_check(&OciClient::new(acc.clone())?).await);
    }
    let mut cfg = state.config.write().await;
    let slot = cfg.accounts.iter_mut().find(|a| a.id == id).ok_or_else(|| anyhow::anyhow!("Account not found"))?;
    *slot = acc.clone();
    save(&state, &cfg).await?;
    drop(cfg);
    let resumed = if rekeyed { after_rekey(&state, &acc).await } else { 0 };
    Ok(Json(json!({ "account": acc.redacted(), "health": health, "rekeyed": rekeyed, "resumed_jobs": resumed })))
}

async fn sync_account(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<AccountSummary> {
    let acc = find_account(&state, &id).await?;
    let e = enrich(&acc).await.ok_or_else(|| anyhow::anyhow!("同步失败"))?;
    let mut cfg = state.config.write().await;
    let acc = cfg.accounts.iter_mut().find(|a| a.id == id).ok_or_else(|| anyhow::anyhow!("Account not found"))?;
    apply_enrich(acc, e);
    let summary = acc.redacted();
    save(&state, &cfg).await?;
    Ok(Json(summary))
}

async fn account_regions(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Vec<governance::RegionSubscription>> {
    let client = get_client(&state, &id).await?;
    Ok(Json(governance::region_subscriptions(&client).await?))
}

async fn delete_account(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    // Without the account the panel could no longer put these disks back.
    let mut mid_way: Vec<String> = state.tasks.open_rescues().await.into_iter().filter(|t| t.account_id == id).map(|t| t.title).collect();
    mid_way.extend(state.tasks.list().await.into_iter().filter(|t| t.account_id == id && t.status == "RUNNING" && (t.kind.starts_with("RESCUE") || t.kind == "REIMAGE")).map(|t| t.title));
    ensure!(mid_way.is_empty(), "这个账号还有机器的系统盘没有装回去（{}），请先在后台任务里处理完再删除", mid_way.join("、"));
    // Stop background work that targets this account before it disappears.
    for j in state.grabber.list_jobs().await {
        if j.account_id == id && matches!(j.status.as_str(), "RUNNING" | "QUEUED") {
            let _ = state.grabber.stop_job(&j.id).await;
        }
    }
    for t in state.tasks.list().await {
        if t.account_id == id && t.status == "RUNNING" {
            let _ = state.tasks.stop(&t.id).await;
        }
    }
    let mut cfg = state.config.write().await;
    cfg.accounts.retain(|a| a.id != id);
    cfg.instance_logins.retain(|l| l.account_id != id);
    // Agents keep running and stay usable for monitoring and commands; they just belong to no account.
    cfg.agents.iter_mut().filter(|a| a.account_id.as_ref() == Some(&id)).for_each(|a| a.account_id = None);
    // Drop automation bound to the account. A workflow limited to it alone is disabled rather than
    // left with an empty account list, which would mean "all accounts".
    cfg.automation.snapshots.retain(|p| p.account_id != id);
    cfg.automation.ddns_records.retain(|r| r.account_id != id);
    for w in cfg.automation.workflows.iter_mut() {
        if w.account_ids.iter().any(|a| a == &id) {
            w.account_ids.retain(|a| a != &id);
            if w.account_ids.is_empty() {
                w.enabled = false;
                w.last_result = Some("已停用：限定的账号已被删除".into());
            }
        }
        for a in w.actions.iter_mut() {
            let stale = match a {
                crate::config::WfAction::Power { target, .. } | crate::config::WfAction::ChangeIp { target } => {
                    target.as_ref().is_some_and(|t| t.account_id == id)
                }
                _ => false,
            };
            if stale {
                w.enabled = false;
                w.last_result = Some("已停用：动作的目标实例所属账号已被删除".into());
            }
        }
    }
    save(&state, &cfg).await?;
    drop(cfg);
    patrol::update(|m| {
        m.refused.remove(&id);
        m.machines.retain(|_, r| r.account_id != id);
    });
    state.health_history.remove(&id).await;
    state.cache.drop_account(&id).await;
    Ok(Json(json!({ "deleted": id })))
}

fn key_error_report(acc: &AccountConfig, e: anyhow::Error) -> identity::HealthReport {
    identity::HealthReport {
        account_id: acc.id.clone(),
        account_name: acc.name.clone(),
        region: acc.region.clone(),
        status: "ERROR".to_string(),
        http_status: 0,
        latency_ms: 0,
        availability_domains: vec![],
        message: format!("客户端初始化失败: {:#}", e),
    }
}

async fn health_all(State(state): State<AppState>) -> ApiResult<Vec<identity::HealthReport>> {
    let accounts = state.config.read().await.accounts.clone();
    let hist = state.health_history.clone();
    let gate = Arc::new(tokio::sync::Semaphore::new(3));
    let mut set = JoinSet::new();
    for (i, acc) in accounts.into_iter().enumerate() {
        let (hist, gate) = (hist.clone(), gate.clone());
        set.spawn(async move {
            let _permit = gate.acquire_owned().await;
            if i > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(rand::random_range(150..600))).await;
            }
            let r = match OciClient::new(acc.clone()) {
                Ok(c) => identity::health_check(&c).await,
                Err(e) => key_error_report(&acc, e),
            };
            hist.record(&r).await;
            (i, r)
        });
    }
    let mut out = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(r) = res {
            out.push(r);
        }
    }
    out.sort_by_key(|r| r.0);
    Ok(Json(out.into_iter().map(|r| r.1).collect()))
}

async fn health_one(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<identity::HealthReport> {
    let client = get_client(&state, &id).await?;
    let report = identity::health_check(&client).await;
    state.health_history.record(&report).await;
    Ok(Json(report))
}

async fn account_health_history(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<crate::health_history::AccountHealthHistory> {
    Ok(Json(state.health_history.get(&id).await))
}

async fn account_usage(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<governance::UsageSummary> {
    let client = get_client(&state, &id).await?;
    Ok(Json(governance::fetch_monthly_usage(&client).await?))
}

async fn fleet_usage(State(state): State<AppState>, Query(q): Query<FreshQ>) -> Result<Response, ApiError> {
    let accounts = state.config.read().await.accounts.clone();
    let gate = Arc::new(tokio::sync::Semaphore::new(3));
    let mut set = JoinSet::new();
    for (idx, acc) in accounts.into_iter().enumerate() {
        let (cache, gate) = (state.cache.clone(), gate.clone());
        let fresh = q.wants_refresh(&acc.id);
        let skip_other = q.is_single_other(&acc.id);
        set.spawn(async move {
            let key = format!("/accounts/{}/~usage", acc.id);
            if !fresh {
                if let Some((item, at)) = cache.get_part::<Value>(&key).await {
                    return (idx, at, item);
                }
                if skip_other && let Some((item, at)) = cache.get_part_stale::<Value>(&key).await {
                    return (idx, at, item);
                }
            }
            if !fresh && patrol::given_up(&acc.id) {
                let item = json!({
                    "account_id": acc.id,
                    "account_name": acc.label(),
                    "account_type": acc.effective_account_type(),
                    "month": chrono::Utc::now().format("%Y-%m").to_string(),
                    "total_cost": 0.0,
                    "currency": "",
                    "items": [],
                    "error": "Oracle 拒绝了这个账号的密钥，面板没有再去访问。请先确认账号状态或点击「刷新」重试",
                });
                return (idx, now_sec(), item);
            }
            let _permit = gate.acquire_owned().await;
            if idx > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(rand::random_range(150..600))).await;
            }
            let (item, ok) = match OciClient::new(acc.clone()) {
                Ok(c) => match governance::fetch_monthly_usage(&c).await {
                    Ok(u) => (
                        json!({
                            "account_id": acc.id,
                            "account_name": acc.label(),
                            "account_type": acc.effective_account_type(),
                            "month": u.month,
                            "total_cost": u.total_cost,
                            "currency": u.currency,
                            "items": u.items,
                            "error": Value::Null,
                        }),
                        true,
                    ),
                    Err(e) => (
                        json!({
                            "account_id": acc.id,
                            "account_name": acc.label(),
                            "account_type": acc.effective_account_type(),
                            "month": chrono::Utc::now().format("%Y-%m").to_string(),
                            "total_cost": 0.0,
                            "currency": "",
                            "items": [],
                            "error": format!("{:#}", e),
                        }),
                        false,
                    ),
                },
                Err(e) => (
                    json!({
                        "account_id": acc.id,
                        "account_name": acc.label(),
                        "account_type": acc.effective_account_type(),
                        "month": chrono::Utc::now().format("%Y-%m").to_string(),
                        "total_cost": 0.0,
                        "currency": "",
                        "items": [],
                        "error": format!("{:#}", e),
                    }),
                    false,
                ),
            };
            cache.put_part_status(key, &item, if ok { 200 } else { 503 }).await;
            (idx, now_sec(), item)
        });
    }
    let mut out = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(r) = res {
            out.push(r);
        }
    }
    out.sort_by_key(|r| r.0);
    let at = out.iter().map(|r| r.1).min().unwrap_or_else(now_sec);
    let items: Vec<Value> = out.into_iter().map(|r| r.2).collect();
    Ok(([(crate::cache::FETCHED_AT, at.to_string())], Json(items)).into_response())
}

async fn cache_stats(State(state): State<AppState>) -> ApiResult<crate::cache::CacheStats> {
    Ok(Json(state.cache.stats().await))
}

async fn cache_clear(State(state): State<AppState>) -> ApiResult<Value> {
    state.cache.clear().await;
    Ok(Json(json!({ "ok": true })))
}

async fn audit_account(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<identity::FreeTierAudit> {
    let client = get_client(&state, &id).await?;
    Ok(Json(identity::free_tier_audit(&client).await?))
}

async fn list_api_keys(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Vec<identity::ApiKeyInfo>> {
    let client = get_client(&state, &id).await?;
    Ok(Json(identity::list_api_keys(&client).await?))
}

async fn delete_api_key(State(state): State<AppState>, Path((id, fp)): Path<(String, String)>) -> ApiResult<Value> {
    let client = get_client(&state, &id).await?;
    ensure!(!fp.eq_ignore_ascii_case(&client.account.fingerprint), "不能删除面板当前正在使用的密钥");
    Ok(Json(identity::delete_api_key(&client, &fp).await?))
}

// ============================================================
// Governance
// ============================================================

#[derive(Deserialize)]
struct LimitsQ {
    region: Option<String>,
    service: Option<String>,
}

async fn limit_services(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>) -> ApiResult<Vec<governance::LimitService>> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(governance::limit_services(&client).await?))
}

async fn account_limits(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<LimitsQ>) -> ApiResult<Vec<governance::LimitRow>> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(match q.service.as_deref().filter(|s| !s.is_empty()) {
        Some(svc) => governance::all_limits(&client, svc).await?,
        None => governance::key_limits(&client).await?,
    }))
}

#[derive(Deserialize)]
struct LimitUsageQ {
    region: Option<String>,
    service: String,
    name: String,
    ad: Option<String>,
}

async fn account_limit_usage(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<LimitUsageQ>) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(governance::limit_usage(&client, &q.service, &q.name, q.ad.as_deref()).await?))
}

#[derive(Deserialize)]
struct AuditQ {
    region: Option<String>,
    hours: Option<i64>,
    reads: Option<bool>,
}

async fn account_audit_events(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<AuditQ>) -> ApiResult<governance::AuditLog> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(governance::audit_events(&client, q.hours.unwrap_or(24), q.reads.unwrap_or(false)).await?))
}

// ============================================================
// Compute
// ============================================================

#[derive(Debug, Clone, serde::Serialize, Deserialize)]
pub(crate) struct PartialErr {
    pub account_id: String,
    pub account_name: String,
    pub region: String,
    pub error: String,
}

/// Instances across the requested region, or every subscribed region when region is empty/"all",
/// returning both collected instances and any per-region errors instead of silently swallowing them.
pub(crate) async fn instances_for_report(
    acc: &AccountConfig,
    region: &Option<String>,
) -> (Vec<compute::InstanceInfo>, Vec<PartialErr>) {
    let base = match OciClient::new(acc.clone()) {
        Ok(c) => c,
        Err(e) => {
            return (
                vec![],
                vec![PartialErr {
                    account_id: acc.id.clone(),
                    account_name: acc.label(),
                    region: acc.region.clone(),
                    error: format!("{:#}", e),
                }],
            );
        }
    };
    let regions = match region.as_deref().filter(|r| !r.is_empty() && *r != "all") {
        Some(r) => vec![r.to_string()],
        None => acc.regions(),
    };
    let mut set = JoinSet::new();
    for r in regions {
        let c = base.with_region(&r);
        set.spawn(async move { (r, compute::list_instances_enriched(&c).await) });
    }
    let mut all = Vec::new();
    let mut errs = Vec::new();
    while let Some(Ok((r, res))) = set.join_next().await {
        match res {
            Ok(mut l) => all.append(&mut l),
            Err(e) => errs.push(PartialErr {
                account_id: acc.id.clone(),
                account_name: acc.label(),
                region: r,
                error: format!("{:#}", e),
            }),
        }
    }
    all.sort_by(|a, b| a.region.cmp(&b.region).then(a.display_name.cmp(&b.display_name)));
    (all, errs)
}

/// Instances across the requested region, or every subscribed region when region is empty/"all".
pub(crate) async fn instances_for(acc: &AccountConfig, region: &Option<String>) -> anyhow::Result<Vec<compute::InstanceInfo>> {
    let (all, errs) = instances_for_report(acc, region).await;
    if all.is_empty() && !errs.is_empty() {
        anyhow::bail!("{}", errs[0].error);
    }
    Ok(all)
}

async fn list_instances(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>) -> Result<Response, ApiError> {
    let acc = find_account(&state, &id).await?;
    let (list, errs) = instances_for_report(&acc, &q.region).await;
    if list.is_empty() && !errs.is_empty() {
        return Err(ApiError(anyhow::anyhow!("{}", errs[0].error)));
    }
    let all_regions = q.region.as_deref().is_none_or(|r| r.is_empty() || r == "all");
    patrol::observe(&id, &list, errs.is_empty() && all_regions);
    if !errs.is_empty() {
        // Partial multi-region result: show healthy regions immediately, but never cache as complete 200.
        return Ok(([(axum::http::header::CACHE_CONTROL, "no-store")], Json(list)).into_response());
    }
    Ok(Json(list).into_response())
}

async fn create_instance(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<RegionQ>,
    Json(mut req): Json<compute::CreateInstanceReq>,
) -> ApiResult<Value> {
    let seed = if req.install_agent { Some(lifecycle::AgentSeed::new(req.server_url.as_deref())?) } else { None };
    req.cloud_init_script = lifecycle::user_data(req.cloud_init_script.as_deref(), seed.as_ref());
    let client = client_in(&state, &id, &q.region).await?;
    let choice = sshkeys::Choice { key_id: req.ssh_key_id.clone(), public_key: req.ssh_public_key.clone() };
    let key = sshkeys::resolve(&state, &client.account, &choice, &req.display_name).await?;
    match compute::create_instance(&client, &req, &key.public_key).await {
        Ok(mut v) => {
            v["ssh_key"] = json!(key);
            if let Some(iid) = v.get("id").and_then(Value::as_str) {
                lifecycle::launched(&client.account, &client.region, iid, &req.display_name, seed.as_ref()).await;
            }
            Ok(Json(v))
        }
        Err(e) => {
            if e.is::<compute::LaunchRejected>() {
                sshkeys::discard(&state, &key).await;
            } else if key.generated {
                return Err(e.context(format!("创建结果未知，请到实例列表确认；自动生成的密钥「{}」已保留", key.name)).into());
            }
            Err(e.into())
        }
    }
}

async fn list_ads(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>) -> ApiResult<Vec<String>> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(identity::list_availability_domains(&client).await?))
}

async fn list_shapes(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>) -> ApiResult<Vec<compute::ShapeInfo>> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(compute::list_shapes(&client).await?))
}

#[derive(Deserialize)]
struct ImageQuery {
    shape: Option<String>,
    os: Option<String>,
    region: Option<String>,
}

async fn list_images(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<ImageQuery>) -> ApiResult<Vec<compute::ImageInfo>> {
    let client = client_in(&state, &id, &q.region).await?;
    let shape = q.shape.as_deref().unwrap_or("VM.Standard.A1.Flex");
    Ok(Json(compute::list_images(&client, shape, q.os.as_deref()).await?))
}

async fn list_os(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<ImageQuery>) -> ApiResult<Vec<String>> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(compute::list_operating_systems(&client, q.shape.as_deref().unwrap_or("VM.Standard.A1.Flex")).await?))
}

#[derive(Deserialize)]
struct ActionReq {
    action: String,
}

async fn instance_action(
    State(state): State<AppState>,
    Path((id, inst_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    Json(req): Json<ActionReq>,
) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    lifecycle::ensure_free(&state, &inst_id).await?;
    patrol::mark_manual(&inst_id);
    Ok(Json(compute::instance_action(&client, &inst_id, &req.action).await?))
}

#[derive(Deserialize)]
struct ResizeReq {
    ocpus: f64,
    memory_in_gbs: f64,
    display_name: Option<String>,
}

async fn resize_instance(
    State(state): State<AppState>,
    Path((id, inst_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    Json(req): Json<ResizeReq>,
) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    lifecycle::ensure_free(&state, &inst_id).await?;
    patrol::mark_manual(&inst_id);
    Ok(Json(compute::resize_instance(&client, &inst_id, req.ocpus, req.memory_in_gbs, req.display_name).await?))
}

async fn change_ip(State(state): State<AppState>, Path((id, inst_id)): Path<(String, String)>, Query(q): Query<RegionQ>) -> ApiResult<network::ChangeIpResult> {
    let client = client_in(&state, &id, &q.region).await?;
    let res = network::change_public_ip(&client, &inst_id).await?;
    lifecycle::ip_changed(&client, &inst_id, None, res.old_ip.as_deref(), Some(&res.new_ip), "更换公网 IP", false, false).await;
    Ok(Json(res))
}

#[derive(Deserialize)]
struct ConsoleReq {
    ssh_public_key: String,
}

async fn create_console(
    State(state): State<AppState>,
    Path((id, inst_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    Json(req): Json<ConsoleReq>,
) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(compute::create_console_connection(&client, &inst_id, &req.ssh_public_key).await?))
}

#[derive(Deserialize)]
struct TerminateQuery {
    preserve_boot_volume: Option<bool>,
    region: Option<String>,
}

async fn terminate_instance(State(state): State<AppState>, Path((id, inst_id)): Path<(String, String)>, Query(q): Query<TerminateQuery>) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    let cleaned = lifecycle::terminate(&state, &client, &inst_id, q.preserve_boot_volume.unwrap_or(false)).await?;
    Ok(Json(json!({ "terminated": inst_id, "cleaned": cleaned })))
}

async fn enable_ipv6(State(state): State<AppState>, Path((id, inst_id)): Path<(String, String)>, Query(q): Query<RegionQ>) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(network::enable_ipv6_for_instance(&client, &inst_id).await?))
}

// ============================================================
// Network
// ============================================================

async fn list_subnets(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>) -> ApiResult<Vec<network::SubnetInfo>> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(network::list_subnets(&client).await?))
}

#[derive(serde::Serialize)]
struct RegionalSecurityList {
    region: String,
    #[serde(flatten)]
    inner: network::SecurityListInfo,
}

async fn list_security_lists(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>) -> Result<Response, ApiError> {
    let acc = find_account(&state, &id).await?;
    let base = OciClient::new(acc.clone())?;
    let regions = match q.region.as_deref().filter(|r| !r.is_empty() && *r != "all") {
        Some(r) => vec![r.to_string()],
        None => acc.regions(),
    };
    let mut out = Vec::new();
    let mut last_err = None;
    for r in regions {
        match network::list_security_lists(&base.with_region(&r)).await {
            Ok(l) => out.extend(l.into_iter().map(|inner| RegionalSecurityList { region: r.clone(), inner })),
            Err(e) => last_err = Some(e),
        }
    }
    if out.is_empty()
        && let Some(e) = last_err
    {
        return Err(e.into());
    }
    if last_err.is_some() {
        return Ok(([(axum::http::header::CACHE_CONTROL, "no-store")], Json(out)).into_response());
    }
    Ok(Json(out).into_response())
}

#[derive(Deserialize, Default)]
struct OpenAllReq {
    #[serde(default)]
    ipv6: bool,
}

async fn open_all_ports(
    State(state): State<AppState>,
    Path((id, sl_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    body: Option<Json<OpenAllReq>>,
) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    let ipv6 = body.map(|b| b.0.ipv6).unwrap_or(false);
    if !ipv6 {
        return Ok(Json(network::open_all_ports(&client, &sl_id).await?));
    }
    let mut ingress = vec![json!({"protocol":"all","source":"0.0.0.0/0","sourceType":"CIDR_BLOCK","isStateless":false,"description":"Allow all ingress (OCI Pilot)"})];
    let mut egress = vec![json!({"protocol":"all","destination":"0.0.0.0/0","destinationType":"CIDR_BLOCK","isStateless":false,"description":"Allow all egress (OCI Pilot)"})];
    ingress.push(json!({"protocol":"all","source":"::/0","sourceType":"CIDR_BLOCK","isStateless":false,"description":"Allow all IPv6 ingress (OCI Pilot)"}));
    egress.push(json!({"protocol":"all","destination":"::/0","destinationType":"CIDR_BLOCK","isStateless":false,"description":"Allow all IPv6 egress (OCI Pilot)"}));
    let path = format!("/20160918/securityLists/{}", sl_id);
    Ok(Json(client.put(&client.iaas_host(), &path, &json!({ "ingressSecurityRules": ingress, "egressSecurityRules": egress })).await?))
}

#[derive(Deserialize)]
struct AddPortReq {
    protocol: String,
    port_min: u16,
    port_max: u16,
    cidr: Option<String>,
    description: Option<String>,
}

async fn add_port_rule(
    State(state): State<AppState>,
    Path((id, sl_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    Json(req): Json<AddPortReq>,
) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(
        network::add_ingress_port(
            &client,
            &sl_id,
            &req.protocol,
            req.port_min,
            req.port_max,
            req.cidr.as_deref().unwrap_or("0.0.0.0/0"),
            req.description.as_deref().unwrap_or("OCI Pilot rule"),
        )
        .await?,
    ))
}

#[derive(Deserialize)]
struct ReplaceRulesReq {
    ingress: Vec<Value>,
    egress: Vec<Value>,
}

/// Replace the full rule set (the UI edits rules client-side and sends the result).
async fn replace_rules(
    State(state): State<AppState>,
    Path((id, sl_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    Json(req): Json<ReplaceRulesReq>,
) -> ApiResult<Value> {
    ensure!(req.ingress.len() + req.egress.len() <= 200, "单个安全列表最多 200 条规则");
    for r in req.ingress.iter() {
        ensure!(r.get("source").and_then(Value::as_str).is_some(), "入站规则缺少 source");
        ensure!(r.get("protocol").and_then(Value::as_str).is_some(), "规则缺少 protocol");
    }
    for r in req.egress.iter() {
        ensure!(r.get("destination").and_then(Value::as_str).is_some(), "出站规则缺少 destination");
        ensure!(r.get("protocol").and_then(Value::as_str).is_some(), "规则缺少 protocol");
    }
    let client = client_in(&state, &id, &q.region).await?;
    let path = format!("/20160918/securityLists/{}", sl_id);
    Ok(Json(
        client
            .put(&client.iaas_host(), &path, &json!({ "ingressSecurityRules": req.ingress, "egressSecurityRules": req.egress }))
            .await?,
    ))
}

async fn init_network(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(network::init_default_network(&client).await?))
}

async fn list_public_ips(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>) -> Result<Response, ApiError> {
    let acc = find_account(&state, &id).await?;
    let base = OciClient::new(acc.clone())?;
    let regions = match q.region.as_deref().filter(|r| !r.is_empty() && *r != "all") {
        Some(r) => vec![r.to_string()],
        None => acc.regions(),
    };
    let mut out = Vec::new();
    let mut last_err = None;
    for r in regions {
        match publicip::list_reserved(&base.with_region(&r)).await {
            Ok(mut l) => out.append(&mut l),
            Err(e) => last_err = Some(e),
        }
    }
    if out.is_empty()
        && let Some(e) = last_err
    {
        return Err(e.into());
    }
    if last_err.is_some() {
        return Ok(([(axum::http::header::CACHE_CONTROL, "no-store")], Json(out)).into_response());
    }
    Ok(Json(out).into_response())
}

#[derive(Deserialize)]
struct CreateIpReq {
    display_name: Option<String>,
    instance_id: Option<String>,
}

async fn create_public_ip(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>, Json(req): Json<CreateIpReq>) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    let name = req.display_name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| format!("reserved-{}", chrono::Utc::now().format("%m%d-%H%M")));
    let ip = publicip::create_reserved(&client, &name).await?;
    if let (Some(inst), Some(ip_id)) = (req.instance_id.filter(|s| !s.is_empty()), ip.get("id").and_then(Value::as_str)) {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        publicip::assign_reserved(&client, ip_id, &inst).await?;
        lifecycle::ip_changed(&client, &inst, None, None, ip.get("ipAddress").and_then(Value::as_str), "绑定保留 IP", false, false).await;
    }
    Ok(Json(ip))
}

async fn delete_public_ip(State(state): State<AppState>, Path((id, ip_id)): Path<(String, String)>, Query(q): Query<RegionQ>) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(publicip::delete_public_ip(&client, &ip_id).await?))
}

#[derive(Deserialize)]
struct AssignIpReq {
    instance_id: String,
}

async fn assign_public_ip(
    State(state): State<AppState>,
    Path((id, ip_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    Json(req): Json<AssignIpReq>,
) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    // The machine it is taken from, if any, loses its address too.
    let from = publicip::list_reserved(&client).await.ok().and_then(|l| l.into_iter().find(|i| i.id == ip_id)).and_then(|i| Some((i.assigned_instance_id.filter(|x| !x.is_empty())?, i.assigned_instance_name)));
    let ip = publicip::assign_reserved(&client, &ip_id, &req.instance_id).await?;
    if let Some((iid, name)) = from.filter(|(iid, _)| iid != &req.instance_id) {
        lifecycle::ip_changed(&client, &iid, name.as_deref(), ip.get("ipAddress").and_then(Value::as_str), None, "保留 IP 换绑走", false, false).await;
    }
    lifecycle::ip_changed(&client, &req.instance_id, None, None, ip.get("ipAddress").and_then(Value::as_str), "绑定保留 IP", false, false).await;
    Ok(Json(ip))
}

#[derive(Deserialize, Default)]
struct UnassignIpReq {
    #[serde(default)]
    give_ephemeral: bool,
}

async fn unassign_public_ip(
    State(state): State<AppState>,
    Path((id, ip_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    body: Option<Json<UnassignIpReq>>,
) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    let give = body.map(|b| b.0.give_ephemeral).unwrap_or(false);
    let had = publicip::list_reserved(&client).await.ok().and_then(|l| l.into_iter().find(|i| i.id == ip_id));
    let res = publicip::unassign_reserved(&client, &ip_id, give).await?;
    if let Some((i, iid)) = had.and_then(|i| i.assigned_instance_id.clone().filter(|x| !x.is_empty()).map(|x| (i, x))) {
        let now = compute::list_instances_enriched(&client).await.ok().and_then(|l| l.into_iter().find(|x| x.id == iid)).and_then(|x| x.public_ip);
        lifecycle::ip_changed(&client, &iid, i.assigned_instance_name.as_deref(), Some(&i.ip_address), now.as_deref(), "解绑保留 IP", false, false).await;
    }
    Ok(Json(res))
}

// ============================================================
// Storage
// ============================================================

async fn list_boot_volumes(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<RegionQ>) -> Result<Response, ApiError> {
    let acc = find_account(&state, &id).await?;
    let base = OciClient::new(acc.clone())?;
    let regions = match q.region.as_deref().filter(|r| !r.is_empty() && *r != "all") {
        Some(r) => vec![r.to_string()],
        None => acc.regions(),
    };
    let mut out = Vec::new();
    let mut last_err = None;
    for r in regions {
        match storage::list_boot_volumes(&base.with_region(&r)).await {
            Ok(l) => out.extend(l.into_iter().map(|inner| storage::RegionalBootVolume { region: r.clone(), inner })),
            Err(e) => last_err = Some(e),
        }
    }
    if out.is_empty()
        && let Some(e) = last_err
    {
        return Err(e.into());
    }
    if last_err.is_some() {
        return Ok(([(axum::http::header::CACHE_CONTROL, "no-store")], Json(out)).into_response());
    }
    Ok(Json(out).into_response())
}

#[derive(Deserialize)]
struct ResizeBvReq {
    size_in_gbs: i64,
    vpus_per_gb: Option<i64>,
}

async fn resize_boot_volume(
    State(state): State<AppState>,
    Path((id, bv_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    Json(req): Json<ResizeBvReq>,
) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(storage::resize_boot_volume(&client, &bv_id, req.size_in_gbs, req.vpus_per_gb).await?))
}

async fn delete_boot_volume(State(state): State<AppState>, Path((id, bv_id)): Path<(String, String)>, Query(q): Query<RegionQ>) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    Ok(Json(storage::delete_boot_volume(&client, &bv_id).await?))
}

#[derive(Deserialize)]
struct BackupBvReq {
    display_name: Option<String>,
}

async fn backup_boot_volume(
    State(state): State<AppState>,
    Path((id, bv_id)): Path<(String, String)>,
    Query(q): Query<RegionQ>,
    Json(req): Json<BackupBvReq>,
) -> ApiResult<Value> {
    let client = client_in(&state, &id, &q.region).await?;
    let name = req.display_name.unwrap_or_else(|| format!("backup-{}", chrono::Utc::now().format("%Y%m%d-%H%M")));
    Ok(Json(storage::create_boot_volume_backup(&client, &bv_id, &name).await?))
}

// ============================================================
// Grabber & tasks
// ============================================================

async fn list_grab_jobs(State(state): State<AppState>) -> ApiResult<Vec<crate::grabber::GrabJobView>> {
    Ok(Json(state.grabber.list_jobs().await))
}

/// A fresh agent identity per job: one machine, one node.
fn seed_agent(req: &mut GrabRequest) -> anyhow::Result<()> {
    req.agent = if req.install_agent && req.existing_instance().is_none() { Some(lifecycle::AgentSeed::new(req.server_url.as_deref())?) } else { None };
    Ok(())
}

fn hide_token(mut j: crate::grabber::GrabJobView) -> crate::grabber::GrabJobView {
    if let Some(r) = j.request.as_mut() {
        r.agent = None;
    }
    j
}

/// Start a job with its SSH key settled first; a key generated for a job that never started is dropped.
async fn start_grab(state: &AppState, mut req: GrabRequest) -> anyhow::Result<crate::grabber::GrabJobView> {
    let acc = find_account(state, &req.account_id).await?;
    seed_agent(&mut req)?;
    let key = sshkeys::resolve_for_grab(state, &acc, &mut req).await?;
    let res = state.grabber.start_job(acc, req).await.map(hide_token);
    if let (Err(_), Some(k)) = (&res, &key) {
        sshkeys::discard(state, k).await;
    }
    res
}

async fn start_grab_job(State(state): State<AppState>, Json(req): Json<GrabRequest>) -> ApiResult<crate::grabber::GrabJobView> {
    Ok(Json(start_grab(&state, req).await?))
}

async fn rerun_grab_job(State(state): State<AppState>, Path(job_id): Path<String>) -> ApiResult<crate::grabber::GrabJobView> {
    let mut req = state
        .grabber
        .job_request(&job_id)
        .await
        .ok_or_else(|| anyhow::anyhow!("任务参数不完整（旧版本创建），请重新创建"))?;
    req.depends_on_job_id = None;
    let job = start_grab(&state, req).await?;
    state.grabber.delete_job(&job_id).await?;
    Ok(Json(job))
}

async fn stop_grab_job(State(state): State<AppState>, Path(job_id): Path<String>) -> ApiResult<Value> {
    state.grabber.stop_job(&job_id).await?;
    Ok(Json(json!({ "stopped": job_id })))
}

async fn delete_grab_job(State(state): State<AppState>, Path(job_id): Path<String>) -> ApiResult<Value> {
    state.grabber.delete_job(&job_id).await?;
    Ok(Json(json!({ "deleted": job_id })))
}

async fn list_tasks(State(state): State<AppState>) -> ApiResult<Vec<crate::tasks::TaskView>> {
    Ok(Json(state.tasks.list().await))
}

#[derive(Deserialize)]
struct IpHuntReq {
    account_id: String,
    region: Option<String>,
    #[serde(flatten)]
    params: HuntParams,
}

async fn start_ip_hunt(State(state): State<AppState>, Json(req): Json<IpHuntReq>) -> ApiResult<crate::tasks::TaskView> {
    let acc = find_account(&state, &req.account_id).await?;
    let region = req.region.filter(|r| !r.is_empty()).unwrap_or_else(|| acc.region.clone());
    lifecycle::ensure_free(&state, &req.params.instance_id).await?;
    Ok(Json(state.tasks.start_hunt(acc, region, req.params).await?))
}

async fn stop_task(State(state): State<AppState>, Path(task_id): Path<String>) -> ApiResult<Value> {
    state.tasks.stop(&task_id).await?;
    Ok(Json(json!({ "stopped": task_id })))
}

async fn delete_task(State(state): State<AppState>, Path(task_id): Path<String>) -> ApiResult<Value> {
    state.tasks.delete(&task_id).await?;
    Ok(Json(json!({ "deleted": task_id })))
}

// ============================================================
// Notify & settings
// ============================================================

async fn get_notify(State(state): State<AppState>) -> ApiResult<NotifyConfig> {
    Ok(Json(state.config.read().await.notify.redacted()))
}

async fn update_notify(State(state): State<AppState>, Json(req): Json<NotifyConfig>) -> ApiResult<NotifyConfig> {
    let mut cfg = state.config.write().await;
    cfg.notify = cfg.notify.merge_redacted(req);
    save(&state, &cfg).await?;
    Ok(Json(cfg.notify.redacted()))
}

async fn test_notify(State(state): State<AppState>) -> ApiResult<Value> {
    let cfg = state.config.read().await.notify.clone();
    let results = notify::deliver(&cfg, "测试通知 ✅", "OCI Pilot 通知通道配置成功！").await?;
    Ok(Json(json!({ "results": results })))
}

/// The UI edition in effect: the panel setting, else OCI_PILOT_EDITION (Docker defaults to lite), else full.
fn effective_edition(cfg: &AppConfig) -> &'static str {
    let v = cfg.edition.clone().or_else(|| std::env::var("OCI_PILOT_EDITION").ok()).unwrap_or_default();
    if v.trim().eq_ignore_ascii_case("lite") { "lite" } else { "full" }
}

fn system_settings_json(cfg: &AppConfig) -> Value {
    json!({
        "edition": effective_edition(cfg),
        "has_panel_password": !cfg.panel_password.trim().is_empty() || env_password().is_some(),
        "password_from_env": env_password().is_some(),
        "watch": {
            "alert_agent_offline": cfg.watch.alert_agent_offline,
        },
        "public_url": cfg.public_url,
    })
}

async fn get_system_settings(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(system_settings_json(&*state.config.read().await)))
}

#[derive(Deserialize)]
struct WatchReq {
    alert_agent_offline: bool,
}

#[derive(Deserialize)]
struct UpdateSystemSettingsReq {
    panel_password: Option<String>,
    watch: Option<WatchReq>,
    edition: Option<String>,
    /// The address this browser opened the panel at.
    public_url: Option<String>,
}

async fn update_system_settings(State(state): State<AppState>, Json(req): Json<UpdateSystemSettingsReq>) -> ApiResult<Value> {
    let mut cfg = state.config.write().await;
    if let Some(e) = req.edition {
        ensure!(e == "lite" || e == "full", "界面模式只能是 lite 或 full");
        cfg.edition = Some(e);
    }
    if let Some(w) = req.watch {
        cfg.watch.alert_agent_offline = w.alert_agent_offline;
    }
    if let Some(u) = req.public_url {
        cfg.public_url = Some(crate::agent::public_server_url(Some(&u))?);
    }
    let mut new_token = None;
    if let Some(pw) = req.panel_password {
        let pw = pw.trim().to_string();
        if pw.is_empty() {
            ensure!(no_auth_optout(), "面板必须设置登录密码。忘记密码时，在服务器上运行 oci-pilot reset-password");
            ensure!(cfg.security.totp_secret.is_empty(), "请先关闭两步验证，再移除面板密码");
            cfg.panel_password.clear();
            cfg.security.tokens.retain(|t| t.kind != "session");
        } else {
            ensure!(pw.chars().count() >= 8, "面板密码至少 8 位");
            cfg.panel_password = crypto::hash_password(&pw);
            // Changing the password signs out every browser; this one gets a fresh session.
            cfg.security.tokens.retain(|t| t.kind != "session");
            let (tok, stored) = issue_token("浏览器会话", "session");
            cfg.security.tokens.push(stored);
            new_token = Some(tok);
        }
    }
    save(&state, &cfg).await?;
    let mut out = system_settings_json(&cfg);
    out["token"] = json!(new_token);
    Ok(Json(out))
}

async fn get_security(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let mine = bearer_from(&headers).map(|t| crypto::sha256_hex(&t));
    let cfg = state.config.read().await;
    let tokens: Vec<Value> = cfg
        .security
        .tokens
        .iter()
        .filter(|t| !crate::auth_guard::is_expired(t))
        .map(|t| {
            json!({
                "id": t.id, "name": t.name, "prefix": t.prefix, "kind": t.kind,
                "created_at": t.created_at, "last_used_at": token_last_used(&t.hash, t.last_used_at.as_deref()),
                "expires_at": crate::auth_guard::session_expires_at(t).map(|d| d.to_rfc3339()),
                "current": Some(&t.hash) == mine.as_ref(),
            })
        })
        .collect();
    Ok(Json(json!({
        "totp_enabled": !cfg.security.totp_secret.is_empty(),
        "has_password": !cfg.panel_password.is_empty() || env_password().is_some(),
        "master_key_fingerprint": crypto::master_fingerprint(),
        "master_key_from_env": crypto::master_key_from_env(),
        "encrypted_accounts": cfg.accounts.len(),
        "tokens": tokens,
        "session_idle_days": crate::auth_guard::SESSION_IDLE_DAYS,
        "session_max_days": crate::auth_guard::SESSION_MAX_DAYS,
        "login_max_fails": crate::auth_guard::MAX_FAILS,
        "login_lock_minutes": crate::auth_guard::lock_minutes(),
    })))
}

async fn totp_setup(State(state): State<AppState>) -> ApiResult<Value> {
    {
        let cfg = state.config.read().await;
        ensure!(!cfg.panel_password.is_empty() || env_password().is_some(), "请先设置面板密码，再开启两步验证");
    }
    let secret = crypto::totp_new_secret();
    *state.pending_totp.lock().await = Some(secret.clone());
    let uri = format!("otpauth://totp/OCI%20Pilot:admin?secret={}&issuer=OCI%20Pilot&algorithm=SHA1&digits=6&period=30", secret);
    Ok(Json(json!({ "secret": secret, "uri": uri })))
}

#[derive(Deserialize)]
struct CodeReq {
    code: String,
}

async fn totp_enable(State(state): State<AppState>, Json(req): Json<CodeReq>) -> ApiResult<Value> {
    let secret = state.pending_totp.lock().await.clone().ok_or_else(|| anyhow::anyhow!("请先生成密钥"))?;
    ensure!(crypto::totp_verify(&secret, &req.code), "验证码不正确，请确认手机时间准确");
    let mut cfg = state.config.write().await;
    cfg.security.totp_secret = secret;
    save(&state, &cfg).await?;
    *state.pending_totp.lock().await = None;
    Ok(Json(json!({ "totp_enabled": true })))
}

async fn totp_disable(State(state): State<AppState>, Json(req): Json<CodeReq>) -> ApiResult<Value> {
    let mut cfg = state.config.write().await;
    ensure!(crypto::totp_verify(&cfg.security.totp_secret, &req.code), "验证码不正确");
    cfg.security.totp_secret.clear();
    save(&state, &cfg).await?;
    Ok(Json(json!({ "totp_enabled": false })))
}

fn issue_token(name: &str, kind: &str) -> (String, StoredToken) {
    let raw = format!("{}_{}", if kind == "api" { "ocp" } else { "ocs" }, crypto::random_token(24));
    let stored = StoredToken {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.to_string(),
        hash: crypto::sha256_hex(&raw),
        prefix: raw.chars().take(10).collect(),
        created_at: chrono::Utc::now().to_rfc3339(),
        last_used_at: None,
        kind: kind.to_string(),
    };
    (raw, stored)
}

#[derive(Deserialize)]
struct NewTokenReq {
    name: String,
}

async fn create_api_token(State(state): State<AppState>, Json(req): Json<NewTokenReq>) -> ApiResult<Value> {
    let name = req.name.trim();
    ensure!(!name.is_empty(), "请填写令牌名称");
    let mut cfg = state.config.write().await;
    ensure!(!cfg.panel_password.is_empty() || env_password().is_some(), "面板未设置密码时 API 无需令牌；请先设置面板密码");
    let (raw, stored) = issue_token(name, "api");
    let id = stored.id.clone();
    cfg.security.tokens.push(stored);
    save(&state, &cfg).await?;
    Ok(Json(json!({ "id": id, "token": raw })))
}

async fn revoke_token(State(state): State<AppState>, Path(token_id): Path<String>) -> ApiResult<Value> {
    let mut cfg = state.config.write().await;
    cfg.security.tokens.retain(|t| t.id != token_id);
    save(&state, &cfg).await?;
    Ok(Json(json!({ "revoked": token_id })))
}

async fn rotate_master_key(State(state): State<AppState>) -> ApiResult<Value> {
    let cfg = state.config.write().await;
    // Write a sealed copy with the old key first so a crash mid-rotation is recoverable.
    let bak = state.config_path.with_file_name(format!("config.pre-rotate-{}.json", chrono::Utc::now().format("%Y%m%d%H%M%S")));
    std::fs::write(&bak, crate::config::sealed_json(&cfg)?)?;
    crypto::rotate_master_key()?;
    save(&state, &cfg).await?;
    let _ = std::fs::remove_file(&bak);
    Ok(Json(json!({ "master_key_fingerprint": crypto::master_fingerprint() })))
}

#[derive(Deserialize)]
struct ExportReq {
    password: String,
}

/// Full config (accounts with keys, proxies, notify, watch rules) sealed with a user password.
/// Sessions/API tokens and the panel password are deliberately excluded.
async fn backup_export(State(state): State<AppState>, Json(req): Json<ExportReq>) -> ApiResult<crypto::BackupEnvelope> {
    let mut cfg = state.config.read().await.clone();
    cfg.security = Default::default();
    cfg.panel_password.clear();
    let plain = serde_json::to_string(&cfg)?;
    Ok(Json(crypto::backup_seal(&req.password, &plain)?))
}

#[derive(Deserialize)]
struct ImportReq {
    password: String,
    backup: crypto::BackupEnvelope,
    /// "merge" (default): add accounts not present yet; "replace": accounts + notify + watch replaced
    #[serde(default)]
    mode: Option<String>,
}

async fn backup_import(State(state): State<AppState>, Json(req): Json<ImportReq>) -> ApiResult<Value> {
    let plain = crypto::backup_open(&req.password, &req.backup)?;
    let incoming: AppConfig = serde_json::from_str(&plain)?;
    let mut cfg = state.config.write().await;
    let replace = req.mode.as_deref() == Some("replace");
    let keys_before = cfg.ssh_keys.len();
    let bodies: HashMap<String, String> = incoming.ssh_keys.iter().map(|k| (k.id.clone(), sshkeys::key_body(&k.public_key))).collect();
    sshkeys::merge(&mut cfg, incoming.ssh_keys, incoming.default_ssh_key_id, replace);
    let ssh_keys_added = cfg.ssh_keys.len() - keys_before;
    for mut l in incoming.instance_logins {
        let here = bodies.get(&l.key_id).and_then(|b| cfg.ssh_keys.iter().find(|k| &sshkeys::key_body(&k.public_key) == b)).map(|k| k.id.clone());
        if let Some(id) = here
            && !cfg.instance_logins.iter().any(|x| x.instance_id == l.instance_id)
        {
            l.key_id = id;
            cfg.instance_logins.push(l);
        }
    }
    for p in incoming.proxy_pool {
        if !cfg.proxy_pool.contains(&p) {
            cfg.proxy_pool.push(p);
        }
    }
    let (mut added, mut skipped) = (0usize, 0usize);
    if replace {
        added = incoming.accounts.len();
        cfg.accounts = incoming.accounts;
        cfg.notify = incoming.notify;
        cfg.watch = incoming.watch;
        cfg.agents = incoming.agents;
        cfg.automation = incoming.automation;
    } else {
        for a in incoming.accounts {
            if cfg.accounts.iter().any(|x| x.id == a.id || same_identity(x, &a)) {
                skipped += 1;
            } else {
                cfg.accounts.push(a);
                added += 1;
            }
        }
        // What was built on those accounts comes along, unless it is here already.
        let here: Vec<String> = cfg.accounts.iter().map(|a| a.id.clone()).collect();
        let known = |id: &String| here.contains(id);
        for a in incoming.agents {
            if !cfg.agents.iter().any(|x| x.id == a.id) && a.account_id.as_ref().is_none_or(known) {
                cfg.agents.push(a);
            }
        }
        let (mine, theirs) = (&mut cfg.automation, incoming.automation);
        for p in theirs.dns_providers {
            if !mine.dns_providers.iter().any(|x| x.id == p.id) {
                mine.dns_providers.push(p);
            }
        }
        for r in theirs.ddns_records {
            if !mine.ddns_records.iter().any(|x| x.id == r.id || x.fqdn == r.fqdn && x.record_type == r.record_type) && known(&r.account_id) {
                mine.ddns_records.push(r);
            }
        }
        for p in theirs.snapshots {
            if !mine.snapshots.iter().any(|x| x.id == p.id || x.volume_id == p.volume_id) && known(&p.account_id) {
                mine.snapshots.push(p);
            }
        }
        for w in theirs.workflows {
            if !mine.workflows.iter().any(|x| x.id == w.id) {
                mine.workflows.push(w);
            }
        }
    }
    save(&state, &cfg).await?;
    let ids: Vec<String> = cfg.accounts.iter().map(|a| a.id.clone()).collect();
    drop(cfg);
    // Jobs of accounts that a "replace" removed have nothing left to work with.
    for j in state.grabber.list_jobs().await {
        if !ids.contains(&j.account_id) && matches!(j.status.as_str(), "RUNNING" | "QUEUED") {
            let _ = state.grabber.stop_job(&j.id).await;
        }
    }
    state.cache.clear().await;
    Ok(Json(json!({ "added": added, "skipped": skipped, "ssh_keys_added": ssh_keys_added, "mode": if replace { "replace" } else { "merge" } })))
}

// ============================================================
// Fleet
// ============================================================

#[derive(serde::Serialize)]
struct FleetAccountItem {
    account: AccountSummary,
    health: identity::HealthReport,
    audit: Option<identity::FreeTierAudit>,
}

#[derive(serde::Serialize)]
struct FleetSummary {
    total_accounts: usize,
    alive_accounts: usize,
    total_instances: usize,
    running_instances: usize,
    arm_ocpus_free: f64,
    arm_memory_gb_free: f64,
    orphaned_volumes: usize,
    active_grab_jobs: usize,
    active_tasks: usize,
}

#[derive(serde::Serialize)]
struct FleetOverviewResp {
    summary: FleetSummary,
    accounts: Vec<FleetAccountItem>,
}

/// One account's part of the overview, kept until refresh or a change in that account.
type Checked = (identity::HealthReport, Option<identity::FreeTierAudit>);

#[derive(Deserialize)]
pub(crate) struct FreshQ {
    /// "1": the user asked for new figures
    pub(crate) refresh: Option<String>,
    /// Optional single account id to refresh (leaving other accounts on cache).
    pub(crate) account_id: Option<String>,
}

impl FreshQ {
    pub(crate) fn wants_refresh(&self, acc_id: &str) -> bool {
        if self.refresh.is_none() {
            return false;
        }
        match self.account_id.as_deref().filter(|s| !s.is_empty()) {
            Some(target) => target == acc_id,
            None => true,
        }
    }

    /// True when the caller is retrying a single specific account and `acc_id` is NOT that target.
    pub(crate) fn is_single_other(&self, acc_id: &str) -> bool {
        self.account_id.as_deref().filter(|s| !s.is_empty()).is_some_and(|target| target != acc_id)
    }
}

async fn fleet_overview(State(state): State<AppState>, Query(q): Query<FreshQ>) -> Result<Response, ApiError> {
    let accounts = state.config.read().await.accounts.clone();
    let active_grab_jobs = state.grabber.list_jobs().await.into_iter().filter(|j| j.status == "RUNNING").count();
    let active_tasks = state.tasks.list().await.into_iter().filter(|t| t.status == "RUNNING").count();

    let mut set = JoinSet::new();
    // At most 3 accounts at a time, each started after a random pause, so tenancies sharing this
    // server's IP don't all call the cloud API in the same second.
    let gate = Arc::new(tokio::sync::Semaphore::new(3));
    for (idx, acc) in accounts.into_iter().enumerate() {
        let (gate, cache, fresh, skip_other) = (gate.clone(), state.cache.clone(), q.wants_refresh(&acc.id), q.is_single_other(&acc.id));
        set.spawn(async move {
            let summary = acc.redacted();
            let key = format!("/accounts/{}/~overview", acc.id);
            if !fresh {
                if let Some(((health, audit), at)) = cache.get_part::<Checked>(&key).await {
                    return (idx, at, FleetAccountItem { account: summary, health, audit });
                }
                if skip_other && let Some(((health, audit), at)) = cache.get_part_stale::<Checked>(&key).await {
                    return (idx, at, FleetAccountItem { account: summary, health, audit });
                }
            }
            if !fresh && patrol::given_up(&acc.id) {
                let health = identity::HealthReport {
                    account_id: acc.id.clone(),
                    account_name: acc.label(),
                    region: acc.region.clone(),
                    status: "AUTH_FAILED".into(),
                    http_status: 401,
                    latency_ms: 0,
                    availability_domains: vec![],
                    message: "Oracle 拒绝了这个账号的密钥，面板没有再去访问".into(),
                };
                return (idx, now_sec(), FleetAccountItem { account: summary, health, audit: None });
            }
            let _permit = gate.acquire_owned().await;
            if idx > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(rand::random_range(150..600))).await;
            }
            let (health, audit) = match OciClient::new(acc.clone()) {
                Ok(client) => {
                    let health = identity::health_check(&client).await;
                    let audit = if health.status == "ALIVE" { identity::free_tier_audit(&client).await.ok() } else { None };
                    (health, audit)
                }
                Err(e) => (key_error_report(&acc, e), None),
            };
            let transient = health.status == "RATE_LIMITED"
                || (health.status == "ALIVE" && audit.is_none())
                || (health.status == "ERROR" && (health.http_status == 0 || health.http_status >= 500));
            cache.put_part_status(key, &(&health, &audit), if transient { 503 } else { 200 }).await;
            (idx, now_sec(), FleetAccountItem { account: summary, health, audit })
        });
    }
    let mut indexed = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(item) = res {
            indexed.push(item);
        }
    }
    indexed.sort_by_key(|(idx, ..)| *idx);
    let at = indexed.iter().map(|x| x.1).min().unwrap_or_else(now_sec);
    let items: Vec<FleetAccountItem> = indexed.into_iter().map(|x| x.2).collect();

    let mut s = FleetSummary {
        total_accounts: items.len(),
        alive_accounts: 0,
        total_instances: 0,
        running_instances: 0,
        arm_ocpus_free: 0.0,
        arm_memory_gb_free: 0.0,
        orphaned_volumes: 0,
        active_grab_jobs,
        active_tasks,
    };
    for it in &items {
        if it.health.status == "ALIVE" {
            s.alive_accounts += 1;
        }
        if let Some(ref a) = it.audit {
            s.total_instances += a.total_instances;
            s.running_instances += a.running_instances;
            s.arm_ocpus_free += (a.arm_ocpus_limit - a.arm_ocpus_used).max(0.0);
            s.arm_memory_gb_free += (a.arm_memory_gb_limit - a.arm_memory_gb_used).max(0.0);
            s.orphaned_volumes += a.orphaned_volumes_count;
        }
    }
    // Account types are looked up along with the rest, at most once a day.
    if q.refresh.is_some() {
        tokio::spawn(async move { refresh_plans(&state).await });
    }
    Ok(([(crate::cache::FETCHED_AT, at.to_string())], Json(FleetOverviewResp { summary: s, accounts: items })).into_response())
}

#[derive(serde::Serialize)]
struct FleetInstance {
    account_id: String,
    account_name: String,
    tenancy_name: Option<String>,
    user_email: Option<String>,
    #[serde(flatten)]
    instance: compute::InstanceInfo,
}

#[derive(Deserialize)]
struct FleetInstancesQ {
    with_errors: Option<bool>,
    refresh: Option<String>,
    account_id: Option<String>,
}

fn now_sec() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

/// Check local cache / refused circuit-breaker for an account's machines without hitting Oracle.
async fn machines_cached(cache: &crate::cache::ApiCache, acc: &AccountConfig, skip_other: bool) -> Option<(Vec<compute::InstanceInfo>, Vec<PartialErr>, u64)> {
    let whole = format!("/accounts/{}/instances", acc.id);
    let partial = format!("/accounts/{}/~instances", acc.id);
    if let Some((list, at)) = cache.get_part(&whole).await {
        return Some((list, vec![], at));
    }
    if let Some(((list, errs), at)) = cache.get_part(&partial).await {
        return Some((list, errs, at));
    }
    if skip_other && let Some(((list, errs), at)) = cache.get_part_stale(&partial).await {
        return Some((list, errs, at));
    }
    if patrol::given_up(&acc.id) {
        return Some((
            vec![],
            vec![PartialErr {
                account_id: acc.id.clone(),
                account_name: acc.label(),
                region: acc.region.clone(),
                error: "Oracle 拒绝了这个账号的密钥，面板没有再去访问".into(),
            }],
            now_sec(),
        ));
    }
    None
}

/// Every machine of an account, as kept or (nothing kept, or `fresh`) from Oracle, and since when.
/// A complete list is the same thing as the account's own instances page, and shares its place.
async fn machines_of(cache: &crate::cache::ApiCache, acc: &AccountConfig, fresh: bool) -> (Vec<compute::InstanceInfo>, Vec<PartialErr>, u64) {
    let whole = format!("/accounts/{}/instances", acc.id);
    let partial = format!("/accounts/{}/~instances", acc.id);
    if !fresh && let Some(hit) = machines_cached(cache, acc, false).await {
        return hit;
    }
    let (list, errs) = instances_for_report(acc, &None).await;
    patrol::observe(&acc.id, &list, errs.is_empty());
    if errs.is_empty() {
        cache.remove(&partial).await;
        cache.put_part(whole, &list).await;
    } else {
        cache.remove(&whole).await;
        cache.put_part_status(partial, &(&list, &errs), 503).await;
    }
    (list, errs, now_sec())
}

async fn fleet_instances(State(state): State<AppState>, Query(q): Query<FleetInstancesQ>) -> Result<Response, ApiError> {
    let accounts = state.config.read().await.accounts.clone();
    let gate = Arc::new(tokio::sync::Semaphore::new(3));
    let mut set = JoinSet::new();
    for (idx, acc) in accounts.into_iter().enumerate() {
        let (cache, gate) = (state.cache.clone(), gate.clone());
        let fresh = q.refresh.is_some() && q.account_id.as_deref().filter(|s| !s.is_empty()).is_none_or(|t| t == acc.id);
        let skip_other = q.account_id.as_deref().filter(|s| !s.is_empty()).is_some_and(|t| t != acc.id);
        set.spawn(async move {
            // Serve cache hits and refused accounts immediately with zero semaphore/jitter delay.
            let (insts, errs, at) = if !fresh && let Some(hit) = machines_cached(&cache, &acc, skip_other).await {
                hit
            } else {
                let _permit = gate.acquire_owned().await;
                if idx > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(rand::random_range(100..400))).await;
                }
                machines_of(&cache, &acc, true).await
            };
            let mapped = insts
                .into_iter()
                .map(|instance| FleetInstance {
                    account_id: acc.id.clone(),
                    account_name: acc.name.clone(),
                    tenancy_name: acc.tenancy_name.clone(),
                    user_email: acc.user_email.clone(),
                    instance,
                })
                .collect::<Vec<_>>();
            (mapped, errs, at)
        });
    }
    let mut all = Vec::new();
    let mut errors = Vec::new();
    let mut oldest = now_sec();
    while let Some(res) = set.join_next().await {
        if let Ok((mut list, mut errs, at)) = res {
            oldest = oldest.min(at);
            all.append(&mut list);
            errors.append(&mut errs);
        }
    }
    all.sort_by(|a, b| a.instance.region.cmp(&b.instance.region).then_with(|| a.instance.display_name.cmp(&b.instance.display_name)));
    let body = if q.with_errors == Some(true) {
        json!({ "items": all, "errors": errors })
    } else {
        serde_json::to_value(all)?
    };
    Ok(([(crate::cache::FETCHED_AT, oldest.to_string())], Json(body)).into_response())
}

#[derive(Deserialize)]
struct BatchGroupReq {
    account_ids: Vec<String>,
    group: Option<String>,
}

async fn batch_set_group(State(state): State<AppState>, Json(req): Json<BatchGroupReq>) -> ApiResult<Value> {
    let g = req.group.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mut cfg = state.config.write().await;
    let mut updated = 0usize;
    for acc in &mut cfg.accounts {
        if req.account_ids.contains(&acc.id) {
            acc.group = g.clone();
            updated += 1;
        }
    }
    save_config(&state.config_path, &cfg)?;
    Ok(Json(json!({ "updated": updated, "group": g })))
}

#[derive(Deserialize)]
struct BatchProxyReq {
    account_ids: Vec<String>,
    /// Empty list = clear proxy; 1 item = shared proxy; multiple items = round-robin pool.
    proxies: Vec<String>,
}

async fn batch_set_proxy(State(state): State<AppState>, Json(req): Json<BatchProxyReq>) -> ApiResult<Value> {
    let pool: Vec<String> = req
        .proxies
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut cfg = state.config.write().await;
    let mut updated = 0usize;
    for acc in &mut cfg.accounts {
        if req.account_ids.contains(&acc.id) {
            acc.proxy = if pool.is_empty() {
                None
            } else {
                Some(pool[updated % pool.len()].clone())
            };
            updated += 1;
        }
    }
    save_config(&state.config_path, &cfg)?;
    Ok(Json(json!({ "updated": updated, "pool_size": pool.len() })))
}

#[derive(Deserialize)]
struct BatchSyncReq {
    account_ids: Vec<String>,
}

async fn batch_sync_accounts(State(state): State<AppState>, Json(req): Json<BatchSyncReq>) -> ApiResult<Value> {
    let targets: Vec<AccountConfig> = {
        let cfg = state.config.read().await;
        cfg.accounts
            .iter()
            .filter(|a| req.account_ids.contains(&a.id))
            .cloned()
            .collect()
    };
    let gate = Arc::new(tokio::sync::Semaphore::new(3));
    let mut set = JoinSet::new();
    for (idx, acc) in targets.into_iter().enumerate() {
        let gate = gate.clone();
        set.spawn(async move {
            let _permit = gate.acquire_owned().await;
            if idx > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(rand::random_range(150..500))).await;
            }
            (acc.id.clone(), enrich(&acc).await)
        });
    }
    let mut synced = 0usize;
    let mut failed = 0usize;
    let mut updates = Vec::new();
    while let Some(Ok(u)) = set.join_next().await {
        updates.push(u);
    }
    {
        let mut cfg = state.config.write().await;
        for (id, e) in updates {
            if let (Some(acc), Some(e)) = (cfg.accounts.iter_mut().find(|a| a.id == id), e) {
                apply_enrich(acc, e);
                synced += 1;
            } else {
                failed += 1;
            }
        }
        save_config(&state.config_path, &cfg)?;
    }
    Ok(Json(json!({ "synced": synced, "failed": failed })))
}

#[derive(Deserialize)]
struct FleetBatchGrabReq {
    account_ids: Vec<String>,
    #[serde(flatten)]
    template: GrabTemplate,
}

/// GrabRequest minus account_id (applied to every selected account).
#[derive(Deserialize)]
struct GrabTemplate {
    #[serde(flatten)]
    rest: serde_json::Map<String, Value>,
}

async fn fleet_batch_grab(State(state): State<AppState>, Json(req): Json<FleetBatchGrabReq>) -> ApiResult<Value> {
    let accounts: Vec<AccountConfig> = state.config.read().await.accounts.iter().filter(|a| req.account_ids.contains(&a.id)).cloned().collect();
    let gate = Arc::new(tokio::sync::Semaphore::new(3));
    let mut set = JoinSet::new();
    // One generated pair is shared by every account of the batch that has no key of its own.
    let mut generated: Option<sshkeys::Resolved> = None;
    let mut failed = Vec::new();
    for (idx, acc) in accounts.into_iter().enumerate() {
        let (grabber, gate) = (state.grabber.clone(), gate.clone());
        let mut m = req.template.rest.clone();
        m.insert("account_id".into(), json!(acc.id));
        let mut parsed: Result<GrabRequest, _> = serde_json::from_value(Value::Object(m));
        if let Ok(r) = parsed.as_mut() {
            seed_agent(r)?;
            match sshkeys::resolve_for_batch(&state, &acc, r, &mut generated).await {
                Ok(()) => {}
                Err(e) => {
                    failed.push(json!({ "account": acc.label(), "error": format!("{:#}", e) }));
                    continue;
                }
            }
        }
        set.spawn(async move {
            let _permit = gate.acquire_owned().await;
            if idx > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(rand::random_range(250..900))).await;
            }
            let label = acc.label();
            let job_req = parsed.map_err(|e| (label.clone(), e.to_string()))?;
            grabber.start_job(acc, job_req).await.map(hide_token).map_err(|e| (label, format!("{:#}", e)))
        });
    }
    let mut started = Vec::new();
    while let Some(Ok(inner)) = set.join_next().await {
        match inner {
            Ok(job) => started.push(job),
            Err((acc, error)) => failed.push(json!({ "account": acc, "error": error })),
        }
    }
    if let Some(k) = generated.as_ref().filter(|_| started.is_empty()) {
        sshkeys::discard(&state, k).await;
        generated = None;
    }
    Ok(Json(json!({ "started": started, "failed": failed, "generated_key": generated })))
}

#[derive(Deserialize)]
struct FleetAccountIdsReq {
    account_ids: Vec<String>,
}

async fn fleet_batch_open_ports(State(state): State<AppState>, Json(req): Json<FleetAccountIdsReq>) -> ApiResult<Value> {
    let accounts: Vec<AccountConfig> = {
        let cfg = state.config.read().await;
        cfg.accounts.iter().filter(|a| req.account_ids.contains(&a.id)).cloned().collect()
    };
    let gate = Arc::new(tokio::sync::Semaphore::new(3));
    let mut set = JoinSet::new();
    for (idx, acc) in accounts.into_iter().enumerate() {
        let gate = gate.clone();
        set.spawn(async move {
            let _permit = gate.acquire_owned().await;
            if idx > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(rand::random_range(150..500))).await;
            }
            let label = acc.label();
            let base = match OciClient::new(acc.clone()) {
                Ok(c) => c,
                Err(e) => return json!({ "account": label, "ok": false, "error": format!("{:#}", e) }),
            };
            let mut opened = 0usize;
            let mut err = None;
            for r in acc.regions() {
                let client = base.with_region(&r);
                match network::list_security_lists(&client).await {
                    Ok(lists) => {
                        for sl in lists {
                            if network::open_all_ports(&client, &sl.id).await.is_ok() {
                                opened += 1;
                            }
                        }
                    }
                    Err(e) => err = Some(format!("{}: {:#}", r, e)),
                }
            }
            json!({ "account": label, "ok": err.is_none() || opened > 0, "opened_lists": opened, "error": err })
        });
    }
    let mut results = Vec::new();
    while let Some(Ok(v)) = set.join_next().await {
        results.push(v);
    }
    Ok(Json(json!({ "results": results })))
}

#[derive(Deserialize)]
struct BatchAddAccountsReq {
    items: Vec<AddAccountReq>,
}

async fn batch_add_accounts(State(state): State<AppState>, Json(req): Json<BatchAddAccountsReq>) -> ApiResult<Value> {
    let gate = Arc::new(tokio::sync::Semaphore::new(3));
    let mut set = JoinSet::new();
    for (idx, item) in req.items.into_iter().enumerate() {
        let gate = gate.clone();
        set.spawn(async move {
            let _permit = gate.acquire_owned().await;
            if idx > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(rand::random_range(150..500))).await;
            }
            let name = item.name.clone().unwrap_or_default();
            build_account(item).await.map_err(|e| (idx, name, format!("{:#}", e)))
        });
    }
    let mut built = Vec::new();
    let mut failed = Vec::new();
    while let Some(Ok(inner)) = set.join_next().await {
        match inner {
            Ok(acc) => built.push(acc),
            Err((idx, name, error)) => failed.push(json!({ "index": idx, "name": name, "error": error })),
        }
    }
    let mut cfg = state.config.write().await;
    let mut added = Vec::new();
    let mut rekeyed = Vec::new();
    for acc in built {
        if cfg.accounts.iter().any(|a| same_identity(a, &acc)) {
            failed.push(json!({ "index": -1, "name": acc.label(), "error": "已导入过" }));
        } else if let Some(slot) = cfg.accounts.iter_mut().find(|a| same_user(a, &acc)) {
            rekey(slot, &acc);
            added.push(slot.redacted());
            rekeyed.push(slot.clone());
        } else {
            added.push(acc.redacted());
            cfg.accounts.push(acc);
        }
    }
    if !added.is_empty() {
        save(&state, &cfg).await?;
    }
    drop(cfg);
    for a in &rekeyed {
        after_rekey(&state, a).await;
    }
    Ok(Json(json!({ "added": added, "failed": failed })))
}

// ============================================================
// Server, auth, background monitor
// ============================================================

pub async fn run_server(host: &str, port: u16) -> anyhow::Result<()> {
    let config_path = crate::config::default_config_path();
    let data_dir = config_path.parent().unwrap_or_else(|| std::path::Path::new("data")).to_path_buf();
    let mut cfg = load_config(&config_path)?;
    cfg.defaults_round = 1;
    crate::inbox::init(&data_dir);
    patrol::init(&data_dir);
    let state = AppState {
        config_path,
        config: Arc::new(RwLock::new(cfg)),
        grabber: GrabberManager::default(),
        tasks: TaskManager::default(),
        pending_totp: Arc::new(Mutex::new(None)),
        cache: {
            let c = crate::cache::ApiCache::load(data_dir.join("cache.json"));
            crate::cache::set_global(c.clone());
            c
        },
        health_history: crate::health_history::HealthHistoryStore::load(data_dir.join("health_history.json")),
    };
    // Bind before anything touches persisted state: a second instance (or a busy port) must exit
    // without resuming jobs, generating keys or rewriting jobs.json on its way out.
    let addr = format!("{}:{}", host, port);
    let listener = anyhow::Context::with_context(tokio::net::TcpListener::bind(&addr).await, || format!("无法监听 {}", addr))?;
    tracing::info!("OCI Pilot Web + API listening on http://{}", addr);
    notify::init(state.config.clone());
    lifecycle::init(state.clone());
    {
        let accounts = state.config.read().await.accounts.clone();
        let s2 = state.clone();
        tokio::spawn(async move {
            for (id, mut req) in s2.grabber.jobs_without_key().await {
                let Some(acc) = accounts.iter().find(|a| a.id == req.account_id) else { continue };
                match sshkeys::resolve_for_grab(&s2, acc, &mut req).await {
                    Ok(Some(k)) => s2.grabber.set_request(&id, req, format!("[恢复] 任务没有指定 SSH 密钥，将使用「{}」", k.name)).await,
                    Ok(None) => {}
                    Err(e) => tracing::warn!("为抢机任务 {} 准备 SSH 密钥失败：{:#}", id, e),
                }
            }
            s2.grabber.resume_jobs(&accounts).await;
            s2.tasks.resume_all(&s2).await;
        });
    }
    save(&state, &*state.config.read().await).await?;
    apply_pending_reset(&state).await;
    crate::backup::spawn(data_dir.clone());
    crate::selfupdate::spawn_auto(data_dir.clone());
    crate::updater::spawn(data_dir.clone(), move |title, body| {
        tokio::spawn(Msg::info(title, body).link("/settings/system").send());
    });
    patrol::spawn(state.clone());
    crate::automation::spawn(state.clone());
    crate::tgbot::spawn(state.clone());
    let app = build_router(state.clone());
    // Listening: a self-upgrade that restarted into this version has succeeded.
    crate::selfupdate::finalize(&data_dir);
    let shut_state = state.clone();
    let shutdown = async move {
        shutdown_signal().await;
        tracing::info!("收到退出信号，立即唤醒长轮询并刷新缓存与状态到磁盘...");
        // Wake 25s agent long-polls immediately so axum finishes well inside Docker's 10s stop window.
        crate::agent::begin_shutdown();
        flush_all_state(&shut_state).await;
    };
    let serve = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown);
    if let Err(e) = serve.await {
        tracing::warn!("HTTP 服务退出异常：{:#}", e);
    }
    // Second quick flush to capture any last in-flight writes before exiting.
    flush_all_state(&state).await;
    Ok(())
}

async fn flush_all_state(state: &AppState) {
    state.cache.flush_now().await;
    crate::agent_history::flush_now();
    if has_token_touches() {
        let mut cfg = state.config.write().await;
        if flush_token_touches(&mut cfg) {
            let _ = save(state, &cfg).await;
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

/// Token `last_used_at` stamps are buffered here instead of acquiring `state.config.write()`
/// on every authenticated request, then merged into config periodically and on shutdown.
static TOKEN_TOUCHES: std::sync::LazyLock<std::sync::Mutex<HashMap<String, String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

pub(crate) fn touch_token(hash: &str) {
    let ts = chrono::Utc::now().to_rfc3339();
    TOKEN_TOUCHES.lock().unwrap_or_else(|e| e.into_inner()).insert(hash.to_string(), ts);
}

pub(crate) fn token_last_used(hash: &str, saved: Option<&str>) -> Option<String> {
    if let Some(ts) = TOKEN_TOUCHES.lock().unwrap_or_else(|e| e.into_inner()).get(hash) {
        return Some(ts.clone());
    }
    saved.map(String::from)
}

pub(crate) fn has_token_touches() -> bool {
    !TOKEN_TOUCHES.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

pub(crate) fn flush_token_touches(cfg: &mut AppConfig) -> bool {
    let drained: HashMap<String, String> = {
        let mut g = TOKEN_TOUCHES.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_empty() {
            return false;
        }
        std::mem::take(&mut *g)
    };
    let mut changed = false;
    for t in &mut cfg.security.tokens {
        if let Some(ts) = drained.get(&t.hash) {
            t.last_used_at = Some(ts.clone());
            changed = true;
        }
    }
    for t in &mut cfg.security.ai_tokens {
        if let Some(ts) = drained.get(&t.hash) {
            t.last_used_at = Some(ts.clone());
            changed = true;
        }
    }
    changed
}

fn env_password() -> Option<String> {
    std::env::var("OCI_PILOT_PASSWORD").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

async fn auth_enabled(state: &AppState) -> bool {
    env_password().is_some() || !state.config.read().await.panel_password.is_empty()
}

/// Explicit opt-out for local-only installs: `OCI_PILOT_NO_AUTH=1` keeps a password-less panel open.
/// Without it, a panel with no password only serves the first-run setup page.
fn no_auth_optout() -> bool {
    std::env::var("OCI_PILOT_NO_AUTH").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false)
}

pub(crate) async fn needs_setup(state: &AppState) -> bool {
    !no_auth_optout() && !auth_enabled(state).await
}

async fn check_password(state: &AppState, pw: &str) -> bool {
    if let Some(env) = env_password() {
        return crypto::constant_eq(env.as_bytes(), pw.trim().as_bytes());
    }
    crypto::verify_password(&state.config.read().await.panel_password, pw.trim())
}

fn bearer_from(h: &HeaderMap) -> Option<String> {
    h.get("x-pilot-token")
        .and_then(|v| v.to_str().ok())
        .map(String::from)
        .or_else(|| h.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(String::from))
        .filter(|s| !s.is_empty())
}

fn bearer(req: &Request) -> Option<String> {
    bearer_from(req.headers())
}

async fn auth_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if !auth_enabled(&state).await {
        if no_auth_optout() {
            return next.run(req).await;
        }
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "面板还没有设置登录密码", "needs_setup": true }))).into_response();
    }
    if let Some(tok) = bearer(&req) {
        let h = crypto::sha256_hex(&tok);
        let (ok, expired) = {
            let cfg = state.config.read().await;
            match cfg.security.tokens.iter().find(|t| crypto::constant_eq(t.hash.as_bytes(), h.as_bytes())) {
                Some(t) if crate::auth_guard::is_expired(t) => (false, true),
                Some(_) => (true, false),
                None => (false, false),
            }
        };
        if expired {
            let mut cfg = state.config.write().await;
            cfg.security.tokens.retain(|t| !crypto::constant_eq(t.hash.as_bytes(), h.as_bytes()));
        }
        if ok {
            touch_token(&h);
            return next.run(req).await;
        }
    }
    (StatusCode::UNAUTHORIZED, Json(json!({ "error": "未登录或登录已过期" }))).into_response()
}

async fn auth_status(State(state): State<AppState>) -> ApiResult<Value> {
    let setup = needs_setup(&state).await;
    let cfg = state.config.read().await;
    Ok(Json(json!({
        "locked": env_password().is_some() || !cfg.panel_password.is_empty(),
        "needs_setup": setup,
        "totp": !cfg.security.totp_secret.is_empty(),
    })))
}

fn too_many(secs: u64) -> Response {
    let mins = secs.div_ceil(60);
    (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": format!("尝试次数过多，请 {} 分钟后再试", mins), "retry_after": secs }))).into_response()
}

/// Count a failed attempt; tell the user how many are left and alert when the IP gets locked.
async fn login_failed(ip: &str, msg: &str, need_totp: bool) -> Response {
    // Record the failure before sleeping so concurrent bursts cannot race past MAX_FAILS.
    let res = crate::auth_guard::fail(ip);
    // A small fixed delay makes scripted guessing slower without hurting a human.
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    match res {
        Some(left) if left <= 2 => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": format!("{}，再错 {} 次将锁定 {} 分钟", msg, left, crate::auth_guard::lock_minutes()), "need_totp": need_totp })),
        )
            .into_response(),
        Some(_) => (StatusCode::UNAUTHORIZED, Json(json!({ "error": msg, "need_totp": need_totp }))).into_response(),
        None => {
            tracing::warn!("面板登录：{} 连续 {} 次失败，已锁定 {} 分钟", ip, crate::auth_guard::MAX_FAILS, crate::auth_guard::lock_minutes());
            let body = format!("IP {} 连续 {} 次输错面板密码或验证码，已被锁定 {} 分钟。如果不是你本人，请检查面板是否暴露在公网。", ip, crate::auth_guard::MAX_FAILS, crate::auth_guard::lock_minutes());
            tokio::spawn(Msg::bad("面板登录被锁定", body).link("/settings/security").send());
            too_many(crate::auth_guard::lock_minutes() * 60)
        }
    }
}

fn new_session(cfg: &mut AppConfig) -> String {
    let (raw, stored) = issue_token("浏览器会话", "session");
    cfg.security.tokens.push(stored);
    cfg.security.tokens.retain(|t| !crate::auth_guard::is_expired(t));
    // Keep at most 20 browser sessions.
    let sessions = cfg.security.tokens.iter().filter(|t| t.kind == "session").count();
    if sessions > 20 {
        let mut drop = sessions - 20;
        cfg.security.tokens.retain(|t| {
            if t.kind == "session" && drop > 0 {
                drop -= 1;
                false
            } else {
                true
            }
        });
    }
    raw
}

#[derive(Deserialize)]
struct LoginReq {
    password: String,
    #[serde(default)]
    code: Option<String>,
}

async fn auth_login(State(state): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(req): Json<LoginReq>) -> Response {
    let ip = crate::auth_guard::client_ip(peer, &headers);
    if let Err(secs) = crate::auth_guard::check(&ip) {
        return too_many(secs);
    }
    if !auth_enabled(&state).await {
        if no_auth_optout() {
            return (StatusCode::OK, Json(json!({ "ok": true, "token": "" }))).into_response();
        }
        return (StatusCode::CONFLICT, Json(json!({ "error": "面板还没有设置登录密码", "needs_setup": true }))).into_response();
    }
    if !check_password(&state, &req.password).await {
        return login_failed(&ip, "密码错误", false).await;
    }
    let totp = state.config.read().await.security.totp_secret.clone();
    if !totp.is_empty() {
        match req.code.as_deref().filter(|c| !c.trim().is_empty()) {
            None => return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "请输入两步验证码", "need_totp": true }))).into_response(),
            Some(c) if !crypto::totp_verify(&totp, c) => return login_failed(&ip, "验证码错误", true).await,
            _ => {}
        }
    }
    crate::auth_guard::success(&ip);
    let mut cfg = state.config.write().await;
    let raw = new_session(&mut cfg);
    let _ = save(&state, &cfg).await;
    (StatusCode::OK, Json(json!({ "ok": true, "token": raw }))).into_response()
}

#[derive(Deserialize)]
struct SetupReq {
    password: String,
}

/// First run: set the panel password. Only works while no password exists.
async fn auth_setup(State(state): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(req): Json<SetupReq>) -> Response {
    let ip = crate::auth_guard::client_ip(peer, &headers);
    if let Err(secs) = crate::auth_guard::check(&ip) {
        return too_many(secs);
    }
    let pw = req.password.trim().to_string();
    if pw.chars().count() < 8 {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "密码至少 8 位" }))).into_response();
    }
    if env_password().is_some() {
        return (StatusCode::CONFLICT, Json(json!({ "error": "密码由环境变量 OCI_PILOT_PASSWORD 提供" }))).into_response();
    }
    let mut cfg = state.config.write().await;
    // Checked under the write lock so two first-run requests can't both win.
    if !cfg.panel_password.is_empty() {
        return (StatusCode::CONFLICT, Json(json!({ "error": "面板已经设置过密码，请直接登录" }))).into_response();
    }
    let mut next_cfg = cfg.clone();
    next_cfg.panel_password = crypto::hash_password(&pw);
    next_cfg.security.tokens.retain(|t| t.kind != "session");
    let raw = new_session(&mut next_cfg);
    if let Err(e) = save(&state, &next_cfg).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": format!("保存失败：{:#}", e) }))).into_response();
    }
    *cfg = next_cfg;
    tracing::info!("面板密码已在首次设置页设置（来自 {}）", ip);
    (StatusCode::OK, Json(json!({ "ok": true, "token": raw }))).into_response()
}

async fn auth_logout(State(state): State<AppState>, req: Request) -> ApiResult<Value> {
    if let Some(tok) = bearer(&req) {
        let h = crypto::sha256_hex(&tok);
        let mut cfg = state.config.write().await;
        cfg.security.tokens.retain(|t| !(t.kind == "session" && t.hash == h));
        save(&state, &cfg).await?;
    }
    Ok(Json(json!({ "ok": true })))
}

/// Apply a `oci-pilot reset-password` request: clear the password (and 2FA unless kept) and sign
/// out every browser. The panel then shows the first-run setup page.
pub(crate) async fn apply_pending_reset(state: &AppState) {
    let Some(r) = crate::auth_guard::take_reset() else { return };
    let mut cfg = state.config.write().await;
    cfg.panel_password.clear();
    if !r.keep_totp {
        cfg.security.totp_secret.clear();
    }
    cfg.security.tokens.retain(|t| t.kind != "session");
    match save(state, &cfg).await {
        Ok(()) => tracing::warn!("已按命令行请求重置面板密码{}，请打开面板重新设置", if r.keep_totp { "" } else { "和两步验证" }),
        Err(e) => tracing::error!("重置面板密码失败：{:#}", e),
    }
}

async fn revoke_other_sessions(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let mine = bearer_from(&headers).map(|t| crypto::sha256_hex(&t));
    let mut cfg = state.config.write().await;
    let before = cfg.security.tokens.len();
    cfg.security.tokens.retain(|t| t.kind != "session" || Some(&t.hash) == mine.as_ref());
    let removed = before - cfg.security.tokens.len();
    save(&state, &cfg).await?;
    Ok(Json(json!({ "removed": removed })))
}

fn data_dir_of(state: &AppState) -> PathBuf {
    state.config_path.parent().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("data"))
}

async fn update_info(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(crate::updater::info(&data_dir_of(&state))))
}

async fn update_check(State(state): State<AppState>) -> ApiResult<Value> {
    let dir = data_dir_of(&state);
    crate::updater::check_manual(&dir).await?;
    Ok(Json(crate::updater::info(&dir)))
}

async fn update_apply(State(state): State<AppState>) -> ApiResult<Value> {
    let dir = data_dir_of(&state);
    crate::updater::request_upgrade(&dir)?;
    tracing::info!("upgrade requested from the panel");
    Ok(Json(crate::updater::info(&dir)))
}

async fn update_rollback(State(state): State<AppState>) -> ApiResult<Value> {
    let dir = data_dir_of(&state);
    let prev = crate::selfupdate::rollback(&dir)?;
    tracing::info!("rollback to v{} requested from the panel", prev);
    Ok(Json(crate::updater::info(&dir)))
}

#[derive(Deserialize)]
struct UpdateAutoReq {
    auto: bool,
}

async fn update_auto(State(state): State<AppState>, Json(req): Json<UpdateAutoReq>) -> ApiResult<Value> {
    let dir = data_dir_of(&state);
    crate::updater::set_auto(&dir, req.auto)?;
    Ok(Json(crate::updater::info(&dir)))
}

async fn list_backups(State(state): State<AppState>) -> ApiResult<Value> {
    let dir = data_dir_of(&state);
    Ok(Json(json!({
        "dir": dir.join("backups").to_string_lossy(),
        "keep": crate::backup::KEEP,
        "items": crate::backup::list(&dir),
    })))
}

async fn run_backup_now(State(state): State<AppState>) -> ApiResult<crate::backup::BackupInfo> {
    let dir = data_dir_of(&state);
    // Write the in-memory config first so the copy is current.
    {
        let cfg = state.config.read().await;
        save(&state, &cfg).await?;
    }
    Ok(Json(tokio::task::spawn_blocking(move || crate::backup::run(&dir)).await??))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn test_state(dir: &std::path::Path) -> AppState {
        AppState {
            config_path: dir.join("config.json"),
            config: Arc::new(RwLock::new(AppConfig::default())),
            grabber: GrabberManager::default(),
            tasks: TaskManager::default(),
            pending_totp: Arc::new(Mutex::new(None)),
            cache: crate::cache::ApiCache::load(dir.join("cache.json")),
            health_history: crate::health_history::HealthHistoryStore::load(dir.join("health_history.json")),
        }
    }

    /// axum panics on conflicting routes only when the router is built; build it in a test.
    #[test]
    fn routes_do_not_conflict() {
        let dir = std::env::temp_dir().join(format!("oci-pilot-routes-{}", uuid::Uuid::new_v4()));
        let _ = build_router(test_state(&dir));
        let _ = std::fs::remove_dir_all(dir);
    }
}
