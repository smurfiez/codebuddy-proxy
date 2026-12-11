# codebuddy-proxy

A tiny, zero-config **OpenAI-compatible API endpoint** backed by your
[CodeBuddy](https://www.codebuddy.cn) account's models — Hy4 Flash (free),
GLM 5.3, Kimi K3, DeepSeek V4, MiniMax, and the rest of the CodeBuddy catalog.
Written in Rust, one small binary, no API keys to manage. Sister project of
[freepi-proxy](https://github.com/smurfiez/freepi-proxy), same shape.

```
your apps (OpenAI SDK, opencode, curl, …)
        │  OpenAI wire format: /v1/chat/completions, /v1/models
        ▼
   codebuddy-proxy (this crate)
        │  Bearer <CodeBuddy IDE sign-in token>, OpenAI-compatible backend
        ▼
   copilot.tencent.com  ←  your CodeBuddy (CN) account & credits
```

**Features**

- `/v1/chat/completions` — streaming (SSE pass-through) and non-streaming
  (the backend only speaks streaming, so non-stream replies are collected
  from the SSE stream server-side)
- `/v1/models` — live list of the backend's current chat catalog, with each
  model's context/output limits and tool/image support flags
- **Tool calling works** — `tools`/`tool_choice` are forwarded as-is and the
  backend answers with proper OpenAI `tool_calls` (verified end-to-end)
- Real `usage` (token counts, incl. reasoning tokens) in every response
- **Credit/quota visibility** — CN `usage.quota` (used percent + reset time)
  is captured from chat responses into the log line and served at
  `GET /v1/quota` together with the account's `paymentType`; `/v1/models`
  carries each model's credit multiplier (`credits` field)
- Request/reply logging to a file, freepi-proxy style
- Optional bearer auth; loopback by default, LAN-ready
- No subprocesses at runtime (except one `security` keychain lookup per
  token load — cached for 60s, re-read immediately after an upstream 401)

## Requirements

- **Rust 1.75+** (`rustup`) — to build; nothing else at runtime
- **A signed-in CodeBuddy IDE on macOS, Windows, or Linux**: the proxy reads
  the login token from the IDE's VSCode secret storage, decrypted per
  platform using the same scheme Electron's `safeStorage` uses:
  - **macOS** — keychain password (`<App> Safe Storage`) → AES-128-CBC.
    First run may prompt you to allow the read — click **Allow**.
  - **Linux** — libsecret password (`secret-tool`, application = app name,
    schema `chrome_libsecret_os_crypt_password_v2`) → AES-128-CBC, or the
    `peanuts` basic-text fallback when the IDE ran without a secret store.
    Needs a desktop session with a running keyring (gnome-keyring/KeePassXC
    via Secret Service); see Troubleshooting for headless/KWallet notes.
  - **Windows** — AES-256-GCM with the DPAPI-wrapped key from the IDE's
    `Local State` file (unwrapped via PowerShell `ProtectedData`).
- The international CodeBuddy app's storage is read as a fallback when CN
  isn't signed in. `CODEBUDDY_ACCESS_TOKEN` / `CODEBUDDY_TOKEN_FILE`
  (below) bypass IDE storage entirely, anywhere.

> Usage spends **your** CodeBuddy account's credits/quota (the free
> `hy4flash-free` model currently costs 0). Everything that hits the proxy
> counts against the same allowance the IDE uses.

## Quick start

```
git clone <this repo>   # or just cd here
cargo build --release
OPENAI_COMPAT_KEY=<pick-a-secret> ./target/release/codebuddy-proxy
```

Then point any OpenAI client at it:

```
export OPENAI_BASE_URL=http://127.0.0.1:8791/v1
export OPENAI_API_KEY=<pick-a-secret>

curl $OPENAI_BASE_URL/chat/completions \
  -H "Authorization: Bearer $OPENAI_API_KEY" \
  -H 'content-type: application/json' \
  -d '{"model":"hy4flash-free","messages":[{"role":"user","content":"hello"}]}'
```

Or with the OpenAI Python/JS SDKs, set `base_url` / `OPENAI_BASE_URL` the same way.

## Configuration (environment)

| var | default | meaning |
| --- | --- | --- |
| `PORT` | `8791` | listen port |
| `HOST` | `127.0.0.1` | bind address; `0.0.0.0` for LAN |
| `OPENAI_COMPAT_KEY` | *(unset = no auth)* | if set, clients must send `Authorization: Bearer <key>` |
| `MAX_CONCURRENT` | `3` | max in-flight backend calls (proxy self-throttle) |
| `CODEBUDDY_PROXY_LOG` | `codebuddy-proxy.log` | log file path (in the working directory) |
| `CODEBUDDY_ACCESS_TOKEN` | *(unset)* | use this token instead of reading the IDE secret storage |
| `CODEBUDDY_TOKEN_FILE` | *(unset)* | path to a token file (bare token, or JSON with `auth.accessToken` / `accessToken` / `token`); `~/.codebuddy/token.json` and `~/.codebuddy/credentials.json` are probed by default |
| `CODEBUDDY_REGION` | *(auto)* | `cn` or `intl`: pin this instance to that region's IDE login (see Regions) |
| `CODEBUDDY_UPSTREAM_BASE` | `https://copilot.tencent.com` | upstream base (testing) |

The token is cached for 60 seconds and re-read from the IDE storage on an
upstream `401` (the IDE refreshes its copy in place — access tokens live
~28 days), so a re-login in CodeBuddy is picked up without a proxy restart.

## Regions: CN + international side by side

CodeBuddy has two regional backends with separate logins and catalogs:

| region | upstream | `x-domain` | IDE app |
| --- | --- | --- | --- |
| `cn` (default) | `https://copilot.tencent.com` | `www.codebuddy.cn` | CodeBuddy CN |
| `intl` | `https://www.codebuddy.ai` | `www.codebuddy.ai` | CodeBuddy (international) |

One proxy process serves **one** region (its catalog is fetched from that
region's upstream at startup). To use both at once, run **two instances on
different ports**:

```
PORT=8791 HOST=127.0.0.1 ./target/release/codebuddy-proxy                                  # CN
PORT=8792 HOST=127.0.0.1 CODEBUDDY_REGION=intl CODEBUDDY_PROXY_LOG=codebuddy-proxy-intl.log \
  ./target/release/codebuddy-proxy                                                          # INTL
```

With `CODEBUDDY_REGION` set explicitly, that region's IDE login is read
first (token files are only a fallback), which is what makes the two
instances pick different logins reliably. Without it, token files win,
then CN, then INTL. Note env/token-file sessions always talk to the CN
upstream unless `CODEBUDDY_UPSTREAM_BASE` overrides it.

The catalogs differ: CN has 30 chat models (incl. the free
`hy4flash-free`), INTL has 26 (aliases like `fast-model`/`default-model`,
GPT-5.x/6.x, Grok, Gemini — no `hy4flash-free`; the default then falls back
to the first catalog model). `GET /v1/models` always reflects the running
instance's region.

On macOS both launchd units are in the repo root
(`com.smurf.codebuddy-proxy.plist` :8791 CN,
`com.smurf.codebuddy-proxy-intl.plist` :8792 INTL); on Linux, duplicate the
systemd unit with `PORT=8792` + `CODEBUDDY_REGION=intl` +
`CODEBUDDY_PROXY_LOG=codebuddy-proxy-intl.log`.

## Models

`GET /v1/models` lists the backend's live chat catalog (fetched from
`/v3/config` at startup; restart the proxy to refresh it) — currently 30
models including `hy4flash-free` (the free default), `hy4std`, `glm-5.4`,
`glm-5.3`, `glm-5.3-flash`, `glm-5.2`, `kimi-k3.1-pro`, `deepseek-v4-pro`,
`deepseek-v4.1-flash`, `minimax-m4`, `space-bunny`, `mimo-v2.6-pro`, `step-5`.
Image/video-generation entries are filtered out. Pass one per request:

```
{"model": "glm-5.3-flash", ...}
```

Provider-prefixed ids are accepted too (`codebuddy/hy4flash-free`). Unknown
ids get a `400` listing the valid ones. The default is `hy4flash-free` when
present, else the first catalog model.

Duplicate display names are disambiguated in `/v1/models`: on CN, "Hy4 flash"
is two backend ids — `hy4flash-free` (`x0.00 credits`, `free: true`) and
`hy4flash` (`x0.03 credits`). The official UI merges them into one picker
entry and auto-switches free→paid when free quota runs out; the proxy does
**not** auto-switch (you pick the id, `/v1/quota` shows the free quota
percent) — it just labels them `Hy4 flash · x0.00 credits` vs
`Hy4 flash · x0.03 credits` and sets `free: true/false`. INTL has one
duplicate pair of its own — `deepseek-v4.1-flash` (`x0.00`, free) vs
`deepseek-v4.1-flash-sg` (`x0.03`, Singapore variant) — plus `hy3` at
`x0.00`; INTL has no free→paid auto-switch mapping, and its
`default/fast/balanced/primary-model` entries are server-side routing
tiers (Auto/Fast/Balanced/Primary), not specific models.

Note: most CodeBuddy models are reasoning models — tiny `max_tokens` values
get consumed by thinking (`finish_reason: "length"`, empty content). Give
agent use-cases a normal budget.

## Tool calling

Send standard OpenAI tools — the proxy forwards them untouched:

```
{
  "model": "glm-5.3-flash",
  "messages": [{"role":"user","content":"Weather in Paris?"}],
  "tools": [{"type":"function","function":{"name":"get_weather","description":"…",
             "parameters":{"type":"object","properties":{"city":{"type":"string"}}}}}]
}
```

The reply comes back with `finish_reason: "tool_calls"` and structured
`tool_calls[].function.arguments` — send a `role:"tool"` message with the
result and continue.

## Upstream quirks (read this if you see errors)

- **Streaming is mandatory upstream.** Non-stream backend requests are
  rejected (`code 11101`). The proxy always asks the backend to stream and
  either passes SSE through (streaming clients) or collects it into one
  JSON completion (non-streaming clients).
- **401 handling:** if the backend rejects the cached token, the proxy
  re-reads the IDE's token once and retries once if it changed. If it still
  fails, re-login in CodeBuddy CN and retry — no proxy restart needed.
- The stream ends with one trailing empty `function_call` chunk before
  `[DONE]`; pass-through clients tolerate it, and the non-stream collector
  ignores it.
- **International gateway extras.** INTL chat calls must carry the official
  client's trace headers (the proxy adds them automatically in `intl`
  mode) and must start with a `system` message — the proxy prepends a
  neutral system prompt when the first message isn't one (logged).
  OpenCode always sends a system prompt, so this only affects direct
  API clients. The CN gateway needs neither.
