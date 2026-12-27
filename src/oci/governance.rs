//! Tenancy-level read APIs: region subscriptions, account type, service limits, audit events.
use crate::oci::OciClient;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::task::JoinSet;

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionSubscription {
    pub region: String,
    pub is_home: bool,
    pub status: String,
}

pub async fn region_subscriptions(client: &OciClient) -> Result<Vec<RegionSubscription>> {
    let path = format!("/20160918/tenancies/{}/regionSubscriptions", client.account.tenancy);
    let v = client.get(&client.identity_host(), &path).await?;
    let mut out: Vec<RegionSubscription> = v
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|r| RegionSubscription {
            region: s(r, "regionName"),
            is_home: r.get("isHomeRegion").and_then(Value::as_bool).unwrap_or(false),
            status: s(r, "status"),
        })
        .filter(|r| !r.region.is_empty())
        .collect();
    out.sort_by(|a, b| b.is_home.cmp(&a.is_home).then(a.region.cmp(&b.region)));
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitRow {
    pub label: Option<String>,
    pub service: String,
    pub name: String,
    pub scope: String,
    pub availability_domain: Option<String>,
    pub limit: i64,
    pub used: Option<f64>,
    pub available: Option<f64>,
}

async fn limit_values(client: &OciClient, service: &str) -> Result<Vec<Value>> {
    let path = format!("/20190729/limitValues?compartmentId={}&serviceName={}&limit=1000", client.account.tenancy, service);
    client.get_all(&client.limits_host(), &path, 30).await
}

pub async fn limit_values_named(client: &OciClient, service: &str, name: &str) -> Result<Vec<Value>> {
    let path = format!("/20190729/limitValues?compartmentId={}&serviceName={}&name={}", client.account.tenancy, service, name);
    client.get_all(&client.limits_host(), &path, 2).await
}

pub async fn availability(client: &OciClient, service: &str, name: &str, ad: Option<&str>) -> Option<(f64, f64)> {
    let mut path = format!(
        "/20190729/services/{}/limits/{}/resourceAvailability?compartmentId={}",
        service, name, client.account.tenancy
    );
    if let Some(ad) = ad {
        path.push_str(&format!("&availabilityDomain={}", ad));
    }
    let v = client.get(&client.limits_host(), &path).await.ok()?;
    let used = v.get("fractionalUsage").and_then(Value::as_f64).or_else(|| v.get("used").and_then(Value::as_f64))?;
    let avail = v
        .get("fractionalAvailability")
        .and_then(Value::as_f64)
        .or_else(|| v.get("available").and_then(Value::as_f64))
        .unwrap_or(0.0);
    Some((used, avail))
}

/// Limits that matter for free-tier style accounts; usage is fetched for these only.
pub const KEY_LIMITS: &[(&str, &str, &str)] = &[
    ("compute", "standard-a1-core-regional-count", "ARM A1 OCPU（区域上限）"),
    ("compute", "standard-a1-memory-regional-count", "ARM A1 内存 GB（区域上限）"),
    ("compute", "standard-a1-core-count", "ARM A1 OCPU（各可用域合计）"),
    ("compute", "standard-a1-memory-count", "ARM A1 内存 GB（各可用域合计）"),
    ("compute", "standard-e2-micro-core-count", "AMD E2 Micro OCPU"),
    ("compute", "standard-e4-core-count", "AMD E4 OCPU"),
    ("compute", "standard-e5-core-count", "AMD E5 OCPU"),
    ("block-storage", "total-storage-gb", "块存储总量 (GB)"),
    ("block-storage", "total-free-storage-gb-regional", "免费块存储 (GB)"),
    ("block-storage", "backup-count", "卷备份数量"),
    ("block-storage", "free-backup-count", "免费卷备份数量"),
    ("vcn", "vcn-count", "VCN 数量"),
    ("vcn", "reserved-public-ip-count", "保留公网 IP"),
    ("object-storage", "storage-bytes", "对象存储 (字节)"),
];

