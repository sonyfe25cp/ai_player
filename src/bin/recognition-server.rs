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
        .layer(DefaultBodyLimit::max(64 * 1024));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:8371").await?;
    println!(
        "Recognition server listening on http://{} ({revision})",
        listener.local_addr()?
    );
    axum::serve(listener, app).await?;
    Ok(())
}