- There is no per-account session-slot limit like free-pi's; requests are
  keyed only by the `x-request-id` header (your `X-Conversation-Id` is
  reused as it when sent).

## Credit/quota visibility

Upstream chat responses include a `usage` object. On **CN** it carries
`usage.quota = {model, percent, reset_at, shared_models}` — `percent` is how
much of that model's quota you've used, `reset_at` the reset epoch — plus
`credit` charged for the call (`0` on free models). The proxy records the
last quota object it sees (both streamed and collected responses) and
returns it, with a live `paymentType` probe, at its own endpoint:

```
$ curl http://127.0.0.1:8791/v1/quota
{"region":"cn","upstream":"https://copilot.tencent.com","paymentType":"free",
 "quota":{"model":"hy4flash-free","percent":0,"reset_at":"1797037971","shared_models":[]},
 "quota_updated_at":"2026-12-11T01:33:36Z"}
```

CN reply log lines also gain a `[quota=0% reset_at=…]` suffix. On **INTL**,
`usage.quota` is always `null`, so `quota` stays null there and only
`paymentType` (`trial`/`pro`/…) is reported. No upstream endpoint returns an
absolute remaining-credits number — percent-of-quota plus each model's
credit multiplier in `/v1/models` (`"credits": "x0.29 credits"`) is all
there is. Quota state is in-memory only (resets on restart; the next chat
response repopulates it).

