// codebuddy-proxy: OpenAI-compatible endpoint over CodeBuddy's models.
//
// Talks directly to https://copilot.tencent.com/v2/chat/completions (OpenAI wire
// format) using the sign-in token from the local CodeBuddy IDE apps. The backend
// requires stream=true, so requests are always sent streaming; non-streaming
// clients get the SSE stream collected server-side.
//
//   GET  /healthz                   -> {"ok":true} (no auth, no upstream call)
//   GET  /v1/models                 -> live chat catalog from /v3/config
//   POST /v1/chat/completions       -> forwarded to the backend (either mode)
//
// Env:
//   PORT                    default 8791
//   HOST                    default 127.0.0.1 (loopback); set 0.0.0.0 for LAN
//   OPENAI_COMPAT_KEY       optional; if set, clients must send `Authorization: Bearer <key>`
//   MAX_CONCURRENT          default 3 - proxy self-throttle on in-flight backend calls
//   CODEBUDDY_PROXY_LOG     log file path (default codebuddy-proxy.log in cwd)
//   CODEBUDDY_ACCESS_TOKEN  override token instead of reading the IDE secret storage
//   CODEBUDDY_TOKEN_FILE    path to a token file (bare token or session JSON);
//                           default locations ~/.codebuddy/token.json and
//                           ~/.codebuddy/credentials.json are also probed
//   CODEBUDDY_REGION        cn (default) or intl - which IDE login to prefer
//                           when reading native secret storage
//   CODEBUDDY_UPSTREAM_BASE override the regional upstream base (testing)
//
// Stateless by design: each request forwards the client's full messages[]. Send
// an `X-Conversation-Id` header to reuse it as the upstream x-request-id for a
// thread; otherwise a fresh id is generated per request.

mod token;

