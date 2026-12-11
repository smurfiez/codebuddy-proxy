# codebuddy-proxy

Use the models you already have in your **CodeBuddy** apps — including the
free Hy4 Flash on the CN side — inside **OpenCode** and other AI coding
tools, without managing any separate API keys.

It works like this: a tiny local server (this project) sits on your own
computer, borrows the sign-in you already have in the CodeBuddy apps, and
offers those models to your tools in the standard format they understand.
No account changes, no new keys to look after. When you use a model, it
spends the same CodeBuddy allowance your IDE uses (`hy4flash-free` on CN
currently costs nothing).

```
OpenCode / your apps
        │
        ▼
   codebuddy-proxy        ← runs on your computer (ports 8791 / 8792)
        │
        ▼
   your CodeBuddy sign-in → CodeBuddy's models
```

## Easiest way to install: ask your AI assistant

You don't need to build anything yourself. Open your AI coding assistant
**(OpenCode, Claude Code, Cursor agent, …)** on this computer, copy the
prompt below, paste it in, and let it do the install. It will check your
machine, build the program, start it, connect it to OpenCode, and test it —
then report back what it did.

````text
Set up codebuddy-proxy on this machine for me. This project lets my AI coding
tools (OpenCode and anything else that accepts OpenAI-compatible local
endpoints) use the models from my signed-in CodeBuddy apps, through a small
local server on this computer. No separate API key is involved.

Safety rules:
- Never print, copy into commits, or upload any login tokens or API keys.
- The proxy reads CodeBuddy's stored sign-in read-only. Never write into
  CodeBuddy's app-data folders.
- Keep the proxy bound to 127.0.0.1 (this computer only) unless I explicitly
  ask for LAN access.

Steps:
1. Find the project. If ~/Projects/codebuddy-proxy exists, work inside it.
   Otherwise stop and ask me where the codebuddy-proxy source folder is.
2. Check Rust: run `cargo --version`. If cargo is missing, install Rust:
   macOS/Linux: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
   Windows: winget install Rustlang.Rustup (then reopen the terminal).
   Then build: cargo build --release
3. Check sign-in: CodeBuddy CN and/or the international CodeBuddy app must
   be installed AND signed in on this machine (the proxy reuses that login).
   If neither is signed in, stop and tell me exactly which app to open and
   sign into. On macOS a keychain permission dialog may appear during first
   run — tell me to click "Allow".
4. Start the CN instance (port 8791), by platform:
   - macOS: cp com.smurf.codebuddy-proxy.plist ~/Library/LaunchAgents/ &&
     launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.smurf.codebuddy-proxy.plist &&
     launchctl kickstart -k gui/$(id -u)/com.smurf.codebuddy-proxy
   - Linux: mkdir -p ~/.config/systemd/user && cp codebuddy-proxy.service
     ~/.config/systemd/user/ && systemctl --user daemon-reload &&
     systemctl --user enable --now codebuddy-proxy
   - Windows: powershell -ExecutionPolicy Bypass -File .\codebuddy-proxy.ps1 -Run
   - Anything else: run ./target/release/codebuddy-proxy in the background.
5. If (and only if) the international CodeBuddy app is signed in, also start
   the INTL instance on port 8792: macOS uses
   com.smurf.codebuddy-proxy-intl.plist the same way; elsewhere run with
   env PORT=8792 CODEBUDDY_REGION=intl CODEBUDDY_PROXY_LOG=codebuddy-proxy-intl.log
   (on Linux, duplicate the systemd unit with those environment values).
6. Verify each running instance: curl http://127.0.0.1:PORT/healthz must
   answer ok, /v1/models must list models, and one tiny chat request must
   reply (CN: model hy4flash-free; INTL: model fast-model or default-model).
   If token loading fails (common on headless Linux / KWallet desktops),
   report that plainly with the error — do not invent credentials; a token
   file fallback exists (see README technical reference).
