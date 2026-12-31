//! The HTTP API.

mod batches;
mod emails;
mod info;
mod types;

use std::sync::Arc;

use axum::{Router, extract::DefaultBodyLimit, middleware};
use tower_http::trace::TraceLayer;
use utoipa::{
    Modify, OpenApi,
    openapi::security::{ApiKey, ApiKeyValue, SecurityScheme},
};
use utoipa_axum::{router::OpenApiRouter, routes};
use utoipa_swagger_ui::SwaggerUi;

use crate::{auth, config::Config, error::ApiError, store::Store, templates::Templates, worker::Signals};

/// Room for 18 MB of attachments as base64, plus the rest of the request.
const MAX_BODY: usize = 32 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub store: Store,
    pub templates: Templates,
    pub signals: Signals,
}

#[derive(OpenApi)]
#[openapi(
    info(title = "paperjet", description = "Send email through several Gmail accounts."),
    modifiers(&Security),
    tags(
        (name = "Emails", description = "Send and preview"),
        (name = "Batches", description = "Follow, cancel and retry what was sent"),
        (name = "Info", description = "Profiles, templates and health")
    )
)]
struct ApiDoc;

struct Security;

impl Modify for Security {
    fn modify(&self, api: &mut utoipa::openapi::OpenApi) {
        api.components.get_or_insert_default().add_security_scheme(
            "api_key",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("x-api-key"))),
        );
    }
}

pub fn router(state: AppState) -> Router {
    let v1 = OpenApiRouter::new()
        .routes(routes!(emails::send))
        .routes(routes!(emails::preview))
        .routes(routes!(batches::get))
        .routes(routes!(batches::cancel))
        .routes(routes!(batches::retry))
        .routes(routes!(info::profiles))
        .routes(routes!(info::templates))
        .fallback(async || ApiError::not_found("this address was"))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        // Added last, so it runs first.
        .layer(middleware::from_fn_with_state(state.clone(), auth::require_api_key));

    let (router, doc) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(info::health))
        .nest("/api/v1", v1)
        .with_state(state)
        .split_for_parts();
    router
        .merge(SwaggerUi::new("/swagger-ui").url("/api-docs/openapi.json", doc))
        .layer(TraceLayer::new_for_http())
}
