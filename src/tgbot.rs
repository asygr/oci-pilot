//! Two-way Telegram bot: long-polls getUpdates and answers commands from the configured chat only.
use crate::api::AppState;
use crate::config::AccountConfig;
use crate::oci::{OciClient, compute, identity, monitoring, network};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Clone)]
struct Item {
    acc: AccountConfig,
    inst: compute::InstanceInfo,
}

struct Bot {
    http: reqwest::Client,
    token: String,
    chat: String,
    /// last /list result, indexed from 1
    cache: Vec<Item>,
}

const HELP: &str = "OCI Pilot 机器人\n\n/list 实例列表（点按钮操作）\n/status 账号健康\n/todo 需要处理的事\n/jobs 抢机任务\n/tasks 后台任务\n/traffic 本月出站流量\n/help 帮助";

fn clip_tg(text: &str) -> String {
    match text.char_indices().nth(3950) {
        Some((at, _)) => format!("{}…\n（内容过长已截断）", &text[..at]),
        None => text.to_string(),
    }
}

/// Stable 8-char identifier for an instance OCID so callback buttons never target a different
/// machine if the list changes or the panel restarts.
fn inst_tag(inst_id: &str) -> String {
    crate::crypto::sha256_hex(inst_id)[..8].to_string()
}

impl Bot {
    async fn call(&self, method: &str, body: Value) -> Result<Value> {
        let v: Value = self
            .http
            .post(format!("https://api.telegram.org/bot{}/{}", self.token, method))
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{}", e.without_url()))?
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("{}", e.without_url()))?;
        Ok(v)
    }

    async fn send(&self, text: &str, kb: Option<Value>) {
        let mut b = json!({ "chat_id": self.chat, "text": clip_tg(text), "disable_web_page_preview": true });
        if let Some(k) = kb {
            b["reply_markup"] = json!({ "inline_keyboard": k });
        }
        let _ = self.call("sendMessage", b).await;
    }

    async fn edit(&self, msg_id: i64, text: &str, kb: Option<Value>) {
        let mut b = json!({ "chat_id": self.chat, "message_id": msg_id, "text": clip_tg(text), "disable_web_page_preview": true });
        if let Some(k) = kb {
            b["reply_markup"] = json!({ "inline_keyboard": k });
        }
        let _ = self.call("editMessageText", b).await;
    }
}

fn state_icon(s: &str) -> &'static str {
    match s {
        "RUNNING" => "🟢",
        "STOPPED" => "⚪",
        "STOPPING" | "STARTING" | "PROVISIONING" => "🟡",
        _ => "🔴",
    }
}

fn card(i: usize, it: &Item) -> String {
    format!(
        "#{} {} {}\n状态: {}\n公网 IP: {}\n规格: {} {}C/{}G\n账号: {} · {}",
        i,
        state_icon(&it.inst.lifecycle_state),
        it.inst.display_name,
        it.inst.lifecycle_state,
        it.inst.public_ip.as_deref().unwrap_or("无"),
        it.inst.shape.replace("VM.Standard.", ""),
        it.inst.ocpus,
        it.inst.memory_in_gbs,
        it.acc.label(),
        it.inst.region
    )
}

const TG_PAGE_SIZE: usize = 10;

fn card_kb(tag: &str, page: usize) -> Value {
    json!([
        [{ "text": "▶ 开机", "callback_data": format!("a:{}:START", tag) }, { "text": "⏹ 关机", "callback_data": format!("c:{}:SOFTSTOP", tag) }, { "text": "🔄 重启", "callback_data": format!("c:{}:SOFTRESET", tag) }],
        [{ "text": "🌐 换 IP", "callback_data": format!("c:{}:CHANGEIP", tag) }, { "text": "↻ 刷新", "callback_data": format!("i:{}", tag) }, { "text": "« 列表", "callback_data": format!("list:{}", page) }]
    ])
}

async fn load_items(st: &AppState) -> (Vec<Item>, usize) {
    let accounts = st.config.read().await.accounts.clone();
    let mut set = tokio::task::JoinSet::new();
    for acc in accounts {
        set.spawn(async move {
            match crate::api::instances_for(&acc, &None).await {
                Ok(insts) => Ok(insts.into_iter().map(|inst| Item { acc: acc.clone(), inst }).collect::<Vec<_>>()),
                Err(_) => Err(()),
            }
        });
    }
    let mut out = Vec::new();
    let mut failed = 0usize;
    while let Some(Ok(res)) = set.join_next().await {
        match res {
            Ok(mut v) => out.append(&mut v),
            Err(_) => failed += 1,
        }
    }
    out.retain(|i| i.inst.lifecycle_state != "TERMINATED");
    out.sort_by(|a, b| a.acc.label().cmp(&b.acc.label()).then(a.inst.display_name.cmp(&b.inst.display_name)));
    (out, failed)
}