7. Register the models in OpenCode: first back up
   ~/.config/opencode/opencode.json (copy it with a dated .bak name). Then add
   providers.codebuddy pointing at http://127.0.0.1:8791/v1 and, if INTL is
   running, providers.codebuddy-intl pointing at http://127.0.0.1:8792/v1.
   Both use package "@opencode/ai/providers/openai-compatible" and
   settings.apiKey "anything" (a non-empty dummy; the proxy uses your
   CodeBuddy sign-in). Generate each provider's models from that instance's
   live /v1/models: name from "name", limit.context from "context_length",
   limit.output from "max_output_tokens", capabilities.tools from "tools",
   capabilities.attachment from "images". Rename for clarity:
   CN hy4flash-free → "Hy4 flash (free)", hy4flash → "Hy4 flash (paid)";
   INTL deepseek-v4.1-flash → "Deepseek-V4.1-Flash (free)",
   deepseek-v4.1-flash-sg → "Deepseek-V4.1-Flash · x0.03 (SG)",
   hy3 → "Hy3 (free)", default-model → "Auto (default)".
   Preserve every existing key in the config file.
8. Test end to end: opencode run --model codebuddy/hy4flash-free
   "Reply with exactly: OK" must answer OK, plus one prompt that makes the
   model run a bash echo command. Finish by reporting: which ports are
   running, how many models per region, the test results, log file
   locations, and the exact command to stop each instance.
````

## What you need beforehand

- **CodeBuddy CN and/or international CodeBuddy installed and signed in on
  this computer.** The proxy reuses that sign-in — there is nothing else to
  log into and no API key to create.
- About 10 minutes. If Rust isn't installed yet, your assistant installs it
  (step 2 in the prompt).
- On macOS, click **Allow** if a keychain permission dialog pops up the
  first time the proxy starts.

## Using your models afterwards

In OpenCode, pick from the `codebuddy/` models (CN) or `codebuddy-intl/`
models (international), exactly like any other provider. For example:

```
opencode --model codebuddy/hy4flash-free
opencode --model codebuddy/glm-5.3-flash
opencode --model codebuddy-intl/glm-5.3-flash
```

Good to know:

- **Which ones are free?** CN: `hy4flash-free` (shown as “Hy4 flash (free)”).
  International: `deepseek-v4.1-flash` and `hy3`. Every model also carries a
  `free` flag and a `credits` price (e.g. `x0.03 credits`) in `/v1/models`.
- **Two “Hy4 flash” entries on CN?** They're the free and paid copies of the
  same model. CodeBuddy's own app merges them and auto-switches when free
  quota runs out; this proxy doesn't auto-switch — you pick the id, and
  `/v1/quota` (below) shows how much free quota you've used.
- **INTL “Auto/Fast/Balanced/Primary”** are routing tiers, not specific
  models — the server picks a model for you.
- Tool calling (the model running bash/edit/read tools in OpenCode) works
  on all listed models.
- Usage spends your CodeBuddy allowance, same as using the IDE.

## Checking your credits

```
curl http://127.0.0.1:8791/v1/quota   # CN: plan type + quota used % and reset time
curl http://127.0.0.1:8792/v1/quota   # INTL: plan type (quota % is not reported there)
```

CN responses include how much of the model's quota you've used (`percent`)
and when it resets. There is no absolute “credits remaining” number from
either backend — percent + each model's price in `/v1/models` is all that
exists.

## If something's wrong

- **“Model unavailable” in OpenCode** — the proxy probably isn't running.
  Restart it (see “Keep it running” below), or ask your assistant to check
  `curl http://127.0.0.1:8791/healthz`.
- **Keeps saying sign in again / 401** — open CodeBuddy CN (or the
  international app) and sign in once. The proxy picks up the refreshed
  sign-in by itself; no restart needed.
- **Empty replies** — most models here think before answering, so a very
  small output limit gets spent on thinking. In OpenCode this is handled
  for you; direct API callers should allow a normal `max_tokens`.
