// CodeBuddy IDE login-token loading (macOS / Windows / Linux).
//
// Priority: CODEBUDDY_ACCESS_TOKEN env > token files (CODEBUDDY_TOKEN_FILE,
// ~/.codebuddy/token.json, ~/.codebuddy/credentials.json) > CodeBuddy CN IDE
// secret storage > international CodeBuddy IDE secret storage.
//
// The IDEs are Electron apps; their extension secrets live in the VSCode
// secret storage (state.vscdb ItemTable, "secret://" keys) encrypted with
// Electron safeStorage (= Chromium OSCrypt), whose format differs per OS:
//   macOS:   "v10" + AES-128-CBC, key = PBKDF2-HMAC-SHA1(keychain password,
//            "saltysalt", 1003 iters, 16 bytes), IV = 16 spaces. Password:
//            keychain service "<App> Safe Storage", account "<App> Key".
//   Linux:   "v11" + AES-128-CBC, PBKDF2 1 iter, password from libsecret
//            (application=<App>, xdg:schema=chrome_libsecret_os_crypt_password_v2);
//            or "v10" + literal password "peanuts" (basic_text fallback).
//   Windows: "v10" + AES-256-GCM (nonce 12 bytes after prefix, 16-byte tag);
//            the 32-byte key is DPAPI-wrapped base64 in "Local State"
//            (os_crypt.encrypted_key, "DPAPI"-prefixed blob).
//
// Read-only: this module never writes IDE files. The access token is cached
// for 60s and re-read on demand (force) after an upstream 401, mirroring
// freepi-proxy's "re-read the stored token" behaviour at a polite cadence.
// KWallet-only Linux setups are not covered natively (token file fallback).

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Session {
    pub access_token: String,
    #[allow(dead_code)]
    pub refresh_token: Option<String>,
    #[allow(dead_code)]
    pub uid: Option<String>,
    /// Upstream base for this session's region.
    pub upstream: &'static str,
    /// `x-domain` header value the regional gateway expects.
    pub x_domain: &'static str,
    /// International region (www.codebuddy.ai): chat additionally requires
    /// official-client trace headers and a leading system message upstream.
    pub intl: bool,
}

struct Source {
    /// Electron app name == user-data directory name on every platform.
    app: &'static str,
    secret_key: &'static str,
    upstream: &'static str,
    x_domain: &'static str,
    intl: bool,
}

const CN: Source = Source {
    app: "CodeBuddy CN",
    secret_key: "planning-genie.new.accessTokencn",
    upstream: "https://copilot.tencent.com",
    x_domain: "www.codebuddy.cn",
    intl: false,
};

const INTL: Source = Source {
    app: "CodeBuddy",
    secret_key: "planning-genie.new.accessToken",
    upstream: "https://www.codebuddy.ai",
    x_domain: "www.codebuddy.ai",
    intl: true,
};

fn home() -> Option<PathBuf> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(PathBuf::from)
}

/// Electron user-data dir for an app, per platform.
fn user_data_dir(app: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        home()?.join("Library/Application Support").join(app).into()
    }
    #[cfg(target_os = "linux")]
    {
        let base = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| home()?.join(".config").into());
        base?.join(app).into()
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var("APPDATA").ok()?;
        PathBuf::from(appdata).join(app).into()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = app;
        None
    }
}

fn parse_session(pt: &[u8], src: &Source) -> Option<Session> {
    let obj: Value = serde_json::from_slice(pt).ok()?;
    Some(Session {
        access_token: obj["auth"]["accessToken"].as_str()?.to_string(),
        refresh_token: obj["auth"]["refreshToken"].as_str().map(|s| s.to_string()),
        uid: obj["account"]["uid"].as_str().map(|s| s.to_string()),
        upstream: src.upstream,
        x_domain: src.x_domain,
        intl: src.intl,
    })
}

