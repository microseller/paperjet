//! The real API, database and workers against a fake mail server, so no real
//! mail is ever sent.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{Router, body::Body, http::{Request, StatusCode}};
use base64::{Engine, engine::general_purpose::STANDARD};
use http_body_util::BodyExt;
use paperjet::{
    api::{self, AppState}, config::Config, store::{Claim, Store}, templates::Templates,
    worker::{self, Signals},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::watch,
};
use tower::ServiceExt;

const LAUNDRY: &str = "laundry-key-0123456789abcdef0123456789";
const SHOP: &str = "shop-key-0123456789abcdef0123456789abcd";

// ---------- fake mail server ----------

#[derive(Clone, Debug)]
struct Mail {
    login: String,
    rcpt: Vec<String>,
    data: String,
}

#[derive(Clone, Default)]
struct Smtp {
    mails: Arc<Mutex<Vec<Mail>>>,
    /// Behaviour per address: "reject", "busy" (always), "busy_once", "drop", "quota".
    rules: Arc<Mutex<HashMap<String, &'static str>>>,
    refuse_login: Arc<Mutex<bool>>,
    logins: Arc<Mutex<u32>>,
    down: Arc<Mutex<bool>>,
}

impl Smtp {
    async fn start() -> (Self, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let smtp = Self::default();
        let server = smtp.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let s = server.clone();
                tokio::spawn(async move { s.talk(stream).await });
            }
        });
        (smtp, port)
    }

    fn rule(&self, address: &str, rule: &'static str) {
        self.rules.lock().unwrap().insert(address.into(), rule);
    }

    fn mails(&self) -> Vec<Mail> {
        self.mails.lock().unwrap().clone()
    }

    async fn talk(&self, stream: TcpStream) -> Option<()> {
        if *self.down.lock().unwrap() {
            return None;
        }
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        write.write_all(b"220 fake\r\n").await.ok()?;
        let (mut login, mut rcpt) = (String::new(), Vec::<String>::new());
        while let Some(line) = lines.next_line().await.ok()? {
            let upper = line.to_uppercase();
            let reply = if upper.starts_with("EHLO") {
                "250-fake\r\n250-8BITMIME\r\n250 AUTH PLAIN\r\n"
            } else if upper.starts_with("AUTH PLAIN") {
                *self.logins.lock().unwrap() += 1;
                let decoded = STANDARD.decode(line.split(' ').next_back()?).ok()?;
                login = String::from_utf8(decoded).ok()?.replace('\0', "|");
                if *self.refuse_login.lock().unwrap() {
                    "535 5.7.8 Username and Password not accepted\r\n"
                } else {
                    "235 ok\r\n"
                }
            } else if upper.starts_with("MAIL FROM") {
                rcpt.clear();
                "250 ok\r\n"
            } else if upper.starts_with("RCPT TO") {
                let address = line.split(['<', '>']).nth(1)?.to_string();
                let rule = {
                    let mut rules = self.rules.lock().unwrap();
                    let rule = rules.get(&address).copied();
                    if rule == Some("busy_once") {
                        rules.remove(&address);
                    }
                    rule
                };
                rcpt.push(address);
                match rule {
                    Some("reject") => "550 5.1.1 no such user\r\n",
                    Some("busy" | "busy_once") => "451 4.3.0 try later\r\n",
                    Some("quota") => "550 5.4.5 Daily user sending limit exceeded\r\n",
                    _ => "250 ok\r\n",
                }
            } else if upper == "DATA" {
                write.write_all(b"354 go\r\n").await.ok()?;
                let mut data = String::new();
                while let Some(l) = lines.next_line().await.ok()? {
                    if l == "." {
                        break;
                    }
                    data.push_str(&l);
                    data.push('\n');
                }
                self.mails.lock().unwrap().push(Mail { login: login.clone(), rcpt: rcpt.clone(), data });
                let drop = rcpt.iter().any(|r| self.rules.lock().unwrap().get(r) == Some(&"drop"));
                if drop {
                    return None;
                }
                "250 ok\r\n"
            } else {
                "250 ok\r\n"
            };
            write.write_all(reply.as_bytes()).await.ok()?;
        }
        Some(())
    }
}

