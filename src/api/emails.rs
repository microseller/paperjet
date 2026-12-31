use std::collections::HashSet;

use axum::{
    Extension,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, TimeDelta, Utc};
use lettre::{Address, message::header::ContentType};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    AppState,
    types::{AttachmentInput, Json, PreviewRequest, PreviewResponse, SendRequest, SendResponse},
};
use crate::{
    auth::Caller,
    config::Profile,
    error::{ApiError, ErrorBody},
    store::{Attachment, Created, NewBatch, NewEmail},
    templates::Templates,
};

const MAX_RECIPIENTS: usize = 1000;
const MAX_COPIES: usize = 50;
/// Gmail allows 25 MB after encoding, which adds about a third.
const MAX_ATTACHMENTS: usize = 18 * 1024 * 1024;

/// Queue mail for one or many recipients
#[utoipa::path(
    post, path = "/emails", tag = "Emails", security(("api_key" = [])),
    params(("Idempotency-Key" = Option<String>, Header, description = "Any text unique to this send. Repeating the call with the same key does not send twice.")),
    request_body = SendRequest,
    responses(
        (status = 202, body = SendResponse, description = "Queued"),
        (status = 400, body = ErrorBody, description = "Something in the request is wrong; nothing was queued"),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody, description = "Your key may not use this profile"),
        (status = 404, body = ErrorBody, description = "No such template"),
        (status = 409, body = ErrorBody, description = "Idempotency-Key was used for a different request"),
        (status = 413, body = ErrorBody),
    )
)]
pub async fn send(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    Json(request): Json<SendRequest>,
) -> Result<(StatusCode, axum::Json<SendResponse>), ApiError> {
    // One answer for "not yours" and "does not exist", so names are not leaked.
    let profile = state
        .config
        .profile(&request.profile)
        .filter(|p| caller.profiles.contains(&p.name))
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::FORBIDDEN,
                "profile_not_allowed",
                format!("this API key may not use profile '{}'", request.profile),
            )
        })?
        .clone();

    let idempotency_key = idempotency_key(&headers)?;
    let request_hash = hash(&request)?;
    let total = request.recipients.len();
    if let Some(key) = &idempotency_key
        && let Some(earlier) =
            state.store.find_by_idempotency_key(&caller.name, key, &request_hash).await?
    {
        return answer(earlier, String::new(), total);
    }

    // Rendering up to 1000 mails and decoding files is heavy work, so it must
    // not hold up other requests.
    let templates = state.templates.clone();
    let batch = tokio::task::spawn_blocking(move || {
        prepare(request, &templates, &profile, caller.name, idempotency_key, request_hash)
    })
    .await
    .map_err(ApiError::internal)??;

    let created = state.store.create_batch(&batch).await?;
    if matches!(created, Created::New) {
        tracing::info!(batch = %batch.id, app = %batch.api_key_name, profile = %batch.profile, mails = total, "queued");
        state.signals.wake();
    }
    answer(created, batch.id, total)
}

fn answer(
    created: Created,
    new_id: String,
    total: usize,
) -> Result<(StatusCode, axum::Json<SendResponse>), ApiError> {
    let (batch_id, duplicate) = match created {
        Created::New => (new_id, false),
        Created::Existing { id, same_request: true } => (id, true),
        Created::Existing { same_request: false, .. } => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "idempotency_key_reused",
                "this Idempotency-Key was already used for a different request",
            ));
        }
    };
    Ok((StatusCode::ACCEPTED, axum::Json(SendResponse { batch_id, queued: total, duplicate })))
}

