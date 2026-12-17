use std::path::{Component, Path, PathBuf};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

use crate::error::ApiError;
use crate::state::AppState;

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct EmbeddedWebAssets;

/// Fallback handler serving either `--web-dir` disk assets (with path-traversal protection)
/// or embedded dashboard assets compiled from `web/dist`, with SPA `index.html` fallback.
pub async fn serve_static_asset(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
) -> Response {
    let raw_path = uri.path();

    // Never shadow API or health endpoints with SPA HTML.
    if raw_path == "/v1" || raw_path.starts_with("/v1/") || raw_path == "/healthz" {
        return ApiError::NotFound(format!("route not found: {raw_path}")).into_response();
    }

    if method != Method::GET && method != Method::HEAD {
        return ApiError::NotFound(format!("route not found: {method} {raw_path}")).into_response();
    }

    let rel_path = raw_path.trim_start_matches('/');

    if let Some(web_dir) = &state.web_dir {
        return serve_from_disk(web_dir, rel_path).await;
    }

    serve_from_embed(rel_path)
}

async fn serve_from_disk(web_dir: &Path, rel_path: &str) -> Response {
    let Ok(canonical_root) = tokio::fs::canonicalize(web_dir).await else {
        return ApiError::NotFound("dashboard web_dir not found".to_string()).into_response();
    };

    if !rel_path.is_empty() {
        if let Some(safe_rel) = sanitize_relative_path(rel_path) {
            let candidate = canonical_root.join(&safe_rel);
            if let Ok(canon) = tokio::fs::canonicalize(&candidate).await {
                if canon.starts_with(&canonical_root) && canon.is_file() {
                    if let Ok(bytes) = tokio::fs::read(&canon).await {
                        let mime = mime_guess::from_path(&canon).first_or_octet_stream();
                        return asset_response(bytes, mime.as_ref());
                    }
                }
            }
        } else {
            return ApiError::BadRequest("invalid asset path".to_string()).into_response();
        }
    }

    let index_path = canonical_root.join("index.html");
    match tokio::fs::read(&index_path).await {
        Ok(bytes) => asset_response(bytes, "text/html; charset=utf-8"),
        Err(_) => ApiError::NotFound("dashboard index.html not found".to_string()).into_response(),
    }
}

fn serve_from_embed(rel_path: &str) -> Response {
    if !rel_path.is_empty() {
        if sanitize_relative_path(rel_path).is_none() {
            return ApiError::BadRequest("invalid asset path".to_string()).into_response();
        }
        if let Some(file) = EmbeddedWebAssets::get(rel_path) {
            let mime = mime_guess::from_path(rel_path).first_or_octet_stream();
            return asset_response(file.data.into_owned(), mime.as_ref());
        }
    }

    match EmbeddedWebAssets::get("index.html") {
        Some(index) => asset_response(index.data.into_owned(), "text/html; charset=utf-8"),
        None => ApiError::NotFound("embedded dashboard index.html not found".to_string())
            .into_response(),
    }
}

fn sanitize_relative_path(rel_path: &str) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for component in Path::new(rel_path).components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(clean)
}

fn asset_response(bytes: Vec<u8>, content_type: &str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
