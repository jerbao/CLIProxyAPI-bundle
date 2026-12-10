use crate::quota::{Window, access_token, account_row, codex_account_id, family_of, normalize};
use serde_json::{Value, json};
use std::thread;

/// A host callback: method and JSON request in, the envelope's `result` out.
pub type HostCall<'a> = &'a (dyn Fn(&str, &Value) -> Result<Value, String> + Sync);

const CODEX_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CLAUDE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const GEMINI_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota";
const ANTIGRAVITY_URL: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary";

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

/// One quota call with the credential's current token; the token is never refreshed, kept or logged.
fn probe(
    agent: &ureq::Agent,
    provider: &str,
    family: &str,
    entry: &Value,
    credential: &Value,
) -> Result<Vec<Window>, String> {
    let token = access_token(credential).ok_or("credential has no access token")?;
    let bearer = format!("Bearer {token}");
    let (response, kind) = match family {
        "codex" => {
            let mut request = agent
                .get(CODEX_URL)
                .header("Authorization", &bearer)
                .header("Accept", "application/json")
                .header("User-Agent", "codex-cli");
            if let Some(account) = codex_account_id(credential) {
                request = request.header("ChatGPT-Account-ID", account);
            }
            (request.call(), "codex")
        }
        "claude" => (
            agent
                .get(CLAUDE_URL)
                .header("Authorization", &bearer)
                .header("Accept", "application/json")
                .header("anthropic-beta", "oauth-2025-04-20")
                .header("User-Agent", "claude-code/2.1.0")
                .call(),
            "claude",
        ),
        _ => {
            let project = [text(entry, "project_id"), text(credential, "project_id")]
                .into_iter()
                .find(|p| !p.is_empty())
                .ok_or("Gemini project unavailable")?;
            let body = json!({"project": project}).to_string();
            let (url, kind) = if provider == "antigravity" {
                (ANTIGRAVITY_URL, "antigravity")
            } else {
                (GEMINI_URL, "gemini")
            };
            let mut request = agent
                .post(url)
                .header("Authorization", &bearer)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json");
            if kind == "antigravity" {
                request = request.header(
                    "User-Agent",
                    "antigravity/cli/1.0.13 (aidev_client; os_type=linux; arch=amd64)",
                );
            }
            (request.send(body.as_bytes()), kind)
        }
    };
    let mut response = response.map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("Provider quota HTTP {status}"));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(2 << 20)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    let payload: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(normalize(kind, &payload))
}

fn provider_of(entry: &Value) -> Option<&str> {
    [text(entry, "provider"), text(entry, "type")]
        .into_iter()
        .find(|p| !p.is_empty())
}

fn row(host: HostCall, agent: &ureq::Agent, entry: &Value) -> Option<(String, Value)> {
    let provider = provider_of(entry)?;
    let family = family_of(provider)?;
    let index = text(entry, "auth_index");
    if index.is_empty() {
        return None;
    }
    let disabled = entry.get("disabled") == Some(&Value::Bool(true));
    let result = if disabled {
        Ok(vec![])
    } else {
        host("host.auth.get", &json!({"auth_index": index}))
            .and_then(|got| probe(agent, provider, family, entry, &got["json"]))
    };
    Some((
        family.to_owned(),
        account_row(family, index, disabled, result),
    ))
}

/// Every account is probed on its own thread, each capped by the agent's timeout, so a sweep lasts about one probe.
pub fn sweep(host: HostCall, agent: &ureq::Agent) -> Result<Vec<(String, Value)>, String> {
    probes(host, agent, None)
}

/// The same sweep for one family, for the loop that reads it on its own interval.
pub fn sweep_family(
    host: HostCall,
    agent: &ureq::Agent,
    family: &str,
) -> Result<Vec<(String, Value)>, String> {
    probes(host, agent, Some(family))
}

/// Whether the sweep loop retries soon: a failed sweep, or a full sweep that found no account, since the host
/// lists no auth file until it has loaded them; a family with no account is normal.
pub fn retry(full: bool, rows: &Result<Vec<(String, Value)>, String>) -> bool {
    rows.as_ref().map_or(true, |rows| full && rows.is_empty())
}

fn probes(
    host: HostCall,
    agent: &ureq::Agent,
    only: Option<&str>,
) -> Result<Vec<(String, Value)>, String> {
    let inventory = host("host.auth.list", &json!({}))?;
    let entries = inventory
        .get("files")
        .and_then(Value::as_array)
        .ok_or("Invalid credential inventory")?;
    Ok(thread::scope(|scope| {
        let probes: Vec<_> = entries
            .iter()
            .filter(|entry| {
                only.is_none_or(|wanted| provider_of(entry).and_then(family_of) == Some(wanted))
            })
            .map(|entry| scope.spawn(move || row(host, agent, entry)))
            .collect();
        probes
            .into_iter()
            .filter_map(|p| p.join().ok().flatten())
            .collect()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> ureq::Agent {
        crate::agent(std::time::Duration::from_secs(1), false)
    }

    #[test]
    fn inventory_failure_fails_the_sweep() {
        let host = |_: &str, _: &Value| Err("no host".to_owned());
        assert!(sweep(&host, &agent()).is_err());
        let bad = |_: &str, _: &Value| Ok(json!({"files": "x"}));
        assert!(sweep(&bad, &agent()).is_err());
    }

    #[test]
    fn empty_full_sweep_is_retried_like_a_failure() {
        let empty = |_: &str, _: &Value| Ok(json!({"files": []}));
        let rows = sweep(&empty, &agent());
        assert!(retry(true, &rows));
        assert!(!retry(false, &sweep_family(&empty, &agent(), "gemini")));
        assert!(retry(false, &Err(String::new())));
        assert!(!retry(true, &Ok(vec![("claude".to_owned(), json!({}))])));
        // still published, so a proxy with no account shows the three empty families
        let snapshot = crate::quota::sweep_snapshot(rows, "t");
        assert!(snapshot["providers"]["claude"]["accounts"].is_array());
    }

    #[test]
    fn disabled_unknown_and_unreadable_credentials_never_reach_the_network() {
        let host = |method: &str, _: &Value| match method {
            "host.auth.list" => Ok(json!({"files": [
                {"auth_index": "a", "provider": "claude", "disabled": true},
                {"auth_index": "b", "provider": "openai-compatibility"},
                {"auth_index": "", "provider": "codex"},
                {"auth_index": "c", "type": "codex"},
                {"auth_index": "d", "provider": "antigravity"}]})),
            _ => Err("no file".to_owned()),
        };
        let rows = sweep(&host, &agent()).unwrap();
        let states: Vec<_> = rows
            .iter()
            .map(|(f, r)| {
                (
                    f.as_str(),
                    r["state"].as_str().unwrap(),
                    r["reason"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            states,
            [
                ("claude", "unavailable", "Credential disabled"),
                ("codex", "unavailable", "Quota query unavailable"),
                ("gemini", "unavailable", "Quota query unavailable"),
            ]
        );
    }

    #[test]
    fn gemini_without_project_is_unavailable_before_any_call() {
        let host = |method: &str, _: &Value| match method {
            "host.auth.list" => {
                Ok(json!({"files": [{"auth_index": "g", "provider": "gemini-cli"}]}))
            }
            _ => Ok(json!({"json": {"access_token": "t"}})),
        };
        let rows = sweep(&host, &agent()).unwrap();
        assert_eq!(rows[0].1["reason"], "Gemini project unavailable");
    }
}
