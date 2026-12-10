use crate::quota::parse_iso;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};

pub const MAX_REQUEST_IDS: usize = 4096;

/// Counters only: no API key, response header or failure body is kept.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counters {
    pub provider: String,
    pub requests: u64,
    pub failed: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cached_tokens: u64,
    pub last_request_at: Option<String>,
}

#[derive(Debug, Default)]
pub struct Store {
    accounts: HashMap<String, Counters>,
    seen: HashSet<String>,
    order: VecDeque<String>,
}

impl Store {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ok(false) for a `RequestID` already counted; Err for a record that is not JSON, so the host retries.
    pub fn record(&mut self, payload: &[u8]) -> Result<bool, String> {
        let record: Value = serde_json::from_slice(payload).map_err(|e| e.to_string())?;
        if !record.is_object() {
            return Err("usage record is not an object".to_owned());
        }
        let text = |key: &str| record.get(key).and_then(Value::as_str).unwrap_or("");
        let id = text("RequestID");
        if !id.is_empty() {
            if self.seen.contains(id) {
                return Ok(false);
            }
            self.seen.insert(id.to_owned());
            self.order.push_back(id.to_owned());
            if self.order.len() > MAX_REQUEST_IDS
                && let Some(old) = self.order.pop_front()
            {
                self.seen.remove(&old);
            }
        }
        let key = [text("AuthIndex"), text("AuthID")]
            .into_iter()
            .find(|k| !k.is_empty());
        let Some(key) = key else {
            return Ok(true);
        };
        let counters = self.accounts.entry(key.to_owned()).or_default();
        counters.provider = text("Provider").to_owned();
        counters.requests += 1;
        counters.failed += u64::from(record.get("Failed") == Some(&Value::Bool(true)));
        let tokens = |name: &str| record["Detail"][name].as_u64().unwrap_or(0);
        counters.input_tokens += tokens("InputTokens");
        counters.output_tokens += tokens("OutputTokens");
        counters.reasoning_tokens += tokens("ReasoningTokens");
        counters.cached_tokens += tokens("CachedTokens");
        let at = text("RequestedAt");
        if let Some(new) = parse_iso(at) {
            let old = counters.last_request_at.as_deref().and_then(parse_iso);
            if old.is_none_or(|old| new > old) {
                counters.last_request_at = Some(at.to_owned());
            }
        }
        Ok(true)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Counters)> {
        self.accounts.iter()
    }

    #[cfg(test)]
    pub fn get(&self, key: &str) -> Option<&Counters> {
        self.accounts.get(key)
    }

    #[cfg(test)]
    pub fn seen_len(&self) -> usize {
        self.seen.len()
    }
}
