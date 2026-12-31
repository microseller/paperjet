//! Reads and checks the settings in `.env`. A wrong or missing setting stops
//! the server at start, naming the setting (never its value).

use std::{collections::HashMap, fmt, path::PathBuf, time::Duration};

use lettre::Address;

pub const DEFAULT_DAILY_LIMIT: i64 = 450;
const MIN_API_KEY_LEN: usize = 32;

#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub database_path: PathBuf,
    pub templates_dir: PathBuf,
    pub smtp: SmtpConfig,
    pub sending: SendingConfig,
    pub profiles: Vec<Profile>,
    pub api_keys: Vec<ApiKey>,
}

#[derive(Clone, Debug)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    /// Always on, except for a test server on this computer.
    pub tls: bool,
}

#[derive(Clone, Debug)]
pub struct SendingConfig {
    pub delay: Duration,
    /// How often a waiting worker looks at the queue again.
    pub poll: Duration,
    /// Waits before each retry of a temporary fault. When used up: failed.
    pub retry_delays: Vec<Duration>,
    /// How long a profile rests when the mail server cannot be reached.
    pub offline_pause: Duration,
    /// How long a profile rests after a refused login.
    pub auth_pause: Duration,
    /// How long a profile rests after Gmail says its limit is reached.
    pub quota_pause: Duration,
}

impl Default for SendingConfig {
    fn default() -> Self {
        let minutes = |m: u64| Duration::from_secs(m * 60);
        Self {
            delay: Duration::from_secs(1),
            poll: Duration::from_secs(5),
            retry_delays: vec![minutes(1), minutes(5), minutes(30)],
            offline_pause: minutes(1),
            auth_pause: minutes(15),
            quota_pause: minutes(60),
        }
    }
}

#[derive(Clone)]
pub struct Profile {
    pub name: String,
    pub email: Address,
    pub app_password: String,
    pub from_name: String,
    pub daily_limit: i64,
}

#[derive(Clone)]
pub struct ApiKey {
    pub name: String,
    pub secret: String,
    pub profiles: Vec<String>,
}

// Written by hand so a debug print can never show a secret.
impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Profile({})", self.name)
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ApiKey({})", self.name)
    }
}

type Vars = HashMap<String, String>;

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Self::from_vars(&std::env::vars().collect())
    }

    pub fn from_vars(vars: &Vars) -> Result<Self, String> {
        let profiles = names(vars, "PROFILES")?
            .into_iter()
            .map(|name| profile(vars, name))
            .collect::<Result<Vec<_>, _>>()?;
        let api_keys = names(vars, "API_KEYS")?
            .into_iter()
            .map(|name| api_key(vars, name, &profiles))
            .collect::<Result<Vec<_>, _>>()?;
        for (i, key) in api_keys.iter().enumerate() {
            if let Some(other) = api_keys[..i].iter().find(|k| k.secret == key.secret) {
                return Err(format!(
                    "API keys '{}' and '{}' have the same value; each app needs its own",
                    other.name, key.name
                ));
            }
        }

        let smtp = SmtpConfig {
            host: optional(vars, "SMTP_HOST").unwrap_or("smtp.gmail.com").into(),
            port: number(vars, "SMTP_PORT", 465)?,
            tls: match optional(vars, "SMTP_TLS").unwrap_or("on") {
                "on" => true,
                "off" => false,
                _ => return Err("SMTP_TLS must be 'on' or 'off'".into()),
            },
        };
        if !smtp.tls && !matches!(smtp.host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            return Err(
                "SMTP_TLS=off is only allowed when SMTP_HOST is this computer, \
                 because the app password would travel unprotected"
                    .into(),
            );
        }

        Ok(Self {
            host: optional(vars, "HOST").unwrap_or("127.0.0.1").into(),
            port: number(vars, "PORT", 4000)?,
            database_path: optional(vars, "DATABASE_PATH")
                .unwrap_or("data/paperjet.db")
                .into(),
            templates_dir: optional(vars, "TEMPLATES_DIR").unwrap_or("templates").into(),
            smtp,
            sending: SendingConfig {
                delay: Duration::from_millis(number(vars, "SEND_DELAY_MS", 1000)?),
                ..Default::default()
            },
            profiles,
            api_keys,
        })
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }
}

fn profile(vars: &Vars, name: String) -> Result<Profile, String> {
    let prefix = format!("PROFILE_{}", name.to_uppercase());

    let email_key = format!("{prefix}_EMAIL");
    let email = required(vars, &email_key)?
        .parse::<Address>()
        .map_err(|_| format!("{email_key} is not a valid email address"))?;

    // Google shows app passwords in groups of four; the spaces are not part of it.
    let password_key = format!("{prefix}_APP_PASSWORD");
    let app_password: String = required(vars, &password_key)?
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if app_password.chars().all(|c| c == 'x') {
        return Err(format!("{password_key} still has the example value"));
    }

    let from_key = format!("{prefix}_FROM_NAME");
    let from_name = required(vars, &from_key)?.to_string();
    if from_name.chars().any(char::is_control) {
        return Err(format!("{from_key} must be one line"));
    }

    let limit_key = format!("{prefix}_DAILY_LIMIT");
    let daily_limit = number(vars, &limit_key, DEFAULT_DAILY_LIMIT)?;
    if daily_limit < 1 {
        return Err(format!("{limit_key} must be 1 or more"));
    }

    Ok(Profile { name, email, app_password, from_name, daily_limit })
}

