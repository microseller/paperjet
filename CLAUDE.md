# paperjet: guide for Claude Code

paperjet is a small Rust server that sends email through Gmail accounts. Other projects call its REST API with a
**profile** (which Gmail account), a **template** (a folder in this project) and **recipients**.

- **Working in another project** that needs to send email? Read Parts 1 to 3.
- **Changing paperjet itself?** Read Part 4.

Never print, copy or commit the values in `.env`. It holds Gmail app passwords and API keys.

---

## Part 1: Call the API from another project

### Connection

Keep these in the calling project's own settings, never in its source code:

```env
PAPERJET_URL=http://127.0.0.1:4000
PAPERJET_API_KEY=<ask the user for this app's key>
PAPERJET_PROFILE=microseller
```

- Call paperjet from the **backend only**. A key in a browser or mobile app is public.
- Send the key in the `x-api-key` header. A key works only with the profiles listed for it.
- If the project has no key yet, ask the user to add an app in paperjet's `.env` (see Part 4) and restart it.

### Send: `POST /api/v1/emails`

```json
{
  "profile": "microseller",
  "template": "welcome",
  "data": { "company": "MicroSeller" },
  "recipients": [
    { "email": "asha@example.com", "data": { "name": "Asha" } },
    { "email": "babu@example.com", "data": { "name": "Babu" }, "cc": ["boss@example.com"], "bcc": [] }
  ],
  "reply_to": "help@example.com",
  "send_at": "2027-01-05T09:00:00+06:00",
  "attachments": [
    { "file_name": "guide.pdf", "content_type": "application/pdf", "content_base64": "JVBERi0..." }
  ]
}
```

| Field | Required | Rules |
|---|---|---|
| `profile` | yes | One your key may use |
| `template` | yes | A name from `GET /api/v1/templates`, e.g. `laundry/order_ready` |
| `data` | no | Values shared by all recipients |
| `recipients` | yes | 1 to 1000, no address twice. Each person gets a separate mail and cannot see the others |
| `recipients[].email` | yes | A plain address: `a@b.com`, not `Name <a@b.com>` |
| `recipients[].data` | no | Values for this person. A key here replaces the same key in the shared `data` |
| `recipients[].cc`, `.bcc` | no | At most 50 together, per recipient |
| `reply_to` | no | One plain address |
| `send_at` | no | Time **with** zone, at most a year ahead. Omit to send now |
| `attachments` | no | Standard base64, 18 MB together before encoding. Every recipient gets them |

Unknown fields are refused, so do not add extra ones.

Answer, `202`:

```json
{ "batch_id": "a1a5cb2d-1b74-409a-acce-7f68496d927c", "queued": 2, "duplicate": false }
```

**`202` means queued, not delivered.** Save `batch_id` if the project needs the result. If anything is wrong, the whole
request is refused and nothing is sent.

### Avoid sending twice

Send an `Idempotency-Key` header with a text that is the same each time the *same* mail is requested, such as
`invoice-1042`. After a timeout, repeat the call with the same key and body: the first batch comes back with
`"duplicate": true`. Do not use a random value for each attempt; that defeats it.

### Other calls

| Call | Purpose |
|---|---|
| `POST /api/v1/emails/preview` | Body `{"template", "data"}`. Returns `subject`, `html`, `text`. Sends nothing |
| `GET /api/v1/batches/{batch_id}` | `counts` per status, and `emails[]` with `email`, `status`, `attempts`, `sent_at`, `error` |
| `POST /api/v1/batches/{batch_id}/cancel` | Cancels what is still queued. Returns `{"changed": n}` |
| `POST /api/v1/batches/{batch_id}/retry` | Queues `failed` and `interrupted` mails again. Returns `{"changed": n}` |
| `GET /api/v1/profiles` | Limit, use in the last 24 hours, waiting mails, and any pause with its reason |
| `GET /api/v1/templates` | A list of template names |
| `GET /health` | No key needed |

Interactive page: `/swagger-ui`. OpenAPI file: `/api-docs/openapi.json`.

### Mail statuses

