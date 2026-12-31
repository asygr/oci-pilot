pub mod blockstore;
pub mod compute;
pub mod monitoring;
pub mod objectstore;
pub mod vnic;
pub mod governance;
pub mod publicip;
pub mod identity;
pub mod network;
pub mod storage;

use crate::config::AccountConfig;
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::Utc;
use reqwest::Method;
use rsa::RsaPrivateKey;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Semaphore;

pub fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{:02X}", b),
        })
        .collect()
}

pub fn valid_region(r: &str) -> bool {
    let b = r.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && b[0].is_ascii_lowercase()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn valid_oci_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 128
        && host.ends_with(".oraclecloud.com")
        && host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && !host.contains("..")
}

/// "Uocm:EU-FRANKFURT-1-AD-2" -> "AD-2"
pub fn short_ad(ad: &str) -> String {
    ad.rsplit('-').next().map(|n| format!("AD-{}", n)).unwrap_or_else(|| ad.to_string())
}

#[derive(Clone)]
pub struct OciClient {
    pub account: AccountConfig,
    /// Region this client talks to (defaults to the account's configured region).
    pub region: String,
    http: reqwest::Client,
    private_key: RsaPrivateKey,
    limiter: Arc<Semaphore>,
}

/// Per-account concurrency cap shared by every client built for that account,
/// so fan-out across regions/pages cannot flood OCI and trip 429s.
const PER_ACCOUNT_CONCURRENCY: usize = 4;

fn limiter_for(account_id: &str) -> Arc<Semaphore> {
    static MAP: OnceLock<Mutex<HashMap<String, Arc<Semaphore>>>> = OnceLock::new();
    let map = MAP.get_or_init(|| Mutex::new(HashMap::new()));
    map.lock()
        .unwrap()
        .entry(account_id.to_string())
        .or_insert_with(|| Arc::new(Semaphore::new(PER_ACCOUNT_CONCURRENCY)))
        .clone()
}

/// The way an account's latest API request went out.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Egress {
    /// "agent" | "proxy" | "direct"
    pub via: String,
    pub at: String,
    /// Why the agent was skipped, when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn egress_map() -> &'static Mutex<HashMap<String, Egress>> {
    static M: OnceLock<Mutex<HashMap<String, Egress>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

pub fn last_egress(account_id: &str) -> Option<Egress> {
    egress_map().lock().unwrap().get(account_id).cloned()
}

fn note_egress(account_id: &str, via: &str, note: Option<String>) {
    let e = Egress { via: via.into(), at: chrono::Utc::now().to_rfc3339(), note };
    egress_map().lock().unwrap().insert(account_id.to_string(), e);
}

pub fn build_http(proxy: Option<&str>, timeout_secs: u64) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder().timeout(std::time::Duration::from_secs(timeout_secs));
    if let Some(p) = proxy.map(str::trim).filter(|p| !p.is_empty()) {
        b = b.proxy(reqwest::Proxy::all(p).with_context(|| format!("代理地址无效: {}", crate::config::redact_proxy(p)))?);
    }
    Ok(b.build()?)
}

#[derive(Debug, Clone)]
pub struct OciResponse {
    pub status: u16,
    pub ok: bool,
    pub body: Value,
    /// `opc-next-page` header, when the list continues.
    pub next_page: Option<String>,
}

impl OciClient {
    pub fn new(account: AccountConfig) -> Result<Self> {
        let region = account.region.trim().to_ascii_lowercase();
        anyhow::ensure!(valid_region(&region), "区域名称无效: {}", account.region);
        let pem = account.private_key_pem.trim();
        let private_key = RsaPrivateKey::from_pkcs8_pem(pem)
            .or_else(|_| RsaPrivateKey::from_pkcs1_pem(pem))
            .context("Failed to parse RSA private key PEM (expected PKCS#8 or PKCS#1)")?;

        let http = build_http(account.proxy.as_deref(), 30)?;
        let limiter = limiter_for(&account.id);

        Ok(Self {
            region,
            account,
            http,
            private_key,
            limiter,
        })
    }

    /// Same credentials, different region.
    pub fn with_region(&self, region: &str) -> Self {
        let mut c = self.clone();
        let r = region.trim().to_ascii_lowercase();
        if valid_region(&r) {
            c.region = r;
        }
        c
    }

    /// Same credentials, different region, returning an error if the region name is malformed.
    pub fn try_with_region(&self, region: &str) -> Result<Self> {
        let r = region.trim().to_ascii_lowercase();
        anyhow::ensure!(valid_region(&r), "区域名称无效: {}", region);
        let mut c = self.clone();
        c.region = r;
        Ok(c)
    }

    pub fn iaas_host(&self) -> String {
        format!("iaas.{}.oraclecloud.com", self.region)
    }

    pub fn identity_host(&self) -> String {
        format!("identity.{}.oraclecloud.com", self.region)
    }

