use std::collections::BTreeMap;

use axum::{
    Extension, Json,
    extract::{Path, State},
};

use super::{
    AppState,
    types::{BatchResponse, ChangedResponse, EmailStatus, time},
};
use crate::{
    auth::Caller,
    error::{ApiError, ErrorBody},
    store::BatchRow,
};

/// A batch of another app is "not found", exactly like one that never existed.
async fn own_batch(state: &AppState, caller: &Caller, id: &str) -> Result<BatchRow, ApiError> {
    state.store.batch(&caller.name, id).await?.ok_or_else(|| ApiError::not_found("batch"))
}

/// Status of a batch and each of its mails
#[utoipa::path(
    get, path = "/batches/{id}", tag = "Batches", security(("api_key" = [])),
    params(("id" = String, Path, description = "The batch_id from sending")),
    responses((status = 200, body = BatchResponse), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<Json<BatchResponse>, ApiError> {
    let batch = own_batch(&state, &caller, &id).await?;
    let emails = state.store.batch_emails(&id).await?;
    let mut counts = BTreeMap::new();
    for e in &emails {
        *counts.entry(e.status.clone()).or_insert(0) += 1;
    }
    Ok(Json(BatchResponse {
        batch_id: batch.id,
        profile: batch.profile,
        template: batch.template,
        created_at: time(batch.created_at),
        send_at: time(batch.send_at),
        total: emails.len(),
        counts,
        emails: emails
            .into_iter()
            .map(|e| EmailStatus {
                email: e.recipient,
                status: e.status,
                attempts: e.attempts,
                sent_at: e.sent_at.map(time),
                error: e.last_error,
            })
            .collect(),
    }))
}

/// Cancel the mails that have not been sent yet
#[utoipa::path(
    post, path = "/batches/{id}/cancel", tag = "Batches", security(("api_key" = [])),
    params(("id" = String, Path)),
    responses((status = 200, body = ChangedResponse), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn cancel(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<Json<ChangedResponse>, ApiError> {
    own_batch(&state, &caller, &id).await?;
    Ok(Json(ChangedResponse { changed: state.store.cancel(&id).await? }))
}

/// Send failed and interrupted mails again
///
/// An interrupted mail may already have arrived, so that person could get it twice.
#[utoipa::path(
    post, path = "/batches/{id}/retry", tag = "Batches", security(("api_key" = [])),
    params(("id" = String, Path)),
    responses((status = 200, body = ChangedResponse), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody))
)]
pub async fn retry(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<Json<ChangedResponse>, ApiError> {
    own_batch(&state, &caller, &id).await?;
    let changed = state.store.retry(&id).await?;
    state.signals.wake();
    Ok(Json(ChangedResponse { changed }))
}