| Status | Meaning | Finished? |
|---|---|---|
| `queued` | Waiting for its turn, its `send_at`, a retry or the daily limit | no |
| `sending` | Being sent now | no |
| `sent` | Gmail accepted it. Later bounces are not reported | yes |
| `failed` | Refused, or still failing after the retries. See `error` | yes |
| `cancelled` | Cancelled by a call | yes |
| `interrupted` | The connection broke while sending. **It may have arrived**, so retry only if a second copy is acceptable | yes |

There is no webhook. To follow a batch, ask every few seconds at most, and stop when nothing is `queued` or `sending`.

### Errors

```json
{ "error": { "code": "invalid_request", "message": "recipients[1]: missing value 'name' (welcome/subject.txt line 1)" } }
```

Decide by `code`, never by `message`.

| Status | `code` | What to do |
|---|---|---|
| 400 | `invalid_request` | Fix the request. Do not retry it unchanged |
| 401 | `unauthorized` | The key is missing or wrong |
| 403 | `profile_not_allowed` | This key may not use that profile |
| 404 | `template_not_found`, `not_found` | Wrong template name; or a batch that is unknown or belongs to another app |
| 409 | `idempotency_key_reused` | The same key was used with a different body |
| 413 | `body_too_large` | Smaller attachments. The connection may also simply close |
| 500 | `internal_error`, `broken_template` | paperjet's own fault, or a mistake in a template file |

### Example

```js
async function sendMail({ template, recipients, data = {}, idempotencyKey }) {
  const res = await fetch(`${process.env.PAPERJET_URL}/api/v1/emails`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-api-key": process.env.PAPERJET_API_KEY,
      ...(idempotencyKey && { "idempotency-key": idempotencyKey }),
    },
    body: JSON.stringify({ profile: process.env.PAPERJET_PROFILE, template, data, recipients }),
    signal: AbortSignal.timeout(15000),
  });
  const body = await res.json();
  if (!res.ok) throw new Error(`paperjet ${res.status} ${body.error?.code}: ${body.error?.message}`);
  return body.batch_id;
}
```

---

## Part 2: Make a template for another project

A template is a folder **in this project**. It works as soon as it is saved, with no restart or code change.
Each project has its own folder, and the template's name includes it:

```text
templates/<project>/<template>/subject.txt   required, one line
templates/<project>/<template>/body.html     required
templates/<project>/<template>/body.txt      plain-text version; optional but recommended
```

`templates/laundry/order_ready/` is the template `"laundry/order_ready"`. Only one folder level: no
`a/b/c`. `templates/layouts/` is shared design, never a project. `welcome` and `invoice` are older templates
directly in `templates/` and keep their plain names.

| Project folder | Used by |
|---|---|
| `templates/laundry/` | Laundry ERP (laundry-core): sign-in codes, password setup, order and payment mail, shop messages |

### Rules

1. **Name:** put it in the project's folder, as templates are shared by all apps: `templates/microseller/order_confirmed/`
   is `microseller/order_confirmed`. Folder names use letters, digits, `-` and `_` only. Do not change another
   project's folder, or `layouts/base.html`, which every template uses.
2. **Values:** `snake_case` names. The caller sends them in `data`.
3. **Every printed value must be sent**, or the request is refused. For an optional one, wrap it in `{% if value %}` or
   write `{{ value | default("text") }}`.
4. **Format values in the calling project.** Send `"৳1,250.00"` and `"5 January 2027"`, not `1250` and an ISO date.
5. **Do not use `| safe`** on anything a person typed. Values in `body.html` are escaped automatically.
6. **HTML for email is old-fashioned:** tables for layout, inline `style="..."`, at most 600px wide. No JavaScript, no
   `<style>` or external CSS, no flex or grid.
7. **Images and links** need full `https://` addresses.
8. **`body.txt`** says the same as the HTML and repeats every link in full.

### Example: `microseller/order_confirmed`

`subject.txt`

```jinja
Order {{ order_no }} is confirmed
```

`body.html`