/// Limits for the curated key list (with usage), aggregated across ADs.
pub async fn key_limits(client: &OciClient) -> Result<Vec<LimitRow>> {
    let mut fetch = JoinSet::new();
    for (svc, name, _) in KEY_LIMITS {
        let c = client.clone();
        fetch.spawn(async move { (svc.to_string(), limit_values_named(&c, svc, name).await) });
    }
    let mut values = Vec::new();
    while let Some(Ok((svc, res))) = fetch.join_next().await {
        if let Ok(list) = res {
            values.extend(list.into_iter().map(|v| (svc.clone(), v)));
        }
    }
    let mut set = JoinSet::new();
    for (svc, v) in values {
        let name = s(&v, "name");
        if !KEY_LIMITS.iter().any(|k| k.0 == svc && k.1 == name) {
            continue;
        }
        let c = client.clone();
        set.spawn(async move {
            let ad = v.get("availabilityDomain").and_then(Value::as_str).map(String::from);
            let use_ = availability(&c, &svc, &name, ad.as_deref()).await;
            LimitRow {
                label: KEY_LIMITS.iter().find(|k| k.1 == name).map(|k| k.2.to_string()),
                service: svc,
                name,
                scope: s(&v, "scopeType"),
                availability_domain: ad,
                limit: v.get("value").and_then(Value::as_i64).unwrap_or(0),
                used: use_.map(|u| u.0),
                available: use_.map(|u| u.1),
            }
        });
    }
    let mut rows = Vec::new();
    while let Some(Ok(r)) = set.join_next().await {
        rows.push(r);
    }
    // Merge AD-scoped rows into one per limit name.
    let mut merged: Vec<LimitRow> = Vec::new();
    for r in rows {
        if let Some(m) = merged.iter_mut().find(|m| m.service == r.service && m.name == r.name) {
            m.limit += r.limit;
            // Unknown in one domain means the sum is unknown, not 0.
            m.used = m.used.zip(r.used).map(|(a, b)| a + b);
            m.available = m.available.zip(r.available).map(|(a, b)| a + b);
            m.availability_domain = None;
            m.scope = "AD (合计)".into();
        } else {
            merged.push(r);
        }
    }
    merged.sort_by_key(|r| KEY_LIMITS.iter().position(|k| k.0 == r.service && k.1 == r.name).unwrap_or(99));
    Ok(merged)
}

#[derive(Debug, Clone, Serialize)]
pub struct LimitService {
    pub name: String,
    pub description: String,
}

/// Every service that has limits in this region.
pub async fn limit_services(client: &OciClient) -> Result<Vec<LimitService>> {
    let path = format!("/20190729/services?compartmentId={}", client.account.tenancy);
    let list = client.get_all(&client.limits_host(), &path, 5).await?;
    Ok(list.iter().map(|v| LimitService { name: s(v, "name"), description: s(v, "description") }).collect())
}

/// Every non-zero limit for one service (no usage — that is one call per row).
pub async fn all_limits(client: &OciClient, service: &str) -> Result<Vec<LimitRow>> {
    let mut rows: Vec<LimitRow> = limit_values(client, service)
        .await?
        .iter()
        .filter(|v| v.get("value").and_then(Value::as_i64).unwrap_or(0) > 0)
        .map(|v| LimitRow {
            label: None,
            service: service.to_string(),
            name: s(v, "name"),
            scope: s(v, "scopeType"),
            availability_domain: v.get("availabilityDomain").and_then(Value::as_str).map(String::from),
            limit: v.get("value").and_then(Value::as_i64).unwrap_or(0),
            used: None,
            available: None,
        })
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(rows)
}

pub async fn limit_usage(client: &OciClient, service: &str, name: &str, ad: Option<&str>) -> Result<Value> {
    let (used, available) = availability(client, service, name, ad)
        .await
        .ok_or_else(|| anyhow::anyhow!("该限额不支持用量查询"))?;
    Ok(serde_json::json!({ "used": used, "available": available }))
}

/// What the tenancy is on. `kind`: FREE | TRIAL | PAYG, or PAID when only the limits could be
/// read (trial and Pay-As-You-Go look the same there), or UNKNOWN.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub kind: &'static str,
    pub trial_ends_at: Option<String>,
}

/// Oracle's own subscription record says it; the service limits are only the fallback for keys
/// that may not read it.
pub async fn account_plan(client: &OciClient) -> Plan {
    let home = client.account.home_region.as_deref().unwrap_or(&client.account.region);
    let tenancy = &client.account.tenancy;
    let (osp_host, org_host) = (format!("osp-oci-integ.osp.{home}.oci.oraclecloud.com"), format!("organizations.{home}.oci.oraclecloud.com"));
    let osp_path = format!("/20191001/subscriptions?ospHomeRegion={home}&compartmentId={tenancy}");
    let org_path = format!("/20230401/subscriptions?compartmentId={tenancy}");
    let (osp, org) = tokio::join!(client.get(&osp_host, &osp_path), client.get(&org_host, &org_path));
    match plan_of(&items(osp.ok()), &items(org.ok()), chrono::Utc::now()) {
        Some(p) => p,
        None => Plan { kind: kind_by_limits(client).await, trial_ends_at: None },
    }
}

