//! Read CC Switch provider metadata without modifying the active CLI configuration.
//! Resolve credentials again for the exact app, id, endpoint and model the user saw.
use crate::assistant::{self, Settings};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Profile {
    app: String,
    id: String,
    pub name: String,
    pub model: String,
    pub endpoint: String,
    pub current: bool,
    pub insecure: bool,
}

impl Profile {
    pub fn memory_partition(&self) -> (&str, &str) {
        (&self.app, &self.id)
    }

    pub fn source(&self) -> &'static str {
        if self.app == "codex" {
            "Codex"
        } else {
            "Claude"
        }
    }

    pub fn protocol(&self) -> &'static str {
        if self.endpoint.ends_with("/responses") {
            "Responses"
        } else {
            "Chat Completions"
        }
    }

    // A WebSocket is optional. Only derive a same-origin URL, never substitute
    // an unrelated host when a gateway lacks a Realtime route.
    pub fn realtime_endpoint(&self) -> Option<String> {
        realtime_endpoint(&self.endpoint)
    }
}

/// Derive the same-origin Realtime route for either a manual or a CC Switch
/// endpoint. A remote plaintext exception never extends to a WebSocket.
pub fn realtime_endpoint(endpoint: &str) -> Option<String> {
    let mut url = assistant::endpoint(endpoint).ok()?;
    let path = url
        .path()
        .strip_suffix("/responses")
        .or_else(|| url.path().strip_suffix("/chat/completions"))?;
    url.set_path(&format!("{path}/realtime"));
    url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
        .ok()?;
    Some(url.into())
}

pub fn directory() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("XIDENG_CC_SWITCH_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(std::env::home_dir()
        .context("找不到用户主目录")?
        .join(".cc-switch"))
}

pub fn discover() -> Result<Vec<Profile>> {
    discover_in(&directory()?)
}

