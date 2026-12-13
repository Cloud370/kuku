//! Public liveness and build information for the HTTP service.

use axum::Json;
use serde_json::json;

use crate::BUILD_VERSION;

/// Return liveness and the running build.
pub async fn health() -> Json<serde_json::Value> {
    Json(json!({
        "ok": true,
        "version": BUILD_VERSION,
    }))
}
