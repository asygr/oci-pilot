//! Proxy pool: a list of outbound proxies entered once and handed out to accounts automatically,
//! so that several accounts do not all call OCI from the panel's own IP.
//!
//! - A newly imported account without a proxy gets the least used pool entry (`pick`).
//! - Saving the pool can also give one to every account that still has none.
//! - An account keeps its proxy until someone changes it; the pool never reshuffles accounts.
//!
//! Entries are sealed at rest like every other secret and redacted (`user:***@host`) in replies.
use crate::api::{ApiError, ApiResult, AppState, save};
use crate::config::{AppConfig, redact_proxy};
use anyhow::{Result, anyhow, ensure};
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

pub fn routes() -> Router<AppState> {
    Router::new().route("/proxy-pool", get(show).put(update))
}

fn users(cfg: &AppConfig, proxy: &str) -> usize {
    cfg.accounts.iter().filter(|a| a.proxy.as_deref() == Some(proxy)).count()
}

/// Least used pool entry (first one on a tie); None when the pool is empty.
pub fn pick(cfg: &AppConfig) -> Option<String> {
    cfg.proxy_pool.iter().min_by_key(|p| users(cfg, p)).cloned()
}

/// Give a pool entry to every account without a proxy, spreading them evenly. Returns how many.
fn assign_missing(cfg: &mut AppConfig) -> usize {
    let mut n = 0;
    for i in 0..cfg.accounts.len() {
        if cfg.accounts[i].proxy.as_deref().is_some_and(|p| !p.trim().is_empty()) {
            continue;
        }
        let Some(p) = pick(cfg) else { break };
        cfg.accounts[i].proxy = Some(p);
        n += 1;
    }
    n
}

fn check(p: &str) -> Result<()> {
    let scheme = p.split_once("://").map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
    ensure!(
        ["http", "https", "socks5", "socks5h"].contains(&scheme.as_str()),
        "代理地址要以 http://、https://、socks5:// 或 socks5h:// 开头：{}",
        redact_proxy(p)
    );
    reqwest::Proxy::all(p).map_err(|_| anyhow!("代理地址无效：{}", redact_proxy(p)))?;
    Ok(())
}

/// Turn the edited list back into real entries: a redacted line (`user:***@host`) stands for
/// the stored entry it was made from, since the client never saw the password.
fn resolve(stored: &[String], lines: Vec<String>) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for line in lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let real = if line.contains("***") {
            stored
                .iter()
                .find(|s| redact_proxy(s) == line)
                .cloned()
                .ok_or_else(|| anyhow!("{} 的密码看不到了，请重新填写完整地址", line))?
        } else {
            check(line)?;
            line.to_string()
        };
        if !out.contains(&real) {
            out.push(real);
        }
    }
    Ok(out)
}

fn view(cfg: &AppConfig) -> Value {
    let items: Vec<Value> = cfg.proxy_pool.iter().map(|p| json!({ "proxy": redact_proxy(p), "accounts": users(cfg, p) })).collect();
    let without = cfg.accounts.iter().filter(|a| a.proxy.as_deref().is_none_or(|p| p.trim().is_empty())).count();
    json!({ "items": items, "accounts_without_proxy": without })
}

async fn show(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(view(&*st.config.read().await)))
}

#[derive(Deserialize)]
struct UpdateReq {
    proxies: Vec<String>,
    /// Also give a proxy to every account that has none.
    #[serde(default)]
    assign_missing: bool,
}

async fn update(State(st): State<AppState>, Json(r): Json<UpdateReq>) -> ApiResult<Value> {
    let mut cfg = st.config.write().await;
    cfg.proxy_pool = resolve(&cfg.proxy_pool, r.proxies).map_err(ApiError)?;
    let assigned = if r.assign_missing { assign_missing(&mut cfg) } else { 0 };
    save(&st, &cfg).await?;
    let mut v = view(&cfg);
    v["assigned"] = json!(assigned);
    Ok(Json(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(pool: &[&str], proxies: &[Option<&str>]) -> AppConfig {
        let accounts = proxies
            .iter()
            .map(|p| {
                let mut a = crate::config::parse_oci_ini("a".into(), "user=u\nfingerprint=f\ntenancy=t\nregion=r", "k".into(), None).unwrap();
                a.proxy = p.map(String::from);
                a
            })
            .collect();
        AppConfig { accounts, proxy_pool: pool.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn picks_least_used() {
        let c = cfg(&["http://a:1", "http://b:1"], &[Some("http://a:1")]);
        assert_eq!(pick(&c).as_deref(), Some("http://b:1"));
        assert_eq!(pick(&cfg(&[], &[])), None);
    }

    #[test]
    fn assigns_evenly_and_keeps_existing() {
        let mut c = cfg(&["http://a:1", "http://b:1"], &[Some("socks5://mine:1"), None, None, None]);
        assert_eq!(assign_missing(&mut c), 3);
        let got: Vec<_> = c.accounts.iter().map(|a| a.proxy.clone().unwrap()).collect();
        assert_eq!(got[0], "socks5://mine:1");
        assert_eq!(got.iter().filter(|p| *p == "http://a:1").count(), 2);
        assert_eq!(got.iter().filter(|p| *p == "http://b:1").count(), 1);
        assert_eq!(assign_missing(&mut c), 0);
    }

    #[test]
    fn redacted_lines_keep_their_password() {
        let stored = vec!["socks5h://u:secret@1.2.3.4:1080".to_string()];
        let out = resolve(&stored, vec!["socks5h://u:***@1.2.3.4:1080".into(), "http://5.6.7.8:3128".into(), "".into()]).unwrap();
        assert_eq!(out, vec!["socks5h://u:secret@1.2.3.4:1080".to_string(), "http://5.6.7.8:3128".to_string()]);
        assert!(resolve(&stored, vec!["socks5h://u:***@9.9.9.9:1080".into()]).is_err());
        assert!(resolve(&[], vec!["ftp://x:1".into()]).is_err());
    }
}
