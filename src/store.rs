//! All SQL. The database is one SQLite file.

use std::path::Path;

use chrono::Utc;
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow},
};
use uuid::Uuid;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

pub struct NewBatch {
    pub id: String,
    pub api_key_name: String,
    pub profile: String,
    pub template: String,
    pub reply_to: Option<String>,
    pub idempotency_key: Option<String>,
    pub request_hash: String,
    pub send_at: i64,
    pub emails: Vec<NewEmail>,
    pub attachments: Vec<Attachment>,
}

pub struct NewEmail {
    pub recipient: String,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub html: String,
    pub text: Option<String>,
}

impl NewEmail {
    /// Gmail counts every address, not every mail.
    pub fn recipient_count(&self) -> i64 {
        (1 + self.cc.len() + self.bcc.len()) as i64
    }
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub file_name: String,
    pub content_type: String,
    pub content: Vec<u8>,
}

/// A mail taken from the queue, ready to send.
#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub batch_id: String,
    pub recipient: String,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub reply_to: Option<String>,
    pub subject: String,
    pub html: String,
    pub text: Option<String>,
    pub attempts: i64,
}

pub enum Claim {
    Job(Box<Job>),
    /// Nothing is due.
    Empty,
    /// Something is due, but the profile's 24-hour limit is used up.
    LimitReached,
}

pub struct BatchRow {
    pub id: String,
    pub profile: String,
    pub template: String,
    pub send_at: i64,
    pub created_at: i64,
}

pub struct EmailRow {
    pub recipient: String,
    pub status: String,
    pub attempts: i64,
    pub sent_at: Option<i64>,
    pub last_error: Option<String>,
}