fn render_list_page(cache: &[Item], page: usize, failed: usize) -> (String, Value) {
    if cache.is_empty() {
        let msg = if failed > 0 {
            format!("没有实例（有 {} 个账号连接失败）", failed)
        } else {
            "没有实例".into()
        };
        return (msg, json!([]));
    }
    let total_pages = cache.len().div_ceil(TG_PAGE_SIZE);
    let p = page.min(total_pages.saturating_sub(1));
    let start = p * TG_PAGE_SIZE;
    let end = (start + TG_PAGE_SIZE).min(cache.len());

    let mut header = format!("共 {} 台实例（第 {}/{} 页）：", cache.len(), p + 1, total_pages);
    if failed > 0 {
        header.push_str(&format!("\n⚠️ {} 个账号拉取失败", failed));
    }
    let mut lines = vec![header];
    let mut kb = Vec::new();
    let mut row = Vec::new();
    for (idx0, it) in cache.iter().enumerate().take(end).skip(start) {
        let i = idx0 + 1;
        lines.push(format!(
            "{}. {} [{} · {}] {} · {}",
            i,
            state_icon(&it.inst.lifecycle_state),
            it.acc.label(),
            it.inst.region,
            it.inst.display_name,
            it.inst.public_ip.as_deref().unwrap_or("无 IP")
        ));
        row.push(json!({ "text": format!("{}", i), "callback_data": format!("i:{}", inst_tag(&it.inst.id)) }));
        if row.len() == 5 {
            kb.push(Value::Array(std::mem::take(&mut row)));
        }
    }
    if !row.is_empty() {
        kb.push(Value::Array(row));
    }
    let mut nav = Vec::new();
    if p > 0 {
        nav.push(json!({ "text": "⬅️ 上一页", "callback_data": format!("list:{}", p - 1) }));
    }
    nav.push(json!({ "text": "↻ 刷新", "callback_data": format!("listr:{}", p) }));
    if p + 1 < total_pages {
        nav.push(json!({ "text": "下一页 ➡️", "callback_data": format!("list:{}", p + 1) }));
    }
    kb.push(Value::Array(nav));
    (lines.join("\n"), Value::Array(kb))
}

async fn list_text(bot: &mut Bot, st: &AppState, page: usize, refresh: bool) -> (String, Value) {
    let mut failed = 0;
    if refresh || bot.cache.is_empty() {
        let (items, f) = load_items(st).await;
        bot.cache = items;
        failed = f;
    }
    render_list_page(&bot.cache, page, failed)
}

async fn status_text(st: &AppState) -> String {
    let accounts = st.config.read().await.accounts.clone();
    let mut set = tokio::task::JoinSet::new();
    for acc in accounts {
        set.spawn(async move {
            let r = match OciClient::new(acc.clone()) {
                Ok(c) => identity::health_check(&c).await.status,
                Err(_) => "ERROR".into(),
            };
            (acc.label(), r)
        });
    }
    let mut lines = Vec::new();
    while let Some(Ok((n, s))) = set.join_next().await {
        lines.push(format!("{} {} {}", if s == "ALIVE" { "✅" } else { "❌" }, n, s));
    }
    lines.sort();
    if lines.is_empty() { "没有账号".into() } else { lines.join("\n") }
}

async fn jobs_text(st: &AppState) -> String {
    let jobs = st.grabber.list_jobs().await;
    let running: Vec<_> = jobs.iter().filter(|j| j.status == "RUNNING").collect();
    if jobs.is_empty() {
        return "没有抢机任务".into();
    }
    let mut lines = vec![format!("抢机任务：运行中 {} / 共 {}", running.len(), jobs.len())];
    for j in jobs.iter().take(15) {
        lines.push(format!("• {} {} {}C/{}G · {} 次 · {}", j.account_name, j.status, j.ocpus, j.memory_in_gbs, j.attempts, j.public_ip.as_deref().unwrap_or("")));
    }
    lines.join("\n")
}

async fn todo_text(st: &AppState) -> String {
    let list = crate::todo::collect(st).await;
    if list.is_empty() {
        return "✅ 没有需要处理的事".into();
    }
    let mut lines = vec![format!("需要处理 {} 项：", list.len())];
    for t in list.iter().take(20) {
        let icon = match t.level {
            "bad" => "🔴",
            "warn" => "🟡",
            _ => "🔵",
        };
        lines.push(format!("{} {}\n    {}", icon, t.title, t.detail.chars().take(120).collect::<String>()));
    }
    lines.join("\n")
}

