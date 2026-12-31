//! Checks `x-api-key` before anything else, including reading the body.

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{api::AppState, config::ApiKey, error::ApiError};

/// The app making this call.
#[derive(Clone)]
pub struct Caller {
    pub name: String,
    pub profiles: Vec<String>,
}

pub async fn require_api_key(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let caller = request
        .headers()
        .get("x-api-key")
        .and_then(|value| find(&state.config.api_keys, value.as_bytes()))
        .ok_or_else(ApiError::unauthorized)?;
    request.extensions_mut().insert(caller);
    Ok(next.run(request).await)
}

/// Hashing first makes lengths equal; comparing every key in constant time
/// means the answer's timing says nothing about how close a guess was.
fn find(keys: &[ApiKey], presented: &[u8]) -> Option<Caller> {
    let presented = Sha256::digest(presented);
    let mut found = None;
    for key in keys {
        if bool::from(Sha256::digest(key.secret.as_bytes()).ct_eq(&presented)) {
            found = Some(Caller { name: key.name.clone(), profiles: key.profiles.clone() });
        }
    }
    found
}