pub enum Created {
    New,
    /// The idempotency key was used before, by this batch.
    Existing { id: String, same_request: bool },
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

impl Store {
    pub async fn open(path: &Path) -> Result<Self, sqlx::Error> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(10));
        let pool = SqlitePoolOptions::new().max_connections(5).connect_with(options).await?;
        sqlx::migrate!().run(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn ping(&self) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT 1").execute(&self.pool).await.map(|_| ())
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    pub async fn find_by_idempotency_key(
        &self,
        api_key_name: &str,
        key: &str,
        request_hash: &str,
    ) -> Result<Option<Created>, sqlx::Error> {
        let row = sqlx::query(
            "SELECT id, request_hash FROM batches WHERE api_key_name = ? AND idempotency_key = ?",
        )
        .bind(api_key_name)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Created::Existing {
            id: r.get("id"),
            same_request: r.get::<String, _>("request_hash") == request_hash,
        }))
    }

    /// Saves the whole batch or nothing.
    pub async fn create_batch(&self, b: &NewBatch) -> Result<Created, sqlx::Error> {
        let now = now_ms();
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query(
            "INSERT INTO batches (id, api_key_name, profile, template, reply_to, idempotency_key,
                                  request_hash, send_at, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(&b.id)
        .bind(&b.api_key_name)
        .bind(&b.profile)
        .bind(&b.template)
        .bind(&b.reply_to)
        .bind(&b.idempotency_key)
        .bind(&b.request_hash)
        .bind(b.send_at)
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 0 {
            // Two calls with one key arrived together; the other one won.
            tx.rollback().await?;
            let key = b.idempotency_key.as_deref().unwrap_or_default();
            return self
                .find_by_idempotency_key(&b.api_key_name, key, &b.request_hash)
                .await?
                .ok_or(sqlx::Error::RowNotFound);
        }
        for a in &b.attachments {
            sqlx::query(
                "INSERT INTO attachments (batch_id, file_name, content_type, content) VALUES (?, ?, ?, ?)",
            )
            .bind(&b.id)
            .bind(&a.file_name)
            .bind(&a.content_type)
            .bind(&a.content)
            .execute(&mut *tx)
            .await?;
        }
        for (position, e) in b.emails.iter().enumerate() {
            sqlx::query(
                "INSERT INTO emails (id, batch_id, profile, position, recipient, cc, bcc,
                                     recipient_count, subject, html, text, status, next_attempt_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&b.id)
            .bind(&b.profile)
            .bind(position as i64)
            .bind(&e.recipient)
            .bind(to_json(&e.cc))
            .bind(to_json(&e.bcc))
            .bind(e.recipient_count())
            .bind(&e.subject)
            .bind(&e.html)
            .bind(&e.text)
            .bind(b.send_at.max(now))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(Created::New)
    }

    /// `None` when the batch does not exist or belongs to another API key.
    pub async fn batch(&self, api_key_name: &str, id: &str) -> Result<Option<BatchRow>, sqlx::Error> {
        let row = sqlx::query(
            "SELECT id, profile, template, send_at, created_at FROM batches
             WHERE id = ? AND api_key_name = ?",
        )
        .bind(id)
        .bind(api_key_name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| BatchRow {
            id: r.get("id"),
            profile: r.get("profile"),
            template: r.get("template"),
            send_at: r.get("send_at"),
            created_at: r.get("created_at"),
        }))
    }

    pub async fn batch_emails(&self, id: &str) -> Result<Vec<EmailRow>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT recipient, status, attempts, sent_at, last_error FROM emails
             WHERE batch_id = ? ORDER BY position",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| EmailRow {
                recipient: r.get("recipient"),
                status: r.get("status"),
                attempts: r.get("attempts"),
                sent_at: r.get("sent_at"),
                last_error: r.get("last_error"),
            })
            .collect())
    }

    /// Returns how many mails were cancelled. One being sent now is not touched.
    pub async fn cancel(&self, batch_id: &str) -> Result<u64, sqlx::Error> {
        Ok(sqlx::query("UPDATE emails SET status = 'cancelled' WHERE batch_id = ? AND status = 'queued'")
            .bind(batch_id)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    /// Puts failed and interrupted mails back in the queue.
    pub async fn retry(&self, batch_id: &str) -> Result<u64, sqlx::Error> {
        Ok(sqlx::query(
            "UPDATE emails SET status = 'queued', attempts = 0, last_error = NULL, next_attempt_at = ?
             WHERE batch_id = ? AND status IN ('failed', 'interrupted')",
        )
        .bind(now_ms())
        .bind(batch_id)
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// Addresses mailed in the last 24 hours. Mails that may have gone out count too.
    pub async fn used(&self, profile: &str) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT COALESCE(SUM(recipient_count), 0) FROM emails
             WHERE profile = ? AND attempted_at > ? AND status IN ('sending', 'sent', 'interrupted')",
        )
        .bind(profile)
        .bind(now_ms() - DAY_MS)
        .fetch_one(&self.pool)
        .await
    }

    pub async fn waiting(&self, profile: &str) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar("SELECT COUNT(*) FROM emails WHERE profile = ? AND status = 'queued'")
            .bind(profile)
            .fetch_one(&self.pool)
            .await
    }

    /// Takes the next due mail. Each profile has exactly one worker calling this.
    pub async fn claim(&self, profile: &str, daily_limit: i64) -> Result<Claim, sqlx::Error> {
        let now = now_ms();
        let next = sqlx::query(
            "SELECT id, recipient_count FROM emails
             WHERE profile = ? AND status = 'queued' AND next_attempt_at <= ?
             ORDER BY next_attempt_at, rowid LIMIT 1",
        )
        .bind(profile)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        let Some(next) = next else { return Ok(Claim::Empty) };
        if self.used(profile).await? + next.get::<i64, _>("recipient_count") > daily_limit {
            return Ok(Claim::LimitReached);
        }
        let row = sqlx::query(
            "UPDATE emails SET status = 'sending', attempts = attempts + 1, attempted_at = ?
             WHERE id = ? AND status = 'queued'
             RETURNING id, batch_id, recipient, cc, bcc, subject, html, text, attempts,
                       (SELECT reply_to FROM batches WHERE batches.id = emails.batch_id) AS reply_to",
        )
        .bind(now)
        .bind(next.get::<String, _>("id"))
        .fetch_optional(&self.pool)
        .await?;
        // No row: it was cancelled a moment ago.
        Ok(row.map_or(Claim::Empty, |r| Claim::Job(Box::new(job(&r)))))
    }

    pub async fn attachments(&self, batch_id: &str) -> Result<Vec<Attachment>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT file_name, content_type, content FROM attachments WHERE batch_id = ? ORDER BY id",
        )
        .bind(batch_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| Attachment {
                file_name: r.get("file_name"),
                content_type: r.get("content_type"),
                content: r.get("content"),
            })
            .collect())
    }

    pub async fn mark_sent(&self, id: &str) -> Result<(), sqlx::Error> {
        self.finish(id, "sent", Some(now_ms()), None).await
    }

    pub async fn mark_failed(&self, id: &str, error: &str) -> Result<(), sqlx::Error> {
        self.finish(id, "failed", None, Some(error)).await
    }

    pub async fn mark_interrupted(&self, id: &str, error: &str) -> Result<(), sqlx::Error> {
        self.finish(id, "interrupted", None, Some(error)).await
    }

    async fn finish(
        &self,
        id: &str,
        status: &str,
        sent_at: Option<i64>,
        error: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE emails SET status = ?, sent_at = ?, last_error = ? WHERE id = ?")
            .bind(status)
            .bind(sent_at)
            .bind(error)
            .bind(id)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    /// Back to the queue. `count_attempt = false` when the mail itself was not at fault.
    pub async fn requeue(
        &self,
        id: &str,
        next_attempt_at: i64,
        error: &str,
        count_attempt: bool,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE emails SET status = 'queued', next_attempt_at = ?, last_error = ?,
                               attempts = attempts - ? WHERE id = ?",
        )
        .bind(next_attempt_at)
        .bind(error)
        .bind(i64::from(!count_attempt))
        .bind(id)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    /// Run at start: a mail still marked "sending" was cut off by a crash. It
    /// may have gone out, so it is not sent again without someone asking.
    pub async fn recover(&self) -> Result<u64, sqlx::Error> {
        Ok(sqlx::query(
            "UPDATE emails SET status = 'interrupted',
                    last_error = 'the server stopped while sending; it may have been delivered'
             WHERE status = 'sending'",
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }
}

fn job(r: &SqliteRow) -> Job {
    Job {
        id: r.get("id"),
        batch_id: r.get("batch_id"),
        recipient: r.get("recipient"),
        cc: from_json(r.get("cc")),
        bcc: from_json(r.get("bcc")),
        reply_to: r.get("reply_to"),
        subject: r.get("subject"),
        html: r.get("html"),
        text: r.get("text"),
        attempts: r.get("attempts"),
    }
}

fn to_json(list: &[String]) -> String {
    serde_json::to_string(list).expect("a list of strings is always valid JSON")
}

fn from_json(text: String) -> Vec<String> {
    serde_json::from_str(&text).expect("written by to_json")
}