// ---------------------------------------------------------------- PBKDF2/HMAC-SHA1 + AES-128-CBC (macOS/Linux formats)
fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    use sha1::{Digest, Sha1};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..20].copy_from_slice(&Sha1::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0u8; 64];
    let mut opad = [0u8; 64];
    for i in 0..64 {
        ipad[i] = k[i] ^ 0x36;
        opad[i] = k[i] ^ 0x5c;
    }
    let mut inner = Sha1::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();
    let mut outer = Sha1::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn pbkdf2_hmac_sha1(password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
    let mut written = 0usize;
    let mut block: u32 = 1;
    while written < out.len() {
        let mut msg = Vec::with_capacity(salt.len() + 4);
        msg.extend_from_slice(salt);
        msg.extend_from_slice(&block.to_be_bytes());
        let mut u = hmac_sha1(password, &msg);
        let mut t = u;
        for _ in 1..iterations {
            u = hmac_sha1(password, &u);
            for i in 0..20 {
                t[i] ^= u[i];
            }
        }
        let take = (out.len() - written).min(20);
        out[written..written + take].copy_from_slice(&t[..take]);
        written += take;
        block += 1;
    }
}

fn decrypt_aes128_cbc(password: &[u8], iterations: u32, ciphertext: &[u8]) -> Option<Vec<u8>> {
    use aes::Aes128;
    use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
    let mut key = [0u8; 16];
    pbkdf2_hmac_sha1(password, b"saltysalt", iterations, &mut key);
    let cipher = cbc::Decryptor::<Aes128>::new((&key).into(), (&[0x20u8; 16]).into());
    cipher.decrypt_padded_vec_mut::<Pkcs7>(ciphertext).ok()
}

// ---------------------------------------------------------------- platform passwords
#[cfg(target_os = "macos")]
fn platform_password(app: &str) -> Option<String> {
    let service = format!("{app} Safe Storage");
    let account = format!("{app} Key");
    let out = Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            &service,
            "-a",
            &account,
            "-w",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout)
        .trim_end_matches(['\n', '\r'])
        .to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

#[cfg(target_os = "linux")]
fn platform_password(app: &str) -> Option<String> {
    // Chromium OSCrypt on Linux: libsecret item keyed by
    // application=<app name>, xdg:schema=chrome_libsecret_os_crypt_password_v2.
    // A couple of fallbacks for older/alternate Electron builds.
    let service = format!("{app} Safe Storage");
    let account = format!("{app} Key");
    let candidates: Vec<Vec<String>> = vec![
        vec![
            "lookup".into(),
            "application".into(),
            app.into(),
            "xdg:schema".into(),
            "chrome_libsecret_os_crypt_password_v2".into(),
        ],
        vec![
            "lookup".into(),
            "application".into(),
            app.into(),
            "xdg:schema".into(),
            "chrome_libsecret_os_crypt_password".into(),
        ],
        vec![
            "lookup".into(),
            "service".into(),
            service,
            "account".into(),
            account,
        ],
        vec!["lookup".into(), "application".into(), app.into()],
    ];
    for args in candidates {
        let Ok(out) = Command::new("secret-tool").args(&args).output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let s = String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(['\n', '\r'])
            .to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform_password(_app: &str) -> Option<String> {
    None
}

// ---------------------------------------------------------------- Windows DPAPI (via PowerShell, no extra deps)
#[cfg(target_os = "windows")]
fn dpapi_unprotect(blob: &[u8]) -> Option<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    use std::io::Write;
    // ProtectedData.Unprotect(current-user DPAPI). Blob goes in on stdin as
    // base64, plaintext comes back base64 on stdout - no secrets in argv.
    const SCRIPT: &str = "$ErrorActionPreference='Stop'; \
        try { Add-Type -AssemblyName System.Security.Cryptography.ProtectedData } catch {}; \
        $b=[Convert]::FromBase64String([Console]::In.ReadToEnd().Trim()); \
        $p=[System.Security.Cryptography.ProtectedData]::Unprotect($b,$null, \
            [System.Security.Cryptography.DataProtectionScope]::CurrentUser); \
        [Console]::Out.Write([Convert]::ToBase64String($p))";
    for exe in ["powershell.exe", "pwsh.exe"] {
        let child = Command::new(exe)
            .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn();
        let Ok(mut child) = child else { continue };
        if let Some(mut stdin) = child.stdin.take() {
            if stdin.write_all(B64.encode(blob).as_bytes()).is_err() {
                continue;
            }
        }
        let Ok(out) = child.wait_with_output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        if let Ok(pt) = B64.decode(text.trim()) {
            if !pt.is_empty() {
                return Some(pt);
            }
        }
    }
    None
}

/// Windows: the 32-byte AES key from "<userData>/Local State" (DPAPI-wrapped).
#[cfg(target_os = "windows")]
fn windows_local_state_key(app: &str) -> Option<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    let path = user_data_dir(app)?.join("Local State");
    let raw = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let encoded = v["os_crypt"]["encrypted_key"].as_str()?;
    let decoded = B64.decode(encoded).ok()?;
    let blob = decoded.strip_prefix(b"DPAPI")?;
    let key = dpapi_unprotect(blob)?;
    if key.len() == 32 {
        Some(key)
    } else {
        None
    }
}

