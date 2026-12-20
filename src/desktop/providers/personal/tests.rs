use super::*;
use std::{
    fs,
    sync::{Arc, mpsc},
};
use windows::core::GUID;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("xideng-personal-{:?}", GUID::new()?));
        fs::create_dir(&dir)?;
        Ok(Self(dir.join("models.dat")))
    }

    fn launch(&self) -> App {
        // App::new must not consult real credentials, skills or voice settings.
        assert!(crate::desktop::settings_path().is_none());
        let mut app = App::new();
        assert!(app.models.personal.path.is_none());
        let dir = self.0.parent().unwrap();
        if dir.join("cc-switch.db").exists() {
            app.models.directory = Some(dir.to_owned());
            app.models.profiles = cc_switch::discover_in(dir).unwrap();
        }
        app.restore_from(self.0.clone());
        app.finish_hidden_model_edits();
        for which in Capability::ALL {
            assert!(matches!(
                app.models.check(which),
                Check::Idle | Check::Previous | Check::RepliedBefore | Check::ConnectedBefore
            ));
        }
        assert!(app.session.is_none() && app.watch.live.is_none());
        assert!(!app.control.enabled() && app.listening_worker.is_none());
        app
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_file(self.0.with_file_name("cc-switch.db"));
        let _ = fs::remove_dir(self.0.parent().unwrap());
    }
}

fn manual(app: &mut App) {
    app.models.source = Source::Manual;
    app.models.chat_provider = Provider::BailianTokenPlan;
    app.settings = Settings {
        endpoint: "https://chat.example.invalid/v1".into(),
        model: "fixture-chat".into(),
        key: "sk-sp-fixture-only-chat".into(),
    };
}

fn independent(app: &mut App) {
    app.models.provider = Provider::BailianPayAsYouGo;
    app.watch.settings = Settings {
        endpoint: "wss://video.example.invalid/api-ws/v1/realtime".into(),
        model: "fixture-stream".into(),
        key: "sk-fixture-only-video".into(),
    };
}

// Exercise the actual completion and persistence path, without ever putting
// a request into the network queue.
fn complete(app: &mut App, which: Capability, success: bool) {
    assert!(
        !Capability::ALL
            .into_iter()
            .any(|c| app.models.check(c).running())
    );
    let (tx, rx) = mpsc::channel();
    *app.models.check_mut(which) = Check::Running {
        rx,
        _active: Arc::new(()),
    };
    let result = if success {
        Ok(())
    } else {
        Err(anyhow::anyhow!("fixture failure"))
    };
    tx.send(result).unwrap();
    app.poll_capabilities(&eframe::egui::Context::default());
    assert_eq!(matches!(app.models.check(which), Check::Verified), success);
    assert!(app.models.personal.error.is_none());
}

#[test]
fn separate_http_and_stream_routes_restore_all_five_checks_without_starting_work() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut app = fixture.launch();
    manual(&mut app);
    independent(&mut app);
    app.auto_attach = false;
    app.restore_local_model_preferences(false, true);
    for which in Capability::ALL {
        complete(&mut app, which, true);
    }
    let ciphertext = fs::read(&fixture.0)?;
    for field in [
        &app.settings.key,
        &app.watch.settings.key,
        &app.settings.endpoint,
        &app.watch.settings.model,
    ] {
        assert!(
            !ciphertext
                .windows(field.len())
                .any(|w| w == field.as_bytes())
        );
    }
    let restored = fixture.launch();
    assert_eq!(restored.models.chat_provider, Provider::BailianTokenPlan);
    assert_eq!(restored.models.provider, Provider::BailianPayAsYouGo);
    let (chat, insecure) = restored.model_settings()?;
    let stream = restored.stream_settings()?;
    assert!(!insecure && restored.separate_stream());
    assert!(chat.key == app.settings.key && stream.key == app.watch.settings.key);
    assert_eq!(chat.endpoint, app.settings.endpoint);
    assert_eq!(chat.model, app.settings.model);
    assert_eq!(stream.endpoint, app.watch.settings.endpoint);
    assert_eq!(stream.model, app.watch.settings.model);
    assert!(!restored.auto_attach);
    assert_eq!(restored.local_model_preferences(), (false, true));
    for which in Capability::ALL {
        assert!(matches!(restored.models.check(which), Check::Previous));
    }
    assert!(fs::read(&fixture.0)? == ciphertext);
    Ok(())
}

