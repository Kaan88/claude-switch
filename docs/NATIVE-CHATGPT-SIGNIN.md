# ChatGPT sign-in for the native agent (roadmap M4 A7 to A9)

Step A7, checked 2026-12-19 against OpenAI's own developer docs: **open to Switch.**

## Who may use it

OpenAI's cookbook article for open-source apps says ChatGPT plan usage "is available to open-source
projects, personal projects that run locally" (and selected private apps), and that "If you're
building a paid or remotely hosted app, join the waitlist to request access". Switch is open source
(MIT, public on GitHub), runs on the user's own computer and charges nothing, so it needs no waitlist
and no client id from OpenAI. Identity-only sign-in (without plan usage) is for selected commercial
partners and is not what Switch needs.

Eligible plans: ChatGPT Plus and Pro. On Plus, the five-hour limit is shared with every other app
that uses the plan; on Pro it does not apply. The user sees and manages each app at
`https://chatgpt.com/settings/usage`; Switch shows a "Manage usage" link there.

## How it works (for A8 and A9)

- **Registration is dynamic.** A first sign-in sends `client_id=dynamic_agent_client`, an
  `agent_name_hint` ("Claude Switch") and a stable opaque `ext_agent_host_id`
  (`urn:uuid:…` is accepted; never an email or user id). OpenAI issues a `client_id` bound to the
  user and workspace; Switch keeps it with the tokens and uses it from then on. No secret, no API key.
- **OAuth with PKCE** and a loopback callback; fresh state, nonce and PKCE each time. The redirect is
  `http://127.0.0.1:<port>/auth/callback`: any free port, never `localhost`, and always the same path.
  Scopes: `openid profile email`, `offline_access`, `resource.invoke` and
  `chatgpt.tokens.use.direct` (plan usage; check it is in the granted scopes before sending any
  request). Resource: `https://api.openai.com/v1`.
  The authorize and revocation endpoints come from
  `https://auth.openai.com/.well-known/openid-configuration`; tokens from
  `https://auth.openai.com/api/accounts/oauth/token`.
- **Refresh:** form POST with `grant_type=refresh_token`, the issued `client_id`, the saved
  `refresh_token` and `resource`; no `scope`. One refresh at a time per session, since the refresh
  token rotates.
- **Sign out:** revoke the refresh token (`token`, `token_type_hint=refresh_token`, `client_id`).
- **Requests:** `POST https://api.openai.com/v1/responses` with `Authorization: Bearer <access token>`,
  `store: false`, `stream: true`, the whole context in `input` every time, and the system prompt
  as `instructions` or a developer message (a `system` message item is refused).
- **Models:** `GET https://api.openai.com/v1/models` answers `{"models": [{"slug", "display_name",
  "visibility"}]}` with this token, not the usual `data`; only `visibility: "list"` is to be shown.
- **Storage:** access, refresh and ID tokens stay in the system's credential store (plan decision
  D4), never in `config.json`, logs, URLs or tab rows.

## Built (A8, A9)

- `crates/agent/src/chatgpt.rs`: discovery, the sign-in with PKCE and a loopback listener on
  `127.0.0.1` (path `/auth/callback`), the code exchange, refresh, revoke, and `Signed`, which gives
  each request a fresh access token.
- `bins/claude-switch/src/chatgpt_login.rs`: the grant and the sign-in server's addresses in the
  credential store, in pieces of at most 2000 bytes (Windows keeps at most 2560 in one credential).
- Settings › Native agent: "Sign in with ChatGPT", then per endpoint Sign in again, Sign out (which
  also ends the sign-in at OpenAI) and Open (ChatGPT's usage page).

## Checking it against OpenAI

`cargo run -p claude-switch-agent --example chatgpt_signin` opens the sign-in (press Allow), then runs
two turns with a tool, compares what OpenAI caches of a system text sent as `instructions` and as a
developer message, forces a refresh, and always revokes the sign-in at the end. It prints one line a
step, keeps the tokens in memory and saves nothing. Options: `--model <id>`, `--port <n>`,
`--localhost`, `--no-browser`. Each run registers Switch anew at OpenAI; the entry can be removed in
ChatGPT's settings.

Not done here: the private ChatGPT backend that some tools call is banned by OpenAI and Switch never
uses it.

## Sources

- https://developers.openai.com/cookbook/articles/sign-in-with-chatgpt
- https://developers.openai.com/siwc/token-sharing-open-source (its pages "Sign in", "Models and
  inference" and "Preview limitations" hold the details above)
- https://developers.openai.com/siwc/llms-full.txt