## Logging

Every request and reply is logged to `codebuddy-proxy.log` (override with
`CODEBUDDY_PROXY_LOG`), e.g.:

```
[2026-12-11T01:22:15Z] POST /v1/chat/completions model=hy4flash-free stream=false msgs=1 tools=0
[2026-12-11T01:22:16Z] reply 200 OK model=hy4flash-free req=7f1a27af-…: OK
```

Streams log total bytes + the first 1 KiB; non-2xx upstream responses are
logged in full. The log also mirrors to stdout.

## Keep it running

**macOS (launchd)** — edit `OPENAI_COMPAT_KEY` in the plist first if you want auth:

```
cp com.smurf.codebuddy-proxy.plist ~/Library/LaunchAgents/
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.smurf.codebuddy-proxy.plist
launchctl kickstart -k gui/$(id -u)/com.smurf.codebuddy-proxy
# international instance on :8792 (optional, runs alongside CN):
cp com.smurf.codebuddy-proxy-intl.plist ~/Library/LaunchAgents/
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.smurf.codebuddy-proxy-intl.plist
launchctl kickstart -k gui/$(id -u)/com.smurf.codebuddy-proxy-intl
```

Stop/uninstall: `launchctl bootout gui/$(id -u)/com.smurf.codebuddy-proxy`.