// ---------- paperjet under test ----------

struct App {
    router: Router,
    smtp: Smtp,
    store: Store,
    stop: watch::Sender<bool>,
    _dir: tempfile::TempDir,
}

async fn app() -> App {
    app_with(&[], |_| {}).await
}

async fn app_with(extra: &[(&str, &str)], change: impl FnOnce(&mut Config)) -> App {
    let (smtp, port) = Smtp::start().await;
    let dir = tempfile::tempdir().unwrap();
    let port = port.to_string();
    let mut vars: HashMap<String, String> = [
        ("PROFILES", "laundry,microseller"),
        ("PROFILE_LAUNDRY_EMAIL", "laundry@send.test"),
        ("PROFILE_LAUNDRY_APP_PASSWORD", "aaaa bbbb cccc dddd"),
        ("PROFILE_LAUNDRY_FROM_NAME", "Laundry"),
        ("PROFILE_MICROSELLER_EMAIL", "micro@send.test"),
        ("PROFILE_MICROSELLER_APP_PASSWORD", "eeee ffff gggg hhhh"),
        ("PROFILE_MICROSELLER_FROM_NAME", "MicroSeller"),
        ("API_KEYS", "laundry_app,shop"),
        ("API_KEY_LAUNDRY_APP", LAUNDRY),
        ("API_KEY_LAUNDRY_APP_PROFILES", "laundry"),
        ("API_KEY_SHOP", SHOP),
        ("API_KEY_SHOP_PROFILES", "laundry,microseller"),
        ("SMTP_HOST", "127.0.0.1"),
        ("SMTP_PORT", &port),
        ("SMTP_TLS", "off"),
        ("SEND_DELAY_MS", "0"),
    ]
    .iter()
    .chain(extra)
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    vars.insert("DATABASE_PATH".into(), dir.path().join("test.db").display().to_string());
    let mut config = Config::from_vars(&vars).unwrap();
    config.sending.poll = Duration::from_millis(20);
    config.sending.retry_delays = vec![Duration::from_millis(30); 2];
    change(&mut config);

    let store = Store::open(&config.database_path).await.unwrap();
    let signals = Signals::default();
    let (stop, stopped) = watch::channel(false);
    worker::start(&config, &store, &signals, &stopped).unwrap();
    let router = api::router(AppState {
        config: Arc::new(config),
        store: store.clone(),
        templates: Templates::new("templates"),
        signals,
    });
    App { router, smtp, store, stop, _dir: dir }
}

