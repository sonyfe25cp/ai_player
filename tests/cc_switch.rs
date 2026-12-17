//! Entirely synthetic CC Switch installation and loopback Responses gateway.
use anyhow::Result;
use axum::{Json, Router, http::HeaderMap, routing::post};
use azeroth_companion::{
    assistant,
    cc_switch::{discover_in, resolve_in},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

const PROVIDERS: [(&str, &str, &str, &str); 2] = [
    ("a", "本机甲", "model-a", "fake-key-a"),
    ("b", "本机乙", "model-b", "fake-key-b"),
];

fn config(base: &str, model: &str, key: &str) -> String {
    json!({
        "auth": {"OPENAI_API_KEY": key},
        "config": format!(r#"
            model_provider = "bridge"
            model = "{model}"
            [model_providers.bridge]
            name = "Loopback gateway"
            base_url = "{base}"
            wire_api = "responses"
        "#)
    })
    .to_string()
}

struct Fixture(PathBuf);

impl Fixture {
    fn new(base: &str, case: &str) -> Result<Self> {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir =
            std::env::temp_dir().join(format!("xideng-cc-{case}-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir)?;
        let fixture = Self(dir);
        let db = fixture.db()?;
        db.execute_batch(
            "CREATE TABLE providers (
                id TEXT, app_type TEXT, name TEXT, settings_config TEXT, meta TEXT, is_current INTEGER
            );",
        )?;
        for (id, name, model, key) in PROVIDERS {
            db.execute(
                "INSERT INTO providers VALUES (?1, 'codex', ?2, ?3, '{}', ?4)",
                params![id, name, config(base, model, key), id == "b"],
            )?;
        }
        // The per-app settings selection intentionally disagrees with the DB.
        fixture.select("a")?;
        Ok(fixture)
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.0.join("cc-switch.db"))?)
    }

    fn select(&self, id: &str) -> Result<()> {
        fs::write(
            self.0.join("settings.json"),
            serde_json::to_vec(&json!({"currentProviderCodex":id}))?,
        )?;
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("settings.json"));
        let _ = fs::remove_file(self.0.join("cc-switch.db"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[tokio::test]
async fn selected_codex_provider_reaches_its_responses_gateway() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/bridge/v1", listener.local_addr()?);
    let fixture = Fixture::new(&base, "gateway")?;
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route(
        "/bridge/v1/responses",
        post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
            tx.send((headers, body)).unwrap();
            ([("content-type", "text/event-stream")], concat!(
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"先看任务追踪。\"}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
            ))
        }),
    );
    let service = tokio::spawn(async move { axum::serve(listener, app).await });
    for (id, name, model, key) in PROVIDERS {
        fixture.select(id)?;
        let profiles = discover_in(&fixture.0)?;
        assert_eq!(profiles.len(), 2);
        let mut selected = profiles.iter().filter(|p| p.current);
        let profile = selected.next().expect("one current Codex provider");
        assert!(selected.next().is_none());
        assert_eq!(profile.name, name);
        assert_eq!(profile.model, model);
        assert_eq!(profile.endpoint, format!("{base}/responses"));
        assert!(!profile.insecure);
        assert_eq!(
            profile.realtime_endpoint(),
            Some(format!("{}/realtime", base.replacen("http:", "ws:", 1)))
        );
        let settings = resolve_in(&fixture.0, profile, false)?;
        assert!(!serde_json::to_string(&settings)?.contains(key));
        let answer = tokio::task::spawn_blocking(move || {
            assistant::ask(&settings, "下一步呢？", None, &[], None)
        })
        .await??;
        assert_eq!(answer, "先看任务追踪。");
        let (headers, body) = requests.try_recv()?;
        assert_eq!(headers["authorization"], format!("Bearer {key}"));
        assert_eq!(body["model"], model);
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert!(
            body["input"][0]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("下一步呢？")
        );
        assert!(!body.to_string().contains("fake-key-"));
    }
    service.abort();
    Ok(())
}

#[test]
fn a_profile_cannot_silently_change_destination_model_or_identity() -> Result<()> {
    let base = "http://127.0.0.1:9797/v1";
    let fixture = Fixture::new(base, "stale")?;
    let profiles = discover_in(&fixture.0)?;
    let original = profiles.iter().find(|p| p.current).unwrap();
    fixture.select("b")?;
    // Explicitly choosing an unchanged profile survives a default switch.
    assert_eq!(resolve_in(&fixture.0, original, false)?.key, "fake-key-a");
    let db = fixture.db()?;
    for (url, model) in [
        ("http://127.0.0.1:9797/other", "model-a"),
        (base, "new-model"),
    ] {
        db.execute(
            "UPDATE providers SET settings_config=?1 WHERE id='a'",
            [config(url, model, "fake-key-a")],
        )?;
        assert!(resolve_in(&fixture.0, original, false).is_err());
    }
    db.execute(
        "UPDATE providers SET id='replacement', settings_config=?1 WHERE id='a'",
        [config(base, "model-a", "fake-replacement-key")],
    )?;
    assert!(resolve_in(&fixture.0, original, false).is_err());
    Ok(())
}

#[test]
fn remote_http_is_opt_in_and_approval_is_not_portable() -> Result<()> {
    let fixture = Fixture::new("http://gateway.invalid:8000/openai/v1", "approval")?;
    let before = fs::read(fixture.0.join("cc-switch.db"))?;
    let profiles = discover_in(&fixture.0)?;
    let profile = &profiles[0];
    assert!(profile.insecure);
    assert!(profile.realtime_endpoint().is_none());
    assert!(resolve_in(&fixture.0, profile, false).is_err());
    let settings = resolve_in(&fixture.0, profile, true)?;
    assert_eq!(
        settings.endpoint,
        "http://gateway.invalid:8000/openai/v1/responses"
    );
    assert!(assistant::endpoint(&settings.endpoint).is_err());
    assert_eq!(before, fs::read(fixture.0.join("cc-switch.db"))?);
    fixture.db()?.execute(
        "UPDATE providers SET settings_config=?1 WHERE id='a'",
        [config("http://another.invalid/v1", "model-a", "fake-key-a")],
    )?;
    assert!(resolve_in(&fixture.0, profile, true).is_err());
    Ok(())
}

#[test]
fn login_only_invalid_and_proxy_placeholders_are_skipped() -> Result<()> {
    let fixture = Fixture::new("https://gateway.invalid/v1", "unusable")?;
    let db = fixture.db()?;
    let no_key = config("https://gateway.invalid/v1", "model-a", "");
    for data in [
        "broken".to_owned(),
        no_key,
        json!({"auth":{"tokens":{"access_token":"not-an-api-key"}},"config":"model = 'demo'"})
            .to_string(),
        config("https://gateway.invalid/v1", "model-a", "PROXY_MANAGED"),
        config(
            "https://gateway.invalid/v1?auth=forbidden",
            "model-a",
            "fake-key",
        ),
    ] {
        db.execute(
            "UPDATE providers SET settings_config=?1 WHERE id='a'",
            [data],
        )?;
        let profiles = discover_in(&fixture.0)?;
        assert_eq!(profiles.len(), 1);
        assert!(!profiles[0].current);
        assert_eq!(
            profiles[0].realtime_endpoint().as_deref(),
            Some("wss://gateway.invalid/v1/realtime")
        );
    }
    Ok(())
}
