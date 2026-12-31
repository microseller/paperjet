//! What the API accepts and answers.

use std::collections::BTreeMap;

use axum::extract::{FromRequest, Request, rejection::JsonRejection};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use utoipa::ToSchema;

use crate::error::ApiError;

/// `axum::Json`, but a bad body gets our error shape.
pub struct Json<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Json<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        match axum::Json::<T>::from_request(request, state).await {
            Ok(axum::Json(value)) => Ok(Self(value)),
            Err(e) => Err(match e {
                JsonRejection::BytesRejection(_) => {
                    ApiError::new(e.status(), "body_too_large", e.body_text())
                }
                _ => ApiError::new(axum::http::StatusCode::BAD_REQUEST, "invalid_request", e.body_text()),
            }),
        }
    }
}

// Unknown fields are refused, so a typo such as "send_on" is not ignored.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SendRequest {
    /// Which Gmail account sends. Your API key must be allowed to use it.
    #[schema(example = "laundry")]
    pub profile: String,
    #[schema(example = "welcome")]
    pub template: String,
    /// Values for the template, shared by all recipients.
    #[serde(default)]
    #[schema(value_type = Object, example = json!({"company": "Laundry"}))]
    pub data: Map<String, Value>,
    /// 1 to 1000. Each gets a separate mail.
    #[schema(min_items = 1, max_items = 1000)]
    pub recipients: Vec<Recipient>,
    /// Where replies go. Omit to receive them in the sending account.
    #[serde(default)]
    #[schema(example = json!(null))]
    pub reply_to: Option<String>,
    /// Send later, at this time. Must include the time zone.
    #[serde(default)]
    #[schema(example = json!(null))]
    pub send_at: Option<DateTime<Utc>>,
    /// Sent to every recipient. At most 18 MB together.
    #[serde(default)]
    #[schema(example = json!([]))]
    pub attachments: Vec<AttachmentInput>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Recipient {
    #[schema(example = "asha@example.com")]
    pub email: String,
    /// Values for this person only. They win over the shared `data`.
    #[serde(default)]
    #[schema(value_type = Object, example = json!({"name": "Asha"}))]
    pub data: Map<String, Value>,
    #[serde(default)]
    #[schema(example = json!([]))]
    pub cc: Vec<String>,
    #[serde(default)]
    #[schema(example = json!([]))]
    pub bcc: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentInput {
    #[schema(example = "guide.pdf")]
    pub file_name: String,
    #[schema(example = "application/pdf")]
    pub content_type: String,
    /// The file as standard base64.
    pub content_base64: String,
}

#[derive(Serialize, ToSchema)]
pub struct SendResponse {
    pub batch_id: String,
    /// How many mails were queued.
    pub queued: usize,
    /// True when this `Idempotency-Key` was used before: nothing new was queued.
    pub duplicate: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    #[schema(example = "welcome")]
    pub template: String,
    #[serde(default)]
    #[schema(value_type = Object, example = json!({"company": "Laundry", "name": "Asha"}))]
    pub data: Map<String, Value>,
}

#[derive(Serialize, ToSchema)]
pub struct PreviewResponse {
    pub subject: String,
    pub html: String,
    pub text: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct BatchResponse {
    pub batch_id: String,
    pub profile: String,
    pub template: String,
    pub created_at: DateTime<Utc>,
    pub send_at: DateTime<Utc>,
    pub total: usize,
    /// Mails per status: queued, sending, sent, failed, cancelled, interrupted.
    #[schema(example = json!({"sent": 2, "queued": 1}))]
    pub counts: BTreeMap<String, usize>,
    pub emails: Vec<EmailStatus>,
}

#[derive(Serialize, ToSchema)]
pub struct EmailStatus {
    pub email: String,
    /// `sent` means Gmail accepted it. `interrupted` means the connection or
    /// server stopped while sending, so it may have been delivered.
    pub status: String,
    pub attempts: i64,
    pub sent_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ChangedResponse {
    /// How many mails were changed.
    pub changed: u64,
}

#[derive(Serialize, ToSchema)]
pub struct ProfileResponse {
    pub name: String,
    pub email: String,
    pub from_name: String,
    pub daily_limit: i64,
    /// Addresses mailed in the last 24 hours, CC and BCC included.
    pub used_last_24h: i64,
    pub remaining: i64,
    /// Mails in the queue, scheduled ones included.
    pub waiting: i64,
    /// Set while sending is on hold, with the reason.
    pub paused_until: Option<DateTime<Utc>>,
    pub paused_reason: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct HealthResponse {
    #[schema(example = "ok")]
    pub status: String,
}

pub fn time(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}
