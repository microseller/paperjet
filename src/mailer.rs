//! Builds one mail and hands it to Gmail over SMTP.

use std::time::Duration;

use lettre::{
    Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Attachment as Part, Mailbox, MultiPart, SinglePart, header::ContentType},
    transport::smtp::{
        Error as SmtpError, PoolConfig,
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
};

use crate::{
    config::{Profile, SmtpConfig},
    store::{Attachment, Job},
};

pub struct Mailer {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

#[derive(Debug, PartialEq)]
pub enum SendError {
    /// This mail can never be sent as it is.
    Rejected(String),
    /// Not accepted now; worth trying this mail again.
    Temporary(String),
    /// No working connection, so nothing was sent. Not this mail's fault.
    Offline(String),
    /// Gmail refused the login: every mail of this profile would fail.
    Login(String),
    /// Gmail's own sending limit is reached.
    Quota(String),
    /// The connection broke while sending, so it may have been delivered.
    Unknown(String),
}

impl Mailer {
    pub fn new(smtp: &SmtpConfig, profile: &Profile) -> Result<Self, SmtpError> {
        let tls = if smtp.tls {
            let params = TlsParameters::new(smtp.host.clone())?;
            // 465 speaks TLS from the start; other ports (587) switch to it.
            if smtp.port == 465 { Tls::Wrapper(params) } else { Tls::Required(params) }
        } else {
            Tls::None
        };
        let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&smtp.host)
            .port(smtp.port)
            .tls(tls)
            .credentials(Credentials::new(
                profile.email.to_string(),
                profile.app_password.clone(),
            ))
            .timeout(Some(Duration::from_secs(60)))
            .pool_config(PoolConfig::new().max_size(1))
            .build();
        Ok(Self {
            transport,
            from: Mailbox::new(Some(profile.from_name.clone()), profile.email.clone()),
        })
    }

    pub async fn send(&self, job: &Job, attachments: Vec<Attachment>) -> Result<(), SendError> {
        let message = build(&self.from, job, attachments).map_err(SendError::Rejected)?;

        // Connect and log in first. A fault here means nothing was sent, which
        // a fault during `send` cannot promise.
        match self.transport.test_connection().await {
            Ok(true) => {}
            Ok(false) => return Err(SendError::Offline("the mail server did not answer".into())),
            Err(e) => return Err(classify(&e, false)),
        }
        self.transport.send(message).await.map(|_| ()).map_err(|e| classify(&e, true))
    }
}

fn classify(error: &SmtpError, sending: bool) -> SendError {
    let mut text = error.to_string();
    if let Some(source) = std::error::Error::source(error) {
        let source = source.to_string();
        if !text.contains(&source) {
            text = format!("{text}: {source}");
        }
    }
    let text: String = text.chars().take(500).collect();
    classify_reply(error.status().map(u16::from), text, sending)
}

fn classify_reply(code: Option<u16>, text: String, sending: bool) -> SendError {
    // 5.4.5 and 4.7.28 are Gmail's "you have sent too much" answers.
    let quota = ["5.4.5", "4.7.28", "sending limit", "sending quota"]
        .iter()
        .any(|mark| text.to_lowercase().contains(mark));
    match code {
        Some(_) if quota => SendError::Quota(text),
        Some(530 | 534 | 535 | 538 | 454) => SendError::Login(text),
        // Any refusal before the mail itself is about the account, not the mail.
        Some(500..) if !sending => SendError::Login(text),
        Some(500..) => SendError::Rejected(text),
        _ if !sending => SendError::Offline(text),
        Some(_) => SendError::Temporary(text),
        None => SendError::Unknown(text),
    }
}

fn build(from: &Mailbox, job: &Job, attachments: Vec<Attachment>) -> Result<Message, String> {
    let mut message = Message::builder()
        .from(from.clone())
        .to(mailbox(&job.recipient)?)
        .message_id(Some(format!("<{}@{}>", job.id, from.email.domain())))
        .subject(job.subject.clone());
    for cc in &job.cc {
        message = message.cc(mailbox(cc)?);
    }
    for bcc in &job.bcc {
        message = message.bcc(mailbox(bcc)?);
    }
    if let Some(reply_to) = &job.reply_to {
        message = message.reply_to(mailbox(reply_to)?);
    }

    let html = SinglePart::html(job.html.clone());
    let body = match &job.text {
        Some(text) => MultiPart::alternative()
            .singlepart(SinglePart::plain(text.clone()))
            .singlepart(html),
        None => MultiPart::alternative().singlepart(html),
    };
    let body = if attachments.is_empty() {
        body
    } else {
        let mut mixed = MultiPart::mixed().multipart(body);
        for a in attachments {
            let kind = ContentType::parse(&a.content_type)
                .map_err(|_| format!("bad content type '{}'", a.content_type))?;
            mixed = mixed.singlepart(Part::new(a.file_name).body(a.content, kind));
        }
        mixed
    };
    message.multipart(body).map_err(|e| e.to_string())
}

fn mailbox(address: &str) -> Result<Mailbox, String> {
    address
        .parse::<Address>()
        .map(|a| Mailbox::new(None, a))
        .map_err(|_| format!("bad address '{address}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gmail_answers_are_sorted_correctly() {
        let c = |code, text: &str, sending| classify_reply(code, text.to_string(), sending);
        assert!(matches!(c(Some(535), "5.7.8 Username and Password not accepted", false), SendError::Login(_)));
        assert!(matches!(c(Some(454), "4.7.0 Too many login attempts", false), SendError::Login(_)));
        assert!(matches!(c(Some(550), "5.4.5 Daily user sending limit exceeded", true), SendError::Quota(_)));
        assert!(matches!(c(Some(421), "4.7.28 unusual rate", true), SendError::Quota(_)));
        assert!(matches!(c(Some(550), "5.1.1 no such user", true), SendError::Rejected(_)));
        assert!(matches!(c(Some(451), "try later", true), SendError::Temporary(_)));
        assert!(matches!(c(None, "connection refused", false), SendError::Offline(_)));
        assert!(matches!(c(None, "connection reset", true), SendError::Unknown(_)));
    }

    /// Needs the internet, so run it by hand: cargo test -- --ignored
    /// Connects to Gmail with the same security settings, without logging in.
    #[tokio::test]
    #[ignore]
    async fn gmail_can_be_reached_securely() {
        let params = TlsParameters::new("smtp.gmail.com".into()).unwrap();
        let t: AsyncSmtpTransport<Tokio1Executor> =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("smtp.gmail.com")
                .port(465)
                .tls(Tls::Wrapper(params))
                .build();
        assert!(t.test_connection().await.unwrap());
    }
}