/// Checks everything and renders every mail. Any fault refuses the whole request.
fn prepare(
    request: SendRequest,
    templates: &Templates,
    profile: &Profile,
    api_key_name: String,
    idempotency_key: Option<String>,
    request_hash: String,
) -> Result<NewBatch, ApiError> {
    if request.recipients.is_empty() {
        return Err(ApiError::invalid("recipients: at least one is needed"));
    }
    if request.recipients.len() > MAX_RECIPIENTS {
        return Err(ApiError::invalid(format!("recipients: at most {MAX_RECIPIENTS} in one request")));
    }
    let send_at = check_send_at(request.send_at)?;
    let reply_to = request.reply_to.map(|a| address(&a, "reply_to")).transpose()?;
    let attachments = decode_attachments(request.attachments)?;
    let template = templates.load(&request.template)?;

    let mut seen = HashSet::new();
    let mut emails = Vec::with_capacity(request.recipients.len());
    for (i, r) in request.recipients.into_iter().enumerate() {
        let place = format!("recipients[{i}]");
        let recipient = address(&r.email, &format!("{place}.email"))?;
        if !seen.insert(recipient.to_lowercase()) {
            return Err(ApiError::invalid(format!("{place}.email: '{recipient}' is listed twice")));
        }
        if r.cc.len() + r.bcc.len() > MAX_COPIES {
            return Err(ApiError::invalid(format!("{place}: at most {MAX_COPIES} cc and bcc addresses")));
        }
        let list = |addresses: &[String], field: &str| {
            addresses.iter().map(|a| address(a, &format!("{place}.{field}"))).collect::<Result<Vec<_>, _>>()
        };
        let (cc, bcc) = (list(&r.cc, "cc")?, list(&r.bcc, "bcc")?);

        let mut data = request.data.clone();
        data.extend(r.data);
        let mail = template.render(&data).map_err(|e| ApiError::from(e).at(&place))?;

        let email = NewEmail {
            recipient,
            cc,
            bcc,
            subject: mail.subject,
            html: mail.html,
            text: mail.text,
        };
        if email.recipient_count() > profile.daily_limit {
            return Err(ApiError::invalid(format!(
                "{place}: more addresses than the profile's daily limit of {}",
                profile.daily_limit
            )));
        }
        emails.push(email);
    }

    Ok(NewBatch {
        id: Uuid::new_v4().to_string(),
        api_key_name,
        profile: profile.name.clone(),
        template: request.template,
        reply_to,
        idempotency_key,
        request_hash,
        send_at: send_at.timestamp_millis(),
        emails,
        attachments,
    })
}

fn check_send_at(send_at: Option<DateTime<Utc>>) -> Result<DateTime<Utc>, ApiError> {
    let now = Utc::now();
    let Some(at) = send_at else { return Ok(now) };
    if at < now - TimeDelta::minutes(5) {
        return Err(ApiError::invalid("send_at is in the past"));
    }
    if at > now + TimeDelta::days(366) {
        return Err(ApiError::invalid("send_at is more than a year away"));
    }
    Ok(at)
}

fn address(text: &str, place: &str) -> Result<String, ApiError> {
    text.trim()
        .parse::<Address>()
        .map(|a| a.to_string())
        .map_err(|_| ApiError::invalid(format!("{place}: not a valid email address")))
}

fn decode_attachments(inputs: Vec<AttachmentInput>) -> Result<Vec<Attachment>, ApiError> {
    let mut total = 0;
    inputs
        .into_iter()
        .enumerate()
        .map(|(i, a)| {
            let place = format!("attachments[{i}]");
            let file_name = a.file_name.trim().to_string();
            if file_name.is_empty()
                || file_name.len() > 255
                || file_name.chars().any(|c| c.is_control() || c == '/' || c == '\\')
            {
                return Err(ApiError::invalid(format!("{place}.file_name: not a valid file name")));
            }
            ContentType::parse(&a.content_type)
                .map_err(|_| ApiError::invalid(format!("{place}.content_type: not a valid type")))?;
            let content = STANDARD
                .decode(a.content_base64.trim())
                .map_err(|_| ApiError::invalid(format!("{place}.content_base64: not valid base64")))?;
            if content.is_empty() {
                return Err(ApiError::invalid(format!("{place}: the file is empty")));
            }
            total += content.len();
            if total > MAX_ATTACHMENTS {
                return Err(ApiError::invalid("attachments: more than 18 MB together"));
            }
            Ok(Attachment { file_name, content_type: a.content_type, content })
        })
        .collect()
}

fn idempotency_key(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(value) = headers.get("idempotency-key") else { return Ok(None) };
    match value.to_str().map(str::trim) {
        Ok(key) if !key.is_empty() && key.len() <= 200 => Ok(Some(key.to_string())),
        _ => Err(ApiError::invalid("Idempotency-Key must be 1 to 200 plain characters")),
    }
}

fn hash(request: &SendRequest) -> Result<String, ApiError> {
    let bytes = serde_json::to_vec(request).map_err(ApiError::internal)?;
    Ok(Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect())
}

/// Show the finished mail without sending it
#[utoipa::path(
    post, path = "/emails/preview", tag = "Emails", security(("api_key" = [])),
    request_body = PreviewRequest,
    responses(
        (status = 200, body = PreviewResponse),
        (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody),
        (status = 404, body = ErrorBody, description = "No such template"),
    )
)]
pub async fn preview(
    State(state): State<AppState>,
    Json(request): Json<PreviewRequest>,
) -> Result<axum::Json<PreviewResponse>, ApiError> {
    let mail = tokio::task::spawn_blocking(move || {
        state.templates.load(&request.template)?.render(&request.data)
    })
    .await
    .map_err(ApiError::internal)??;
    Ok(axum::Json(PreviewResponse { subject: mail.subject, html: mail.html, text: mail.text }))
}