#[cfg(target_os = "windows")]
fn decrypt_windows(src: &Source, raw: &[u8]) -> Option<Session> {
    use aes_gcm::{aead::Payload, Aes256Gcm, KeyInit, Nonce};
    if raw.len() < 3 || &raw[..3] != b"v10" {
        return None;
    }
    let body = &raw[3..];
    // Current format: AES-256-GCM, nonce = first 12 bytes, tag appended.
    if let Some(key) = windows_local_state_key(src.app) {
        if body.len() >= 12 + 16 {
            let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
            let nonce = Nonce::from_slice(&body[..12]);
            if let Ok(pt) = cipher.decrypt(
                nonce,
                Payload {
                    msg: &body[12..],
                    aad: &[],
                },
            ) {
                if let Some(s) = parse_session(&pt, src) {
                    return Some(s);
                }
            }
        }
    }
    // Legacy format: the payload itself is a DPAPI blob.
    if let Some(pt) = dpapi_unprotect(body) {
        if let Some(s) = parse_session(&pt, src) {
            return Some(s);
        }
    }
    None
}

// ---------------------------------------------------------------- secret-storage reading + dispatch
/// Decode a state.vscdb secret value into raw ciphertext bytes.
/// Handles Node Buffer JSON (`{"type":"Buffer","data":[...]}`), the newer
/// `{"data":"<base64>"}` shape, and a bare base64 string.
fn stored_bytes(stored: &str) -> Option<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    let trimmed = stored.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return match v.get("data")? {
            Value::Array(arr) => {
                let mut out = Vec::with_capacity(arr.len());
                for n in arr {
                    out.push(u8::try_from(n.as_u64()?).ok()?);
                }
                Some(out)
            }
            Value::String(s) => B64.decode(s).ok(),
            _ => None,
        };
    }
    B64.decode(trimmed).ok()
}

