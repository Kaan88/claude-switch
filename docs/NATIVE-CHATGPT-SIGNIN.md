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
`https://chatgpt.com/settings/usage`; Settings opens that page from "What Switch used of your plan".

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
- **Accounts and workspaces.** [OpenAI’s account guide](https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions)
  binds a registration to one user and workspace. Sign in again uses the issued client ID. Switch adds the optional ID token hint
  only when the whole encoded address stays below 2,080 characters. A browser launch failure
  ends the wait and shows an error without the address.
  Use another account registers anew on the same host. The settings worker verifies the signature against
  the published keys, issuer, audience, expiry, nonce, subject and plan permission before replacing a grant.
  Each endpoint has one active grant. Replacing it with another registration also attempts to revoke the old one.
- **Restoring tabs.** Startup workers share one credential lookup per endpoint. Window actions
  use the cached grant. Opening a tab or switching to a cold account loads it on a worker. During a credential
  replacement or sign-out the endpoint cannot start another request with the old grant.
- **Damaged credentials.** A saved record that cannot be decoded can be replaced after successful
  verification or removed with Sign out. Switch warns that revocation could not be confirmed.
  An error accessing the credential store stops the operation without replacing the record.
- **Sign out.** Stop requests and revoke the latest refresh token (`token`, `token_type_hint=refresh_token`,
  `client_id`). Retry network and server failures before clearing the local tokens. Keep the client and
  subject mapping. If OpenAI does not confirm, tell the user to disconnect the app in ChatGPT Settings.
  The next ordinary sign-in uses dynamic registration. The reason for a workspace refusal after signing out
  has not been reproduced.
- **Requests:** `POST https://api.openai.com/v1/responses` with `Authorization: Bearer <access token>`,
  `store: false`, `stream: true`, the whole context in `input` every time, and the system prompt
  as the first `developer` message. If a model refuses that role, Switch retries with
  `instructions` and keeps using that form for the session. The prompt goes on the wire only.
- **Cache routing:** Signed-in requests send typed input items, `include: ["reasoning.encrypted_content"]`
  and `tool_choice: "auto"`. A hash of the existing session ID supplies `prompt_cache_key`,
  `session-id`, `thread-id` and `x-client-request-id`. Reopening, switching models and compacting
  retain the ID. Child sessions and one-shot requests use distinct IDs. The first `x-codex-turn-state`
  response header is echoed within that turn, including tool and approval continuations. It stays
  in memory and is cleared at turn end, on model or endpoint change, or when the sign-in changes.
  If the endpoint rejects a routing header or field, Switch retries once with the routing
  additions removed and remembers that response for the endpoint during the sign-in.
- **Reasoning replay:** The Responses provider stamps reasoning with an opaque identity for
  the endpoint address and sign-in kind. For ChatGPT sign-in the identity also uses the
  user-and-workspace-bound OAuth registration, so a token refresh keeps the identity. Reasoning
  and its summary stay with that identity. Old shared provider names are excluded from replay,
  and the visible conversation stays in place.
  An API-key replacement keeps the same identity. If the endpoint explicitly rejects replayed
  encrypted reasoning, Switch sends the request once more without it and omits replay for the
  rest of the open session.
- **Models:** `GET https://api.openai.com/v1/models` answers `{"models": [{"slug", "display_name",
  "visibility"}]}` with this token, not the usual `data`; only `visibility: "list"` is to be shown.
  For `service_tiers` see "Fast and Ultrafast".
- **Storage:** access, refresh and ID tokens stay in the system's credential store (plan decision
  D4), never in `config.json`, logs, URLs or tab rows.

## Fast and Ultrafast

Built against a scripted server and a made-up sign-in. The model list was read once with a real
sign-in (2026-12-25), and it names the tiers. **Not tried with a real account:** whether a request
with `service_tier` is accepted and served at that speed, and what it takes from the plan.

**What Codex does** (its source at `f8cc658d`):

