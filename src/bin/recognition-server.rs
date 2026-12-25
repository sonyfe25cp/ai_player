use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    http::StatusCode,
    routing::{get, post},
};
use azeroth_companion::{
    knowledge,
    model::{GAME, Observation, REVISION, Recognition, recognize},
};

async fn classify(Json(observation): Json<Observation>) -> Result<Json<Recognition>, StatusCode> {
    if !observation.valid() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    Ok(Json(recognize(&observation)))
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    for error in knowledge::diagnostics() {
        eprintln!("知识包加载失败：{error}");
    }
    let revision = knowledge::revision(GAME).unwrap_or_else(|| REVISION.into());
    let app = Router::new()
        .route(
            "/health",
            get({
                let revision = revision.clone();
                move || async move { revision }
            }),
        )
        .route("/v1/games", get(|| async { Json(knowledge::games()) }))
        .route("/v1/recognize", post(classify))
        .route("/v1/knowledge/search", post(search_knowledge))
        .layer(DefaultBodyLimit::max(64 * 1024));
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