- **macOS keychain dialog** — click **Allow** (once per rebuilt binary).
- **Linux: “no token found” while signed in** — the desktop keyring isn't
  reachable from where the proxy runs. Run it as the provided systemd
  *user* service inside your desktop session, or use a token file
  (`CODEBUDDY_TOKEN_FILE`, see technical reference).

## Manual install (without an AI assistant)

```
cargo build --release
./target/release/codebuddy-proxy     # CN on port 8791
# international, second terminal:
CODEBUDDY_REGION=intl PORT=8792 CODEBUDDY_PROXY_LOG=codebuddy-proxy-intl.log ./target/release/codebuddy-proxy
```

(macOS: `target/release/codebuddy-proxy` — same binary name on Windows with
`.exe`.) Then register the providers in OpenCode as shown in the install
prompt above, or see “Using with opencode” in the technical reference.

---

## Technical reference

Everything below is the detail behind the friendly version above.

### How it works

```
your apps (OpenAI SDK, opencode, curl, …)
        │  OpenAI wire format: /v1/chat/completions, /v1/models
        ▼
   codebuddy-proxy (this crate)
        │  Bearer <CodeBuddy IDE sign-in token>, OpenAI-compatible backend
        ▼
   copilot.tencent.com / www.codebuddy.ai  ←  your CodeBuddy account & credits
```

- One async Rust process; stateless HTTP → HTTP(S) translation. Sister
  project of [freepi-proxy](https://github.com/smurfiez/freepi-proxy).
- `/v1/chat/completions` — streaming (SSE pass-through) and non-streaming.
  Both backends reject non-stream requests (`code 11101`), so the proxy
  always asks upstream to stream and collects the SSE into one JSON reply
  for non-streaming clients.
- `/v1/models` — the backend's live chat catalog (fetched from `/v3/config`
  at startup; restart to refresh), with context/output limits, tool/image
  flags, per-model `credits` multiplier and a `free` flag (credits = `x0.00`).
  Image/video-generation entries are filtered out. Duplicate display names
  are suffixed with their credit multiplier so free/paid pairs stay
  tellable apart.
- Tool calling works — `tools`/`tool_choice` forward untouched; backend
  replies carry proper OpenAI `tool_calls`. Real `usage` (incl. reasoning
  tokens) is passed through/collected.
- Auth is the IDE's own sign-in session, decrypted **read-only** from its
  VSCode secret storage using each platform's Electron `safeStorage`
  scheme (macOS keychain + AES-128-CBC; Linux libsecret/`peanuts` +
  AES-128-CBC; Windows DPAPI-wrapped key from `Local State` + AES-256-GCM),
  sent as `Authorization: Bearer …` plus `x-domain` / `x-product` /
  `x-request-id` headers. Cached 60s; re-read once and retried once after
  an upstream 401 (IDE refreshes its copy in place; tokens live ~28 days).
- Request/reply logging to a file, freepi-proxy style; the only subprocess
  is the per-token-load OS secret lookup (macOS `security`, Linux
  `secret-tool`, Windows PowerShell DPAPI).

### Regions: CN + international side by side

One process serves **one** region (catalog fetched from that region's
upstream at startup). Run two instances on different ports to use both:

| region | upstream | `x-domain` | IDE app |
| --- | --- | --- | --- |
| `cn` (default) | `https://copilot.tencent.com` | `www.codebuddy.cn` | CodeBuddy CN |
| `intl` | `https://www.codebuddy.ai` | `www.codebuddy.ai` | CodeBuddy (international) |

```
PORT=8791 HOST=127.0.0.1 ./target/release/codebuddy-proxy                                  # CN
PORT=8792 HOST=127.0.0.1 CODEBUDDY_REGION=intl CODEBUDDY_PROXY_LOG=codebuddy-proxy-intl.log \
  ./target/release/codebuddy-proxy                                                          # INTL
```

Explicit `CODEBUDDY_REGION` pins that region's IDE login first (token files
only as fallback) — that's what makes both instances pick different logins.
Without it: token files → CN → INTL. Env/token-file sessions talk to the CN
upstream unless `CODEBUDDY_UPSTREAM_BASE` overrides it.