    /// IAM writes (users, API keys) must go to the home region.
    pub fn home_identity_host(&self) -> String {
        let r = self.account.home_region.as_deref().unwrap_or(&self.account.region);
        format!("identity.{}.oraclecloud.com", r)
    }

    pub fn limits_host(&self) -> String {
        format!("limits.{}.oci.oraclecloud.com", self.region)
    }

    pub fn audit_host(&self) -> String {
        format!("audit.{}.oraclecloud.com", self.region)
    }

    pub fn telemetry_host(&self) -> String {
        format!("telemetry.{}.oraclecloud.com", self.region)
    }

    /// Signed request with the per-account limiter and bounded retry on 429 for
    /// idempotent reads (writes are never retried automatically).
    pub async fn request(
        &self,
        method: Method,
        host: &str,
        path_and_query: &str,
        body: Option<&Value>,
    ) -> Result<OciResponse> {
        let retries = if method == Method::GET { 3 } else { 0 };
        let mut attempt = 0;
        loop {
            let resp = {
                let _permit = self.limiter.acquire().await.expect("semaphore closed");
                self.request_once(method.clone(), host, path_and_query, body).await?
            };
            if resp.status == 429 && attempt < retries {
                attempt += 1;
                let base = 800u64 * (1 << attempt);
                let jitter: u64 = rand::random::<u64>() % 400;
                tokio::time::sleep(std::time::Duration::from_millis(base + jitter)).await;
                continue;
            }
            if resp.status == 401 && resp.body.get("code").and_then(Value::as_str) == Some("NotAuthenticated") {
                crate::patrol::refused(&self.account).await;
            } else if resp.ok {
                crate::patrol::accepted(&self.account.id);
            }
            // A successful write changes cloud state: drop this account's cached reads so the
            // console (and background jobs like grabber / workflows / bot) never show stale data.
            // summarizeMetricsData and the usage report are reads that happen to be POSTs.
            if method != Method::GET && resp.ok && !path_and_query.contains("/actions/summarize") && !path_and_query.ends_with("/usage") {
                crate::cache::invalidate(&self.account.id);
            }
            return Ok(resp);
        }
    }

    pub fn compartment_id(&self) -> &str {
        self.account.effective_compartment()
    }