fn items(v: Option<Value>) -> Vec<Value> {
    v.and_then(|v| v.get("items").and_then(Value::as_array).cloned()).unwrap_or_default()
}

/// `osp`: billing subscriptions (planType); `org`: organization subscriptions (paymentModel, endDate).
/// A finished trial keeps paymentModel FREE_TRIAL and lifecycleState ACTIVE: only the date tells.
fn plan_of(osp: &[Value], org: &[Value], now: chrono::DateTime<chrono::Utc>) -> Option<Plan> {
    let time = |v: &Value, k: &str| chrono::DateTime::parse_from_rfc3339(&s(v, k)).ok().map(|t| t.with_timezone(&chrono::Utc));
    let trials: Vec<&Value> = org.iter().filter(|o| s(o, "paymentModel") == "FREE_TRIAL").collect();
    if osp.iter().any(|o| s(o, "planType") == "PAYG") {
        return Some(Plan { kind: "PAYG", trial_ends_at: None });
    }
    let free = osp.iter().find(|o| s(o, "planType") == "FREE_TIER");
    if free.is_none() && trials.is_empty() {
        return None;
    }
    let ends = trials.iter().filter_map(|o| time(o, "endDate")).max().or_else(|| {
        // 30 days, the first one included.
        let start = time(free?, "timeStart")?.date_naive().and_hms_opt(0, 0, 0)?.and_utc();
        Some(start + chrono::Duration::days(30) - chrono::Duration::seconds(1))
    });
    Some(match ends {
        Some(t) if t > now => Plan { kind: "TRIAL", trial_ends_at: Some(t.to_rfc3339()) },
        _ => Plan { kind: "FREE", trial_ends_at: ends.map(|t| t.to_rfc3339()) },
    })
}

/// After the trial an Always Free tenancy has every paid compute shape limited to 0.
async fn kind_by_limits(client: &OciClient) -> &'static str {
    let paid = ["standard-e4-core-count", "standard-e5-core-count", "standard3-core-count", "standard-e3-core-ad-count"];
    let mut list = Vec::new();
    for n in paid {
        match limit_values_named(client, "compute", n).await {
            Ok(mut l) => list.append(&mut l),
            Err(_) => return "UNKNOWN",
        }
    }
    let total: i64 = list
        .iter()
        .filter(|v| paid.contains(&s(v, "name").as_str()))
        .map(|v| v.get("value").and_then(Value::as_i64).unwrap_or(0))
        .sum();
    match (list.is_empty(), total) {
        (true, _) => "UNKNOWN",
        (_, 0) => "FREE",
        _ => "PAID",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub time: String,
    pub event_name: String,
    pub source: String,
    pub action: String,
    pub principal: String,
    pub ip: String,
    pub user_agent: String,
    pub resource: String,
    pub status: String,
    pub region: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditLog {
    pub events: Vec<AuditEvent>,
    /// Everything since then is in `events`.
    pub since: String,
    /// false = the range held more than could be read in time.
    pub complete: bool,
}

/// Oracle hands events out oldest first, 100 or so at a time. Read day by day from now backwards,
/// so that what is missing when time runs out is the oldest part, never the latest.
pub async fn audit_events(client: &OciClient, hours: i64, include_reads: bool) -> Result<AuditLog> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    let end = chrono::Utc::now();
    let start = end - chrono::Duration::hours(hours.clamp(1, 24 * 90));
    // Latest days first, leaving the account a slot for other requests.
    let turns = std::sync::Arc::new(tokio::sync::Semaphore::new(3));
    let mut set = JoinSet::new();
    let mut to = end;
    while to > start {
        let from = (to - chrono::Duration::hours(24)).max(start);
        let c = client.clone();
        let turn = turns.clone();
        set.spawn(async move {
            let _turn = turn.acquire_owned().await;
            (from, audit_window(&c, from, to, deadline).await)
        });
        to = from;
    }
    let mut days = Vec::new();
    while let Some(Ok(d)) = set.join_next().await {
        days.push(d);
    }
    days.sort_by_key(|d| std::cmp::Reverse(d.0));
    let mut log = AuditLog { events: Vec::new(), since: fmt_utc(end), complete: true };
    for (from, got) in days {
        let (events, all) = match got {
            Ok(x) => x,
            // Newer days are fine: show them. The newest one failing is an error.
            Err(_) if !log.events.is_empty() => (Vec::new(), false),
            Err(e) => return Err(e),
        };
        if !all {
            log.complete = false;
            break;
        }
        log.since = fmt_utc(from);
        log.events.extend(events.iter().map(|e| audit_event(e, &client.region)).filter(|e| include_reads || (e.action != "GET" && !e.action.is_empty())));
    }
    log.events.sort_by(|a, b| b.time.cmp(&a.time));
    Ok(log)
}