fn api_key(vars: &Vars, name: String, profiles: &[Profile]) -> Result<ApiKey, String> {
    let key = format!("API_KEY_{}", name.to_uppercase());
    let secret = required(vars, &key)?.to_string();
    if secret.starts_with("replace-with") {
        return Err(format!("{key} still has the example value; make one with: openssl rand -hex 32"));
    }
    if secret.len() < MIN_API_KEY_LEN {
        return Err(format!("{key} must have at least {MIN_API_KEY_LEN} characters"));
    }

    let list_key = format!("{key}_PROFILES");
    let allowed = names(vars, &list_key)?;
    for wanted in &allowed {
        if !profiles.iter().any(|p| &p.name == wanted) {
            return Err(format!("{list_key} names '{wanted}', which is not in PROFILES"));
        }
    }
    Ok(ApiKey { name, secret, profiles: allowed })
}

fn optional<'a>(vars: &'a Vars, key: &str) -> Option<&'a str> {
    vars.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

fn required<'a>(vars: &'a Vars, key: &str) -> Result<&'a str, String> {
    optional(vars, key).ok_or_else(|| format!("{key} is missing"))
}

fn number<T: std::str::FromStr>(vars: &Vars, key: &str, default: T) -> Result<T, String> {
    match optional(vars, key) {
        None => Ok(default),
        Some(v) => v.parse().map_err(|_| format!("{key} must be a number")),
    }
}

/// A comma-separated list of names, at least one, no repeats.
fn names(vars: &Vars, key: &str) -> Result<Vec<String>, String> {
    let mut found: Vec<String> = Vec::new();
    for name in required(vars, key)?.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
            return Err(format!("{key}: '{name}' may use only small letters, digits and _"));
        }
        if found.iter().any(|f| f == name) {
            return Err(format!("{key}: '{name}' is listed twice"));
        }
        found.push(name.to_string());
    }
    if found.is_empty() {
        return Err(format!("{key} is missing"));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vars {
        [
            ("PROFILES", "laundry, microseller"),
            ("PROFILE_LAUNDRY_EMAIL", "l@example.com"),
            ("PROFILE_LAUNDRY_APP_PASSWORD", "abcd efgh ijkl mnop"),
            ("PROFILE_LAUNDRY_FROM_NAME", "Laundry"),
            ("PROFILE_MICROSELLER_EMAIL", "m@example.com"),
            ("PROFILE_MICROSELLER_APP_PASSWORD", "ponmlkjihgfedcba"),
            ("PROFILE_MICROSELLER_FROM_NAME", "MicroSeller"),
            ("PROFILE_MICROSELLER_DAILY_LIMIT", "1900"),
            ("API_KEYS", "laundry_app"),
            ("API_KEY_LAUNDRY_APP", "0123456789abcdef0123456789abcdef"),
            ("API_KEY_LAUNDRY_APP_PROFILES", "laundry"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn error_with(key: &str, value: Option<&str>) -> String {
        let mut v = vars();
        match value {
            Some(value) => v.insert(key.into(), value.into()),
            None => v.remove(key),
        };
        Config::from_vars(&v).err().expect("must be refused")
    }

    #[test]
    fn a_complete_file_loads() {
        let c = Config::from_vars(&vars()).unwrap();
        assert_eq!(c.profiles[0].app_password, "abcdefghijklmnop");
        assert_eq!(c.profiles[0].daily_limit, DEFAULT_DAILY_LIMIT);
        assert_eq!(c.profiles[1].daily_limit, 1900);
        assert_eq!(c.api_keys[0].profiles, ["laundry"]);
        assert_eq!((c.smtp.host.as_str(), c.smtp.port, c.smtp.tls), ("smtp.gmail.com", 465, true));
    }

    #[test]
    fn a_problem_names_its_setting() {
        for (key, value) in [
            ("PROFILES", None),
            ("PROFILES", Some("Laundry")),
            ("PROFILE_LAUNDRY_EMAIL", None),
            ("PROFILE_LAUNDRY_EMAIL", Some("nope")),
            ("PROFILE_LAUNDRY_APP_PASSWORD", Some("xxxx xxxx xxxx xxxx")),
            ("PROFILE_LAUNDRY_DAILY_LIMIT", Some("0")),
            ("API_KEY_LAUNDRY_APP", Some("short")),
            ("API_KEY_LAUNDRY_APP_PROFILES", Some("other")),
            ("PORT", Some("abc")),
        ] {
            let e = error_with(key, value);
            assert!(e.contains(key), "{key}: {e}");
        }
    }

    #[test]
    fn the_password_is_never_sent_unprotected_to_another_machine() {
        assert!(error_with("SMTP_TLS", Some("off")).contains("SMTP_TLS"));
    }

    #[test]
    fn the_example_file_is_complete_but_refused_until_edited() {
        let parse = |text: &str| -> Vars {
            dotenvy::from_read_iter(text.as_bytes()).map(|x| x.unwrap()).collect()
        };
        let text = include_str!("../.env.example");
        assert!(Config::from_vars(&parse(text)).err().unwrap().contains("example value"));
        let edited = text
            .replace("xxxx xxxx xxxx xxxx", "abcd efgh ijkl mnop")
            .replace("replace-with-", "0123456789abcdef-");
        assert_eq!(Config::from_vars(&parse(&edited)).unwrap().profiles.len(), 2);
    }

    #[test]
    fn debug_output_hides_secrets() {
        let c = Config::from_vars(&vars()).unwrap();
        let out = format!("{:?} {:?}", c.profiles, c.api_keys);
        assert!(!out.contains("abcdefgh") && !out.contains("012345"), "{out}");
    }
}