async fn tasks_text(st: &AppState) -> String {
    let list = st.tasks.list().await;
    if list.is_empty() {
        return "没有后台任务".into();
    }
    let mut lines = vec![format!("后台任务：运行中 {} / 共 {}", list.iter().filter(|t| t.status == "RUNNING").count(), list.len())];
    for t in list.iter().take(12) {
        let icon = match t.status.as_str() {
            "RUNNING" => "⏳",
            "SUCCEEDED" => "✅",
            "FAILED" => "❌",
            _ => "⏹",
        };
        lines.push(format!("{} {}\n    {}", icon, t.title, t.logs.last().map(String::as_str).unwrap_or("").chars().take(120).collect::<String>()));
    }
    lines.join("\n")
}

async fn traffic_text(st: &AppState) -> String {
    let accounts = st.config.read().await.accounts.clone();
    let mut lines = vec!["本月出站流量（UTC 月初起）：".to_string()];
    for acc in accounts {
        let Ok(base) = OciClient::new(acc.clone()) else { continue };
        let (_, total, _, err) = monitoring::account_egress(&base).await;
        lines.push(format!("• {}: {:.2} GB{}", acc.label(), total / 1e9, if err.is_some() { "（部分读取失败）" } else { "" }));
    }
    lines.join("\n")
}

async fn do_action(st: &AppState, it: &Item, action: &str) -> String {
    let Ok(c) = OciClient::new(it.acc.clone()).map(|c| c.with_region(&it.inst.region)) else { return "账号凭证无效".into() };
    if action == "CHANGEIP" {
        return match network::change_public_ip(&c, &it.inst.id).await {
            Ok(r) => {
                crate::lifecycle::ip_changed(&c, &it.inst.id, Some(&it.inst.display_name), r.old_ip.as_deref(), Some(&r.new_ip), "Telegram 换 IP", true, false).await;
                format!("✅ 新 IP: {}", r.new_ip)
            }
            Err(e) => format!("❌ {:#}", e),
        };
    }
    if let Err(e) = crate::lifecycle::ensure_free(st, &it.inst.id).await {
        return format!("❌ {:#}", e);
    }
    crate::patrol::mark_manual(&it.inst.id);
    match compute::instance_action(&c, &it.inst.id, action).await {
        Ok(_) => format!("✅ 已发送 {}", action),
        Err(e) => format!("❌ {:#}", e),
    }
}

async fn handle_callback(bot: &mut Bot, st: &AppState, data: &str, msg_id: i64) {
    if data == "list" || data.starts_with("list:") || data.starts_with("listr:") {
        let refresh = data == "list" || data.starts_with("listr:");
        let page: usize = data.split(':').nth(1).and_then(|x| x.parse().ok()).unwrap_or(0);
        let (t, kb) = list_text(bot, st, page, refresh).await;
        bot.edit(msg_id, &t, Some(kb)).await;
        return;
    }
    let parts: Vec<&str> = data.split(':').collect();
    let tag = parts.get(1).copied().unwrap_or("");
    if bot.cache.is_empty() {
        let (items, _) = load_items(st).await;
        bot.cache = items;
    }
    let Some(pos) = bot.cache.iter().position(|it| inst_tag(&it.inst.id) == tag) else {
        bot.edit(msg_id, "该实例已变更或列表已过期，请重新 /list", None).await;
        return;
    };
    let idx = pos + 1;
    let it = bot.cache[pos].clone();
    let back_page = pos / TG_PAGE_SIZE;
    match parts[0] {
        "i" => {
            // refresh this instance
            let fresh = crate::api::instances_for(&it.acc, &Some(it.inst.region.clone())).await.ok().and_then(|l| l.into_iter().find(|x| x.id == it.inst.id));
            let it = Item { inst: fresh.unwrap_or(it.inst), acc: it.acc };
            bot.cache[pos] = it.clone();
            bot.edit(msg_id, &card(idx, &it), Some(card_kb(tag, back_page))).await;
        }
        "c" => {
            let action = parts.get(2).copied().unwrap_or("");
            let label = match action {
                "SOFTSTOP" => "关机",
                "SOFTRESET" => "重启",
                "CHANGEIP" => "更换公网 IP",
                _ => action,
            };
            let kb = json!([[{ "text": format!("确认{}", label), "callback_data": format!("a:{}:{}", tag, action) }, { "text": "取消", "callback_data": format!("i:{}", tag) }]]);
            bot.edit(msg_id, &format!("{}\n\n⚠️ 确认对 {} 执行「{}」？", card(idx, &it), it.inst.display_name, label), Some(kb)).await;
        }
        "a" => {
            let action = parts.get(2).copied().unwrap_or("");
            bot.edit(msg_id, &format!("{}\n\n⏳ 执行中…", card(idx, &it)), None).await;
            let r = do_action(st, &it, action).await;
            bot.edit(msg_id, &format!("{}\n\n{}", card(idx, &it), r), Some(card_kb(tag, back_page))).await;
        }
        _ => {}
    }
}