fn database(dir: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        dir.join("cc-switch.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .context("未找到可读取的 CC Switch 数据库")?;
    db.busy_timeout(Duration::from_millis(200))?;
    db.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA query_only = ON;")?;
    Ok(db)
}

fn current_ids(dir: &Path) -> Value {
    std::fs::read(dir.join("settings.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn discover_in(dir: &Path) -> Result<Vec<Profile>> {
    let db = database(dir)?;
    let ids = current_ids(dir);
    let mut stmt = db
        .prepare(
            "SELECT app_type, id, name, settings_config, meta, is_current
         FROM providers WHERE app_type IN ('codex', 'claude') ORDER BY name, id",
        )
        .context("CC Switch 数据表不兼容，请检查版本")?;
    let mut profiles = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if let Some((mut profile, _)) = parse_row(row) {
            let field = if profile.app == "codex" {
                "currentProviderCodex"
            } else {
                "currentProviderClaude"
            };
            if let Some(id) = ids[field].as_str().filter(|s| !s.is_empty()) {
                profile.current = profile.id == id;
            }
            profiles.push(profile);
        }
    }
    profiles.sort_by_key(|p| (!p.current, p.app != "codex"));
    Ok(profiles)
}

pub fn resolve_in(dir: &Path, profile: &Profile, allow_http: bool) -> Result<Settings> {
    let db = database(dir)?;
    let (actual, key) = db
        .query_row(
            "SELECT app_type, id, name, settings_config, meta, is_current
         FROM providers WHERE app_type = ?1 AND id = ?2",
            [&profile.app, &profile.id],
            |row| Ok(parse_row(row)),
        )
        .ok()
        .flatten()
        .context("供应商不可用，请刷新 CC Switch 配置")?;
    ensure!(
        actual.endpoint == profile.endpoint
            && actual.model == profile.model
            && actual.name == profile.name
            && actual.insecure == profile.insecure,
        "CC Switch 配置已变更，请刷新并重新接入"
    );
    assistant::endpoint_for(&actual.endpoint, allow_http)?;
    Ok(Settings {
        endpoint: actual.endpoint,
        model: actual.model,
        key,
    })
}

fn parse_row(row: &rusqlite::Row<'_>) -> Option<(Profile, String)> {
    let app: String = row.get(0).ok()?;
    let data: Value = serde_json::from_str(row.get_ref(3).ok()?.as_str().ok()?).ok()?;
    let meta: Value = row
        .get_ref(4)
        .ok()
        .and_then(|v| v.as_str().ok())
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let format = meta["apiFormat"].as_str();
    let (base, model, key, responses) = match app.as_str() {
        "codex" => {
            let config = toml_edit::Document::parse(data["config"].as_str()?).ok()?;
            let provider = config.get("model_provider")?.as_str()?;
            let section = config.get("model_providers")?.get(provider)?;
            let responses = match section.get("wire_api").and_then(|s| s.as_str()).or(format) {
                Some("chat" | "openai_chat" | "chat_completions") => false,
                Some("responses" | "openai_responses") | None => true,
                _ => return None,
            };
            (
                section.get("base_url")?.as_str()?.to_owned(),
                config.get("model")?.as_str()?.to_owned(),
                data["auth"]["OPENAI_API_KEY"].as_str()?,
                responses,
            )
        }
        "claude" => {
            let env = &data["env"];
            let responses = match format? {
                "openai_chat" => false,
                "openai_responses" => true,
                _ => return None, // Native Messages is a different protocol.
            };
            (
                env["ANTHROPIC_BASE_URL"].as_str()?.to_owned(),
                env["ANTHROPIC_MODEL"].as_str()?.to_owned(),
                env["ANTHROPIC_AUTH_TOKEN"]
                    .as_str()
                    .filter(|k| !k.trim().is_empty())
                    .or_else(|| env["ANTHROPIC_API_KEY"].as_str())?,
                responses,
            )
        }
        _ => return None,
    };
    let key = key.trim();
    let model = model.trim();
    if key.is_empty() || key == "PROXY_MANAGED" || key.contains(['\n', '\r']) || model.is_empty() {
        return None;
    }
    let endpoint = canonical_endpoint(&base, responses)?;
    let insecure = assistant::endpoint(&endpoint).is_err();
    Some((
        Profile {
            app,
            id: row.get(1).ok()?,
            name: row.get(2).ok()?,
            model: model.to_owned(),
            endpoint,
            current: row.get(5).unwrap_or(false),
            insecure,
        },
        key.to_owned(),
    ))
}

fn canonical_endpoint(base: &str, responses: bool) -> Option<String> {
    let raw = reqwest::Url::parse(base.trim()).ok()?;
    let path = raw.path().trim_end_matches('/');
    let mut url = assistant::endpoint_for(base, true).ok()?;
    if responses && !path.ends_with("/chat/completions") && !path.ends_with("/responses") {
        let prefix = url.path().strip_suffix("/chat/completions")?;
        url.set_path(&format!("{prefix}/responses"));
    }
    Some(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_preserves_prefix_and_explicit_wire_route() {
        for (base, responses, expected) in [
            ("https://server", true, "https://server/v1/responses"),
            (
                "https://server/openai/v1/",
                true,
                "https://server/openai/v1/responses",
            ),
            (
                "https://server/x/chat/completions/",
                true,
                "https://server/x/chat/completions",
            ),
            (
                "https://server/responses",
                false,
                "https://server/responses",
            ),
            (
                "http://localhost:9000",
                false,
                "http://localhost:9000/v1/chat/completions",
            ),
        ] {
            assert_eq!(
                canonical_endpoint(base, responses).as_deref(),
                Some(expected)
            );
        }
        for invalid in [
            "ftp://server/v1",
            "https://id:secret@server",
            "https://server?token=a",
            "https://server#frag",
        ] {
            assert!(canonical_endpoint(invalid, true).is_none());
        }
    }

    #[test]
    fn only_explicit_openai_claude_formats_are_eligible() {
        let db = Connection::open_in_memory().unwrap();
        let parse = |format: &str| {
            let data = serde_json::json!({"env":{"ANTHROPIC_MODEL":"demo","ANTHROPIC_AUTH_TOKEN":"fake-test-only","ANTHROPIC_BASE_URL":"https://server/prefix/v1"}});
            let meta = serde_json::json!({"apiFormat":format});
            db.query_row(
                "SELECT 'claude', 'id', 'name', ?1, ?2, 1",
                [data.to_string(), meta.to_string()],
                |r| Ok(parse_row(r)),
            )
            .unwrap()
        };
        assert!(parse("anthropic").is_none());
        let (profile, _) = parse("openai_chat").unwrap();
        assert_eq!(
            profile.realtime_endpoint().as_deref(),
            Some("wss://server/prefix/v1/realtime")
        );
        assert!(!format!("{profile:?}").contains("fake-test-only"));
        assert!(
            parse("openai_responses")
                .unwrap()
                .0
                .endpoint
                .ends_with("/responses")
        );
    }
}
