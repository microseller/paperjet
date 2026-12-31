//! One worker per profile takes mails from the queue and sends them.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    sync::{Notify, watch},
    task::JoinHandle,
};

use crate::{
    config::{Config, Profile, SendingConfig},
    mailer::{Mailer, SendError},
    store::{Claim, Job, Store, now_ms},
};

/// Shared by the workers and the API.
#[derive(Clone, Default)]
pub struct Signals {
    wake: Arc<Notify>,
    pauses: Arc<Mutex<HashMap<String, Pause>>>,
}

#[derive(Clone, Debug)]
pub struct Pause {
    pub until: i64,
    pub reason: String,
}

impl Signals {
    /// Tells the workers there is new mail.
    pub fn wake(&self) {
        self.wake.notify_waiters();
    }

    pub fn pause_of(&self, profile: &str) -> Option<Pause> {
        let pauses = self.pauses.lock().unwrap_or_else(|e| e.into_inner());
        pauses.get(profile).filter(|p| p.until > now_ms()).cloned()
    }

    fn pause(&self, profile: &str, length: Duration, reason: &str) -> i64 {
        let until = now_ms() + length.as_millis() as i64;
        self.pauses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(profile.into(), Pause { until, reason: reason.into() });
        until
    }
}

pub fn start(
    config: &Config,
    store: &Store,
    signals: &Signals,
    stop: &watch::Receiver<bool>,
) -> Result<Vec<JoinHandle<()>>, String> {
    config
        .profiles
        .iter()
        .map(|profile| {
            let worker = Worker {
                mailer: Mailer::new(&config.smtp, profile)
                    .map_err(|e| format!("profile '{}': {e}", profile.name))?,
                profile: profile.clone(),
                sending: config.sending.clone(),
                store: store.clone(),
                signals: signals.clone(),
            };
            Ok(tokio::spawn(worker.run(stop.clone())))
        })
        .collect()
}

struct Worker {
    profile: Profile,
    sending: SendingConfig,
    mailer: Mailer,
    store: Store,
    signals: Signals,
}

impl Worker {
    async fn run(self, mut stop: watch::Receiver<bool>) {
        while !*stop.borrow() {
            // Listen before looking, so mail added in between is not missed.
            let wake = self.signals.wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();

            // A send in progress always finishes; only the waiting is cut short.
            let (wait, may_wake) = match self.step().await {
                Ok(true) => (self.sending.delay, false),
                Ok(false) => (self.sending.poll, true),
                Err(e) => {
                    tracing::error!(profile = %self.profile.name, error = %e, "database error in worker");
                    (self.sending.poll, false)
                }
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = wake, if may_wake => {}
                changed = stop.changed() => if changed.is_err() { return },
            }
        }
    }

    /// `true` when a mail was handled, `false` when there is nothing to do now.
    async fn step(&self) -> Result<bool, sqlx::Error> {
        let name = &self.profile.name;
        if self.signals.pause_of(name).is_some() {
            return Ok(false);
        }
        match self.store.claim(name, self.profile.daily_limit).await? {
            Claim::Empty => Ok(false),
            Claim::LimitReached => {
                tracing::debug!(profile = %name, "daily limit reached; mail is waiting");
                Ok(false)
            }
            Claim::Job(job) => {
                self.deliver(&job).await?;
                Ok(true)
            }
        }
    }

    async fn deliver(&self, job: &Job) -> Result<(), sqlx::Error> {
        let name = &self.profile.name;
        let attachments = match self.store.attachments(&job.batch_id).await {
            Ok(a) => a,
            Err(e) => {
                // Nothing was sent, so it must not stay marked as "sending".
                self.store.requeue(&job.id, now_ms(), "database error", false).await?;
                return Err(e);
            }
        };
        let Err(error) = self.mailer.send(job, attachments).await else {
            tracing::info!(profile = %name, email = %job.id, "sent");
            return self.store.mark_sent(&job.id).await;
        };
        match error {
            SendError::Rejected(m) => {
                tracing::warn!(profile = %name, email = %job.id, "rejected");
                self.store.mark_failed(&job.id, &m).await
            }
            SendError::Unknown(m) => {
                tracing::warn!(profile = %name, email = %job.id, "connection lost while sending");
                self.store
                    .mark_interrupted(&job.id, &format!("{m}; it may have been delivered"))
                    .await
            }
            SendError::Temporary(m) => {
                match self.sending.retry_delays.get(job.attempts as usize - 1) {
                    Some(wait) => {
                        tracing::warn!(profile = %name, email = %job.id, "temporary fault; will retry");
                        let at = now_ms() + wait.as_millis() as i64;
                        self.store.requeue(&job.id, at, &m, true).await
                    }
                    None => {
                        tracing::warn!(profile = %name, email = %job.id, "failed after all retries");
                        self.store.mark_failed(&job.id, &m).await
                    }
                }
            }
            SendError::Offline(m) => {
                tracing::warn!(profile = %name, answer = %m, "mail server cannot be reached; will try again soon");
                self.signals.pause(name, self.sending.offline_pause, "the mail server cannot be reached");
                self.store.requeue(&job.id, now_ms(), &m, false).await
            }
            SendError::Login(m) => {
                tracing::error!(profile = %name, answer = %m, "login refused; profile paused. Check its email and app password");
                self.signals.pause(name, self.sending.auth_pause, "Gmail refused the login");
                self.store.requeue(&job.id, now_ms(), &m, false).await
            }
            SendError::Quota(m) => {
                tracing::warn!(profile = %name, answer = %m, "Gmail's limit reached; profile paused");
                self.signals.pause(name, self.sending.quota_pause, "Gmail's sending limit is reached");
                self.store.requeue(&job.id, now_ms(), &m, false).await
            }
        }
    }
}