fn fmt_utc(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// The raw events of one window, and whether those are all of them.
async fn audit_window(client: &OciClient, from: chrono::DateTime<chrono::Utc>, to: chrono::DateTime<chrono::Utc>, deadline: std::time::Instant) -> Result<(Vec<Value>, bool)> {
    let path = format!("/20190901/auditEvents?compartmentId={}&startTime={}&endTime={}", client.account.tenancy, fmt_utc(from), fmt_utc(to));
    let mut out = Vec::new();
    let mut next = path.clone();
    loop {
        if std::time::Instant::now() > deadline {
            return Ok((out, false));
        }
        let r = client.request(reqwest::Method::GET, &client.audit_host(), &next, None).await?;
        anyhow::ensure!(r.ok, "读取审计日志失败（HTTP {}）：{}", r.status, r.body);
        out.extend(r.body.as_array().cloned().unwrap_or_default());
        match r.next_page.filter(|p| !p.is_empty()) {
            Some(p) => next = format!("{path}&page={}", crate::oci::urlencode(&p)),
            None => return Ok((out, true)),
        }
    }
}

fn audit_event(e: &Value, region: &str) -> AuditEvent {
    let d = e.get("data").cloned().unwrap_or(Value::Null);
    let idt = d.get("identity").cloned().unwrap_or(Value::Null);
    let req = d.get("request").cloned().unwrap_or(Value::Null);
    let resp = d.get("response").cloned().unwrap_or(Value::Null);
    AuditEvent {
        time: s(e, "eventTime"),
        event_name: s(&d, "eventName"),
        source: s(e, "source"),
        action: s(&req, "action"),
        principal: s(&idt, "principalName"),
        ip: s(&idt, "ipAddress"),
        user_agent: s(&idt, "userAgent"),
        resource: s(&d, "resourceName"),
        status: resp.get("status").map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).unwrap_or_default(),
        region: region.into(),
    }
}

