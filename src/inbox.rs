//! The panel's own notification centre: every notification is kept here, so an alert is not lost
//! when no push channel is configured or a channel fails.
use crate::api::{ApiResult, AppState};
use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const KEEP: usize = 300;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notice {
    pub id: String,
    pub at: String,
    /// info | good | warn | bad
    pub level: String,
    pub title: String,
    pub body: String,
    /// Panel path that deals with it, e.g. /compute/tasks?view=…
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub read: bool,
    /// Channels that refused it ("Telegram: HTTP 400 …").
    #[serde(default)]
    pub failed: Vec<String>,
    /// At least one channel took it.
    #[serde(default)]
    pub pushed: bool,
}

struct Store {
    items: Vec<Notice>,
    path: PathBuf,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();

pub fn init(data: &Path) {
    let path = data.join("notices.json");
    let items = match std::fs::read_to_string(&path) {
        Ok(r) => match serde_json::from_str(&r) {
            Ok(v) => v,
            Err(_) => {
                crate::backup::preserve_corrupt(&path);
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    };
    let _ = STORE.set(Mutex::new(Store { items, path }));
}

fn with<R>(f: impl FnOnce(&mut Vec<Notice>) -> R) -> Option<R> {
    let mut s = STORE.get()?.lock().unwrap_or_else(|e| e.into_inner());
    let r = f(&mut s.items);
    if let Ok(j) = serde_json::to_string(&s.items) {
        let tmp = s.path.with_extension("json.tmp");
        if std::fs::write(&tmp, j).is_ok() {
            let _ = std::fs::rename(&tmp, &s.path);
        }
    }
    Some(r)
}

/// Keep a notice; returns its id. Newest first.
pub fn add(level: &str, title: &str, body: &str, link: Option<&str>) -> String {
    let n = Notice {
        id: uuid::Uuid::new_v4().to_string(),
        at: chrono::Utc::now().to_rfc3339(),
        level: level.into(),
        title: title.into(),
        body: body.replace('`', ""),
        link: link.map(String::from),
        read: false,
        failed: vec![],
        pushed: false,
    };
    let id = n.id.clone();
    with(|v| {
        v.insert(0, n);
        v.truncate(KEEP);
    });
    id
}

pub fn delivered(id: &str, pushed: bool, failed: Vec<String>) {
    with(|v| {
        if let Some(n) = v.iter_mut().find(|n| n.id == id) {
            n.pushed = pushed;
            n.failed = failed;
        }
    });
}

/// What the newest pushed-or-refused notice says about the channels: the errors, if it failed.
pub fn last_failure() -> Option<Vec<String>> {
    let s = STORE.get()?.lock().unwrap_or_else(|e| e.into_inner());
    s.items.iter().find(|n| n.pushed || !n.failed.is_empty()).map(|n| n.failed.clone()).filter(|f| !f.is_empty())
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/notices", get(list).delete(clear)).route("/notices/read", post(mark_read))
}

async fn list(State(_): State<AppState>) -> ApiResult<Value> {
    let items = with_read(|v| v.to_vec());
    let unread = items.iter().filter(|n| !n.read).count();
    Ok(Json(json!({ "items": items, "unread": unread })))
}

fn with_read<R: Default>(f: impl FnOnce(&[Notice]) -> R) -> R {
    STORE.get().map(|s| f(&s.lock().unwrap_or_else(|e| e.into_inner()).items)).unwrap_or_default()
}

#[derive(Deserialize)]
struct ReadReq {
    /// Empty = all of them.
    #[serde(default)]
    ids: Vec<String>,
}

async fn mark_read(Json(r): Json<ReadReq>) -> ApiResult<Value> {
    with(|v| v.iter_mut().filter(|n| r.ids.is_empty() || r.ids.contains(&n.id)).for_each(|n| n.read = true));
    Ok(Json(json!({ "ok": true })))
}

async fn clear() -> ApiResult<Value> {
    with(|v| v.clear());
    Ok(Json(json!({ "ok": true })))
}
