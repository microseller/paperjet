use axum::{Extension, Json, extract::State};

use super::{
    AppState,
    types::{HealthResponse, ProfileResponse, time},
};
use crate::{
    auth::Caller,
    error::{ApiError, ErrorBody},
};

/// Is the server and its database working? No key needed
#[utoipa::path(get, path = "/health", tag = "Info", responses((status = 200, body = HealthResponse), (status = 500, body = ErrorBody)))]
pub async fn health(State(state): State<AppState>) -> Result<Json<HealthResponse>, ApiError> {
    state.store.ping().await?;
    Ok(Json(HealthResponse { status: "ok".into() }))
}

/// The profiles your key may use, and what is left of their limits
#[utoipa::path(
    get, path = "/profiles", tag = "Info", security(("api_key" = [])),
    responses((status = 200, body = Vec<ProfileResponse>), (status = 401, body = ErrorBody))
)]
pub async fn profiles(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<Vec<ProfileResponse>>, ApiError> {
    let mut out = Vec::new();
    for p in state.config.profiles.iter().filter(|p| caller.profiles.contains(&p.name)) {
        let used = state.store.used(&p.name).await?;
        let pause = state.signals.pause_of(&p.name);
        out.push(ProfileResponse {
            name: p.name.clone(),
            email: p.email.to_string(),
            from_name: p.from_name.clone(),
            daily_limit: p.daily_limit,
            used_last_24h: used,
            remaining: (p.daily_limit - used).max(0),
            waiting: state.store.waiting(&p.name).await?,
            paused_until: pause.as_ref().map(|x| time(x.until)),
            paused_reason: pause.map(|x| x.reason),
        });
    }
    Ok(Json(out))
}

/// The templates you can use
#[utoipa::path(
    get, path = "/templates", tag = "Info", security(("api_key" = [])),
    responses((status = 200, body = Vec<String>), (status = 401, body = ErrorBody))
)]
pub async fn templates(State(state): State<AppState>) -> Result<Json<Vec<String>>, ApiError> {
    state.templates.list().map(Json).map_err(ApiError::internal)
}