impl App {
    async fn call(&self, method: &str, path: &str, key: Option<&str>, idem: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
        let mut r = Request::builder().method(method).uri(path).header("content-type", "application/json");
        if let Some(k) = key { r = r.header("x-api-key", k); }
        if let Some(k) = idem { r = r.header("idempotency-key", k); }
        let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
        let response = self.router.clone().oneshot(r.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn send(&self, body: Value) -> String {
        let (status, v) = self.call("POST", "/api/v1/emails", Some(LAUNDRY), None, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{v}");
        v["batch_id"].as_str().unwrap().to_string()
    }

    async fn refused(&self, body: Value) -> (StatusCode, String) {
        let (status, v) = self.call("POST", "/api/v1/emails", Some(LAUNDRY), None, Some(body)).await;
        assert!(v["batch_id"].is_null(), "should be refused: {v}");
        (status, v["error"]["message"].as_str().unwrap_or_default().to_string())
    }

    async fn batch(&self, id: &str) -> Value {
        let (status, v) = self.call("GET", &format!("/api/v1/batches/{id}"), Some(LAUNDRY), None, None).await;
        assert_eq!(status, StatusCode::OK);
        v
    }

    async fn until(&self, id: &str, counts: Value) -> Value {
        for _ in 0..200 {
            let b = self.batch(id).await;
            if b["counts"] == counts { return b; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never became {counts}: {}", self.batch(id).await);
    }

    async fn laundry(&self) -> Value {
        self.call("GET", "/api/v1/profiles", Some(LAUNDRY), None, None).await.1[0].clone()
    }
}

fn mail_to(addresses: &[&str]) -> Value {
    let recipients: Vec<_> = addresses.iter().map(|a| json!({"email": a, "data": {"name": a}})).collect();
    json!({"profile": "laundry", "template": "welcome", "data": {"company": "ACME"}, "recipients": recipients})
}

const SOON: Duration = Duration::from_millis(250);

// ---------- tests ----------

#[tokio::test]
async fn each_recipient_gets_a_separate_mail_with_their_own_values() {
    let app = app().await;
    let id = app.send(json!({
        "profile": "laundry", "template": "welcome",
        "data": {"company": "ACME", "name": "Friend"},
        "recipients": [{"email": "asha@x.test", "data": {"name": "Asha"}}, {"email": "b@x.test"}],
        "reply_to": "help@x.test"
    })).await;
    let b = app.until(&id, json!({"sent": 2})).await;
    assert!(b["emails"][0]["sent_at"].is_string());

    let mails = app.smtp.mails();
    assert_eq!(mails.len(), 2);
    assert_eq!(mails[0].rcpt, ["asha@x.test"]);
    assert_eq!(mails[1].rcpt, ["b@x.test"]);
    assert_eq!(mails[0].login, "|laundry@send.test|aaaabbbbccccdddd");
    assert!(mails[0].data.contains("Subject: Welcome to ACME, Asha!"), "{}", mails[0].data);
    assert!(mails[1].data.contains("Subject: Welcome to ACME, Friend!"));
    assert!(mails[0].data.contains("Reply-To: help@x.test"));
    assert!(mails[0].data.contains("From: Laundry <laundry@send.test>") || mails[0].data.contains("From: \"Laundry\" <laundry@send.test>"));
    assert!(!mails[0].data.contains("b@x.test"), "recipients must not see each other");
}

#[tokio::test]
async fn cc_is_shown_and_bcc_is_hidden() {
    let app = app().await;
    let id = app.send(json!({
        "profile": "laundry", "template": "welcome", "data": {"company": "A", "name": "B"},
        "recipients": [{"email": "a@x.test", "cc": ["cc@x.test"], "bcc": ["secret@x.test"]}]
    })).await;
    app.until(&id, json!({"sent": 1})).await;
    let m = &app.smtp.mails()[0];
    assert_eq!(m.rcpt, ["a@x.test", "cc@x.test", "secret@x.test"]);
    assert!(m.data.contains("Cc: cc@x.test") && !m.data.contains("secret@x.test"));
    assert_eq!(app.laundry().await["used_last_24h"], 3, "every address counts");
}

#[tokio::test]
async fn attachments_arrive_whole() {
    let app = app().await;
    let mut body = mail_to(&["a@x.test", "b@x.test"]);
    let file = STANDARD.encode([0u8, 255, 200, 13, 10, 0, 128, 7]);
    body["attachments"] = json!([{"file_name": "note.txt", "content_type": "application/pdf", "content_base64": file}]);
    let id = app.send(body).await;
    app.until(&id, json!({"sent": 2})).await;
    for m in app.smtp.mails() {
        assert!(m.data.contains("note.txt") && m.data.contains("application/pdf"), "{}", m.data);
        assert!(m.data.contains(&file));
    }
}

#[tokio::test]
async fn keys_open_only_their_own_doors() {
    let app = app().await;
    for key in [None, Some("wrong"), Some("")] {
        for (method, path) in [("POST", "/api/v1/emails"), ("POST", "/api/v1/emails/preview"), ("GET", "/api/v1/profiles"),
            ("GET", "/api/v1/templates"), ("GET", "/api/v1/batches/x"), ("POST", "/api/v1/batches/x/cancel"),
            ("POST", "/api/v1/batches/x/retry")] {
            let (s, v) = app.call(method, path, key, None, None).await;
            assert_eq!((s, &v["error"]["code"]), (StatusCode::UNAUTHORIZED, &json!("unauthorized")), "{method} {path}");
        }
    }
    let mut body = mail_to(&["a@x.test"]);
    body["profile"] = json!("microseller");
    let not_mine = app.refused(body.clone()).await;
    assert_eq!(not_mine.0, StatusCode::FORBIDDEN);
    body["profile"] = json!("nothing");
    assert_eq!(app.refused(body).await.0, StatusCode::FORBIDDEN);

    let (_, mine) = app.call("GET", "/api/v1/profiles", Some(LAUNDRY), None, None).await;
    assert_eq!(mine.as_array().unwrap().len(), 1);
    assert!(!mine.to_string().contains("aaaabbbb"), "no password in answers");

    let id = app.send(mail_to(&["a@x.test"])).await;
    for (method, tail) in [("GET", ""), ("POST", "/cancel"), ("POST", "/retry")] {
        let (s, _) = app.call(method, &format!("/api/v1/batches/{id}{tail}"), Some(SHOP), None, None).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "another app's batch: {method} {tail}");
    }
}

#[tokio::test]
async fn one_mistake_refuses_the_whole_request() {
    let app = app().await;
    let with = |field: &str, value: Value| { let mut b = mail_to(&["a@x.test"]); b[field] = value; b };
    let cases = [
        (json!({"profile": "laundry", "template": "welcome", "data": {"company": "A"},
            "recipients": [{"email": "a@x.test", "data": {"name": "A"}}, {"email": "b@x.test"}]}), "recipients[1]: missing value 'name'"),
        (mail_to(&["a@x.test", "nope"]), "recipients[1].email"),
        (mail_to(&["a@x.test", "A@x.test"]), "listed twice"),
        (mail_to(&[]), "at least one"),
        (with("recipients", json!([{"email": "a@x.test\r\nBcc: z@z.z", "data": {"name": "A"}}])), "recipients[0].email"),
        (with("send_at", json!("2020-01-01T00:00:00Z")), "past"),
        (with("send_on", json!("x")), "send_on"),
        (with("reply_to", json!("x")), "reply_to"),
        (with("attachments", json!([{"file_name": "a", "content_type": "text/plain", "content_base64": "%%"}])), "attachments[0].content_base64"),
        (with("attachments", json!([{"file_name": "../a", "content_type": "text/plain", "content_base64": "aGk="}])), "attachments[0].file_name"),
    ];
    for (body, expected) in cases {
        let (status, message) = app.refused(body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{expected}");
        assert!(message.contains(expected), "wanted '{expected}', got '{message}'");
    }
    assert_eq!(app.refused(with("template", json!("../secret"))).await.0, StatusCode::NOT_FOUND);
    let many: Vec<String> = (0..1001).map(|i| format!("p{i}@x.test")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert!(app.refused(mail_to(&many)).await.1.contains("at most 1000"));
    tokio::time::sleep(SOON).await;
    assert!(app.smtp.mails().is_empty());
}

#[tokio::test]
async fn a_scheduled_mail_waits_for_its_time_and_can_be_cancelled() {
    let app = app().await;
    let at = |ms| json!((chrono::Utc::now() + chrono::TimeDelta::milliseconds(ms)).to_rfc3339());
    let mut soon = mail_to(&["soon@x.test"]);
    soon["send_at"] = at(600);
    let soon = app.send(soon).await;
    let mut later = mail_to(&["later@x.test"]);
    later["send_at"] = at(3_600_000);
    let later = app.send(later).await;

    tokio::time::sleep(SOON).await;
    assert!(app.smtp.mails().is_empty(), "too early");
    app.until(&soon, json!({"sent": 1})).await;

    let (_, v) = app.call("POST", &format!("/api/v1/batches/{later}/cancel"), Some(LAUNDRY), None, None).await;
    assert_eq!(v["changed"], 1);
    app.until(&later, json!({"cancelled": 1})).await;
    assert_eq!(app.smtp.mails().len(), 1);
}

#[tokio::test]
async fn the_daily_limit_holds_mail_back() {
    let app = app_with(&[("PROFILE_LAUNDRY_DAILY_LIMIT", "2")], |_| {}).await;
    let id = app.send(mail_to(&["a@x.test", "b@x.test", "c@x.test"])).await;
    app.until(&id, json!({"sent": 2, "queued": 1})).await;
    tokio::time::sleep(SOON).await;
    assert_eq!(app.smtp.mails().len(), 2);
    let p = app.laundry().await;
    assert_eq!((&p["used_last_24h"], &p["remaining"], &p["waiting"]), (&json!(2), &json!(0), &json!(1)));

    let mut too_big = mail_to(&["d@x.test"]);
    too_big["recipients"][0]["cc"] = json!(["e@x.test", "f@x.test"]);
    assert!(app.refused(too_big).await.1.contains("daily limit"), "could never be sent");
}

#[tokio::test]
async fn faults_are_retried_or_failed_as_they_deserve() {
    let app = app().await;
    app.smtp.rule("gone@x.test", "reject");
    app.smtp.rule("slow@x.test", "busy_once");
    app.smtp.rule("never@x.test", "busy");
    let id = app.send(mail_to(&["gone@x.test", "slow@x.test", "never@x.test", "ok@x.test"])).await;
    let b = app.until(&id, json!({"failed": 2, "sent": 2})).await;
    let e = &b["emails"];
    assert_eq!((&e[0]["status"], &e[0]["attempts"]), (&json!("failed"), &json!(1)));
    assert!(e[0]["error"].as_str().unwrap().contains("no such user"));
    assert_eq!((&e[1]["status"], &e[1]["attempts"]), (&json!("sent"), &json!(2)));
    assert_eq!((&e[2]["status"], &e[2]["attempts"]), (&json!("failed"), &json!(3)));

    app.smtp.rules.lock().unwrap().clear();
    let (_, v) = app.call("POST", &format!("/api/v1/batches/{id}/retry"), Some(LAUNDRY), None, None).await;
    assert_eq!(v["changed"], 2);
    app.until(&id, json!({"sent": 4})).await;
    assert_eq!(app.smtp.mails().len(), 4, "mail already sent is not sent again");
}

#[tokio::test]
async fn a_mail_that_may_have_arrived_is_not_sent_twice() {
    let app = app().await;
    app.smtp.rule("lost@x.test", "drop");
    let id = app.send(mail_to(&["lost@x.test", "ok@x.test"])).await;
    let b = app.until(&id, json!({"interrupted": 1, "sent": 1})).await;
    assert!(b["emails"][0]["error"].as_str().unwrap().contains("may have been delivered"));
    tokio::time::sleep(SOON).await;
    assert_eq!(app.smtp.mails().iter().filter(|m| m.rcpt == ["lost@x.test"]).count(), 1);
}

#[tokio::test]
async fn a_refused_login_pauses_the_profile_and_keeps_the_mail() {
    let app = app_with(&[], |c| c.sending.auth_pause = Duration::from_millis(700)).await;
    *app.smtp.refuse_login.lock().unwrap() = true;
    let id = app.send(mail_to(&["a@x.test", "b@x.test"])).await;
    tokio::time::sleep(SOON).await;
    assert_eq!(app.batch(&id).await["counts"], json!({"queued": 2}));
    assert!(app.laundry().await["paused_reason"].as_str().unwrap().contains("login"));
    assert_eq!(*app.smtp.logins.lock().unwrap(), 1, "must not keep trying a bad password");

    // The other account is not held up.
    let mut other = mail_to(&["c@x.test"]);
    other["profile"] = json!("microseller");
    *app.smtp.refuse_login.lock().unwrap() = false;
    let (s, _) = app.call("POST", "/api/v1/emails", Some(SHOP), None, Some(other)).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(app.smtp.mails().iter().any(|m| m.login.contains("micro@")));

    app.until(&id, json!({"sent": 2})).await;
}

#[tokio::test]
async fn a_long_outage_does_not_use_up_the_retries() {
    let app = app_with(&[], |c| c.sending.offline_pause = Duration::from_millis(20)).await;
    *app.smtp.down.lock().unwrap() = true;
    let id = app.send(mail_to(&["a@x.test", "b@x.test"])).await;
    // Far longer than all retry waits together.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let b = app.batch(&id).await;
    assert_eq!((&b["counts"], &b["emails"][0]["attempts"]), (&json!({"queued": 2}), &json!(0)));
    *app.smtp.down.lock().unwrap() = false;
    app.until(&id, json!({"sent": 2})).await;
}

#[tokio::test]
async fn gmails_own_limit_pauses_instead_of_failing() {
    let app = app().await;
    app.smtp.rule("a@x.test", "quota");
    let id = app.send(mail_to(&["a@x.test", "b@x.test"])).await;
    tokio::time::sleep(SOON).await;
    assert_eq!(app.batch(&id).await["counts"], json!({"queued": 2}));
    assert!(app.laundry().await["paused_reason"].as_str().unwrap().contains("limit"));
}

#[tokio::test]
async fn an_idempotency_key_stops_a_second_send() {
    let app = app().await;
    let send = |body: Value, key: &'static str| app.call("POST", "/api/v1/emails", Some(LAUNDRY), Some("order-1").filter(|_| key == "same"), Some(body));
    let (one, two) = tokio::join!(send(mail_to(&["a@x.test"]), "same"), send(mail_to(&["a@x.test"]), "same"));
    assert_eq!((one.0, two.0), (StatusCode::ACCEPTED, StatusCode::ACCEPTED), "{} {}", one.1, two.1);
    assert_eq!(one.1["batch_id"], two.1["batch_id"]);
    assert_ne!(one.1["duplicate"], two.1["duplicate"]);
    let (s, _) = send(mail_to(&["b@x.test"]), "same").await;
    assert_eq!(s, StatusCode::CONFLICT);
    // The key belongs to one app; another app may use the same text.
    let (s, v) = app.call("POST", "/api/v1/emails", Some(SHOP), Some("order-1"), Some(mail_to(&["c@x.test"]))).await;
    assert_eq!((s, &v["duplicate"]), (StatusCode::ACCEPTED, &json!(false)));
    tokio::time::sleep(SOON).await;
    assert_eq!(app.smtp.mails().len(), 2);
}

#[tokio::test]
async fn waiting_mail_survives_a_restart_but_a_cut_off_one_is_not_resent() {
    let app = app_with(&[], |c| c.sending.poll = Duration::from_millis(20)).await;
    app.stop.send(true).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let id = app.send(mail_to(&["a@x.test", "b@x.test"])).await;
    // Take one mail and "crash" before finishing it.
    assert!(matches!(app.store.claim("laundry", 100).await.unwrap(), Claim::Job(_)));

    let reopened = Store::open(&app._dir.path().join("test.db")).await.unwrap();
    assert_eq!(reopened.recover().await.unwrap(), 1);
    let b = app.batch(&id).await;
    assert_eq!(b["counts"], json!({"interrupted": 1, "queued": 1}));
    assert_eq!(app.laundry().await["used_last_24h"], 1, "it may have gone out, so it counts");
}

#[tokio::test]
async fn preview_shows_the_mail_and_sends_nothing() {
    let app = app().await;
    let (s, v) = app.call("POST", "/api/v1/emails/preview", Some(LAUNDRY), None,
        Some(json!({"template": "welcome", "data": {"name": "Asha", "company": "ACME"}}))).await;
    assert_eq!((s, &v["subject"]), (StatusCode::OK, &json!("Welcome to ACME, Asha!")));
    tokio::time::sleep(SOON).await;
    assert!(app.smtp.mails().is_empty());
}

#[tokio::test]
async fn the_open_pages_work_and_unknown_ones_answer_in_our_shape() {
    let app = app().await;
    assert_eq!(app.call("GET", "/health", None, None, None).await.1["status"], "ok");
    let (s, doc) = app.call("GET", "/api-docs/openapi.json", None, None, None).await;
    assert_eq!(s, StatusCode::OK);
    for path in ["/health", "/api/v1/emails", "/api/v1/emails/preview", "/api/v1/batches/{id}", "/api/v1/profiles", "/api/v1/templates"] {
        assert!(doc["paths"][path].is_object(), "{path}");
    }
    let (s, v) = app.call("GET", "/api/v1/nope", Some(LAUNDRY), None, None).await;
    assert_eq!((s, &v["error"]["code"]), (StatusCode::NOT_FOUND, &json!("not_found")));
}