#[test]
fn failed_edits_and_unrelated_success_never_replace_other_verified_routes() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut app = fixture.launch();
    manual(&mut app);
    independent(&mut app);
    complete(&mut app, Capability::Text, true);
    complete(&mut app, Capability::Decision, true);
    complete(&mut app, Capability::Stream, true);
    let original = fs::read(&fixture.0)?;
    let old_stream_key = app.watch.settings.key.clone();
    app.settings.key = "sk-sp-replacement-chat".into();
    app.watch.settings.key = "sk-unverified-video".into();
    complete(&mut app, Capability::Text, false);
    complete(&mut app, Capability::Stream, false);
    app.online_check_failed(false, "fixture error");
    assert!(fs::read(&fixture.0)? == original);

    app.auto_attach = !app.auto_attach;
    app.save_model_preferences();
    let previous = fixture.launch();
    assert!(previous.settings.key != app.settings.key);
    assert!(previous.watch.settings.key == old_stream_key);
    assert_eq!(previous.auto_attach, app.auto_attach);
    assert!(matches!(previous.models.decision_check, Check::Previous));

    // The same endpoint and model with a different key is a different route.
    complete(&mut app, Capability::Image, true);
    let current = fixture.launch();
    assert!(current.settings.key == app.settings.key);
    assert!(current.watch.settings.key == old_stream_key);
    assert!(matches!(current.models.image_check, Check::Previous));
    assert!(matches!(current.models.stream_check, Check::Previous));
    for which in [Capability::Text, Capability::Timed, Capability::Decision] {
        assert!(matches!(current.models.check(which), Check::Idle));
    }
    Ok(())
}

#[test]
fn standalone_connection_is_not_a_video_test_and_only_keeps_proof_for_the_same_key() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut app = fixture.launch();
    independent(&mut app);
    app.remember_model(Capability::Stream, Success::Connected);
    let mut restored = fixture.launch();
    assert!(!restored.has_model() && restored.settings.key.is_empty());
    assert!(restored.stream_settings()?.key == app.watch.settings.key);
    assert!(matches!(
        restored.models.stream_check,
        Check::ConnectedBefore
    ));
    complete(&mut restored, Capability::Stream, true);
    restored.remember_model(Capability::Stream, Success::Connected);
    assert!(matches!(
        fixture.launch().models.stream_check,
        Check::Previous
    ));
    restored.watch.settings.key = "sk-other-account".into();
    restored.remember_model(Capability::Stream, Success::Connected);
    assert!(matches!(
        fixture.launch().models.stream_check,
        Check::ConnectedBefore
    ));
    Ok(())
}

#[test]
fn changing_chat_cannot_redirect_a_previously_shared_websocket() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut app = fixture.launch();
    app.models.source = Source::Manual;
    app.settings = Settings {
        endpoint: "https://old.example.invalid/v1/responses".into(),
        model: "original-chat".into(),
        key: "fixture-shared".into(),
    };
    app.models.realtime_model = "original-realtime".into();
    complete(&mut app, Capability::Stream, true);
    let mut shared = fixture.launch();
    assert!(!shared.separate_stream());
    assert!(matches!(shared.models.text_check, Check::Idle));
    assert_eq!(shared.stream_settings()?.model, "original-realtime");
    manual(&mut shared);
    shared.note_model_use(Capability::Text);
    let split = fixture.launch();
    assert!(split.separate_stream() && split.models.custom_realtime);
    assert!(split.settings.key == shared.settings.key);
    let stream = split.stream_settings()?;
    assert_eq!(stream.endpoint, "wss://old.example.invalid/v1/realtime");
    assert_eq!(stream.model, "original-realtime");
    assert!(stream.key == app.settings.key);
    assert!(matches!(split.models.text_check, Check::RepliedBefore));
    assert!(matches!(split.models.stream_check, Check::Previous));
    Ok(())
}