```jinja
{% extends "layouts/base.html" %}
{% block content %}
<h1 style="font-size:22px;margin:0 0 16px;">Thank you, {{ name }}</h1>
<p>Your order <strong>{{ order_no }}</strong> is confirmed.</p>
<table width="100%" cellpadding="8" cellspacing="0" style="border-collapse:collapse;">
  {% for item in items %}
  <tr style="border-top:1px solid #e4e7eb;">
    <td>{{ item.name }} x {{ item.qty }}</td>
    <td align="right">{{ item.price }}</td>
  </tr>
  {% endfor %}
  <tr style="border-top:2px solid #1f2933;">
    <td><strong>Total</strong></td>
    <td align="right"><strong>{{ total }}</strong></td>
  </tr>
</table>
{% if track_url %}
<p style="margin:24px 0;">
  <a href="{{ track_url }}" style="background:#1f6feb;color:#ffffff;padding:12px 20px;border-radius:6px;text-decoration:none;">Track your order</a>
</p>
{% endif %}
<p>Questions? Write to {{ support_email | default("our support team") }}.</p>
{% endblock %}
```

`body.txt`

```jinja
Thank you, {{ name }}

Your order {{ order_no }} is confirmed.
{% for item in items %}
- {{ item.name }} x {{ item.qty }}: {{ item.price }}
{%- endfor %}

Total: {{ total }}
{% if track_url %}
Track your order: {{ track_url }}
{% endif %}
Questions? Write to {{ support_email | default("our support team") }}.
```

`data`

```json
{
  "name": "Asha",
  "order_no": "MS-1042",
  "items": [{ "name": "Blue shirt", "qty": 2, "price": "৳1,200" }],
  "total": "৳1,200",
  "track_url": "https://example.com/orders/MS-1042"
}
```

The language is Jinja; every feature is in the [minijinja syntax docs](https://docs.rs/minijinja/2/minijinja/syntax/).

### Check it before use

Call `POST /api/v1/emails/preview` twice: with all values, and with only the required ones. Read the `subject`, `html`
and `text`. Preview sends nothing. Then tell the user which values are required and which are optional.

**Never send a real mail to test, unless the user asks and gives the address.** Mail cannot be taken back.

---

## Part 3: Limits to design around

- **Daily limit:** each profile sends to about 450 addresses in 24 hours (CC and BCC count). The rest waits in the
  queue, so 1000 recipients take about 3 days. Tell the user before building bulk sending.
- **Speed:** about one mail per second for each profile.
- **Urgent mail** such as login codes waits behind bulk mail of the same profile. Give it a separate profile.
- **Pauses:** Gmail refusing the login, or its own limit being reached, pauses a profile for 15 or 60 minutes. Mail waits.
- **No unsubscribe feature.** Marketing mail needs a working unsubscribe link and a list of people who left, kept by the
  calling project.
- **Stored text:** paperjet keeps every mail and attachment. Do not send passwords or card numbers.
- If paperjet cannot be reached, the calling project must not lose its own work: save the order, log the mail failure and
  try again later with the same `Idempotency-Key`.

---

## Part 4: Work on paperjet itself

```bash
cargo run --release                          # http://127.0.0.1:4000
cargo test                                   # fake mail server, sends nothing real
cargo clippy --all-targets -- -D warnings
```

| File | Holds |
|---|---|
| `src/main.rs` | Start, single-copy lock, clean stop |
| `src/config.rs` | Reads and checks `.env` |
| `src/auth.rs` | `x-api-key` check |
| `src/api/` | Routes, and request and answer types |
| `src/templates.rs` | Finds (`name` or `project/name`), loads and renders templates |
| `src/store.rs` | All SQL (SQLite) |
| `src/mailer.rs` | Builds a mail, sends it, sorts Gmail's answers |
| `src/worker.rs` | One queue worker per profile: limits, retries, pauses |
| `tests/end_to_end.rs` | The whole server against a fake mail server |

**Add a profile or app** in `.env`, then restart: put its name in `PROFILES` or `API_KEYS`, and add its
`PROFILE_<NAME>_...` or `API_KEY_<NAME>` and `API_KEY_<NAME>_PROFILES` lines. `.env.example` shows all of them.

Rules to keep:

- A mail that may already have been delivered becomes `interrupted` and is never resent automatically.
- Connect and log in before sending: only then is a connection fault known to mean "not sent".
- Check and render the whole request before saving anything.
- Never log app passwords, API keys, addresses, template values or mail text.
- Never edit a migration that has run; add a new file in `migrations/`.
- Keep `[profile.release.build-override]` in `Cargo.toml`: without it the release build fails on macOS.
- When the API changes, update this file and `README.md` in the same change.
