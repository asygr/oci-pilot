use crate::config::{AppConfig, NotifyConfig};
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};
use tokio::sync::RwLock;

static CONFIG: OnceLock<Arc<RwLock<AppConfig>>> = OnceLock::new();

/// Where long-running jobs read the current settings from (channels, account keys, proxies).
pub fn init(cfg: Arc<RwLock<AppConfig>>) {
    let _ = CONFIG.set(cfg);
}

pub fn config() -> Option<&'static Arc<RwLock<AppConfig>>> {
    CONFIG.get()
}

/// Something the user should know: kept in the panel's notification centre and pushed to every
/// channel configured at that moment.
pub struct Msg {
    level: &'static str,
    title: String,
    body: String,
    link: Option<String>,
}

impl Msg {
    fn new(level: &'static str, title: impl Into<String>, body: impl Into<String>) -> Self {
        Self { level, title: title.into(), body: body.into(), link: None }
    }
    pub fn info(t: impl Into<String>, b: impl Into<String>) -> Self {
        Self::new("info", t, b)
    }
    pub fn good(t: impl Into<String>, b: impl Into<String>) -> Self {
        Self::new("good", t, b)
    }
    pub fn warn(t: impl Into<String>, b: impl Into<String>) -> Self {
        Self::new("warn", t, b)
    }
    pub fn bad(t: impl Into<String>, b: impl Into<String>) -> Self {
        Self::new("bad", t, b)
    }
    /// Panel page that deals with it.
    pub fn link(mut self, path: impl Into<String>) -> Self {
        self.link = Some(path.into());
        self
    }

    /// Returns one line per channel.
    pub async fn send(self) -> Vec<String> {
        let id = crate::inbox::add(self.level, &self.title, &self.body, self.link.as_deref());
        let Some(src) = CONFIG.get() else { return vec![] };
        let cfg = src.read().await.notify.clone();
        if !cfg.any_channel() {
            return vec!["没有配置推送渠道，已记在面板的通知中心".into()];
        }
        let res = deliver(&cfg, &self.title, &self.body).await.unwrap_or_else(|e| vec![format!("推送失败: {:#}", e)]);
        let failed: Vec<String> = res.iter().filter(|r| !r.ends_with(": OK")).cloned().collect();
        crate::inbox::delivered(&id, failed.len() < res.len(), failed);
        res
    }
}

async fn post_json(client: &reqwest::Client, name: &str, url: &str, body: Value) -> String {
    match client.post(url).json(&body).send().await {
        Ok(r) => {
            let st = r.status();
            if st.is_success() {
                let body: Value = r.json().await.unwrap_or(Value::Null);
                match refusal(name, &body) {
                    Some(why) => format!("{}: {}", name, why),
                    None => format!("{}: OK", name),
                }
            } else {
                let t = r.text().await.unwrap_or_default();
                format!("{}: HTTP {} {}", name, st, t.chars().take(160).collect::<String>())
            }
        }
        Err(e) => format!("{}: 请求失败 {}", name, e.without_url()),
    }
}

/// Several services answer 200 and put the refusal in the body.
fn refusal(name: &str, body: &Value) -> Option<String> {
    let (field, ok) = match name {
        "钉钉" | "企业微信" => ("errcode", 0),
        "飞书" | "Server酱" => ("code", 0),
        "PushPlus" => ("code", 200),
        _ => return None,
    };
    let code = body.get(field).and_then(Value::as_i64).filter(|c| *c != ok)?;
    let msg = ["errmsg", "msg", "message"].iter().find_map(|k| body.get(k).and_then(Value::as_str)).unwrap_or("");
    Some(format!("被拒绝（{}）{}", code, msg.chars().take(160).collect::<String>()))
}

