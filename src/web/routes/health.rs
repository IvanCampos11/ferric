use rocket::get;
use rocket::serde::json::Json;
use serde::Serialize;

use crate::web::errors::ApiResult;

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
}

#[get("/health")]
pub fn get_health() -> ApiResult<Json<HealthResponse>> {
    Ok(Json(HealthResponse { status: "ok" }))
}