/// Sum of a limit's values (regional: one row; AD-scoped: summed). None when unavailable.
pub async fn limit_total(client: &OciClient, service: &str, name: &str) -> Option<f64> {
    let rows = limit_values_named(client, service, name).await.ok()?;
    if rows.is_empty() {
        return None;
    }
    Some(rows.iter().map(|v| v.get("value").and_then(Value::as_f64).unwrap_or(0.0)).sum())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceCost {
    pub service: String,
    pub cost: f64,
    pub currency: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSummary {
    pub month: String,
    pub total_cost: f64,
    pub currency: String,
    pub items: Vec<ServiceCost>,
}

async fn month_usage(client: &OciClient, query: &str, group_by: &[&str]) -> Result<Vec<Value>> {
    let now = chrono::Utc::now();
    let home = client.account.home_region.as_deref().filter(|r| !r.is_empty()).unwrap_or(&client.region);
    let host = format!("usageapi.{home}.oci.oraclecloud.com");
    let body = serde_json::json!({
        "tenantId": client.account.tenancy,
        "timeUsageStarted": now.format("%Y-%m-01T00:00:00Z").to_string(),
        "timeUsageEnded": (now + chrono::Duration::days(1)).format("%Y-%m-%dT00:00:00Z").to_string(),
        "granularity": "MONTHLY",
        "queryType": query,
        "groupBy": group_by,
    });
    let v = client.post(&host, "/20200107/usage", Some(&body)).await?;
    Ok(v.get("items").and_then(Value::as_array).cloned().unwrap_or_default())
}

/// Outbound traffic of the whole tenancy this month as Oracle bills it, in bytes (1 GB = 10^9).
pub async fn billed_egress(client: &OciClient) -> Option<f64> {
    Some(egress_of(&month_usage(client, "USAGE", &["service", "skuName", "unit"]).await.ok()?))
}

fn egress_of(items: &[Value]) -> f64 {
    let outbound = items.iter().filter(|i| s(i, "skuName").contains("Outbound Data Transfer") && s(i, "unit").starts_with("GB"));
    outbound.filter_map(|i| i.get("computedQuantity").and_then(Value::as_f64)).sum::<f64>() * 1e9
}

/// Current month's cost by service via the OCI Usage API.
pub async fn fetch_monthly_usage(client: &OciClient) -> Result<UsageSummary> {
    Ok(summarize_cost(&month_usage(client, "COST", &["service"]).await?))
}

fn summarize_cost(rows: &[Value]) -> UsageSummary {
    let cur = |v: &Value| Some(s(v, "currency").trim().to_string()).filter(|c| !c.is_empty());
    // Rows without a cost carry a blank currency.
    let currency = rows.iter().find_map(cur).unwrap_or_default();
    let mut by_svc: std::collections::HashMap<String, (f64, String)> = std::collections::HashMap::new();
    for it in rows {
        let svc = Some(s(it, "service")).filter(|x| !x.trim().is_empty()).unwrap_or_else(|| "Other".into());
        let entry = by_svc.entry(svc).or_insert((0.0, currency.clone()));
        entry.0 += it.get("computedAmount").and_then(Value::as_f64).unwrap_or(0.0);
        if let Some(c) = cur(it) {
            entry.1 = c;
        }
    }
    let round = |c: f64| (c * 100.0).round() / 100.0;
    let total_cost = round(by_svc.values().map(|v| v.0).sum());
    let mut items: Vec<ServiceCost> = by_svc
        .into_iter()
        .filter(|(_, (c, _))| *c > 0.0001)
        .map(|(service, (cost, currency))| ServiceCost { service, cost: round(cost), currency })
        .collect();
    items.sort_by(|a, b| b.cost.partial_cmp(&a.cost).unwrap_or(std::cmp::Ordering::Equal));
    UsageSummary { month: chrono::Utc::now().format("%Y-%m").to_string(), total_cost, currency, items }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_plan_comes_from_the_subscription_record() {
        let at = |t: &str| chrono::DateTime::parse_from_rfc3339(t).unwrap().with_timezone(&chrono::Utc);
        let free = [json!({ "planType": "FREE_TIER", "upgradeState": "PROMO", "timeStart": "2026-11-27T08:00:00.000Z" })];
        let paid = [json!({ "planType": "PAYG", "upgradeState": "UPGRADED", "timeStart": "2026-11-27T08:00:00.000Z" })];
        let org = [json!({ "paymentModel": "FREE_TRIAL", "lifecycleState": "ACTIVE", "endDate": "2026-12-26T23:59:59.999Z" })];
        let kind = |osp: &[Value], org: &[Value], t| plan_of(osp, org, at(t)).map(|p| p.kind);
        // With and without the end date: the same last day.
        for o in [&org[..], &[]] {
            assert_eq!(kind(&free, o, "2026-12-26T23:59:00Z"), Some("TRIAL"));
            assert_eq!(kind(&free, o, "2026-12-27T00:00:00Z"), Some("FREE"));
        }
        assert_eq!(kind(&[], &org, "2026-12-27T00:00:00Z"), Some("FREE"));
        // Upgraded during the trial.
        assert_eq!(kind(&paid, &org, "2026-12-01T00:00:00Z"), Some("PAYG"));
        assert_eq!(kind(&[], &[], "2026-12-01T00:00:00Z"), None);
    }

    #[test]
    fn usage_rows_add_up() {
        let rows = [
            json!({ "service": "Compute", "computedAmount": 6.887, "currency": "SGD" }),
            json!({ "service": "Compute", "computedAmount": 0.0, "currency": " " }),
            json!({ "service": "Block Storage", "computedAmount": 0.0, "currency": " " }),
        ];
        let u = summarize_cost(&rows);
        assert_eq!((u.total_cost, u.currency.as_str(), u.items.len()), (6.89, "SGD", 1));
        let usage = [
            json!({ "skuName": "Outbound Data Transfer Zone 2", "unit": "GB Months", "computedQuantity": 54.4 }),
            json!({ "skuName": "Outbound Data Transfer Zone 1", "unit": "GB Months", "computedQuantity": 0.6 }),
            json!({ "skuName": "Block Volume - Free", "unit": "GB Months", "computedQuantity": 87.1 }),
        ];
        assert!((egress_of(&usage) - 55e9).abs() < 1.0);
    }
}