use axum::extract::State;
use axum::http::{header::AUTHORIZATION, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{Stream, TryStreamExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use tokio::sync::Semaphore;

const USER_AGENT: &str = "CLI/2.189.0 CodeBuddy/2.189.0";
const FALLBACK_MODEL: &str = "hy4flash-free";
const MEDIA_TAGS: [&str; 4] = [
    "text-to-image",
    "image-to-image",
    "text-to-video",
    "image-to-video",
];

#[derive(Clone)]
struct AppState {
    http: reqwest::Client,
    upstream_override: Option<Arc<String>>,
    catalog: Arc<Vec<ModelInfo>>,
    sem: Arc<Semaphore>,
    key: Option<Arc<String>>,
    log_path: Arc<PathBuf>,
    // Last CN quota object seen in a chat response ({percent, reset_at, ...})
    // plus when it was observed. INTL responses carry quota:null, so this
    // stays empty there. Served by GET /v1/quota.
    last_quota: Arc<Mutex<Option<(Value, String)>>>,
}

/// Record a response's usage.quota (when present and non-null); returns a
/// short "[quota=..% reset_at=..]" suffix for log lines.
fn note_quota(state: &AppState, usage: &Value) -> Option<String> {
    let q = usage.get("quota")?;
    if q.is_null() {
        return None;
    }
    let ts = humantime::format_rfc3339_seconds(std::time::SystemTime::now()).to_string();
    if let Ok(mut guard) = state.last_quota.lock() {
        *guard = Some((q.clone(), ts));
    }
    let pct = &q["percent"];
    let reset = q["reset_at"].as_str().unwrap_or("");
    Some(format!("quota={pct}% reset_at={reset}"))
}

/// Append a timestamped line to the log file and stdout.
fn log_line(state: &AppState, msg: &str) {
    let ts = humantime::format_rfc3339_seconds(std::time::SystemTime::now());
    let line = format!("[{ts}] {msg}");
    println!("{line}");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&*state.log_path)
    {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
}

fn snippet(bytes: &[u8], max: usize) -> String {
    let s = String::from_utf8_lossy(&bytes[..bytes.len().min(max)]);
    s.replace('\n', " \\n ")
}

fn with_upstream_headers(
    mut rb: reqwest::RequestBuilder,
    session: &token::Session,
    req_id: &str,
    trace_model: Option<&str>,
) -> reqwest::RequestBuilder {
    rb = rb
        .bearer_auth(&session.access_token)
        .header("User-Agent", USER_AGENT)
        .header("x-domain", session.x_domain)
        .header("x-product", "SaaS")
        .header("x-request-id", req_id);
    // The international gateway performs "channel verification": chat calls
    // must carry the official client's trace header set (all ids = one random
    // dashless-uuid value, plus X-Model-ID and B3 sampling headers).
    if session.intl {
        if let Some(model) = trace_model {
            let pn = uuid::Uuid::new_v4().simple().to_string();
            let span = uuid::Uuid::new_v4().simple().to_string()[..16].to_string();
            let parent = uuid::Uuid::new_v4().simple().to_string()[..16].to_string();
            rb = rb
                .header("X-Trace-ID", &pn)
                .header("X-Request-ID", &pn)
                .header("X-Conversation-ID", &pn)
                .header("X-Conversation-Request-ID", &pn)
                .header("X-Conversation-Message-ID", &pn)
                .header("X-Model-ID", model)
                .header("X-Request-Trace-Id", uuid::Uuid::new_v4().to_string())
                .header("X-Env-ID", "production")
                .header("X-B3-TraceId", &pn)
                .header("X-B3-ParentSpanId", &parent)
                .header("X-B3-SpanId", &span)
                .header("X-B3-Sampled", "1")
                .header("b3", format!("{pn}-{span}-1-{parent}"));
        }
    }
    rb
}

fn effective_upstream(state: &AppState, session: &token::Session) -> String {
    match &state.upstream_override {
        Some(u) => (**u).clone(),
        None => session.upstream.to_string(),
    }
}

// ---------------------------------------------------------------- catalog
#[derive(Clone)]
struct ModelInfo {
    id: String,
    name: String,
    context: u64,
    output: u64,
    tools: bool,
    images: bool,
    credits: Option<String>,
    free: bool,
}

/// Several catalog ids can share one display name (e.g. CN "Hy4 flash" is
/// both hy4flash-free at x0.00 credits and hy4flash at x0.03 - the free/paid
/// pair of one model, merged into a single picker entry by the official UI).
/// Suffix duplicates with their credit multiplier (or id) so they stay
/// tellable apart in generic OpenAI clients.
fn disambiguate_names(mut models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    use std::collections::HashMap;
    let mut counts: HashMap<String, usize> = HashMap::new();
    for m in &models {
        *counts.entry(m.name.clone()).or_default() += 1;
    }
    for m in &mut models {
        if counts.get(&m.name).copied().unwrap_or(0) > 1 {
            let suffix = m
                .credits
                .clone()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| m.id.clone());
            m.name = format!("{} · {suffix}", m.name);
        }
    }
    models
}

/// Chat models from the backend's /v3/config product catalog (image/video
/// generation entries filtered out by tag).
async fn fetch_models(
    http: &reqwest::Client,
    upstream: &str,
    session: &token::Session,
) -> Vec<ModelInfo> {
    let req_id = uuid::Uuid::new_v4().to_string();
    let req = with_upstream_headers(
        http.get(format!("{upstream}/v3/config")),
        session,
        &req_id,
        None,
    );
    match req.send().await {
        Ok(res) if res.status().is_success() => match res.json::<Value>().await {
            Ok(v) => {
                let models: Vec<ModelInfo> = v["data"]["models"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|m| {
                                let id = m["id"].as_str()?.to_string();
                                let tags: Vec<&str> = m["tags"]
                                    .as_array()
                                    .map(|t| t.iter().filter_map(|x| x.as_str()).collect())
                                    .unwrap_or_default();
                                if tags.iter().any(|t| MEDIA_TAGS.contains(t)) {
                                    return None;
                                }
                                Some(ModelInfo {
                                    name: m["name"].as_str().unwrap_or(&id).to_string(),
                                    id,
                                    context: m["maxInputTokens"].as_u64().unwrap_or(128_000),
                                    output: m["maxOutputTokens"].as_u64().unwrap_or(8_192),
                                    tools: m["supportsToolCall"] == json!(true),
                                    images: m["supportsImages"] == json!(true),
                                    credits: m["credits"].as_str().map(|s| s.to_string()),
                                    free: m["credits"]
                                        .as_str()
                                        .map(|c| c.starts_with("x0.00"))
                                        .unwrap_or(false),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !models.is_empty() {
                    return disambiguate_names(models);
                }
            }
            Err(e) => eprintln!("[warn] catalog parse failed: {e}"),
        },
        Ok(res) => eprintln!("[warn] catalog fetch status {}", res.status()),
        Err(e) => eprintln!("[warn] catalog fetch failed: {e}"),
    }
    eprintln!("[warn] falling back to {FALLBACK_MODEL} only");
    vec![ModelInfo {
        id: FALLBACK_MODEL.to_string(),
        name: "Hy4 flash".to_string(),
        context: 960_000,
        output: 64_000,
        tools: true,
        images: true,
        credits: Some("x0.00 credits".to_string()),
        free: true,
    }]
}

// ---------------------------------------------------------------- handlers
fn auth_ok(state: &AppState, headers: &HeaderMap) -> bool {
    match &state.key {
        None => true,
        Some(expected) => headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == format!("Bearer {expected}")),
    }
}

fn err_response(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": {"message": message.into()}}))).into_response()
}

/// Map an upstream non-2xx JSON body ({code,msg}) to an OpenAI-style error.
fn upstream_error(status: StatusCode, bytes: &[u8]) -> Response {
    let (msg, code) = match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => (
            v["msg"]
                .as_str()
                .or_else(|| v["message"].as_str())
                .unwrap_or("upstream error")
                .to_string(),
            v["code"].clone(),
        ),
        Err(_) => (snippet(bytes, 300), Value::Null),
    };
    (
        status,
        Json(json!({"error": {"message": msg, "type": "upstream_error", "code": code}})),
    )
        .into_response()
}

async fn healthz() -> Response {
    Json(json!({"ok": true})).into_response()
}

async fn models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    log_line(&state, "GET /v1/models");
    if !auth_ok(&state, &headers) {
        return err_response(StatusCode::UNAUTHORIZED, "bad bearer token");
    }
    Json(json!({
        "object": "list",
        "data": state.catalog.iter().map(|m| {
            let mut o = json!({
                "id": m.id, "object": "model", "owned_by": "codebuddy",
                "name": m.name, "context_length": m.context,
                "max_output_tokens": m.output, "tools": m.tools, "images": m.images,
                "free": m.free
            });
            if let Some(c) = &m.credits {
                if !c.is_empty() {
                    o["credits"] = json!(c);
                }
            }
            o
        }).collect::<Vec<_>>()
    }))
    .into_response()
}

/// GET /v1/quota — the proxy's own informational endpoint (not OpenAI-standard):
/// the account's paymentType (probed live from the regional billing-meter
/// endpoint, like the official client does) plus the last CN quota object
/// observed in a chat response ({model, percent, reset_at}), if any yet.
/// INTL chat responses carry quota:null, so `quota` stays null there.
async fn quota(State(state): State<AppState>, headers: HeaderMap) -> Response {
    log_line(&state, "GET /v1/quota");
    if !auth_ok(&state, &headers) {
        return err_response(StatusCode::UNAUTHORIZED, "bad bearer token");
    }
    let Some(sess) = token::session(false) else {
        return err_response(
            StatusCode::UNAUTHORIZED,
            "no CodeBuddy login token found - open CodeBuddy CN (or the international \
             CodeBuddy) and sign in (or set CODEBUDDY_ACCESS_TOKEN / CODEBUDDY_TOKEN_FILE)",
        );
    };
    let upstream = effective_upstream(&state, &sess);
    let req_id = uuid::Uuid::new_v4().to_string();
    let payment_type: Option<String> = {
        let req = with_upstream_headers(
            state
                .http
                .post(format!("{upstream}/v2/billing/meter/get-payment-type")),
            &sess,
            &req_id,
            None,
        )
        .timeout(std::time::Duration::from_secs(5))
        .json(&json!({}));
        match req.send().await {
            Ok(res) if res.status().is_success() => match res.json::<Value>().await {
                Ok(v) => v["data"]["paymentType"].as_str().map(|s| s.to_string()),
                Err(_) => None,
            },
            _ => None,
        }
    };
    let (quota, quota_updated_at) = match state.last_quota.lock() {
        Ok(guard) => match &*guard {
            Some((q, ts)) => (q.clone(), Some(ts.clone())),
            None => (Value::Null, None),
        },
        Err(_) => (Value::Null, None),
    };
    Json(json!({
        "region": if sess.intl { "intl" } else { "cn" },
        "upstream": upstream,
        "paymentType": payment_type,
        "quota": quota,
        "quota_updated_at": quota_updated_at,
    }))
    .into_response()
}

async fn send_chat(
    state: &AppState,
    session: &token::Session,
    payload: &Value,
    req_id: &str,
    model: &str,
) -> Result<reqwest::Response, reqwest::Error> {
    let upstream = effective_upstream(state, session);
    let req = with_upstream_headers(
        state.http.post(format!("{upstream}/v2/chat/completions")),
        session,
        req_id,
        Some(model),
    );
    req.json(payload).send().await
}

async fn chat(State(state): State<AppState>, headers: HeaderMap, body: Json<Value>) -> Response {
    if !auth_ok(&state, &headers) {
        return err_response(StatusCode::UNAUTHORIZED, "bad bearer token");
    }

    let Some(sess) = token::session(false) else {
        return err_response(
            StatusCode::UNAUTHORIZED,
            "no CodeBuddy login token found - open CodeBuddy CN (or the international \
             CodeBuddy) and sign in (or set CODEBUDDY_ACCESS_TOKEN / CODEBUDDY_TOKEN_FILE)",
        );
    };

    let messages = body.0.get("messages").cloned().unwrap_or(Value::Null);
    if !messages.is_array() {
        return err_response(StatusCode::BAD_REQUEST, "messages[] required");
    }

    // log every request BEFORE model validation, so client misconfigurations show up too
    let stream = body
        .0
        .get("stream")
        .and_then(|s| s.as_bool())
        .unwrap_or(false);
    let msg_count = body
        .0
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let tool_count = body
        .0
        .get("tools")
        .and_then(|m| m.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    log_line(
        &state,
        &format!(
        "POST /v1/chat/completions model={} stream={stream} msgs={msg_count} tools={tool_count}",
        body.0.get("model").and_then(|m| m.as_str()).unwrap_or("(default)")
    ),
    );

    // model: accept bare id or "<any-provider>/<id>" (opencode sends provider-prefixed ids)
    let requested = body.0.get("model").and_then(|m| m.as_str()).unwrap_or("");
    let wanted = requested.rsplit('/').next().unwrap_or("").to_string();
    // default = hy4flash-free when present, else the first catalog model
    let wanted = if wanted.is_empty() {
        state
            .catalog
            .iter()
            .find(|m| m.id == FALLBACK_MODEL)
            .or_else(|| state.catalog.first())
            .map(|m| m.id.clone())
            .unwrap_or_default()
    } else {
        wanted
    };
    if !state.catalog.iter().any(|m| m.id == wanted) {
        return err_response(
            StatusCode::BAD_REQUEST,
            format!(
                "unknown model '{}'. Available models: {}",
                requested,
                state
                    .catalog
                    .iter()
                    .map(|m| m.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }

    let req_id = headers
        .get("x-conversation-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    // stay under a modest self-throttle on in-flight backend calls
    let _permit = match state.sem.try_acquire() {
        Ok(p) => p,
        Err(_) => {
            return err_response(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "proxy busy: max {} concurrent backend call(s)",
                    state.sem.available_permits() + 1
                ),
            )
        }
    };

    // Forward the client body as-is (tools, tool_choice, temperature, ...);
    // only override the model with the resolved id and force stream=true
    // (the backend rejects non-stream chat requests with code 11101).
    let mut payload = body.0.clone();
    payload["model"] = json!(wanted);
    payload["stream"] = json!(true);

    // The international backend rejects requests whose first message is not
    // system (code 11128). OpenCode always sends a system prompt first, so
    // this only affects direct API clients; prepend a neutral one if missing.
    if sess.intl {
        let needs_system = payload["messages"]
            .as_array()
            .and_then(|a| a.first())
            .map(|m| m["role"] != json!("system"))
            .unwrap_or(true);
        if needs_system {
            if let Some(msgs) = payload["messages"].as_array_mut() {
                msgs.insert(
                    0,
                    json!({"role": "system", "content": "You are a helpful AI assistant."}),
                );
            }
            log_line(
                &state,
                "intl backend: prepended system prompt (first message was not system)",
            );
        }
    }

    let res = match send_chat(&state, &sess, &payload, &req_id, &wanted).await {
        Ok(up) if up.status() == StatusCode::UNAUTHORIZED => {
            // The IDE may have refreshed its token since we cached ours: reload
            // once and retry only if the token actually changed.
            match token::session(true) {
                Some(s2) if s2.access_token != sess.access_token => {
                    log_line(&state, "upstream 401: reloaded IDE token, retrying once");
                    send_chat(&state, &s2, &payload, &req_id, &wanted).await
                }
                _ => Ok(up),
            }
        }
        other => other,
    };

    match res {
        Err(e) => {
            log_line(&state, &format!("upstream ERROR: {e}"));
            err_response(
                StatusCode::BAD_GATEWAY,
                format!("backend request failed: {e}"),
            )
        }
        Ok(up) => {
            let status =
                StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            if !status.is_success() {
                let bytes = up.bytes().await.unwrap_or_default();
                log_line(
                    &state,
                    &format!(
                        "upstream {status} model={wanted} req={req_id}: {}",
                        snippet(&bytes, 400)
                    ),
                );
                return upstream_error(status, &bytes);
            }
            if stream {
                // pass the backend's SSE stream straight through, logging its first bytes
                let byte_stream = up
                    .bytes_stream()
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e));
                let tee = LogStream {
                    inner: byte_stream,
                    buf: Vec::new(),
                    tail: Vec::new(),
                    total: 0,
                    state: state.clone(),
                    label: format!("stream {status} model={wanted} req={req_id}"),
                };
                Response::builder()
                    .status(status)
                    .header("content-type", "text/event-stream")
                    .header("cache-control", "no-cache")
                    .body(axum::body::Body::from_stream(tee))
                    .unwrap()
            } else {
                // The backend only speaks streaming: collect the SSE into one
                // OpenAI completion object for non-streaming clients.
                let bytes = up.bytes().await.unwrap_or_default();
                let text = String::from_utf8_lossy(&bytes);
                let completion = collect_completion(&text);
                let reply = completion["choices"][0]["message"]["content"]
                    .as_str()
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        match completion["choices"][0]["message"]["tool_calls"].as_array() {
                            Some(tcs) if !tcs.is_empty() => format!(
                                "<tool_calls: {}>",
                                tcs.iter()
                                    .filter_map(|t| t["function"]["name"].as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                            _ => String::new(),
                        }
                    });
                let quota_suffix = note_quota(&state, &completion["usage"])
                    .map(|n| format!(" [{n}]"))
                    .unwrap_or_default();
                log_line(
                    &state,
                    &format!(
                        "reply {status} model={wanted} req={req_id}: {}{quota_suffix}",
                        snippet(reply.as_bytes(), 300)
                    ),
                );
                Json(completion).into_response()
            }
        }
    }
}

/// Collect a complete OpenAI SSE stream ([DONE]-terminated) into one
/// chat.completion object. Content, reasoning_content and tool-call fragments
/// are concatenated per choice index; usage (if any chunk carries it) is kept.
fn collect_completion(text: &str) -> Value {
    #[derive(Default)]
    struct TcAcc {
        id: String,
        ty: String,
        name: String,
        args: String,
    }
    #[derive(Default)]
    struct ChoiceAcc {
        content: String,
        reasoning: String,
        tools: BTreeMap<usize, TcAcc>,
        finish: Option<String>,
    }

    let mut id = String::new();
    let mut model = String::new();
    let mut created: Value = json!(0);
    let mut usage: Option<Value> = None;
    let mut choices: BTreeMap<usize, ChoiceAcc> = BTreeMap::new();

    for line in text.lines() {
        let Some(data) = line.strip_prefix("data:").map(|s| s.trim()) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if id.is_empty() {
            id = chunk["id"].as_str().unwrap_or("").to_string();
        }
        if model.is_empty() {
            model = chunk["model"].as_str().unwrap_or("").to_string();
        }
        if created == json!(0) {
            created = chunk["created"].clone();
        }
        if chunk.get("usage").is_some_and(|u| !u.is_null()) {
            usage = Some(chunk["usage"].clone());
        }
        let Some(arr) = chunk["choices"].as_array() else {
            continue;
        };
        for (pos, choice) in arr.iter().enumerate() {
            let idx = choice["index"].as_u64().unwrap_or(pos as u64) as usize;
            let acc = choices.entry(idx).or_default();
            let delta = &choice["delta"];
            if let Some(s) = delta["content"].as_str() {
                acc.content.push_str(s);
            }
            if let Some(s) = delta["reasoning_content"].as_str() {
                acc.reasoning.push_str(s);
            }
            if let Some(tcs) = delta["tool_calls"].as_array() {
                for (tpos, tc) in tcs.iter().enumerate() {
                    let tidx = tc["index"].as_u64().unwrap_or(tpos as u64) as usize;
                    let tacc = acc.tools.entry(tidx).or_default();
                    if let Some(s) = tc["id"].as_str() {
                        if !s.is_empty() {
                            tacc.id = s.to_string();
                        }
                    }
                    if let Some(s) = tc["type"].as_str() {
                        if !s.is_empty() {
                            tacc.ty = s.to_string();
                        }
                    }
                    if let Some(s) = tc["function"]["name"].as_str() {
                        tacc.name.push_str(s);
                    }
                    if let Some(s) = tc["function"]["arguments"].as_str() {
                        tacc.args.push_str(s);
                    }
                }
            }
            if let Some(f) = choice["finish_reason"].as_str() {
                if !f.is_empty() {
                    acc.finish = Some(f.to_string());
                }
            }
        }
    }

    let out_choices: Vec<Value> = choices
        .into_iter()
        .map(|(idx, acc)| {
            let mut msg = json!({"role": "assistant", "content": acc.content});
            if !acc.reasoning.is_empty() {
                msg["reasoning_content"] = json!(acc.reasoning);
            }
            let tcs: Vec<Value> = acc
                .tools
                .values()
                .filter(|t| !t.id.is_empty() || !t.name.is_empty())
                .map(|t| {
                    json!({
                        "id": t.id,
                        "type": if t.ty.is_empty() { "function" } else { &t.ty },
                        "function": {"name": t.name, "arguments": t.args}
                    })
                })
                .collect();
            let has_tools = !tcs.is_empty();
            if has_tools {
                msg["tool_calls"] = Value::Array(tcs);
            }
            let finish = acc.finish.unwrap_or_else(|| {
                if has_tools {
                    "tool_calls".to_string()
                } else {
                    "stop".to_string()
                }
            });
            json!({"index": idx, "message": msg, "finish_reason": finish})
        })
        .collect();

    let mut top = json!({
        "id": if id.is_empty() { format!("chatcmpl-{}", uuid::Uuid::new_v4()) } else { id },
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": out_choices,
    });
    if let Some(u) = usage {
        top["usage"] = u;
    }
    top
}

/// Stream wrapper: passes bytes through untouched, logs the first 1 KiB and
/// the total size when the upstream stream ends.
struct LogStream<S> {
    inner: S,
    buf: Vec<u8>,
    tail: Vec<u8>,
    total: usize,
    state: AppState,
    label: String,
}

impl<S> Stream for LogStream<S>
where
    S: Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Unpin,
{
    type Item = Result<axum::body::Bytes, std::io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                self.total += chunk.len();
                if self.buf.len() < 1024 {
                    let take = (1024 - self.buf.len()).min(chunk.len());
                    self.buf.extend_from_slice(&chunk[..take]);
                }
                self.tail.extend_from_slice(&chunk);
                if self.tail.len() > 8192 {
                    let excess = self.tail.len() - 8192;
                    self.tail.drain(..excess);
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(e))) => {
                log_line(&self.state, &format!("{}: stream ERROR: {e}", self.label));
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                // Quota (CN) rides in the final usage chunk: scan the retained
                // tail for the last data: line carrying usage.quota.
                let tail_text = String::from_utf8_lossy(&self.tail);
                let mut quota_suffix = String::new();
                for line in tail_text.lines().rev() {
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let Ok(chunk_json) = serde_json::from_str::<Value>(data.trim()) else {
                        continue;
                    };
                    if let Some(usage) = chunk_json.get("usage") {
                        if let Some(n) = note_quota(&self.state, usage) {
                            quota_suffix = format!(" [{n}]");
                            break;
                        }
                    }
                }
                log_line(
                    &self.state,
                    &format!(
                        "{}: done total={}B first-bytes: {}{quota_suffix}",
                        self.label,
                        self.total,
                        snippet(&self.buf, 300)
                    ),
                );
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

// ---------------------------------------------------------------- main
#[tokio::main]
async fn main() {
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8791);
    let max_conc: usize = std::env::var("MAX_CONCURRENT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(3);
    let log_path = std::env::var("CODEBUDDY_PROXY_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("codebuddy-proxy.log"));
    let upstream_override = std::env::var("CODEBUDDY_UPSTREAM_BASE")
        .ok()
        .map(|s| s.trim_end_matches('/').to_string());

    let Some(startup_session) = token::session(true) else {
        eprintln!("No CodeBuddy login token found. Open CodeBuddy CN (or the international CodeBuddy) once and sign in,");
        eprintln!("or set CODEBUDDY_ACCESS_TOKEN=<access token> / CODEBUDDY_TOKEN_FILE=<path>.");
        eprintln!("Set CODEBUDDY_REGION=intl to prefer the international IDE login.");
        std::process::exit(1);
    };

    let http = reqwest::Client::new();
    let startup_upstream = upstream_override
        .clone()
        .unwrap_or_else(|| startup_session.upstream.to_string());
    let catalog = fetch_models(&http, &startup_upstream, &startup_session).await;
    println!(
        "[catalog] {} chat model(s): {}",
        catalog.len(),
        catalog
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );

    let state = AppState {
        http,
        upstream_override: upstream_override.map(Arc::from),
        catalog: Arc::new(catalog),
        sem: Arc::new(Semaphore::new(max_conc)),
        key: std::env::var("OPENAI_COMPAT_KEY").ok().map(Arc::from),
        log_path: Arc::new(log_path.clone()),
        last_quota: Arc::new(Mutex::new(None)),
    };
    println!("[log] writing to {}", log_path.display());

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/models", get(models))
        .route("/v1/quota", get(quota))
        .route("/v1/chat/completions", post(chat))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .unwrap();
    let lan = if host == "0.0.0.0" {
        local_ip_hint()
    } else {
        None
    };
    let mut urls = format!("http://127.0.0.1:{port}/v1");
    if let Some(ip) = lan {
        urls = format!("{urls} and http://{ip}:{port}/v1");
    }
    println!(
        "codebuddy-proxy: CodeBuddy ({}) on {urls} via {startup_upstream} (auth {})",
        if startup_session.intl { "intl" } else { "cn" },
        if state.key.is_some() { "on" } else { "OFF" }
    );
    if host != "127.0.0.1" && state.key.is_none() {
        eprintln!("[warn] listening on the LAN with NO auth - anyone on this network can spend your CodeBuddy credits.");
        eprintln!("       set OPENAI_COMPAT_KEY=<secret> and have clients send: Authorization: Bearer <secret>");
    }
    axum::serve(listener, app).await.unwrap();
}

/// First site-local IPv4 address, for the startup banner (best effort).
fn local_ip_hint() -> Option<String> {
    // cheap trick: a UDP "connect" picks a route without sending packets
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.168.0.1:1").ok()?;
    s.local_addr().ok().map(|a| a.ip().to_string())
}
