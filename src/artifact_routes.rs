//! Artifact server HTTP surface, backed by `conduit::artifact`
//! (github.com/Ptyktos/conduit). conduit owns storage and behavior, this
//! module is just the axum adapter.
//!
//! Not mounted under `/api/v1` — `routes::create_router`'s
//! `.nest_service("/api/v1", dynamic_service)` is a full-subtree catch-all
//! for pipeline forwarding, so anything registered under `/api/v1/*` here
//! would either panic at router-build time on the overlap or get silently
//! shadowed by the pipeline service. syndesi's own artifact HTTP surface
//! does use `/api/v1/artifacts`; this deviates from that on purpose.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
};
use serde_json::{Value, json};
use std::collections::HashMap;

pub fn router() -> Router {
    Router::new()
        .route("/artifacts/capabilities", get(capabilities))
        .route(
            "/artifacts/projects",
            get(project_list).post(project_create),
        )
        .route("/artifacts", get(artifact_list))
        .route("/artifacts/:id", get(artifact_get))
        .route("/artifacts/:id/versions", get(artifact_version_list))
        .route("/artifacts/:id/diff", get(artifact_diff))
        .route(
            "/artifacts/:id/comments",
            get(comment_list).post(comment_create),
        )
        .route("/artifacts/:id/versions/:version/file", get(version_file))
        .route("/uploads", post(create_upload))
        .route("/uploads/:upload/files/:index", put(upload_bytes))
        .route("/uploads/:upload/commit", post(commit_upload))
        .route("/review/:id", get(review))
        .route("/artifact-content/:id/:version/*path", get(content))
}

/// Every `conduit::artifact` op returns `Result<String, String>` where the
/// success case is already a JSON document. Adapt that straight to an axum
/// response instead of re-wrapping it in another JSON layer.
fn json_result(result: Result<String, String>) -> Response {
    match result {
        Ok(body) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": error})),
        )
            .into_response(),
    }
}

async fn capabilities() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        conduit::artifact::capabilities_json(),
    )
        .into_response()
}

async fn project_list() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        conduit::artifact::project_list_json(),
    )
        .into_response()
}

async fn project_create(body: String) -> Response {
    json_result(conduit::artifact::project_create_json(&body))
}

async fn artifact_list(Query(query): Query<HashMap<String, String>>) -> Response {
    let args = json!({ "projectId": query.get("projectId") }).to_string();
    json_result(conduit::artifact::artifact_list_json(&args))
}

async fn artifact_get(Path(id): Path<String>) -> Response {
    let args = json!({ "artifactId": id }).to_string();
    json_result(conduit::artifact::artifact_get_json(&args))
}

async fn artifact_version_list(Path(id): Path<String>) -> Response {
    let args = json!({ "artifactId": id }).to_string();
    json_result(conduit::artifact::artifact_version_list_json(&args))
}

async fn artifact_diff(
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let args = json!({
        "artifactId": id,
        "fromVersionId": query.get("fromVersionId"),
        "toVersionId": query.get("toVersionId"),
    })
    .to_string();
    json_result(conduit::artifact::artifact_diff_json(&args))
}

async fn comment_list(
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let args = json!({ "artifactId": id, "versionId": query.get("versionId") }).to_string();
    json_result(conduit::artifact::comment_json("comment_list", &args))
}

async fn comment_create(Path(id): Path<String>, body: String) -> Response {
    let mut value: Value = match serde_json::from_str(&body) {
        Ok(value) => value,
        Err(error) => {
            return json_result(Err(format!("comment_create: {error}")));
        }
    };
    if let Some(object) = value.as_object_mut() {
        object.insert("artifactId".into(), id.into());
    }
    json_result(conduit::artifact::comment_json(
        "comment_create",
        &value.to_string(),
    ))
}

async fn version_file(
    Path((id, version)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    match conduit::artifact::content_for(&id, Some(&version), query.get("path").map(String::as_str))
    {
        Ok((body, media_type)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, media_type.as_str()),
                (header::CONTENT_SECURITY_POLICY, "sandbox"),
            ],
            body,
        )
            .into_response(),
        Err(error) => json_result(Err(error)),
    }
}

async fn create_upload(body: String) -> Response {
    json_result(conduit::artifact::create_upload_json(&body))
}

async fn upload_bytes(Path((upload, index)): Path<(String, usize)>, body: Bytes) -> Response {
    json_result(conduit::artifact::upload_bytes(&upload, index, &body))
}

async fn commit_upload(Path(upload): Path<String>, body: String) -> Response {
    json_result(conduit::artifact::commit_upload_http(&upload, &body))
}

async fn review(Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    match conduit::artifact::review_html(&id, query.get("version").map(String::as_str)) {
        Ok(body) => Html(body).into_response(),
        Err(error) => json_result(Err(error)),
    }
}

async fn content(Path((id, version, path)): Path<(String, String, String)>) -> Response {
    let path = (!path.is_empty()).then_some(path.as_str());
    match conduit::artifact::content_for(&id, Some(&version), path) {
        Ok((body, media_type)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, media_type.as_str()),
                (header::CONTENT_SECURITY_POLICY, "sandbox"),
            ],
            body,
        )
            .into_response(),
        Err(error) => json_result(Err(error)),
    }
}