**Linux (systemd user service)** — edit `OPENAI_COMPAT_KEY` in the unit first if you want auth.
A *user* service is deliberate: it inherits your desktop session bus, so
libsecret lookups can reach gnome-keyring/KeePassXC:

```
mkdir -p ~/.config/systemd/user && cp codebuddy-proxy.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now codebuddy-proxy
loginctl enable-linger $USER    # keep running after logout
```

**Windows** — PowerShell 5.1+:

```
winget install Rustlang.Rustup
powershell -ExecutionPolicy Bypass -File .\codebuddy-proxy.ps1            # checks + build
powershell -ExecutionPolicy Bypass -File .\codebuddy-proxy.ps1 -Run       # + start
```

Token comes from `%APPDATA%\CodeBuddy CN\` (sign in to the IDE once first).
For keep-alive use Task Scheduler or NSSM instead of launchd/systemd.

## Using with opencode

Add to `~/.config/opencode/opencode.json`:

```jsonc
{
  "providers": {
    "codebuddy": {
      "name": "CodeBuddy",
      "package": "@opencode/ai/providers/openai-compatible",
      "settings": {
        "baseURL": "http://127.0.0.1:8791/v1",
        "apiKey": "anything"
      },
      "models": {
        "hy4flash-free": {
          "name": "Hy4 flash (free)",
          "limit": { "context": 960000, "output": 64000 },
          "capabilities": { "tools": true, "attachment": true }
        },
        "glm-5.3-flash": {
          "name": "GLM 5.3 Flash",
          "limit": { "context": 1000000, "output": 131072 },
          "capabilities": { "tools": true, "attachment": true }
        }
      }
    }
  }
}
```

The `apiKey` value is ignored when the proxy runs without
`OPENAI_COMPAT_KEY`, but it must be non-empty — opencode refuses to start a
provider without one. Then use e.g. `--model codebuddy/hy4flash-free`.
`/v1/models` carries every model's limits/flags if you want more than two
entries above.

For the international instance (:8792) register a second provider the same
way — its catalog is different, so generate the `models` block from
`http://127.0.0.1:8792/v1/models`:

```jsonc
{
  "providers": {
    "codebuddy-intl": {
      "name": "CodeBuddy (intl)",
      "package": "@opencode/ai/providers/openai-compatible",
      "settings": { "baseURL": "http://127.0.0.1:8792/v1", "apiKey": "anything" },
      "models": {
        "glm-5.3-flash": {
          "name": "GLM 5.3 Flash",
          "capabilities": { "tools": true, "attachment": true }
        }
      }
    }
  }
}
```

Then `--model codebuddy-intl/glm-5.3-flash` uses your international login
while `--model codebuddy/...` keeps using CN.

## Troubleshooting

| symptom | cause / fix |
| --- | --- |
| proxy exits at startup: "No CodeBuddy login token found" | CodeBuddy IDE never signed in, or its secret storage moved. Open CodeBuddy CN and sign in once, or set `CODEBUDDY_ACCESS_TOKEN`. |
| macOS keychain dialog | the proxy (via `/usr/bin/security`) is reading the IDE's Safe Storage password — click **Allow** (once per binary path). |
| `401` with "re-login in CodeBuddy CN" on every request | stored session expired/rotated — re-login in the IDE; the proxy re-reads the token after a 401, no restart needed |
| empty replies with `finish_reason: "length"` | reasoning model spent `max_tokens` thinking; raise the budget |
| `unknown model` 400 | id not in the startup catalog — check `GET /v1/models`, restart proxy to refresh the catalog |
| `proxy busy` 429 | more than `MAX_CONCURRENT` (default 3) in-flight calls; raise `MAX_CONCURRENT` |
| Linux: "No CodeBuddy login token found" despite IDE sign-in | no Secret Service reachable from the proxy's environment (headless/SSH/system service), `secret-tool` missing (`libsecret-tools` package), or KWallet-only desktop (not read natively). Run as a `systemctl --user` service inside your desktop session, or bypass with `CODEBUDDY_TOKEN_FILE`. Verify the keyring entry: `secret-tool lookup application "CodeBuddy CN" xdg:schema chrome_libsecret_os_crypt_password_v2` |
| Windows: token load fails but env override works | DPAPI unwrap via PowerShell failed (e.g. `pwsh` without the ProtectedData assembly, or IDE profile under a different user). Keep `powershell.exe` (5.1) available, or use `CODEBUDDY_TOKEN_FILE` |

## How it works

- One async Rust process; stateless HTTP → HTTP(S) translation
- The model catalog comes from CodeBuddy's `/v3/config` product endpoint at startup
- Auth is the CodeBuddy IDE's own sign-in session, decrypted read-only from
  its VSCode secret storage using each platform's Electron `safeStorage`
  scheme (macOS keychain + AES-128-CBC; Linux libsecret/`peanuts` +
  AES-128-CBC; Windows DPAPI-wrapped key + AES-256-GCM), sent as
  `Authorization: Bearer …` plus `x-domain` / `x-product` / `x-request-id`
  headers, mirroring what the official CLI sends. Token files
  (`CODEBUDDY_TOKEN_FILE`, `~/.codebuddy/token.json`) are honoured first
  when present, which also covers KWallet/headless setups
- SSE streams are piped through byte-for-byte (the backend already speaks
  OpenAI chunk format); the code differs from freepi-proxy mainly in token
  loading and in collecting streams for non-streaming clients

## Disclaimer

This is an unofficial companion to CodeBuddy — it uses the login session your
local IDE apps store on your machine and stays within the same account limits
the IDE itself is subject to. It is meant for **personal use on your own
machine/network**: there is no multi-tenant auth, rate limiting, or billing,
and it is not affiliated with or endorsed by Tencent. Using IDE credentials
outside the IDE may violate CodeBuddy's terms — keep it off the public
internet, and expect to re-login in the IDE if upstream behaviour changes.

## License

MIT — see [LICENSE](/LICENSE) (text in repo root).