    async fn request_once(
        &self,
        method: Method,
        host: &str,
        path_and_query: &str,
        body: Option<&Value>,
    ) -> Result<OciResponse> {
        anyhow::ensure!(valid_oci_host(host), "拒绝向非 OCI 主机发请求: {}", host);
        anyhow::ensure!(
            path_and_query.starts_with('/') && !path_and_query.starts_with("//") && !path_and_query.contains(['\r', '\n', '#']),
            "OCI 请求路径无效"
        );
        let date = Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        let method_lower = method.as_str().to_ascii_lowercase();
        let request_target = format!("{} {}", method_lower, path_and_query);

        let mut signing_headers = vec!["date", "(request-target)", "host"];
        let mut signing_lines = vec![
            format!("date: {}", date),
            format!("(request-target): {}", request_target),
            format!("host: {}", host),
        ];

        let mut body_bytes: Option<Vec<u8>> = None;
        let mut content_sha256 = String::new();

        if method == Method::POST || method == Method::PUT {
            let bytes = match body {
                Some(v) => serde_json::to_vec(v)?,
                None => Vec::new(),
            };
            let hash = Sha256::digest(&bytes);
            content_sha256 = B64.encode(hash);
            signing_headers.extend(["content-length", "content-type", "x-content-sha256"]);
            signing_lines.push(format!("content-length: {}", bytes.len()));
            signing_lines.push("content-type: application/json".to_string());
            signing_lines.push(format!("x-content-sha256: {}", content_sha256));
            body_bytes = Some(bytes);
        }

        let signing_string = signing_lines.join("\n");
        let signing_key = SigningKey::<Sha256>::new(self.private_key.clone());
        let sig = signing_key.sign(signing_string.as_bytes());
        let sig_b64 = B64.encode(sig.to_bytes());

        let key_id = format!(
            "{}/{}/{}",
            self.account.tenancy, self.account.user, self.account.fingerprint
        );
        let auth_header = format!(
            "Signature version=\"1\",keyId=\"{}\",algorithm=\"rsa-sha256\",headers=\"{}\",signature=\"{}\"",
            key_id,
            signing_headers.join(" "),
            sig_b64
        );

        let url = format!("https://{}{}", host, path_and_query);

        // Go out through this account's online Agent, if it has one; else its proxy; direct only
        // when it has no proxy (a proxy is set to keep the panel's own IP out of it).
        let mut agent_err = None;
        if !self.account.agent_proxy_off {
            let mut hdrs = vec![
                ("date".to_string(), date.clone()),
                ("host".to_string(), host.to_string()),
                ("authorization".to_string(), auth_header.clone()),
            ];
            let body_str = if let Some(ref bytes) = body_bytes {
                hdrs.push(("content-type".to_string(), "application/json".to_string()));
                hdrs.push(("x-content-sha256".to_string(), content_sha256.clone()));
                Some(String::from_utf8_lossy(bytes).to_string())
            } else {
                None
            };
            if let Some(proxied) = crate::agent::hub()
                .proxy_for_account(&self.account.id, self.account.exit_via.as_deref(), method.as_str(), &url, hdrs, body_str)
                .await
            {
                match proxied {
                    Ok((status, text, next_page)) => {
                        note_egress(&self.account.id, "agent", None);
                        let ok = (200..300).contains(&status);
                        let json = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
                        return Ok(OciResponse { status, ok, body: json, next_page });
                    }
                    // Reads are safe to repeat. A write may already have reached OCI: sending it
                    // again could launch a second instance, so that error goes to the caller.
                    Err(e) if method == Method::GET => agent_err = Some(format!("{:#}", e)),
                    Err(e) => return Err(e),
                }
            }
        }

        let mut req = self
            .http
            .request(method.clone(), &url)
            .header("date", &date)
            .header("host", host)
            .header("authorization", auth_header);

        if let Some(bytes) = body_bytes {
            req = req
                .header("content-type", "application/json")
                .header("content-length", bytes.len().to_string())
                .header("x-content-sha256", content_sha256)
                .body(bytes);
        }

        let resp = req.send().await.with_context(|| format!("OCI HTTP {}", url))?;
        let proxied = self.account.proxy.as_deref().is_some_and(|p| !p.trim().is_empty());
        note_egress(&self.account.id, if proxied { "proxy" } else { "direct" }, agent_err);
        let status = resp.status().as_u16();
        let next_page = resp.headers().get("opc-next-page").and_then(|v| v.to_str().ok()).map(String::from);
        let ok = resp.status().is_success();
        let text = resp.text().await.unwrap_or_default();
        let json = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));

        Ok(OciResponse {
            status,
            ok,
            body: json,
            next_page,
        })
    }

    pub async fn get(&self, host: &str, path: &str) -> Result<Value> {
        let resp = self.request(Method::GET, host, path, None).await?;
        if !resp.ok {
            bail!("OCI GET {} failed (HTTP {}): {}", path, resp.status, resp.body);
        }
        Ok(resp.body)
    }

    /// GET a list endpoint following `opc-next-page` (capped at `max_pages`).
    pub async fn get_all(&self, host: &str, path: &str, max_pages: usize) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        for _ in 0..max_pages.max(1) {
            let p = match &page {
                Some(tok) => format!("{}{}page={}", path, if path.contains('?') { "&" } else { "?" }, urlencode(tok)),
                None => path.to_string(),
            };
            let resp = self.request(Method::GET, host, &p, None).await?;
            if !resp.ok {
                bail!("OCI GET {} failed (HTTP {}): {}", path, resp.status, resp.body);
            }
            out.extend(resp.body.as_array().cloned().unwrap_or_default());
            match resp.next_page {
                Some(n) if !n.is_empty() => page = Some(n),
                _ => break,
            }
        }
        Ok(out)
    }

    pub async fn post(&self, host: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let resp = self.request(Method::POST, host, path, body).await?;
        if !resp.ok {
            bail!("OCI POST {} failed (HTTP {}): {}", path, resp.status, resp.body);
        }
        Ok(resp.body)
    }

    pub async fn put(&self, host: &str, path: &str, body: &Value) -> Result<Value> {
        let resp = self.request(Method::PUT, host, path, Some(body)).await?;
        if !resp.ok {
            bail!("OCI PUT {} failed (HTTP {}): {}", path, resp.status, resp.body);
        }
        Ok(resp.body)
    }

    pub async fn delete(&self, host: &str, path: &str) -> Result<Value> {
        let resp = self.request(Method::DELETE, host, path, None).await?;
        if !resp.ok {
            bail!("OCI DELETE {} failed (HTTP {}): {}", path, resp.status, resp.body);
        }
        Ok(resp.body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_and_host_validation() {
        assert!(valid_region("eu-frankfurt-1"));
        assert!(valid_region("ap-osaka-1"));
        assert!(!valid_region(""));
        assert!(!valid_region("x@evil.com/hook#"));
        assert!(!valid_region("eu-frankfurt-1.evil.com"));
        assert!(!valid_region("../etc"));

        assert!(valid_oci_host("iaas.eu-frankfurt-1.oraclecloud.com"));
        assert!(valid_oci_host("limits.ap-tokyo-1.oci.oraclecloud.com"));
        assert!(!valid_oci_host("iaas.x@evil.com/hook#.oraclecloud.com"));
        assert!(!valid_oci_host("evil.com"));
        assert!(!valid_oci_host("iaas..oraclecloud.com"));
    }
}
