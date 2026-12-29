//! 「需要处理」: every loose end the panel knows of, computed from its own records (no Oracle calls),
//! each with the page that settles it.
use crate::api::{ApiResult, AppState};
use crate::patrol;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize)]
pub struct Todo {
    /// Stable, e.g. "task:<id>"
    pub id: String,
    /// bad | warn | info
    pub level: &'static str,
    pub title: String,
    pub detail: String,
    /// Button text and the panel path it opens.
    pub action: &'static str,
    pub link: String,
}

fn todo(id: impl Into<String>, level: &'static str, title: impl Into<String>, detail: impl Into<String>, action: &'static str, link: impl Into<String>) -> Todo {
    Todo { id: id.into(), level, title: title.into(), detail: detail.into(), action, link: link.into() }
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/todo", get(list))
}

async fn list(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "items": collect(&st).await })))
}

fn recent(iso: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(iso).is_ok_and(|t| chrono::Utc::now().signed_duration_since(t).num_days() < 7)
}

pub async fn collect(st: &AppState) -> Vec<Todo> {
    let cfg = st.config.read().await.clone();
    let mut out = Vec::new();
    if cfg.accounts.is_empty() {
        return out;
    }

    for (id, title) in crate::mcp::waiting() {
        out.push(todo(format!("ai:{id}"), "warn", title, "批准之后才会执行", "去处理", "/settings/ai"));
    }

    // ---- the panel itself
    if !cfg.notify.any_channel() {
        out.push(todo("notify", "warn", "没有配置推送渠道", "提醒只会留在面板的通知中心，不会发到手机", "去配置", "/settings/notifications"));
    } else if let Some(f) = crate::inbox::last_failure() {
        out.push(todo("push", "bad", "最近一次通知没有推送成功", f.join("；"), "检查渠道", "/settings/notifications"));
    }

    // ---- accounts
    for a in &cfg.accounts {
        if patrol::given_up(&a.id) {
            out.push(todo(format!("key:{}", a.id), "bad", format!("{} 连不上：Oracle 拒绝了密钥", a.label()), "先登录 Oracle 控制台确认账号没有被停用；能登录的话，换一把新密钥就能恢复", "更换密钥", format!("/identity/accounts/{}?edit=key", a.id)));
        }
    }

    // ---- machines
    let tasks = st.tasks.list().await;
    let machines = patrol::read(|m| m.machines.clone());
    for t in st.tasks.open_rescues().await {
        let name = t.params.get("instance_name").and_then(Value::as_str).unwrap_or("");
        out.push(todo(format!("rescue:{}", t.id), "warn", format!("{} 还在救援模式", name), "系统盘挂在救援机上，机器处于关机状态", "结束救援", format!("/compute/tasks?view={}", t.id)));
    }
    let mut stranger = Vec::new();
    for (id, m) in machines.iter().filter(|(_, m)| m.state == "RUNNING" && cfg.accounts.iter().any(|a| a.id == m.account_id)) {
        let known = cfg.instance_logins.iter().any(|l| &l.instance_id == id) || cfg.agents.iter().any(|a| a.instance_id.as_ref() == Some(id));
        let coming = tasks.iter().any(|t| t.status == "RUNNING" && t.params.get("instance_id").and_then(Value::as_str) == Some(id));
        if !known && !coming {
            stranger.push((id, m));
        }
    }
    stranger.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    if let [(id, m)] = stranger[..] {
        out.push(todo("access", "warn", format!("{} 还没有接入面板", m.name), "没有登录密钥也没有 Agent，面板管不了它的系统", "接入", format!("/compute/instances/{}/{}", m.account_id, id)));
    } else if !stranger.is_empty() {
        let names: Vec<&str> = stranger.iter().map(|(_, m)| m.name.as_str()).collect();
        out.push(todo("access", "warn", format!("{} 台机器还没有接入面板", stranger.len()), names.join("、"), "接入", "/compute/instances?access=none"));
    }
    // ---- agents
    let off: Vec<&str> = cfg.agents.iter().filter(|a| patrol::read(|m| m.agents.get(&a.id).is_some_and(|r| r.alerted))).map(|a| a.name.as_str()).collect();
    if !off.is_empty() {
        out.push(todo("agent-off", "warn", format!("{} 个 Agent 离线", off.len()), off.join("、"), "查看", "/compute/agents"));
    }
    let old = crate::agent::outdated_agents().await;
    if !old.is_empty() {
        let names: Vec<&str> = cfg.agents.iter().filter(|a| old.contains(&a.id)).map(|a| a.name.as_str()).collect();
        out.push(todo("agent-old", "info", format!("{} 个 Agent 可以更新到 v{}", old.len(), env!("CARGO_PKG_VERSION")), names.join("、"), "更新", "/compute/agents"));
    }

    // ---- background work that failed and has not been repeated since
    for t in tasks.iter().filter(|t| t.status == "FAILED" && t.finished_at.as_deref().is_some_and(recent)) {
        let inst = t.params.get("instance_id");
        let later = tasks.iter().any(|x| x.kind == t.kind && x.params.get("instance_id") == inst && x.started_at > t.started_at);
        if later || t.result.get("boot_volume_id").is_some() {
            continue; // done over, or already listed as an open rescue
        }
        out.push(todo(format!("task:{}", t.id), "bad", format!("{} 失败", t.title), t.last_error.clone().unwrap_or_default(), "查看", format!("/compute/tasks?view={}", t.id)));
    }
    let jobs = st.grabber.list_jobs().await;
    for j in jobs.iter().filter(|j| j.status == "FAILED") {
        if jobs.iter().any(|x| x.account_id == j.account_id && x.region == j.region && x.started_at > j.started_at) {
            continue; // tried again since
        }
        out.push(todo(format!("grab:{}", j.id), "bad", format!("抢机任务「{}」失败", j.display_name), format!("{}：{}", j.account_name, j.last_error.as_deref().unwrap_or("见任务日志")), "查看", "/compute/grabber"));
    }

    // ---- automation
    for r in &cfg.automation.ddns_records {
        let res = r.last_result.as_deref().unwrap_or("");
        if !r.enabled && res.starts_with("已暂停") {
            out.push(todo(format!("ddns:{}", r.id), "warn", format!("域名 {} 没有对应的机器了", r.fqdn), res, "改绑", "/automation/ddns"));
        } else if r.enabled && res.starts_with("失败") {
            out.push(todo(format!("ddns:{}", r.id), "bad", format!("域名 {} 更新失败", r.fqdn), res, "查看", "/automation/ddns"));
        }
    }
    for p in &cfg.automation.snapshots {
        if let Some(e) = p.last_result.as_deref().filter(|r| r.starts_with("失败")) {
            out.push(todo(format!("snap:{}", p.id), "bad", format!("{} 的定时快照失败", p.volume_name), e, "查看", "/storage/backups?tab=policies"));
        }
    }
    for w in &cfg.automation.workflows {
        let res = w.last_result.as_deref().unwrap_or("");
        if (w.enabled && res.contains('✗')) || (!w.enabled && res.starts_with("已停用")) {
            out.push(todo(format!("wf:{}", w.id), "warn", format!("工作流「{}」需要检查", w.name), res.replace('\n', "；"), "查看", "/automation/workflows"));
        }
    }
    let rank = |l: &str| ["bad", "warn", "info"].iter().position(|x| *x == l);
    out.sort_by_key(|t| rank(t.level));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn loose_ends_are_listed_worst_first() {
        let dir = std::env::temp_dir().join(format!("oci-pilot-todo-{}", uuid::Uuid::new_v4()));
        let st = crate::api::tests::test_state(&dir);
        assert!(collect(&st).await.is_empty(), "nothing to nag about before the first account");
        {
            let mut c = st.config.write().await;
            c.accounts.push(serde_json::from_value(json!({ "id": "a", "name": "acc", "tenancy": "t", "user": "u", "fingerprint": "f", "region": "r", "private_key_pem": "" })).unwrap());
            c.automation.ddns_records.push(
                serde_json::from_value(json!({ "id": "d", "provider_id": "p", "account_id": "a", "region": "r", "instance_id": "i", "fqdn": "x.example.com", "zone": "example.com", "record_type": "A", "enabled": false, "last_result": "已暂停：实例已终止，请改绑到其他机器" })).unwrap(),
            );
        }
        let got = collect(&st).await;
        let ids: Vec<&str> = got.iter().map(|t| t.id.as_str()).collect();
        assert!(ids.contains(&"notify") && ids.contains(&"ddns:d"), "{ids:?}");
    }
}