async fn handle_text(bot: &mut Bot, st: &AppState, text: &str) {
    let cmd = text.split_whitespace().next().unwrap_or("").split('@').next().unwrap_or("");
    match cmd {
        "/list" | "/ls" => {
            let (t, kb) = list_text(bot, st, 0, true).await;
            bot.send(&t, Some(kb)).await;
        }
        "/status" => bot.send(&status_text(st).await, None).await,
        "/todo" => bot.send(&todo_text(st).await, None).await,
        "/tasks" => bot.send(&tasks_text(st).await, None).await,
        "/jobs" => bot.send(&jobs_text(st).await, None).await,
        "/traffic" => {
            bot.send("⏳ 查询中…", None).await;
            bot.send(&traffic_text(st).await, None).await;
        }
        _ => {
            let kb = json!([[{ "text": "实例列表", "callback_data": "list" }]]);
            bot.send(HELP, Some(kb)).await;
        }
    }
}

pub fn spawn(st: AppState) {
    tokio::spawn(async move {
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(70)).build().unwrap_or_default();
        let mut offset: i64 = 0;
        let mut bot: Option<Bot> = None;
        let mut registered: HashMap<String, bool> = HashMap::new();
        loop {
            let (token, chat, enabled) = {
                let c = st.config.read().await;
                (c.notify.telegram_bot_token.trim().to_string(), c.notify.telegram_chat_id.trim().to_string(), c.notify.telegram_commands)
            };
            if !enabled || token.is_empty() || chat.is_empty() {
                bot = None;
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                continue;
            }
            if bot.as_ref().map(|b| b.token != token || b.chat != chat).unwrap_or(true) {
                bot = Some(Bot { http: http.clone(), token: token.clone(), chat: chat.clone(), cache: vec![] });
                offset = 0;
            }
            let b = bot.as_mut().unwrap();
            if !registered.contains_key(&token) {
                let _ = b
                    .call(
                        "setMyCommands",
                        json!({ "commands": [
                            { "command": "list", "description": "实例列表" },
                            { "command": "status", "description": "账号健康" },
                            { "command": "todo", "description": "需要处理的事" },
                            { "command": "tasks", "description": "后台任务" },
                            { "command": "jobs", "description": "抢机任务" },
                            { "command": "traffic", "description": "本月流量" },
                            { "command": "help", "description": "帮助" }
                        ]}),
                    )
                    .await;
                registered.insert(token.clone(), true);
            }
            let resp = b.call("getUpdates", json!({ "offset": offset, "timeout": 50, "allowed_updates": ["message", "callback_query"] })).await;
            let updates = match resp {
                Ok(v) if v["ok"].as_bool() == Some(true) => v["result"].as_array().cloned().unwrap_or_default(),
                Ok(v) => {
                    tracing::warn!("telegram getUpdates: {}", v);
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    continue;
                }
                Err(e) => {
                    tracing::warn!("telegram getUpdates error: {:#}", e);
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                    continue;
                }
            };
            for u in updates {
                offset = offset.max(u["update_id"].as_i64().unwrap_or(0) + 1);
                if let Some(m) = u.get("message") {
                    if m["chat"]["id"].to_string().trim_matches('"') != b.chat {
                        continue;
                    }
                    if let Some(t) = m["text"].as_str() {
                        handle_text(b, &st, t).await;
                    }
                } else if let Some(cq) = u.get("callback_query") {
                    if cq["message"]["chat"]["id"].to_string().trim_matches('"') != b.chat {
                        continue;
                    }
                    let _ = b.call("answerCallbackQuery", json!({ "callback_query_id": cq["id"] })).await;
                    let mid = cq["message"]["message_id"].as_i64().unwrap_or(0);
                    if let Some(d) = cq["data"].as_str() {
                        handle_callback(b, &st, d, mid).await;
                    }
                }
            }
        }
    });
}