/// Push to every configured channel. Never fails as a whole: per-channel results are returned.
pub async fn deliver(cfg: &NotifyConfig, title: &str, body: &str) -> Result<Vec<String>> {
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)).build()?;
    let mut results = Vec::new();
    let plain_title = format!("[OCI Pilot] {}", title);
    let plain = format!("{}\n{}", plain_title, body);
    let t = |s: &String| s.trim().to_string();

    if !t(&cfg.telegram_bot_token).is_empty() && !t(&cfg.telegram_chat_id).is_empty() {
        let url = format!("https://api.telegram.org/bot{}/sendMessage", t(&cfg.telegram_bot_token));
        let chat = t(&cfg.telegram_chat_id);
        let mut r = post_json(
            &client,
            "Telegram",
            &url,
            json!({ "chat_id": chat, "text": format!("🚀 *{}*\n{}", plain_title, body), "parse_mode": "Markdown" }),
        )
        .await;
        // An underscore in an instance name is enough for Telegram to refuse the Markdown.
        if r.contains("HTTP 400") {
            r = post_json(&client, "Telegram", &url, json!({ "chat_id": chat, "text": format!("🚀 {}\n{}", plain_title, body.replace('`', "")) })).await;
        }
        results.push(r);
    }
    if !t(&cfg.webhook_url).is_empty() {
        results.push(
            post_json(
                &client,
                "Webhook",
                &t(&cfg.webhook_url),
                json!({ "title": plain_title, "text": body, "msgtype": "text", "content": { "text": plain } }),
            )
            .await,
        );
    }
    if !t(&cfg.bark_url).is_empty() {
        let url = t(&cfg.bark_url).trim_end_matches('/').to_string();
        results.push(post_json(&client, "Bark", &url, json!({ "title": plain_title, "body": body, "group": "OCI Pilot" })).await);
    }
    if !t(&cfg.serverchan_key).is_empty() {
        let key = t(&cfg.serverchan_key);
        // SendKey starting with "sctp" belongs to Server酱³, others to Turbo.
        let url = if let Some(rest) = key.strip_prefix("sctp") {
            let uid: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            format!("https://{}.push.ft07.com/send/{}.send", uid, key)
        } else {
            format!("https://sctapi.ftqq.com/{}.send", key)
        };
        results.push(post_json(&client, "Server酱", &url, json!({ "title": plain_title, "desp": body.replace('\n', "\n\n") })).await);
    }
    if !t(&cfg.pushplus_token).is_empty() {
        results.push(
            post_json(
                &client,
                "PushPlus",
                "https://www.pushplus.plus/send",
                json!({ "token": t(&cfg.pushplus_token), "title": plain_title, "content": body.replace('\n', "<br>"), "template": "html" }),
            )
            .await,
        );
    }
    if !t(&cfg.dingtalk_webhook).is_empty() {
        results.push(post_json(&client, "钉钉", &t(&cfg.dingtalk_webhook), json!({ "msgtype": "text", "text": { "content": plain } })).await);
    }
    if !t(&cfg.feishu_webhook).is_empty() {
        results.push(post_json(&client, "飞书", &t(&cfg.feishu_webhook), json!({ "msg_type": "text", "content": { "text": plain } })).await);
    }
    if !t(&cfg.wecom_webhook).is_empty() {
        results.push(post_json(&client, "企业微信", &t(&cfg.wecom_webhook), json!({ "msgtype": "text", "text": { "content": plain } })).await);
    }
    if !t(&cfg.smtp_host).is_empty() && !t(&cfg.smtp_to).is_empty() {
        results.push(match send_email(cfg, &plain_title, body).await {
            Ok(()) => "邮件: OK".to_string(),
            Err(e) => format!("邮件: {:#}", e),
        });
    }

    if results.is_empty() {
        results.push("没有配置任何通知渠道".to_string());
    }
    Ok(results)
}

async fn send_email(cfg: &NotifyConfig, subject: &str, body: &str) -> Result<()> {
    use lettre::message::{Mailbox, header::ContentType};
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

    let host = cfg.smtp_host.trim();
    let from_raw = if cfg.smtp_from.trim().is_empty() { cfg.smtp_user.trim() } else { cfg.smtp_from.trim() };
    let from: Mailbox = from_raw.parse().map_err(|e| anyhow::anyhow!("发件人地址无效: {}", e))?;
    let mut msg = Message::builder().from(from).subject(subject);
    for to in cfg.smtp_to.split([',', ';', ' ']).map(str::trim).filter(|s| !s.is_empty()) {
        msg = msg.to(to.parse().map_err(|e| anyhow::anyhow!("收件人 {} 无效: {}", to, e))?);
    }
    let email = msg.header(ContentType::TEXT_PLAIN).body(body.to_string())?;

    let security = cfg.smtp_security.trim();
    let mut builder = match security {
        "none" => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host),
        "starttls" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)?,
        _ => AsyncSmtpTransport::<Tokio1Executor>::relay(host)?,
    };
    let default_port = match security {
        "none" => 25,
        "starttls" => 587,
        _ => 465,
    };
    builder = builder
        .port(if cfg.smtp_port == 0 { default_port } else { cfg.smtp_port })
        .timeout(Some(std::time::Duration::from_secs(15)));
    if !cfg.smtp_user.trim().is_empty() {
        builder = builder.credentials(Credentials::new(cfg.smtp_user.trim().to_string(), cfg.smtp_password.clone()));
    }
    builder.build().send(email).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_hidden_in_a_200_are_seen() {
        assert!(refusal("钉钉", &json!({ "errcode": 310000, "errmsg": "keywords not in content" })).unwrap().contains("keywords"));
        assert_eq!(refusal("钉钉", &json!({ "errcode": 0, "errmsg": "ok" })), None);
        assert_eq!(refusal("PushPlus", &json!({ "code": 200 })), None);
        assert!(refusal("PushPlus", &json!({ "code": 903, "msg": "无效的用户token" })).is_some());
        assert_eq!(refusal("Webhook", &json!({ "code": 1 })), None);
    }

    #[test]
    fn channels_need_all_their_parts() {
        let mut c = NotifyConfig::default();
        assert!(!c.any_channel());
        c.telegram_bot_token = "t".into();
        assert!(!c.any_channel());
        c.telegram_chat_id = "1".into();
        assert!(c.any_channel());
    }
}
