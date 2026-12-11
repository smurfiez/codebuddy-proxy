// CodeBuddy IDE login-token loading (macOS).
//
// Order: CODEBUDDY_ACCESS_TOKEN env, then the CodeBuddy CN IDE's VSCode secret
// storage, then the international CodeBuddy IDE's. The IDE stores its session
// JSON encrypted in state.vscdb ("secret://" ItemTable rows): a Node Buffer
// JSON blob, "v10"-prefixed AES-128-CBC ciphertext, key derived from the
// keychain "Safe Storage" password via PBKDF2-SHA1(salt="saltysalt", 1003
// iterations), IV = 16 space bytes. Plaintext: {account:{uid},auth:{...}}.
//
// Read-only: this module never writes the IDE databases. The access token is
// cached for 60s and re-read on demand (force) after an upstream 401, mirroring
// freepi-proxy's "re-read the stored token" behaviour at a polite cadence.

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub struct Session {
    pub access_token: String,
    #[allow(dead_code)]
    pub refresh_token: Option<String>,
    #[allow(dead_code)]
    pub uid: Option<String>,
}

struct Source {
    // relative to ~/Library/Application Support/
    db_rel: &'static str,
    keychain_service: &'static str,
    keychain_account: &'static str,
    secret_key: &'static str,
}

const CN: Source = Source {
    db_rel: "CodeBuddy CN/User/globalStorage/state.vscdb",
    keychain_service: "CodeBuddy CN Safe Storage",
    keychain_account: "CodeBuddy CN Key",
    secret_key: "planning-genie.new.accessTokencn",
};

const INTL: Source = Source {
    db_rel: "CodeBuddy/User/globalStorage/state.vscdb",
    keychain_service: "CodeBuddy Safe Storage",
    keychain_account: "CodeBuddy Key",
    secret_key: "planning-genie.new.accessToken",
};

fn home() -> Option<PathBuf> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(PathBuf::from)
}

fn keychain_password(service: &str, account: &str) -> Option<String> {
    let out = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout)
        .trim_end_matches(['\n', '\r'])
        .to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Decrypt a VSCode secret-storage value (Buffer JSON, "v10" prefix) into a Session.
fn decrypt(password: &str, stored: &str) -> Option<Session> {
    use aes::Aes128;
    use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};

    let v: Value = serde_json::from_str(stored).ok()?;
    let arr = v.get("data")?.as_array()?;
    let mut raw: Vec<u8> = Vec::with_capacity(arr.len());
    for n in arr {
        raw.push(u8::try_from(n.as_u64()?).ok()?);
    }
    if raw.len() < 4 || &raw[..3] != b"v10" {
        return None;
    }
    raw.drain(..3);

    let mut key = [0u8; 16];
    pbkdf2_hmac_sha1(password.as_bytes(), b"saltysalt", 1003, &mut key);
    let cipher = cbc::Decryptor::<Aes128>::new((&key).into(), (&[0x20u8; 16]).into());
    let pt = cipher.decrypt_padded_vec_mut::<Pkcs7>(&raw).ok()?;

    let obj: Value = serde_json::from_slice(&pt).ok()?;
    Some(Session {
        access_token: obj["auth"]["accessToken"].as_str()?.to_string(),
        refresh_token: obj["auth"]["refreshToken"].as_str().map(|s| s.to_string()),
        uid: obj["account"]["uid"].as_str().map(|s| s.to_string()),
    })
}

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

fn load_from_source(src: &Source) -> Option<Session> {
    let db_path = home()?
        .join("Library/Application Support")
        .join(src.db_rel);
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    let pattern = format!("%\"key\":\"{}\"%", src.secret_key);
    let stored: String = conn
        .query_row(
            "select value from ItemTable where key like ?1",
            rusqlite::params![pattern],
            |r| r.get(0),
        )
        .ok()?;
    let password = keychain_password(src.keychain_service, src.keychain_account)?;
    decrypt(&password, &stored)
}

/// Fresh load, ignoring the cache: env override, then CN IDE, then INTL IDE.
pub fn load_session() -> Option<Session> {
    if let Ok(t) = std::env::var("CODEBUDDY_ACCESS_TOKEN") {
        if !t.trim().is_empty() {
            return Some(Session {
                access_token: t,
                refresh_token: None,
                uid: None,
            });
        }
    }
    load_from_source(&CN).or_else(|| load_from_source(&INTL))
}

struct Cache {
    session: Session,
    at: Instant,
}

fn cache() -> &'static Mutex<Option<Cache>> {
    static C: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// Cached access token (60s TTL). `force` re-reads the sources (used after a 401,
/// when the IDE may have refreshed its own copy in the meantime).
pub fn access_token(force: bool) -> Option<String> {
    let mut guard = cache().lock().ok()?;
    if !force {
        if let Some(c) = guard.as_ref() {
            if c.at.elapsed() < Duration::from_secs(60) {
                return Some(c.session.access_token.clone());
            }
        }
    }
    let session = load_session()?;
    let tok = session.access_token.clone();
    *guard = Some(Cache {
        session,
        at: Instant::now(),
    });
    Some(tok)
}
