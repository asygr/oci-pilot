use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::oci::identity::HealthReport;

const MAX_RECORDS_PER_ACCOUNT: usize = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthRecord {
    pub at: String,
    pub status: String,
    pub http_status: u16,
    pub latency_ms: u128,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountHealthHistory {
    pub consecutive_failures: u32,
    pub last_ok_at: Option<String>,
    pub first_fail_at: Option<String>,
    pub records: Vec<HealthRecord>,
}

#[derive(Clone)]
pub struct HealthHistoryStore {
    data: Arc<RwLock<HashMap<String, AccountHealthHistory>>>,
    path: PathBuf,
}

impl HealthHistoryStore {
    pub fn load(path: PathBuf) -> Self {
        let initial = match std::fs::read_to_string(&path) {
            Ok(s) => match serde_json::from_str::<HashMap<String, AccountHealthHistory>>(&s) {
                Ok(v) => v,
                Err(_) => {
                    crate::backup::preserve_corrupt(&path);
                    HashMap::new()
                }
            },
            Err(_) => HashMap::new(),
        };
        Self {
            data: Arc::new(RwLock::new(initial)),
            path,
        }
    }

    pub async fn record(&self, report: &HealthReport) {
        let now = Utc::now().to_rfc3339();
        let rec = HealthRecord {
            at: now.clone(),
            status: report.status.clone(),
            http_status: report.http_status,
            latency_ms: report.latency_ms,
            message: report.message.clone(),
        };
        let snapshot = {
            let mut map = self.data.write().await;
            let entry = map.entry(report.account_id.clone()).or_default();
            if report.status == "ALIVE" {
                entry.consecutive_failures = 0;
                entry.last_ok_at = Some(now);
                entry.first_fail_at = None;
            } else {
                entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
                if entry.first_fail_at.is_none() {
                    entry.first_fail_at = Some(now);
                }
            }
            entry.records.push(rec);
            if entry.records.len() > MAX_RECORDS_PER_ACCOUNT {
                let drop_n = entry.records.len() - MAX_RECORDS_PER_ACCOUNT;
                entry.records.drain(0..drop_n);
            }
            map.clone()
        };
        self.save_snapshot(&snapshot);
    }

    pub async fn get(&self, account_id: &str) -> AccountHealthHistory {
        self.data
            .read()
            .await
            .get(account_id)
            .cloned()
            .unwrap_or_default()
    }

    pub async fn remove(&self, account_id: &str) {
        let snapshot = {
            let mut map = self.data.write().await;
            if map.remove(account_id).is_none() {
                return;
            }
            map.clone()
        };
        self.save_snapshot(&snapshot);
    }

    fn save_snapshot(&self, snapshot: &HashMap<String, AccountHealthHistory>) {
        if let Ok(json) = serde_json::to_string_pretty(snapshot) {
            let _ = crate::crypto::write_secret_file(&self.path, &json);
        }
    }
}