fn decrypt_session(src: &Source, raw: &[u8]) -> Option<Session> {
    if raw.len() < 4 {
        return None;
    }
    let prefix = &raw[..3];
    let body = &raw[3..];

    #[cfg(target_os = "windows")]
    {
        if prefix == b"v10" {
            return decrypt_windows(src, raw);
        }
    }

    // (password, pbkdf2 iterations) candidates by platform + prefix.
    let mut tries: Vec<(String, u32)> = Vec::new();
    if prefix == b"v11" {
        // Linux libsecret-backed keys (Chromium freedesktop provider).
        if let Some(pw) = platform_password(src.app) {
            tries.push((pw, 1));
        }
    } else if prefix == b"v10" {
        #[cfg(target_os = "macos")]
        if let Some(pw) = platform_password(src.app) {
            tries.push((pw, 1003));
        }
        #[cfg(target_os = "linux")]
        {
            // basic_text fallback first (no secret store configured),
            // then a real libsecret password if one exists.
            tries.push(("peanuts".to_string(), 1));
            if let Some(pw) = platform_password(src.app) {
                tries.push((pw, 1));
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        tries.push(("peanuts".to_string(), 1));
    } else {
        return None;
    }

    for (pw, iters) in tries {
        if let Some(pt) = decrypt_aes128_cbc(pw.as_bytes(), iters, body) {
            if let Some(s) = parse_session(&pt, src) {
                return Some(s);
            }
        }
    }
    None
}

fn load_from_source(src: &Source) -> Option<Session> {
    let db_path = user_data_dir(src.app)?.join("User/globalStorage/state.vscdb");
    let conn =
        rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    let pattern = format!("%\"key\":\"{}\"%", src.secret_key);
    let stored: String = conn
        .query_row(
            "select value from ItemTable where key like ?1",
            rusqlite::params![pattern],
            |r| r.get(0),
        )
        .ok()?;
    let raw = stored_bytes(&stored)?;
    decrypt_session(src, &raw)
}

// ---------------------------------------------------------------- token files (all platforms)
fn session_from_token_text(text: &str) -> Option<Session> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if t.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            let access = v["auth"]["accessToken"]
                .as_str()
                .or_else(|| v["accessToken"].as_str())
                .or_else(|| v["token"].as_str());
            if let Some(at) = access {
                return Some(Session {
                    access_token: at.to_string(),
                    refresh_token: v["auth"]["refreshToken"].as_str().map(|s| s.to_string()),
                    uid: v["account"]["uid"].as_str().map(|s| s.to_string()),
                    upstream: CN.upstream,
                    x_domain: CN.x_domain,
                    intl: false,
                });
            }
        }
        return None;
    }
    // Bare token: first line, no whitespace inside.
    let tok = t.lines().next()?.trim();
    if tok.is_empty() || tok.len() > 8192 || tok.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    Some(Session {
        access_token: tok.to_string(),
        refresh_token: None,
        uid: None,
        upstream: CN.upstream,
        x_domain: CN.x_domain,
        intl: false,
    })
}

fn load_token_files() -> Option<Session> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("CODEBUDDY_TOKEN_FILE") {
        if !p.trim().is_empty() {
            candidates.push(PathBuf::from(p));
        }
    }
    if let Some(h) = home() {
        candidates.push(h.join(".codebuddy/token.json"));
        candidates.push(h.join(".codebuddy/credentials.json"));
    }
    for p in candidates {
        if let Ok(txt) = std::fs::read_to_string(&p) {
            if let Some(s) = session_from_token_text(&txt) {
                return Some(s);
            }
        }
    }
    None
}

/// Fresh load, ignoring the cache: env token, then (explicit region ? native
/// IDE logins in region order, then token files : token files, then CN, INTL).
pub fn load_session() -> Option<Session> {
    if let Ok(t) = std::env::var("CODEBUDDY_ACCESS_TOKEN") {
        if !t.trim().is_empty() {
            return Some(Session {
                access_token: t,
                refresh_token: None,
                uid: None,
                upstream: CN.upstream,
                x_domain: CN.x_domain,
                intl: false,
            });
        }
    }
    // Native IDE sources. An explicit CODEBUDDY_REGION (cn|intl) pins this
    // instance to that region's IDE login first (token files only as fallback)
    // - this is what lets CN and INTL instances run side by side on different
    // ports. Without it: token files first, then CN, then INTL.
    let region = std::env::var("CODEBUDDY_REGION")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| v == "cn" || v == "intl");
    let (first, second) = match region.as_deref() {
        Some("intl") => (&INTL, &CN),
        _ => (&CN, &INTL),
    };
    if region.is_some() {
        return load_from_source(first)
            .or_else(|| load_from_source(second))
            .or_else(load_token_files);
    }
    if let Some(s) = load_token_files() {
        return Some(s);
    }
    load_from_source(first).or_else(|| load_from_source(second))
}

struct Cache {
    session: Session,
    at: Instant,
}

fn cache() -> &'static Mutex<Option<Cache>> {
    static C: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// Cached session (60s TTL). `force` re-reads the sources (used after a 401,
/// when the IDE may have refreshed its own copy in the meantime).
pub fn session(force: bool) -> Option<Session> {
    let mut guard = cache().lock().ok()?;
    if !force {
        if let Some(c) = guard.as_ref() {
            if c.at.elapsed() < Duration::from_secs(60) {
                return Some(c.session.clone());
            }
        }
    }
    let s = load_session()?;
    *guard = Some(Cache {
        session: s.clone(),
        at: Instant::now(),
    });
    Some(s)
}
