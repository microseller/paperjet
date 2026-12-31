//! paperjet: a REST API that sends email through several Gmail accounts.

pub mod api;
pub mod auth;
pub mod config;
pub mod error;
pub mod mailer;
pub mod store;
pub mod templates;
pub mod worker;
