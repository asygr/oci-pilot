//! What Oracle answered, kept on disk. A page shows the kept answer, however old, together with its
//! age; Oracle is asked only when there is none, or when the user presses refresh (`refresh=1`).
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;

use crate::api::AppState;

const MAX_CACHE_BODY_BYTES: usize = 2 * 1024 * 1024; // 2 MB stored at most
/// Response header: unix time at which Oracle gave the answer.
pub const FETCHED_AT: &str = "x-fetched-at";
const MAX_ENTRIES: usize = 1000;
const MAX_PASSTHROUGH_BYTES: usize = 256 * 1024 * 1024;

static GLOBAL: std::sync::OnceLock<ApiCache> = std::sync::OnceLock::new();

/// Register the process-wide cache so background jobs (grabber, workflows, bot, tasks) can invalidate it.
pub fn set_global(cache: ApiCache) {
    let _ = GLOBAL.set(cache);
}

/// Drop cached reads for an account after a change made outside an HTTP request.
pub fn invalidate(account_id: &str) {
    if let Some(c) = GLOBAL.get() {
        let c = c.clone();
        let id = account_id.to_string();
        tokio::spawn(async move { c.invalidate_account(&id).await });
    }
}

/// Share an already-fetched Oracle response with another page's cache entry so opening that page
/// does not issue duplicate Oracle calls.
pub fn warm_part<T: Serialize>(key: String, v: &T) {
    if let Some(c) = GLOBAL.get()
        && let Ok(body) = serde_json::to_string(v)
    {
        let c = c.clone();
        tokio::spawn(async move { c.put(key, 200, body).await });
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    body: String,
    stored_at: u64,
    /// HTTP status; failures are kept for a while too.
    #[serde(default = "ok_status")]
    status: u16,
}

fn ok_status() -> u16 {
    200
}

impl CacheEntry {
    fn usable(&self, key: &str, now: u64) -> bool {
        let age = now.saturating_sub(self.stored_at);
        if self.status == 429 || self.status >= 500 {
            return age < 60; // transient failures expire quickly so retries heal
        }
        if self.status != 200 {
            return age < 600; // forms have no refresh button: a failure must not stick to them
        }
        !is_catalogue(key.split('?').next().unwrap_or(key)) || age < 7 * 86400
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheStats {
    pub entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub disk_path: String,
}

#[derive(Clone)]
pub struct ApiCache {
    entries: Arc<RwLock<HashMap<String, CacheEntry>>>,
    path: PathBuf,
    dirty: Arc<AtomicBool>,
    hits: Arc<AtomicU64>,
    misses: Arc<AtomicU64>,
}

fn now_sec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl ApiCache {
    pub fn load(path: PathBuf) -> Self {
        let now = now_sec();
        let initial: HashMap<String, CacheEntry> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, CacheEntry>>(&s).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|(k, e)| e.usable(k, now))
            .collect();
        Self {
            entries: Arc::new(RwLock::new(initial)),
            path,
            dirty: Arc::new(AtomicBool::new(false)),
            hits: Arc::new(AtomicU64::new(0)),
            misses: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The kept answer: HTTP status, body, unix time it came in.
    pub async fn get(&self, key: &str) -> Option<(u16, String, u64)> {
        let map = self.entries.read().await;
        let e = map.get(key).filter(|e| e.usable(key, now_sec()))?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some((e.status, e.body.clone(), e.stored_at))
    }

    pub async fn put(&self, key: String, status: u16, body: String) {
        {
            let mut map = self.entries.write().await;
            map.insert(key, CacheEntry { body, stored_at: now_sec(), status });
            if map.len() > MAX_ENTRIES {
                let drop_n = (map.len() - MAX_ENTRIES) + (MAX_ENTRIES / 5);
                let mut order: Vec<(u64, String)> = map.iter().map(|(k, e)| (e.stored_at, k.clone())).collect();
                order.sort_unstable();
                for (_, k) in order.into_iter().take(drop_n) {
                    map.remove(&k);
                }
            }
        }
        self.schedule_flush();
    }

    /// A value the panel puts together itself, such as one account's part of a fleet page.
    pub async fn get_part<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<(T, u64)> {
        let (_, body, at) = self.get(key).await?;
        Some((serde_json::from_str(&body).ok()?, at))
    }

    /// Return a cached composite part even if its short error TTL has elapsed (used when retrying
    /// a single account so non-targeted accounts never get re-queried against Oracle).
    pub async fn get_part_stale<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<(T, u64)> {
        let (body, at) = {
            let map = self.entries.read().await;
            let e = map.get(key)?;
            (e.body.clone(), e.stored_at)
        };
        Some((serde_json::from_str(&body).ok()?, at))
    }

    pub async fn put_part<T: Serialize>(&self, key: String, v: &T) {
        self.put_part_status(key, v, 200).await;
    }

    /// Store a composite cache part with an explicit status (e.g. 503 for transient errors so they
    /// expire after 60s instead of sticking permanently as HTTP 200).
    pub async fn put_part_status<T: Serialize>(&self, key: String, v: &T, status: u16) {
        if let Ok(body) = serde_json::to_string(v) {
            self.put(key, status, body).await;
        }
    }

    /// Immediately flush pending cache entries to disk (used on graceful shutdown).
    pub async fn flush_now(&self) {
        self.dirty.store(false, Ordering::SeqCst);
        let now = now_sec();
        let snapshot: HashMap<String, CacheEntry> = {
            let map = self.entries.read().await;
            map.iter()
                .filter(|(k, e)| e.usable(k, now))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        if let Ok(json) = serde_json::to_string(&snapshot) {
            let path = self.path.clone();
            let _ = tokio::task::spawn_blocking(move || crate::crypto::write_secret_file(&path, &json)).await;
        }
    }

    async fn drop_where(&self, gone: impl Fn(&str) -> bool) {
        let removed = {
            let mut map = self.entries.write().await;
            let before = map.len();
            map.retain(|k, _| !gone(k.split('?').next().unwrap_or(k)));
            before != map.len()
        };
        if removed {
            self.schedule_flush();
        }
    }

    pub async fn remove(&self, key: &str) {
        self.drop_where(|k| k == key).await;
    }

    /// Something changed in this account. Other accounts, and what a change cannot affect at once
    /// (catalogues, billing figures), stay.
    pub async fn invalidate_account(&self, account_id: &str) {
        let mine = format!("/accounts/{}/", account_id);
        self.drop_where(|k| k.starts_with(&mine) && !is_catalogue(k) && !is_billing(k)).await;
    }

    /// The account itself was edited or removed.
    pub async fn drop_account(&self, account_id: &str) {
        let mine = format!("/accounts/{}/", account_id);
        self.drop_where(|k| k.starts_with(&mine) || k.starts_with("/fleet/")).await;
    }

    pub async fn clear(&self) {
        {
            let mut map = self.entries.write().await;
            map.clear();
        }
        let _ = std::fs::remove_file(&self.path);
    }

    pub async fn stats(&self) -> CacheStats {
        CacheStats {
            entries: self.entries.read().await.len(),
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            disk_path: self.path.to_string_lossy().to_string(),
        }
    }

    fn schedule_flush(&self) {
        if self.dirty.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            this.dirty.store(false, Ordering::SeqCst);
            let now = now_sec();
            let snapshot: HashMap<String, CacheEntry> = {
                let map = this.entries.read().await;
                map.iter()
                    .filter(|(k, e)| e.usable(k, now))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            };
            if let Ok(json) = serde_json::to_string(&snapshot) {
                let path = this.path.clone();
                let _ = tokio::task::spawn_blocking(move || crate::crypto::write_secret_file(&path, &json)).await;
            }
        });
    }
}

/// `/accounts/{id}/<tail>` -> tail
fn tail(path: &str) -> Option<&str> {
    path.strip_prefix("/accounts/")?.split_once('/').map(|x| x.1)
}

/// Lists that hardly ever change and that no action in the panel changes.
fn is_catalogue(path: &str) -> bool {
    matches!(tail(path), Some("availability-domains" | "operating-systems" | "images" | "regions" | "shapes" | "limit-services"))
}

fn is_billing(path: &str) -> bool {
    matches!(tail(path), Some("usage" | "egress" | "~usage" | "~egress" | "audit-events"))
}

/// Is this answer Oracle's (and worth keeping)? The parts of /fleet/overview, /fleet/instances,
/// /fleet/usage and /fleet/egress are kept per account by their handlers so one account changing
/// or failing never forces all other accounts to re-query Oracle.
fn from_oracle(path: &str) -> bool {
    let Some(t) = tail(path) else { return false };
    let first = t.split('/').next().unwrap_or(t);
    match first {
        "instances" => t == "instances" || ["/metrics", "/idle-check", "/vnics", "/reimage"].iter().any(|e| t.ends_with(e)),
        // A download link is good for a short time only.
        "buckets" => !t.ends_with("/download"),
        "limits" => true,
        _ => matches!(
            t,
            "availability-domains"
                | "operating-systems"
                | "images"
                | "regions"
                | "shapes"
                | "limit-services"
                | "api-keys"
                | "audit"
                | "usage"
                | "audit-events"
                | "subnets"
                | "security-lists"
                | "public-ips"
                | "boot-volumes"
                | "block-volumes"
                | "backups"
                | "custom-images"
                | "egress"
                | "vcns"
                | "nsgs"
        ),
    }
}

fn extract_account_id(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/accounts/")?;
    let id = rest.split('/').next()?;
    if id.is_empty() || id.starts_with("batch") {
        None
    } else {
        Some(id)
    }
}

fn strip_refresh_param(query: Option<&str>) -> (String, bool) {
    let Some(q) = query else {
        return (String::new(), false);
    };
    let mut bypass = false;
    let mut kept = Vec::new();
    for part in q.split('&') {
        if part.is_empty() {
            continue;
        }
        if let Some((k, v)) = part.split_once('=')
            && k == "refresh" && (v == "1" || v.eq_ignore_ascii_case("true")) {
                bypass = true;
                continue;
            }
        kept.push(part);
    }
    kept.sort();
    (kept.join("&"), bypass)
}

pub async fn cache_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let raw_path = req.uri().path().to_string();
    let path = raw_path.strip_prefix("/api").unwrap_or(&raw_path).to_string();

    // A change: what is kept about that account is out of date. (Changes made by jobs, by fleet-wide
    // actions and by the AI end up in OciClient, which drops the account's entries as well.)
    if method != Method::GET {
        let resp = next.run(req).await;
        if resp.status().is_success()
            && let Some(id) = extract_account_id(&path)
        {
            if tail(&path).is_none() { state.cache.drop_account(id).await } else { state.cache.invalidate_account(id).await }
        }
        return resp;
    }

    if !from_oracle(&path) {
        return next.run(req).await;
    }

    let (norm_q, bypass) = strip_refresh_param(req.uri().query());
    let mut key = if norm_q.is_empty() { path.clone() } else { format!("{}?{}", path, norm_q) };
    if path.starts_with("/fleet/") {
        // One answer for all accounts: another set of accounts is another question.
        let ids: Vec<String> = state.config.read().await.accounts.iter().map(|a| a.id.clone()).collect();
        key.push_str(&format!("?accounts={}", &crate::crypto::sha256_hex(&ids.join(","))[..16]));
    }

    if !bypass {
        if let Some((status, body, at)) = state.cache.get(&key).await {
            return Response::builder()
                .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK))
                .header("content-type", "application/json")
                .header("x-cache", "HIT")
                .header(FETCHED_AT, at.to_string())
                .body(Body::from(body))
                .unwrap();
        }
        if extract_account_id(&path).is_some_and(crate::patrol::given_up) {
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"error":"Oracle 拒绝了这个账号的密钥，面板没有再去访问。先确认账号没有被停用，再点「刷新」或「重试」"}"#))
                .unwrap();
        }
    }

    state.cache.misses.fetch_add(1, Ordering::Relaxed);
    let resp = next.run(req).await;
    let status = resp.status();
    let (mut parts, body) = resp.into_parts();
    // Buffer generously; only bodies up to MAX_CACHE_BODY_BYTES are stored, larger ones are passed through.
    let bytes = match to_bytes(body, MAX_PASSTHROUGH_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("cache: failed to buffer {}: {}", key, e);
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"error":"响应过大，无法读取"}"#))
                .unwrap();
        }
    };

    // Do not cache responses explicitly marked no-store (e.g. partial multi-region results)
    // or transient rate-limit (429) / server/gateway (5xx) errors.
    let no_store = parts
        .headers
        .get(axum::http::header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("no-store"));
    let cacheable_status = status.is_success() || (status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS);
    if !no_store
        && cacheable_status
        && bytes.len() <= MAX_CACHE_BODY_BYTES
        && let Ok(text) = std::str::from_utf8(&bytes)
    {
        state.cache.put(key, status.as_u16(), text.to_string()).await;
    }
    parts.headers.insert("x-cache", HeaderValue::from_static(if bypass { "BYPASS" } else { "MISS" }));
    parts.headers.insert(FETCHED_AT, HeaderValue::from(now_sec()));
    Response::from_parts(parts, Body::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, patch, post};
    use axum::{Json, Router, middleware};
    use tower::ServiceExt;

    async fn ask(app: &Router, method: &str, uri: &str) -> (u16, String, Option<String>) {
        let r = app.clone().oneshot(Request::builder().method(method).uri(uri).body(Body::empty()).unwrap()).await.unwrap();
        let at = r.headers().get(FETCHED_AT).map(|v| v.to_str().unwrap().to_string());
        let status = r.status().as_u16();
        (status, String::from_utf8(to_bytes(r.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap(), at)
    }

    /// Stands for Oracle: every call that gets through is counted.
    fn panel(st: &AppState, n: Arc<AtomicU64>) -> Router {
        let hit = move || {
            let n = n.clone();
            async move { Json(n.fetch_add(1, Ordering::SeqCst) + 1) }
        };
        Router::new()
            .route("/accounts/{id}/instances", get(hit.clone()))
            .route("/accounts/{id}/images", get(hit.clone()))
            .route("/accounts/{id}/usage", get(hit.clone()))
            .route("/fleet/usage", get(hit.clone()))
            .route("/tasks", get(hit))
            .route("/accounts/{id}/subnets", get(|| async { (StatusCode::BAD_REQUEST, "no") }))
            .route("/accounts/{id}/instances/{i}/action", post(|| async { "ok" }))
            .route("/accounts/{id}", patch(|| async { "ok" }))
            .route("/auth/login", post(|| async { "ok" }))
            .layer(middleware::from_fn_with_state(st.clone(), cache_middleware))
    }

    #[tokio::test]
    async fn oracle_is_asked_once_until_refresh_or_change() {
        let dir = std::env::temp_dir().join(format!("oci-pilot-cache-{}", uuid::Uuid::new_v4()));
        let st = crate::api::tests::test_state(&dir);
        let n = Arc::new(AtomicU64::new(0));
        let calls = || n.load(Ordering::SeqCst);
        let app = panel(&st, n.clone());

        for _ in 0..5 {
            let (s, body, at) = ask(&app, "GET", "/accounts/a/instances").await;
            assert_eq!((s, body.as_str()), (200, "1"));
            assert!(at.is_some(), "the page can say how old it is");
        }
        assert_eq!(calls(), 1, "opening a page again asks nobody");
        ask(&app, "POST", "/auth/login").await;
        ask(&app, "GET", "/accounts/a/instances").await;
        assert_eq!(calls(), 1, "logging in changes nothing at Oracle");
        assert_eq!(ask(&app, "GET", "/accounts/a/instances?refresh=1").await.1, "2");
        assert_eq!(ask(&app, "GET", "/accounts/a/instances").await.1, "2", "the refreshed answer is the kept one");

        for p in ["/accounts/b/instances", "/accounts/a/images", "/accounts/a/usage"] {
            ask(&app, "GET", p).await;
        }
        assert_eq!(calls(), 5);
        ask(&app, "POST", "/accounts/a/instances/i/action").await;
        for p in ["/accounts/b/instances", "/accounts/a/images", "/accounts/a/usage"] {
            ask(&app, "GET", p).await;
        }
        assert_eq!(calls(), 5, "a change in one account leaves the rest alone");
        ask(&app, "GET", "/accounts/a/instances").await;
        assert_eq!(calls(), 6, "but its own machines are read again");
        ask(&app, "PATCH", "/accounts/a").await;
        ask(&app, "GET", "/accounts/a/images").await;
        assert_eq!(calls(), 7);

        // the panel's own data is never kept
        ask(&app, "GET", "/tasks").await;
        ask(&app, "GET", "/tasks").await;
        assert_eq!(calls(), 9);

        // failures are kept too, as failures
        assert_eq!(ask(&app, "GET", "/accounts/a/subnets").await.0, 400);
        assert_eq!(st.cache.get("/accounts/a/subnets").await.unwrap().0, 400);

        // days later, after a restart
        st.cache.entries.write().await.values_mut().for_each(|e| e.stored_at -= 30 * 86400);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.json");
        std::fs::write(&path, serde_json::to_string(&*st.cache.entries.read().await).unwrap()).unwrap();
        let again = ApiCache::load(path);
        assert!(again.get("/accounts/b/instances").await.is_some(), "still there");
        assert!(again.get("/accounts/a/images").await.is_none(), "catalogues are read again after a week");
        assert!(again.get("/accounts/a/subnets").await.is_none());
    }

    #[tokio::test]
    async fn a_refused_account_is_not_asked_again() {
        let st = crate::api::tests::test_state(&std::env::temp_dir().join(format!("oci-pilot-cache-{}", uuid::Uuid::new_v4())));
        let n = Arc::new(AtomicU64::new(0));
        let app = panel(&st, n.clone());
        crate::patrol::update(|m| m.refused.insert("refused-acc".into()));
        assert_eq!(ask(&app, "GET", "/accounts/refused-acc/instances").await.0, 502);
        assert_eq!(n.load(Ordering::SeqCst), 0);
        ask(&app, "GET", "/accounts/refused-acc/instances?refresh=1").await;
        assert_eq!(n.load(Ordering::SeqCst), 1, "the user may insist");
    }

    #[tokio::test]
    async fn no_store_and_transient_errors_are_not_cached() {
        let dir = std::env::temp_dir().join(format!("oci-pilot-cache-{}", uuid::Uuid::new_v4()));
        let st = crate::api::tests::test_state(&dir);
        let n = Arc::new(AtomicU64::new(0));
        let n1 = n.clone();
        let n2 = n.clone();
        let n3 = n.clone();
        let app = Router::new()
            .route(
                "/accounts/{id}/instances",
                get(move || {
                    let n = n1.clone();
                    async move { ([(axum::http::header::CACHE_CONTROL, "no-store")], Json(n.fetch_add(1, Ordering::SeqCst) + 1)) }
                }),
            )
            .route(
                "/accounts/{id}/boot-volumes",
                get(move || {
                    let n = n2.clone();
                    async move { (StatusCode::TOO_MANY_REQUESTS, Json(n.fetch_add(1, Ordering::SeqCst) + 1)) }
                }),
            )
            .route(
                "/accounts/{id}/public-ips",
                get(move || {
                    let n = n3.clone();
                    async move { (StatusCode::BAD_GATEWAY, Json(n.fetch_add(1, Ordering::SeqCst) + 1)) }
                }),
            )
            .layer(middleware::from_fn_with_state(st.clone(), cache_middleware));

        assert_eq!(ask(&app, "GET", "/accounts/a/instances").await.1, "1");
        assert_eq!(ask(&app, "GET", "/accounts/a/instances").await.1, "2");
        assert!(st.cache.get("/accounts/a/instances").await.is_none());

        assert_eq!(ask(&app, "GET", "/accounts/a/boot-volumes").await.0, 429);
        assert_eq!(ask(&app, "GET", "/accounts/a/boot-volumes").await.0, 429);
        assert!(st.cache.get("/accounts/a/boot-volumes").await.is_none());

        assert_eq!(ask(&app, "GET", "/accounts/a/public-ips").await.0, 502);
        assert_eq!(ask(&app, "GET", "/accounts/a/public-ips").await.0, 502);
        assert!(st.cache.get("/accounts/a/public-ips").await.is_none());
        assert_eq!(n.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn what_is_kept() {
        for p in ["/accounts/a/instances/i/metrics", "/accounts/a/limits/usage", "/accounts/a/buckets/b/objects"] {
            assert!(from_oracle(p), "{p}");
        }
        for p in ["/accounts/a/usage", "/accounts/a/egress", "/accounts/a/~usage", "/accounts/a/~egress"] {
            assert!(is_billing(p), "{p}");
        }
        for p in ["/accounts", "/accounts/a/health", "/accounts/a/health-history", "/accounts/a/instances/i/login", "/accounts/a/buckets/b/download", "/accounts/quick-import/t", "/fleet/overview", "/fleet/usage", "/fleet/egress", "/todo"] {
            assert!(!from_oracle(p), "{p}");
        }
    }
}
