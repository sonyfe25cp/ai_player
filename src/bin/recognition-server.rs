use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path},
    http::StatusCode,
    routing::{get, post},
};
use azeroth_companion::{
    adapter::{self, Descriptor, ReadOnlyAdapter},
    knowledge,
    model::{GAME, Observation, REVISION, Recognition},
};

async fn classify(Json(observation): Json<Observation>) -> Result<Json<Recognition>, StatusCode> {
    ReadOnlyAdapter::for_game(&observation.game)
        .recognize_ocr(&observation, None, None)
        .map(Json)
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)
}

async fn list_adapters() -> Json<Vec<Descriptor>> {
    Json(adapter::descriptors())
}

async fn game_adapter(Path(game): Path<String>) -> Result<Json<Descriptor>, StatusCode> {
    if game.is_empty() || game.len() > 64 {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    Ok(Json(ReadOnlyAdapter::for_game(&game).descriptor()))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KnowledgeQuery {
    game: String,
    query: String,
    expected_version: Option<String>,
    expected_revision: Option<String>,
    limit: Option<usize>,
    #[serde(default)]
    allow_spoilers: bool,
}

async fn search_knowledge(
    Json(request): Json<KnowledgeQuery>,
) -> Result<Json<knowledge::SearchReport>, StatusCode> {
    let limit = request.limit.unwrap_or(4);
    if request.game.is_empty()
        || request.game.len() > 64
        || request.query.trim().is_empty()
        || request.query.len() > 8192
        || !(1..=16).contains(&limit)
        || request
            .expected_version
            .as_ref()
            .is_some_and(|v| v.chars().count() > 64)
        || request
            .expected_revision
            .as_ref()
            .is_some_and(|r| r.chars().count() > 96)
    {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    Ok(Json(knowledge::scope(&request.game).search_local(
        &request.query,
        limit,
        request.expected_version.as_deref(),
        request.expected_revision.as_deref(),
        if request.allow_spoilers {
            knowledge::Disclosure::IncludeSpoilers
        } else {
            knowledge::Disclosure::Safe
        },
    )))
}

fn router() -> Router {
    let revision = knowledge::revision(GAME).unwrap_or_else(|| REVISION.into());
    Router::new()
        .route(
            "/health",
            get(move || {
                let revision = revision.clone();
                async move { revision }
            }),
        )
        .route("/v1/games", get(|| async { Json(knowledge::games()) }))
        .route("/v1/adapters", get(list_adapters))
        .route("/v1/adapters/game/{game}", get(game_adapter))
        .route("/v1/recognize", post(classify))
        .route("/v1/knowledge/search", post(search_knowledge))
        .layer(DefaultBodyLimit::max(64 * 1024))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    for error in knowledge::diagnostics() {
        eprintln!("知识包加载失败：{error}");
    }
    let revision = knowledge::revision(GAME).unwrap_or_else(|| REVISION.into());
    let app = router();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:8371").await?;
    println!(
        "Recognition server listening on http://{} ({revision})",
        listener.local_addr()?
    );
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn actual_loopback_adapter_capabilities_and_recognition_remain_read_only() {
        use serde_json::{Value, json};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router()).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let descriptors: Vec<Value> = client
            .get(format!("{base}/v1/adapters"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            descriptors
                .iter()
                .all(|d| d["input_dispatch"] == false && d["installed_client_verified"] == false)
        );
        let wow = descriptors
            .iter()
            .find(|d| d["id"] == "game:wow-forever")
            .unwrap();
        assert_eq!(wow["kind"], "wow_forever");
        assert_eq!(wow["pack"]["revision"], REVISION);
        assert!(descriptors.iter().any(|d| d["id"] == "sandbox:two-tile"
            && d["synthetic"] == true
            && d["pack"].is_null()));
        let unknown: Value = client
            .get(format!("{base}/v1/adapters/game/unknown"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unknown["kind"], "unsupported");
        assert_eq!(unknown["available"], false);
        assert!(unknown["capabilities"].as_array().unwrap().is_empty());
        let body =
            |game: &str| json!({"game":game,"minimap":"艾尔文森林","tracker":"","target":""});
        let recognition: Value = client
            .post(format!("{base}/v1/recognize"))
            .json(&body(GAME))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(recognition["revision"], wow["pack"]["revision"]);
        assert!(
            recognition["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["name"] == "艾尔文森林")
        );
        assert_eq!(
            client
                .post(format!("{base}/v1/recognize"))
                .json(&body("unknown"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let games: Vec<Value> = client
            .get(format!("{base}/v1/games"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            games
                .iter()
                .any(|g| g["game"] == GAME && g["revision"] == REVISION)
        );
        assert!(games.iter().all(|g| g["game"] != "sandbox:two-tile"));
        assert_eq!(
            client
                .post(format!("{base}/v1/adapters"))
                .json(&json!({"command":"not-supported"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        let long_id = "x".repeat(65);
        assert_eq!(
            client
                .get(format!("{base}/v1/adapters/game/{long_id}"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        server.abort();
    }

    #[tokio::test]
    async fn knowledge_endpoint_only_returns_matching_edition_and_reports_unknown() {
        let request = || KnowledgeQuery {
            game: GAME.into(),
            query: "悬赏黑石氏族".into(),
            expected_version: None,
            expected_revision: Some(REVISION.into()),
            limit: Some(1),
            allow_spoilers: false,
        };
        let Json(hit) = search_knowledge(Json(request())).await.unwrap();
        assert_eq!(hit.status, knowledge::SearchStatus::Matched);
        assert_eq!(hit.matches[0].id, "quest:128");
        let Json(mismatch) = search_knowledge(Json(KnowledgeQuery {
            expected_version: Some("different-edition".into()),
            ..request()
        }))
        .await
        .unwrap();
        assert_eq!(mismatch.status, knowledge::SearchStatus::VersionMismatch);
        assert!(mismatch.matches.is_empty());
        let Json(missing) = search_knowledge(Json(KnowledgeQuery {
            game: "unknown-game".into(),
            ..request()
        }))
        .await
        .unwrap();
        assert_eq!(missing.status, knowledge::SearchStatus::UnknownGame);
        assert!(missing.matches.is_empty());
        let Json(safe) = search_knowledge(Json(KnowledgeQuery {
            query: "洛克莫丹".into(),
            limit: Some(4),
            ..request()
        }))
        .await
        .unwrap();
        assert!(safe.matches.iter().all(|e| !e.id.starts_with("story:")));
        let Json(disclosed) = search_knowledge(Json(KnowledgeQuery {
            query: "洛克莫丹".into(),
            limit: Some(4),
            allow_spoilers: true,
            ..request()
        }))
        .await
        .unwrap();
        assert!(disclosed.matches.iter().any(|e| e.id == "story:loch-modan"));
        assert_eq!(disclosed.disclosure, knowledge::Disclosure::IncludeSpoilers);
        for invalid in [
            KnowledgeQuery {
                limit: Some(17),
                ..request()
            },
            KnowledgeQuery {
                query: "".into(),
                ..request()
            },
        ] {
            assert_eq!(
                search_knowledge(Json(invalid)).await.unwrap_err(),
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
    }
}