#[test]
fn independent_openai_stream_survives_a_switch_from_local_to_cc_chat() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut local = fixture.launch();
    assert!(!local.has_model());
    local.models.custom_realtime = true;
    local.watch.settings = Settings {
        endpoint: "wss://independent.example.invalid/v1/realtime".into(),
        model: "fixture-standalone".into(),
        key: "fixture-video-credential".into(),
    };
    assert!(local.separate_stream());
    assert!(local.reflection_settings(true)()?.0.key == local.watch.settings.key);
    complete(&mut local, Capability::Stream, true);

    let db = rusqlite::Connection::open(fixture.0.with_file_name("cc-switch.db"))?;
    db.execute_batch(
        "CREATE TABLE providers (app_type, id, name, settings_config, meta, is_current);",
    )?;
    let config = serde_json::json!({
        "auth": {"OPENAI_API_KEY": "fixture-cc-credential"},
        "config": "model='fixture-cc'\nmodel_provider='demo'\n[model_providers.demo]\nbase_url='https://chat.example.invalid/v1'"
    });
    db.execute(
        "INSERT INTO providers VALUES ('codex','example','Demo',?1,'{}',1)",
        [config.to_string()],
    )?;
    drop(db);
    let mut cc = fixture.launch();
    cc.models.source = Source::Switch;
    cc.models.bound = Some(cc.models.profiles[0].clone());
    complete(&mut cc, Capability::Text, true);
    let restored = fixture.launch();
    assert!(restored.cc_bound() && restored.separate_stream());
    assert!(restored.model_settings()?.0.key == "fixture-cc-credential");
    let stream = restored.stream_settings()?;
    assert_eq!(stream.endpoint, local.watch.settings.endpoint);
    assert_eq!(stream.model, local.watch.settings.model);
    assert!(stream.key == local.watch.settings.key);
    assert!(restored.reflection_settings(true)()?.0.key == stream.key);
    assert!(matches!(restored.models.stream_check, Check::Previous));
    let plain = vault::read(&fixture.0)?.unwrap();
    assert!(!String::from_utf8(plain)?.contains("fixture-cc-credential"));
    Ok(())
}

#[test]
fn explicitly_choosing_local_keeps_chat_disabled_across_restarts() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut app = fixture.launch();
    manual(&mut app);
    independent(&mut app);
    complete(&mut app, Capability::Image, true);
    app.models.source = Source::Local;
    app.suspend_saved_chat();
    complete(&mut app, Capability::Stream, true);
    let mut restored = fixture.launch();
    assert!(!restored.has_model() && !restored.manual_models());
    assert!(restored.model_settings().is_err());
    assert!(matches!(restored.models.image_check, Check::Idle));
    assert!(restored.stream_settings()?.key == app.watch.settings.key);
    restored.models.source = Source::Manual;
    assert!(restored.model_settings()?.0.key == app.settings.key);
    restored.note_model_use(Capability::Text);
    let resumed = fixture.launch();
    assert!(resumed.manual_models());
    assert!(matches!(resumed.models.text_check, Check::RepliedBefore));
    assert!(matches!(resumed.models.image_check, Check::Previous));
    Ok(())
}

#[test]
fn successful_use_can_retry_a_failed_write_without_another_probe() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut app = fixture.launch();
    manual(&mut app);
    fs::create_dir(&fixture.0)?;
    app.note_model_use(Capability::Text);
    assert!(app.models.personal.error.is_some());
    fs::remove_dir(&fixture.0)?;
    app.note_model_use(Capability::Text);
    assert!(app.models.personal.error.is_none());
    assert!(matches!(
        fixture.launch().models.text_check,
        Check::RepliedBefore
    ));
    app.models.personal.clear()?;
    app.note_model_use(Capability::Text);
    assert!(fixture.launch().settings.key == app.settings.key);
    Ok(())
}

#[test]
fn broken_or_incompatible_files_stay_untouched_until_explicit_removal() -> Result<()> {
    let fixture = Fixture::new()?;
    for case in 0..3 {
        match case {
            0 => fs::write(&fixture.0, b"not encrypted")?,
            1 => vault::write(&fixture.0, b"not JSON")?,
            _ => vault::write(&fixture.0, &serde_json::to_vec(&(99u8, Saved::default()))?)?,
        }
        let original = fs::read(&fixture.0)?;
        let mut app = fixture.launch();
        assert!(app.models.personal.blocked && app.models.personal.error.is_some());
        assert!(!app.has_model());
        manual(&mut app);
        app.remember_model(Capability::Text, Success::Tested);
        app.save_model_preferences();
        assert!(fs::read(&fixture.0)? == original);
        app.models.personal.clear()?;
        assert!(!fixture.0.exists());
        assert!(!app.models.personal.blocked && app.models.personal.error.is_none());
        app.remember_model(Capability::Text, Success::Tested);
        let restored = fixture.launch();
        assert!(restored.settings.key == app.settings.key);
        assert!(matches!(restored.models.text_check, Check::Previous));
        app.models.personal.clear()?;
    }
    Ok(())
}