- The model list has `service_tiers` for each model, with an `id`, a `name` and a `description`.
  `additional_speed_tiers` is the older field and marked deprecated
  ([openai_models.rs](https://github.com/openai/codex/blob/f8cc658d4616a071489aa0d2d67a04b57cb20412/codex-rs/protocol/src/openai_models.rs)).
- A request has the tier's id in the top-level field `service_tier`
  (`ResponsesApiRequest` in [common.rs](https://github.com/openai/codex/blob/f8cc658d4616a071489aa0d2d67a04b57cb20412/codex-rs/codex-api/src/common.rs),
  filled in by [client.rs](https://github.com/openai/codex/blob/f8cc658d4616a071489aa0d2d67a04b57cb20412/codex-rs/core/src/client.rs)).
  `service_tier_for_request` in openai_models.rs drops a tier the model's list entry does not name, except `flex`.
- Fast is the id `priority`
  ([config_types.rs](https://github.com/openai/codex/blob/f8cc658d4616a071489aa0d2d67a04b57cb20412/codex-rs/protocol/src/config_types.rs)).
- Codex reads its list from its own backend and adds `client_version`
  ([models.rs](https://github.com/openai/codex/blob/f8cc658d4616a071489aa0d2d67a04b57cb20412/codex-rs/codex-api/src/endpoint/models.rs)).

**What the list says.** Switch reads `https://api.openai.com/v1/models` and sends no client version.
Asked that way, each entry of `models` has `service_tiers` (an array of `id`, `name` and `description`),
`additional_speed_tiers` and `default_service_tier` (null for all). Every model to be shown has `priority`
(Fast), described as "2x speed, increased usage", "1.5x speed, increased usage" or only "1.5x speed".
gpt-6.2-sol also has `ultrafast` (Ultrafast). A model without the field gets no version.

**What is not known.** Whether a request may name a tier with this sign-in: OpenAI's
[sign-in model guide](https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference)
does not mention the field. The
[Codex pricing table](https://learn.chatgpt.com/docs/pricing#speed-multipliers) lists Fast at 2× to
2.5× the usual plan usage, depending on the model. Switch shows only the list's own words.

**What Switch does:**

- It offers a version only where the list's `service_tiers` names it, never by a model's name or by
  `additional_speed_tiers`. `auto`, `default`, `flex` and `standard` are not faster and are left out.
- A version is named `gpt-6.2-sol-fast` (`priority`) or by the tier's id, `gpt-6.2-sol-ultrafast`. If the
  list has a model of that very name, the version is written `gpt-6.2-sol (fast)`.
- The request names the real model and adds `service_tier` with the list's id. Nothing else in it changes.
- Window, efforts and pictures are the model's own. A version has no cost estimate, and a chat with a fast
  answer shows its total as incomplete, also after a restart.
- The tiers are saved beside the endpoint's models as `speedTiers`; an empty object means that the list was
  read and names none. An older Switch offers the models alone and leaves `speedTiers` out when it saves its
  native settings. A file without them says nothing of them: a window that already has the tiers keeps them.
  A window started from such a file has none until it reads the list again.
- A chat, a subagent or a history keeps the version as `gpt-6.2-sol?service_tier=priority`, an id no listed model
  has. An older Switch would send that id as a model name, so choose a model there first.
- Before each request Switch checks that the list still names the version. If not, nothing is sent, the
  chat says so, and the picker marks it "not listed". The same goes for Task.
- Switch never picks a version itself. Defaults and the choices for summaries and reviews are models only.
  Titles, summaries, reviews and suggested prompts of a fast chat run on its model at the usual speed. A side
  question (`/btw`) runs at the chat's speed.
- Subagents and workflow agents of a fast chat run on its model at normal speed. They are fast only where the
  Task call, an agent file or a workflow step names a version. A resumed subagent keeps its own version and
  is refused if the list no longer names it, or if the call names another model.
- Endpoints with a key and the gateway send the id as it stands.

To try it: choose a version in the model picker of a signed-in chat, and
compare the time and the plan usage with the same prompt on the model itself.

## Built (A8, A9)

- `crates/agent/src/chatgpt.rs`: discovery, the sign-in with PKCE and a loopback listener on
  `127.0.0.1` (path `/auth/callback`), the code exchange, refresh, revoke, and `Signed`, which gives
  each request a fresh access token.
- `bins/claude-switch/src/chatgpt_login.rs`: the grant and the sign-in server's addresses in the
  credential store, in pieces of at most 2000 bytes (Windows keeps at most 2560 in one credential).
- Settings › Native agent: "Sign in with ChatGPT", then per endpoint Sign in again, Sign out (which
  also ends the sign-in at OpenAI) and Open (ChatGPT's usage page).

## Checking it against OpenAI

`cargo run -p claude-switch-agent --example chatgpt_signin -- --model gpt-6.2-sol` opens the sign-in
(press Allow), then runs two turns with a tool,
forces a refresh, and revokes the sign-in even when a check fails. Ctrl+C, Ctrl+Break and closing
the Windows console request cleanup. Windows gives a closing console a limited cleanup window,
so use Ctrl+C when you can. If the program cannot confirm sign-out, disconnect Claude Switch at
https://chatgpt.com/settings/usage. The grant stays in memory. Each run registers Switch anew.

`--cache-only` drives a native session with an approximately 14,000-token prompt and low reasoning
effort, matching the earlier comparison. The first turn
reads three temporary files in separate steps. The second turn reuses the open session and the
third reopens its temporary transcript. The report gives input and cached tokens for every model
call, with missing usage shown explicitly. The temporary transcript and files are removed.
`--max-input` sets one budget for all model attempts, including retries, with a default of 150,000.
The first attempt reserves one token per two serialized characters. Later attempts reserve the
last reported input plus 15% and an allowance for added characters at the same rate. The check
stops if reported input is missing or the reservation exceeds the remaining budget.
`--pause` controls seconds before each model request in cache mode (default 5).
The other options are `--port <n>`, `--localhost` and `--no-browser`. Manual sign-in puts the
authorization link in a temporary file and removes it after the callback or timeout.

**First run (2026-12-20, gpt-6.2-sol), with the owner:** every step was ok: the sign-in on a free port
of `127.0.0.1`, the scopes `chatgpt.tokens.use.direct email offline_access openid profile
resource.invoke`, 9 models listed (the first gpt-6.3-astra), the Read turn and the second turn, a
refresh (the refresh token was replaced), the revoke, and the old refresh token refused after it.
So OpenAI takes Switch's tools as they are sent, outside any namespace.
Nothing was cached, though: 0 cached tokens for `instructions` (2610, 2627 and 2644 input tokens), for
the developer message (2612, 2629, 2646) and in the two turns (4251 over two calls, then 2176). That
run tried only this one size, so it does not settle which way is cached.

**Owner's longer run (2026-12-20, gpt-6.2-sol, ChatGPT plan):** 293,784 input tokens charged.
Sign-out completed.

| System text and request form | Request 1 | Request 2 | Request 3 |
| --- | ---: | ---: | ---: |
| 2,600, 14,000 and 26,000 tokens as `instructions` | 0% | 0% | 0% |
| 2,600, 14,000 and 26,000 tokens as a plain developer message | 0% | 0% | 0% |
| 14,000 tokens with the Codex request additions | 0% | 99.9% (13,807 / 13,827) | 99.9% (13,824 / 13,844) |

A routing token arrived with the first answer in the last row. The run changed headers and
request fields together, so the effect of each individual addition remains unknown.

**What OpenAI's prompt caching guide says:** from GPT-6.2 on, `instructions` are put after `input`,
beyond what can be cached, and billed in full on every request; a text to be reused belongs in a
developer message at the start of `input`. The minimum eligible prefix varies by model and
`prompt_cache_key` is generally optional from GPT-5.6 on. The first run did not measure a cache
read for the developer message at 2,600 tokens.

OpenCode PR #64542 applies the leading developer form to all models on its OpenAI Responses routes,
including API-key and ChatGPT sign-in, Azure and Cloudflare's OpenAI route. Its OpenAI-compatible
routes and `/responses/compact` retain `instructions`. Switch applies the change only to its
ChatGPT sign-in endpoint.

**Codex source at `07dbaa63`:** a new model turn creates fresh routing state. The first header
is kept for same-turn continuation and discarded on a new turn, auth-owner change or model
fallback. Switch uses that lifetime on the public Responses endpoint above, with Switch's own
sign-in identity.

## Sources

- https://developers.openai.com/cookbook/articles/sign-in-with-chatgpt
- https://developers.openai.com/siwc/token-sharing-open-source (its pages "Sign in", "Models and
  inference" and "Preview limitations" hold the details above)
- https://developers.openai.com/siwc/llms-full.txt
- https://developers.openai.com/api/docs/guides/prompt-caching
- https://github.com/anomalyco/opencode/pull/64542
- https://github.com/openai/codex/blob/07dbaa63b2fbff7a0e8540b8ac07541613435d9f/codex-rs/core/src/client.rs