Catalogs differ: CN 30 chat models (incl. free `hy4flash-free`); INTL 26
(`default/fast/balanced/primary-model` Auto tiers, GPT-5.x/6.x, Grok,
Gemini; free: `deepseek-v4.1-flash`, `hy3`; duplicate pair
`deepseek-v4.1-flash` vs `-sg`). INTL has no free→paid auto-switch mapping;
the proxy never auto-switches on either region.

### Configuration (environment)

| var | default | meaning |
| --- | --- | --- |
| `PORT` | `8791` | listen port |
| `HOST` | `127.0.0.1` | bind address; `0.0.0.0` for LAN |
| `OPENAI_COMPAT_KEY` | *(unset = no auth)* | if set, clients must send `Authorization: Bearer <key>` |
| `MAX_CONCURRENT` | `3` | max in-flight backend calls (proxy self-throttle) |
| `CODEBUDDY_PROXY_LOG` | `codebuddy-proxy.log` | log file path (in the working directory) |
| `CODEBUDDY_ACCESS_TOKEN` | *(unset)* | use this token instead of reading the IDE secret storage |
| `CODEBUDDY_TOKEN_FILE` | *(unset)* | path to a token file (bare token, or JSON with `auth.accessToken` / `accessToken` / `token`); `~/.codebuddy/token.json` and `~/.codebuddy/credentials.json` are probed by default |
| `CODEBUDDY_REGION` | *(auto)* | `cn` or `intl`: pin this instance to that region's IDE login |
| `CODEBUDDY_UPSTREAM_BASE` | *(per-region default)* | override upstream base (testing) |

### Endpoints

| route | purpose |
| --- | --- |
| `GET /healthz` | `{"ok":true}` — no auth, no upstream call |
| `GET /v1/models` | live chat catalog for this instance's region |
| `POST /v1/chat/completions` | OpenAI chat; streaming pass-through or collected non-stream |
| `GET /v1/quota` | proxy-specific: `{region, upstream, paymentType, quota, quota_updated_at}` — `paymentType` probed live from `/v2/billing/meter/get-payment-type`; `quota` is the last CN `usage.quota` object (`{model, percent, reset_at, shared_models}`) seen in a chat response, `null` on INTL/stale. In-memory only. |

Any OpenAI client works against these (`base_url=http://127.0.0.1:8791/v1`).

### Upstream quirks

- Streaming mandatory upstream (see above); stream ends with one trailing
  empty `function_call` chunk before `[DONE]` — tolerated/passed through.
- INTL gateway extras: chat calls carry the official client's trace-header
  set (added automatically in `intl` mode; channel verification `11128`
  otherwise) and must start with a `system` message — the proxy prepends a
  neutral one when missing (logged). OpenCode always sends a system prompt.
- 401 handling: reload IDE token once, retry once if changed, else a clear
  “re-login in CodeBuddy” error; never loops.

### Logging

Every request/reply logs to `codebuddy-proxy.log` (or
`CODEBUDDY_PROXY_LOG`), mirrored to stdout; CN lines gain a
`[quota=…% reset_at=…]` suffix when quota was seen:

```
[2026-12-11T01:22:15Z] POST /v1/chat/completions model=hy4flash-free stream=false msgs=1 tools=0
[2026-12-11T01:22:16Z] reply 200 OK model=hy4flash-free req=7f1a27af-…: OK [quota=0% reset_at=1797037971]
```

Streams log total bytes + first 1 KiB; non-2xx upstream bodies log in full.

### Keep it running

**macOS (launchd)** — set `OPENAI_COMPAT_KEY` in the plist first if you want auth:

```
cp com.smurf.codebuddy-proxy.plist ~/Library/LaunchAgents/
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.smurf.codebuddy-proxy.plist
launchctl kickstart -k gui/$(id -u)/com.smurf.codebuddy-proxy
# international instance on :8792 (optional, runs alongside CN):
cp com.smurf.codebuddy-proxy-intl.plist ~/Library/LaunchAgents/
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.smurf.codebuddy-proxy-intl.plist
launchctl kickstart -k gui/$(id -u)/com.smurf.codebuddy-proxy-intl
```

