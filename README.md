# paperjet

A small server that sends email through one or more Gmail accounts. Your apps call its REST API with a **profile**
(which Gmail account), a **template**, and a list of **recipients**. Each person gets a separate mail with their own
values filled in.

## Start

You need [Rust](https://rustup.rs) 1.89 or newer. There is no database to install: paperjet creates one file, `data/paperjet.db`.

```bash
cp .env.example .env
```

Edit `.env`, then:

```bash
cargo run --release
```

Open <http://127.0.0.1:4000/swagger-ui> to see and try the API. Run it from this folder, so it finds `.env` and `templates/`.

### Gmail app password

1. Turn on **2-Step Verification** in the Google account.
2. Open <https://myaccount.google.com/apppasswords> and create a password.
3. Put the 16 letters in `PROFILE_<NAME>_APP_PASSWORD`, in quotes.

Some Google Workspace administrators switch app passwords off.

### API keys

Make each one with:

```bash
openssl rand -hex 32
```

## Settings

`<NAME>` is a name from `PROFILES` or `API_KEYS`, in capitals. Restart after a change.

| Setting | Meaning | If left out |
|---|---|---|
| `HOST`, `PORT` | Where the server listens | `127.0.0.1`, `4000` |
| `DATABASE_PATH` | The queue and history file | `data/paperjet.db` |
| `TEMPLATES_DIR` | The templates folder | `templates` |
| `SEND_DELAY_MS` | Pause between two mails of one account | `1000` |
| `PROFILES` | Your names for the Gmail accounts | required |
| `PROFILE_<NAME>_EMAIL` | The Gmail address | required |
| `PROFILE_<NAME>_APP_PASSWORD` | Its app password | required |
| `PROFILE_<NAME>_FROM_NAME` | The sender name people see | required |
| `PROFILE_<NAME>_DAILY_LIMIT` | Most addresses in 24 hours, CC and BCC included | `450` |
| `API_KEYS` | Your names for the apps | required |
| `API_KEY_<NAME>` | That app's secret, 32 characters or more | required |
| `API_KEY_<NAME>_PROFILES` | The profiles that app may use | required |

## Send mail

```bash
curl -X POST http://127.0.0.1:4000/api/v1/emails \
  -H "x-api-key: YOUR_KEY" -H "content-type: application/json" \
  -d '{
    "profile": "laundry",
    "template": "welcome",
    "data": { "company": "Laundry" },
    "recipients": [
      { "email": "asha@example.com", "data": { "name": "Asha" } },
      { "email": "babu@example.com", "data": { "name": "Babu" }, "cc": ["boss@example.com"] }
    ]
  }'
```

The answer has a `batch_id`. Mail goes out in the background; ask for the result with `GET /api/v1/batches/{batch_id}`.

| Field | Meaning |
|---|---|
| `profile`, `template` | Required |
| `data` | Values for everyone |
| `recipients[]` | 1 to 1000. Each has `email`, and optionally `data` (wins over the shared one), `cc`, `bcc` |
| `reply_to` | Optional address for replies |
| `send_at` | Optional time with zone, such as `2027-01-05T09:00:00+06:00` |
| `attachments[]` | Optional `file_name`, `content_type`, `content_base64`. 18 MB together |

If anything is wrong, such as a missing value for one person, the whole request is refused and **nothing** is sent.

Send an `Idempotency-Key` header with a text unique to that send (an order number, for example). If your app repeats
the call after a timeout, nobody is mailed twice.

## All calls

| Call | Purpose |
|---|---|
| `POST /api/v1/emails` | Queue mail |
| `POST /api/v1/emails/preview` | Show the finished mail without sending (`template`, `data`) |
| `GET /api/v1/batches/{id}` | Status of every mail |
| `POST /api/v1/batches/{id}/cancel` | Cancel what is not sent yet |
| `POST /api/v1/batches/{id}/retry` | Send failed and interrupted mails again |
| `GET /api/v1/profiles` | Your profiles, with today's use and any pause |
| `GET /api/v1/templates` | Template names |
| `GET /health` | Is the server working? No key needed |

Errors look like `{"error": {"code": "invalid_request", "message": "..."}}`.

## Templates

A template is a folder. Add or edit one and it works at once, without a restart.
Each project keeps its templates in its own folder, and the name includes it:

```text
templates/<project>/<template>/subject.txt   required, one line
templates/<project>/<template>/body.html     required
templates/<project>/<template>/body.txt      optional plain-text version
```

For example `templates/laundry/order_ready/` is the template `"laundry/order_ready"`. The older templates
directly in `templates/` (`welcome`, `invoice`) keep their plain names. `templates/layouts/` is shared design,
not a project.

```html
<p>Hi {{ name }}</p>
{% if login_url %}<a href="{{ login_url }}">Sign in</a>{% endif %}
{% for item in items %}<li>{{ item.name }}: {{ item.price }}</li>{% endfor %}
```

A value that is printed must be in the request. Use `{% if value %}` for optional ones. `templates/layouts/base.html`
holds the shared design. The full language is described in the [minijinja docs](https://docs.rs/minijinja/latest/minijinja/syntax/).

## What each status means

| Status | Meaning |
|---|---|
| `queued` | Waiting: for its turn, its time, a retry, or the daily limit |
| `sending` | Being sent now |
| `sent` | Gmail accepted it. A later bounce arrives in that Gmail inbox, not here |
| `failed` | Refused, or still failing after 3 retries (1, 5 and 30 minutes apart) |
| `cancelled` | You cancelled it |
| `interrupted` | The connection or server stopped while sending. It may have arrived, so it is not sent again unless you call `retry` |

If Gmail cannot be reached, that profile pauses for a minute; if it refuses the login, for 15 minutes; if Gmail's own
limit is reached, for an hour. Its mail
stays queued, and `GET /api/v1/profiles` shows the reason.

## Good to know

- Run one paperjet per database file. A second one refuses to start.
- To reach it from other machines, put it behind HTTPS (nginx or Caddy). Otherwise API keys travel unprotected.
- The database keeps the text of every mail and attachment, and is not cleaned automatically.
- `*.lock` is git-ignored, so `Cargo.lock` is not saved and a fresh build may use newer library versions.

## Tests

```bash
cargo test
```

They use a fake mail server on your computer. No real mail is sent.