Stop: `launchctl bootout gui/$(id -u)/com.smurf.codebuddy-proxy`
(resp. `…-intl`).

**Linux (systemd user service)** — a *user* unit is deliberate: it inherits
your desktop session bus so libsecret can reach gnome-keyring/KeePassXC:

```
mkdir -p ~/.config/systemd/user && cp codebuddy-proxy.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now codebuddy-proxy
loginctl enable-linger $USER    # keep running after logout
# INTL second instance: duplicate the unit with Environment=PORT=8792,
# CODEBUDDY_REGION=intl, CODEBUDDY_PROXY_LOG=codebuddy-proxy-intl.log
```

**Windows** — PowerShell 5.1+:

```
winget install Rustlang.Rustup
powershell -ExecutionPolicy Bypass -File .\codebuddy-proxy.ps1            # checks + build
powershell -ExecutionPolicy Bypass -File .\codebuddy-proxy.ps1 -Run       # + start
```

Token comes from `%APPDATA%\CodeBuddy CN\` (sign in to the IDE once first).
For keep-alive use Task Scheduler or NSSM.

### Using with opencode

Add to `~/.config/opencode/opencode.json` (the install prompt above does
this for you, including generating every model from the live catalog):

```jsonc
{
  "providers": {
    "codebuddy": {
      "name": "CodeBuddy",
      "package": "@opencode/ai/providers/openai-compatible",
      "settings": { "baseURL": "http://127.0.0.1:8791/v1", "apiKey": "anything" },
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

`apiKey` is ignored unless the proxy runs with `OPENAI_COMPAT_KEY`, but must
be non-empty. Repeat as `codebuddy-intl` → `:8792` for the international
instance (different catalog — generate its models from
`http://127.0.0.1:8792/v1/models`).

### Troubleshooting

| symptom | cause / fix |
| --- | --- |
| proxy exits: “No CodeBuddy login token found” | IDE never signed in, or secret storage moved. Sign in to CodeBuddy CN/INTL once, or set `CODEBUDDY_ACCESS_TOKEN` / `CODEBUDDY_TOKEN_FILE`. |
| macOS keychain dialog | proxy (via `/usr/bin/security`) reading the IDE's Safe Storage password — click **Allow** (once per binary path). |
| `401` “re-login…” on every request | stored session expired/rotated — re-login in the IDE; proxy re-reads after 401, no restart needed |
| empty replies, `finish_reason: "length"` | reasoning model spent a tiny `max_tokens` thinking; raise the budget |
| `unknown model` 400 | id not in startup catalog — check `GET /v1/models`, restart proxy to refresh |
| `proxy busy` 429 | more than `MAX_CONCURRENT` (default 3) in-flight calls; raise it |
| Linux: no token despite sign-in | no Secret Service reachable (headless/SSH/system service), `secret-tool` missing (`libsecret-tools`), or KWallet-only (not read natively). Use the systemd *user* service in your desktop session, or `CODEBUDDY_TOKEN_FILE`. Check: `secret-tool lookup application "CodeBuddy CN" xdg:schema chrome_libsecret_os_crypt_password_v2` |
| Windows: token load fails | DPAPI unwrap via PowerShell failed (e.g. `pwsh` without ProtectedData, different user profile). Keep `powershell.exe` 5.1 available, or use `CODEBUDDY_TOKEN_FILE` |

## Disclaimer

Unofficial companion to CodeBuddy — uses the login session your local IDE
apps store on your machine, within the same account limits as the IDE
itself. For **personal use on your own machine/network**: no multi-tenant
auth, rate limiting, or billing; not affiliated with or endorsed by Tencent.
Using IDE credentials outside the IDE may violate CodeBuddy's terms — keep
it off the public internet, and expect to re-login in the IDE if upstream
behaviour changes.

## License

MIT — see [LICENSE](LICENSE).
