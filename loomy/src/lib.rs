//! Loomy（com.loomy.desktop）账号切换插件。
//!
//! Loomy 是 Electron 应用，用户数据目录是 `~/.loomy`（进程启动参数 `--user-data-dir`）。
//! 当前登录态 = 分区 `loomy-auth` 里的会话 Cookie `loomy_web_session`（Chromium `v10`
//! 加密，密钥在钥匙串条目「Loomy Safe Storage」）。`~/Library/Application Support/loomy/auth-session.json`
//! 是旧版客户端遗留的文件，新版已不再读写它。
//!
//! 快照 = `~/.loomy/Partitions/loomy-auth/Cookies` + 两个 Local Storage leveldb 目录
//! （auth 分区、根分区里按账号缓存的头像 / 积分等界面状态，切号时一并换掉，避免串号）。
//! 账号身份（手机号）通过 `GET https://loomy.xunfei.cn/api/workspace/auth/me` 获取；
//! 拿不到（离线 / 钥匙串被拒）时退化为「会话指纹」命名，不影响捕获与切换。

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use sha2::{Digest, Sha256};
use switchdock_plugin_sdk as sdk;

mod checkin;
mod instance;
mod quota;
mod sessions;

sdk::export_provider!(handle);

pub const ID: &str = "loomy";
const BUNDLE: &str = "com.loomy.desktop";
const COOKIES_FILE: &str = "~/.loomy/Partitions/loomy-auth/Cookies";
const LEVELDB_DIRS: [&str; 2] = [
    "~/.loomy/Partitions/loomy-auth/Local Storage/leveldb",
    "~/.loomy/Local Storage/leveldb",
];
const KEYCHAIN_SERVICE: &str = "Loomy Safe Storage";
const ME_URL: &str = "https://loomy.xunfei.cn/api/workspace/auth/me";
const COOKIE_NAME: &str = "loomy_web_session";
const COOKIE_HOST: &str = "loomy.xunfei.cn";
const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";
/// 虚拟文件：从 Agent2API 导出 JSON 导入的账号，快照里只带这份会话描述（不落盘到 ~/.loomy）。
/// 切换时插件用服务端会话令牌在真实的 Cookies 库里注入一条加密 Cookie。
const IMPORT_FILE: &str = "~/.loomy/Partitions/loomy-auth/switchdock-import.json";
const IMPORT_FORMAT: &str = "agent2api-account";
/// Agent2API 导出的 32 位 hex 令牌只认 `Authorization: Bearer`，而 Loomy 桌面端只认
/// 网站会话 Cookie。官方客户端「浏览器登录」在服务端有一整套票据握手：
/// `desktop-handoff`（Bearer 令牌换一次性票据）→ `preview`（拿 challenge + 握手 Cookie）
/// → `exchange`（下发真正的 `loomy_web_session` 网站会话）。切换时按这条链路现换现用，
/// 因此导入的账号也能让桌面端真正进入已登录状态。
const HANDOFF_URL: &str = "https://loomy.xunfei.cn/api/workspace/auth/desktop-handoff";
const PREVIEW_URL: &str = "https://loomy.xunfei.cn/api/workspace/auth/desktop-handoff/preview";
const EXCHANGE_URL: &str = "https://loomy.xunfei.cn/api/workspace/auth/desktop-handoff/exchange";
const HANDOFF_COOKIE_PREFIX: &str = "loomy_desktop_handoff_";
const SITE_ORIGIN: &str = "https://loomy.xunfei.cn";
/// Chromium 时间戳（1601-01-01 起的微秒）与 Unix 毫秒的换算。
const CHROME_EPOCH_OFFSET_MS: i64 = 11_644_473_600_000;
/// 注入 Cookie 的有效期（Chromium 上限 400 天；服务端会话过期时间由服务端决定）。
const INJECT_COOKIE_DAYS: i64 = 365;

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;
type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

fn meta() -> Value {
    json!({
        "id": ID,
        "label": "Loomy",
        "order": 20,
        "client": { "bundleId": BUNDLE, "appName": "Loomy" },
        "capabilities": { "capture": true, "apply": true, "relaunch": true, "quota": true, "checkin": true, "multiInstance": true, "sessionSharing": true, "imports": [IMPORT_FORMAT] },
        "hint": "在 Loomy 里登录要保存的账号，回到这里点「捕获当前账号」；切换时会自动退出并重新启动 Loomy。也支持导入 Agent2API 导出的账号 JSON、查询积分额度与每日签到；点账号旁的「多开」可在独立数据目录里再起一个 Loomy 窗口。Loomy 的本机会话库不区分账号，所有账号天然共享同一份本机会话与项目。",
        "storage": [COOKIES_FILE, LEVELDB_DIRS[0], LEVELDB_DIRS[1], IMPORT_FILE]
    })
}

fn format_phone(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 11 {
        format!("{} {} {}", &digits[0..3], &digits[3..7], &digits[7..11])
    } else {
        raw.to_string()
    }
}

// ─────────────────────────── 读取会话 Cookie ───────────────────────────

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let digit = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        out.push((digit(pair[0])? << 4) | digit(pair[1])?);
    }
    Some(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 与 `decrypt_cookie` 对应的加密：`v10` + AES-128-CBC(PKCS7)，明文 = SHA256(host_key) + 值。
fn encrypt_cookie(host: &str, plaintext: &str, password: &str) -> Vec<u8> {
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), b"saltysalt", 1003, &mut key);
    let iv = [0x20u8; 16];
    let host_hash = Sha256::digest(host.as_bytes());
    let mut payload = Vec::with_capacity(host_hash.len() + plaintext.len());
    payload.extend_from_slice(&host_hash);
    payload.extend_from_slice(plaintext.as_bytes());
    let ciphertext = Aes128CbcEnc::new(&key.into(), &iv.into())
        .encrypt_padded_vec_mut::<Pkcs7>(&payload);
    let mut out = Vec::with_capacity(3 + ciphertext.len());
    out.extend_from_slice(b"v10");
    out.extend_from_slice(&ciphertext);
    out
}

/// Chromium macOS 的 `v10` Cookie 解密：密钥 = PBKDF2-HMAC-SHA1(钥匙串口令, "saltysalt", 1003)，
/// AES-128-CBC，IV 为 16 个空格；新版本明文前还拼了 SHA256(host_key)。
fn decrypt_cookie(host: &str, encrypted: &[u8], password: &str) -> Result<Vec<u8>> {
    if encrypted.starts_with(b"v10") || encrypted.starts_with(b"v11") {
        let mut key = [0u8; 16];
        pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), b"saltysalt", 1003, &mut key);
        let iv = [0x20u8; 16];
        let plain = Aes128CbcDec::new(&key.into(), &iv.into())
            .decrypt_padded_vec_mut::<Pkcs7>(&encrypted[3..])
            .map_err(|_| Error::coded("Loomy 会话 Cookie 解密失败", "cookie_decrypt"))?;
        let host_hash = Sha256::digest(host.as_bytes());
        if plain.starts_with(&host_hash) {
            return Ok(plain[host_hash.len()..].to_vec());
        }
        return Ok(plain);
    }
    // 未加密的明文 Cookie
    Ok(encrypted.to_vec())
}

/// 从 Cookies 查询结果里解出 `loomy_web_session` 令牌；没有该 Cookie 时返回 `Ok(None)`。
fn token_from_rows(rows: &[Value]) -> Result<Option<String>> {
    let Some(row) = rows
        .iter()
        .find(|r| r["name"].as_str() == Some(COOKIE_NAME))
    else {
        return Ok(None);
    };
    let host = row["host_key"].as_str().unwrap_or(COOKIE_HOST);
    let plaintext = row["value"].as_str().unwrap_or("");
    if !plaintext.is_empty() {
        return Ok(Some(plaintext.to_string()));
    }
    let encrypted_hex = row["encrypted"].as_str().unwrap_or("");
    let encrypted = hex_decode(encrypted_hex)
        .ok_or_else(|| Error::coded("Loomy 会话 Cookie 数据损坏", "cookie_decrypt"))?;
    if encrypted.is_empty() {
        return Ok(None);
    }
    let password = sdk::keychain_password(KEYCHAIN_SERVICE)?;
    let decrypted = decrypt_cookie(host, &encrypted, &password)?;
    let token = String::from_utf8(decrypted)
        .map_err(|_| Error::coded("Loomy 会话 Cookie 不是有效文本", "cookie_decrypt"))?;
    let token = token.trim().to_string();
    if token.is_empty() {
        Ok(None)
    } else {
        Ok(Some(token))
    }
}

const COOKIE_SELECT: &str =
    "SELECT host_key, name, value, hex(encrypted_value) AS encrypted FROM cookies WHERE name = 'loomy_web_session'";

/// 返回当前 Loomy 的会话令牌；没有登录（没有该 Cookie）时返回 `Ok(None)`。
fn session_token() -> Result<Option<String>> {
    session_token_at(COOKIES_FILE)
}

/// 读取指定 Cookies 库（主目录或隔离多开实例目录）里的 `loomy_web_session` 令牌。
fn session_token_at(cookies_path: &str) -> Result<Option<String>> {
    if !sdk::fs_exists(cookies_path) {
        return Ok(None);
    }
    let rows = sdk::sqlite_query(cookies_path, COOKIE_SELECT)?;
    token_from_rows(&rows)
}

/// 虚拟临时库路径：把账号快照里的 Cookies 库落到切换坞自己的 tmp 目录，
/// 用通用 sqlite 桥查询后立即删除（不碰 Loomy 当前正在使用的 Cookies）。
const QUOTA_TMP_DB: &str = "~/Library/Application Support/SwitchDock/tmp/loomy-quota-cookies.db";

/// 从账号快照的 `Cookies` 文件解出该账号自己的 `loomy_web_session`。
/// 用于按「同一客户端整批账号」查询额度：不读取客户端当前登录的 Cookies。
fn snapshot_session_token(files: &[Value]) -> Result<Option<String>> {
    let Some(file) = files
        .iter()
        .find(|f| f["path"].as_str() == Some(COOKIES_FILE))
    else {
        return Ok(None);
    };
    let raw = base64::engine::general_purpose::STANDARD
        .decode(file["data"].as_str().unwrap_or(""))
        .map_err(|_| Error::coded("Loomy 快照里的 Cookies 数据损坏", "snapshot_invalid"))?;
    if raw.is_empty() {
        return Ok(None);
    }
    if !raw.starts_with(SQLITE_MAGIC) {
        return Err(Error::coded("Loomy 快照里的 Cookies 不是有效的数据库", "snapshot_invalid"));
    }
    sdk::fs_write_bytes(QUOTA_TMP_DB, &raw, Some(0o600))?;
    let result = sdk::sqlite_query(QUOTA_TMP_DB, COOKIE_SELECT).and_then(|rows| token_from_rows(&rows));
    let _ = sdk::fs_remove(QUOTA_TMP_DB);
    result
}

// ─────────────────────────── 账号身份 ───────────────────────────

fn identity_from_profile(profile: &Value) -> Value {
    let uid = match &profile["userId"] {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    };
    let phone = match &profile["phone"] {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    };
    let masked_raw = profile["maskedPhone"].as_str().unwrap_or("").trim().to_string();
    // 「****」「***」这类纯掩码不算手机号信息
    let masked = if masked_raw.chars().any(|c| c.is_ascii_digit()) { masked_raw } else { String::new() };
    let pretty = format_phone(&phone);
    let suggested = if !pretty.is_empty() {
        pretty.clone()
    } else if !masked.is_empty() {
        masked.clone()
    } else {
        format!("Loomy · {}", uid.chars().take(8).collect::<String>())
    };
    let mut detail = Vec::new();
    if !uid.is_empty() {
        detail.push(format!("UID {uid}"));
    }
    if !phone.is_empty() || !masked.is_empty() {
        detail.push("手机号登录".to_string());
    }
    json!({
        "uid": uid,
        "suggestedName": suggested,
        "detail": detail.join(" · "),
        "avatarUrl": Value::Null,
        "phone": if phone.is_empty() { masked } else { phone },
    })
}

/// 拿不到手机号时的退化身份：用会话令牌的 SHA-256 前缀做 uid（同一会话内稳定）。
fn fallback_identity(token: &str) -> Value {
    let digest = Sha256::digest(token.as_bytes());
    let hex: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    json!({
        "uid": format!("session-{hex}"),
        "suggestedName": format!("Loomy · {}", &hex[..8.min(hex.len())]),
        "detail": format!("UID session-{hex} · 手机号登录（暂时无法联网确认手机号）"),
        "avatarUrl": Value::Null,
    })
}

fn set_cookie_pairs(headers: &Value) -> Vec<(String, String)> {
    headers
        .get("set-cookie")
        .and_then(Value::as_array)
        .map(|lines| {
            lines
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|line| {
                    let first = line.split(';').next()?.trim();
                    let (name, value) = first.split_once('=')?;
                    Some((name.trim().to_string(), value.trim().to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_handoff_json(status: i64, body: &str, step: &str) -> Result<Value> {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if (200..300).contains(&status) && value["success"].as_bool() == Some(true) {
        return Ok(value["data"].clone());
    }
    if status == 401 || status == 403 {
        return Err(Error::coded(
            "Loomy 账号会话已失效，请到 Agent2API 重新登录并导出该账号后再导入",
            "loomy_import_expired",
        ));
    }
    if status == 409 {
        return Err(Error::coded(
            format!("Loomy 登录握手（{step}）票据已过期，请再试一次"),
            "loomy_session_exchange_failed",
        ));
    }
    let detail = value["error"].as_str().unwrap_or("").to_string();
    Err(Error::coded(
        format!("Loomy 登录握手（{step}）失败：HTTP {status} {detail}"),
        "loomy_session_exchange_failed",
    ))
}

fn handoff_headers(extra: Value) -> Value {
    let mut headers = json!({
        "Accept": "application/json",
        "Content-Type": "application/json",
        "Origin": SITE_ORIGIN,
        "Referer": format!("{SITE_ORIGIN}/auth/desktop"),
    });
    if let (Some(map), Value::Object(extra)) = (headers.as_object_mut(), extra) {
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    headers
}

/// 用 Agent2API 导出的账号令牌，走官方桌面登录握手换一个真正的 `loomy_web_session`
/// 网站会话（桌面端只认这种会话 Cookie）。
fn exchange_web_session(token: &str) -> Result<String> {
    let clean = token.trim();
    if clean.is_empty() {
        return Err(Error::coded("Loomy 会话不能为空", "loomy_import_invalid"));
    }
    // 1) Bearer 令牌 → 一次性票据
    let (status, body, _) = sdk::http_request_full(
        "POST",
        HANDOFF_URL,
        handoff_headers(json!({ "Authorization": format!("Bearer {clean}") })),
        Some("{}"),
        Some(15000),
    )?;
    let ticket_data = parse_handoff_json(status, &body, "请求票据")?;
    let ticket = ticket_data["ticket"].as_str().unwrap_or("").trim().to_string();
    if ticket.is_empty() {
        return Err(Error::coded(
            "Loomy 登录握手没有返回票据",
            "loomy_session_exchange_failed",
        ));
    }
    // 2) 校验票据 → challenge + 握手 Cookie
    let (status, body, headers) = sdk::http_request_full(
        "POST",
        PREVIEW_URL,
        handoff_headers(json!({})),
        Some(&json!({ "ticket": ticket }).to_string()),
        Some(15000),
    )?;
    let preview = parse_handoff_json(status, &body, "校验票据")?;
    let challenge = preview["challenge"].as_str().unwrap_or("").trim().to_string();
    if challenge.is_empty() {
        return Err(Error::coded(
            "Loomy 登录握手没有返回校验码",
            "loomy_session_exchange_failed",
        ));
    }
    let needs_confirm = preview["requiresConfirmation"].as_bool().unwrap_or(false);
    let handoff_cookie = set_cookie_pairs(&headers)
        .into_iter()
        .find(|(name, _)| name.starts_with(HANDOFF_COOKIE_PREFIX));
    // 3) 确认兑换 → Set-Cookie: loomy_web_session=...
    let mut request_headers = handoff_headers(json!({}));
    if let Some((name, value)) = handoff_cookie {
        request_headers["Cookie"] = json!(format!("{name}={value}"));
    }
    let payload = if needs_confirm {
        json!({ "ticket": ticket, "challenge": challenge, "confirmed": true })
    } else {
        json!({ "ticket": ticket, "challenge": challenge })
    };
    let (status, body, headers) = sdk::http_request_full(
        "POST",
        EXCHANGE_URL,
        request_headers,
        Some(&payload.to_string()),
        Some(15000),
    )?;
    let _ = parse_handoff_json(status, &body, "兑换会话")?;
    let session = set_cookie_pairs(&headers)
        .into_iter()
        .find(|(name, value)| name == COOKIE_NAME && !value.is_empty())
        .map(|(_, value)| value);
    session.ok_or_else(|| {
        Error::coded(
            "Loomy 登录握手没有下发网站会话 Cookie",
            "loomy_session_exchange_failed",
        )
    })
}

#[allow(dead_code)]
enum ProfileLookup {
    Found(Value),
    Unauthorized,
    Unavailable(String),
}

/// 查当前用户信息：先按桌面端网页会话（Cookie）查；401 时回退 `Authorization: Bearer`
/// ——Agent2API 导出的 Loomy 会话令牌（32 位 hex）在官网接口上就是 Bearer token。
fn fetch_profile(token: &str) -> ProfileLookup {
    let attempts = [
        json!({ "Cookie": format!("{COOKIE_NAME}={token}"), "Accept": "application/json" }),
        json!({ "Authorization": format!("Bearer {token}"), "Accept": "application/json" }),
    ];
    for headers in attempts {
        match sdk::http_request("GET", ME_URL, headers) {
            Ok((status, body)) => {
                if status == 401 || status == 403 {
                    continue;
                }
                if !(200..300).contains(&status) {
                    return ProfileLookup::Unavailable(format!("HTTP {status}"));
                }
                return match serde_json::from_str::<Value>(&body) {
                    Ok(value) if value["success"].as_bool() == Some(true) => {
                        ProfileLookup::Found(value["data"].clone())
                    }
                    Ok(_) => ProfileLookup::Unavailable("接口未返回用户信息".to_string()),
                    Err(_) => ProfileLookup::Unavailable("接口响应不是有效 JSON".to_string()),
                };
            }
            Err(error) => return ProfileLookup::Unavailable(error.message),
        }
    }
    ProfileLookup::Unauthorized
}

// ─────────────────────────── 快照文件收集 ───────────────────────────

fn push_file(files: &mut Vec<Value>, path: &str, bytes: &[u8]) {
    files.push(json!({
        "path": path,
        "encoding": "base64",
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
        "mode": 384,
    }));
}

fn collect_files() -> Result<Vec<Value>> {
    let mut files: Vec<Value> = Vec::new();
    let cookies = sdk::fs_read_bytes(COOKIES_FILE)?
        .ok_or_else(|| Error::coded("Loomy 还没有登录，请先在客户端登录", "signed_out"))?;
    if !cookies.starts_with(SQLITE_MAGIC) {
        return Err(Error::coded("Loomy 的 Cookies 文件不是有效的 SQLite 数据库", "auth_corrupt"));
    }
    push_file(&mut files, COOKIES_FILE, &cookies);
    for dir in LEVELDB_DIRS {
        for entry in sdk::fs_list(dir)? {
            let name = entry["name"].as_str().unwrap_or("");
            if name.is_empty() || entry["isDir"].as_bool() == Some(true) || name == "LOCK" {
                continue;
            }
            let path = format!("{dir}/{name}");
            if let Some(bytes) = sdk::fs_read_bytes(&path)? {
                push_file(&mut files, &path, &bytes);
            }
        }
    }
    Ok(files)
}

// ─────────────────────────── provider.* 方法 ───────────────────────────

fn probe() -> Result<Value> {
    let installed = sdk::app_installed(BUNDLE);
    let running = sdk::app_running(BUNDLE);

    let (state, current) = match session_token() {
        Ok(Some(token)) => match fetch_profile(&token) {
            ProfileLookup::Found(profile) => ("signed_in", Some(identity_from_profile(&profile))),
            ProfileLookup::Unauthorized => ("signed_out", None),
            ProfileLookup::Unavailable(_) => ("signed_in", Some(fallback_identity(&token))),
        },
        Ok(None) => ("signed_out", None),
        Err(error) if error.code.as_deref() == Some("keychain_unavailable") => {
            ("signed_in", Some(json!({
                "uid": "loomy-session",
                "suggestedName": "Loomy 已登录账号",
                "detail": "已登录 · 无法读取钥匙串，暂不能确认手机号",
            })))
        }
        Err(_) => ("corrupt", None),
    };

    Ok(json!({
        "installed": installed,
        "running": running,
        "signedIn": state == "signed_in",
        "authState": state,
        "current": current,
        "client": { "bundleId": BUNDLE, "appName": "Loomy" },
        "checkedAt": sdk::now(),
    }))
}

fn capture(params: &Value) -> Result<Value> {
    if !sdk::app_installed(BUNDLE) {
        return Err(Error::coded("没有找到 Loomy 客户端", "client_missing"));
    }
    // 先确认当前确实有登录态，再动客户端。
    if session_token()?.is_none() {
        return Err(Error::coded("Loomy 还没有登录，请先在客户端登录", "signed_out"));
    }
    let stay_closed = params["options"]["stayClosed"].as_bool().unwrap_or(false);
    let was_running = sdk::app_running(BUNDLE);
    if was_running && sdk::app_quit(BUNDLE)? {
        return Err(Error::coded(
            "Loomy 没有响应退出请求，请手动退出客户端后重试",
            "client_busy",
        ));
    }
    // 退出时 Chromium 会把内存里的 Cookie 落盘，所以退出后再读一次。
    let token = session_token()?
        .ok_or_else(|| Error::coded("Loomy 还没有登录，请先在客户端登录", "signed_out"))?;
    let files = collect_files()?;
    let account = match fetch_profile(&token) {
        ProfileLookup::Found(profile) => identity_from_profile(&profile),
        ProfileLookup::Unauthorized => {
            if was_running && !stay_closed {
                let _ = sdk::app_launch(BUNDLE);
            }
            return Err(Error::coded("Loomy 的登录已过期，请先在客户端重新登录", "signed_out"));
        }
        ProfileLookup::Unavailable(_) => fallback_identity(&token),
    };
    let relaunched = if was_running && !stay_closed {
        sdk::app_launch(BUNDLE).unwrap_or(false)
    } else {
        false
    };
    Ok(json!({
        "account": account,
        "files": files,
        "capturedAt": sdk::now(),
        "relaunched": relaunched,
    }))
}

fn allowed_path(path: &str) -> bool {
    path == COOKIES_FILE
        || path == IMPORT_FILE
        || LEVELDB_DIRS.iter().any(|dir| {
            path.strip_prefix(dir)
                .map(|rest| rest.starts_with('/') && !rest[1..].is_empty() && !rest[1..].contains('/'))
                .unwrap_or(false)
        })
}

fn validate(snapshot: &Value) -> Result<Value> {
    let files = snapshot["files"].as_array().cloned().unwrap_or_default();
    let mut problems = Vec::new();
    let mut has_cookie = false;
    let mut has_import = false;
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        let data = file["data"].as_str().unwrap_or("");
        if path == IMPORT_FILE {
            has_import = true;
            match import_session(&[file.clone()]) {
                Some(_) => {}
                None => problems.push("导入的 Loomy 会话数据无效".to_string()),
            }
        } else if path == COOKIES_FILE {
            has_cookie = true;
            if data.is_empty() {
                problems.push("Loomy 的 Cookies 文件内容为空".to_string());
                continue;
            }
            match base64::engine::general_purpose::STANDARD.decode(data) {
                Ok(bytes) if bytes.starts_with(SQLITE_MAGIC) => {
                    if !bytes
                        .windows(COOKIE_NAME.len())
                        .any(|window| window == COOKIE_NAME.as_bytes())
                    {
                        problems.push("Cookies 里没有 Loomy 的登录会话（loomy_web_session）".to_string());
                    }
                }
                Ok(_) => problems.push("Cookies 不是有效的 SQLite 数据库".to_string()),
                Err(_) => problems.push("Cookies 数据不是有效 base64".to_string()),
            }
        } else if !allowed_path(path) {
            problems.push(format!("包含未知路径：{path}"));
        }
    }
    if !has_cookie && !has_import {
        problems.push(format!("缺少 Loomy 的 Cookies 文件 {COOKIES_FILE}（或 Agent2API 导入的会话）"));
    }
    Ok(json!({ "valid": problems.is_empty(), "problems": problems }))
}

fn apply(params: &Value) -> Result<Value> {
    let files = params["snapshot"]["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        return Err(Error::coded("凭证快照为空，无法切换", "bad_snapshot"));
    }
    // 先完整校验，再动客户端。
    let mut writes: Vec<(String, Vec<u8>, u32)> = Vec::new();
    let mut has_cookie = false;
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        let data = file["data"].as_str().unwrap_or("");
        if !allowed_path(path) {
            return Err(Error::coded(
                format!("快照包含不支持的路径: {path}"),
                "bad_snapshot",
            ));
        }
        if data.is_empty() {
            return Err(Error::coded("快照里的文件内容为空", "bad_snapshot"));
        }
        if path == IMPORT_FILE {
            // 虚拟文件：下面单独走「注入 Cookie」流程，不写盘。
            continue;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| Error::coded("快照数据不是有效 base64", "bad_snapshot"))?;
        if path == COOKIES_FILE {
            if !bytes.starts_with(SQLITE_MAGIC) {
                return Err(Error::coded("快照里的 Cookies 不是有效的 SQLite 数据库", "bad_snapshot"));
            }
            has_cookie = true;
        }
        let mode = file["mode"].as_u64().unwrap_or(0o600) as u32;
        writes.push((path.to_string(), bytes, mode));
    }
    let imported = import_session(&files);
    if imported.is_some() {
        // 导入的会话：会写进本机真实的 Cookies 库，所以本机必须已有 Loomy 的 Cookies 库（登录过一次即可）。
        if !sdk::fs_exists(COOKIES_FILE) {
            return Err(Error::coded(
                "本机还没有 Loomy 的本地 Cookie 存储，请先在 Loomy 客户端登录一次，再回来切换",
                "loomy_cookie_store_missing",
            ));
        }
    } else if !has_cookie {
        return Err(Error::coded("快照里缺少 Loomy 的 Cookies 文件", "bad_snapshot"));
    }

    let was_running = sdk::app_running(BUNDLE);
    if was_running && sdk::app_quit(BUNDLE)? {
        return Err(Error::coded(
            "Loomy 没有响应退出请求，请手动退出客户端后重试",
            "client_busy",
        ));
    }
    // 清掉 SQLite 的 hot journal / WAL，免得 Chromium 启动时把刚写入的 Cookies 回滚成旧账号。
    for leftover in [
        "~/.loomy/Partitions/loomy-auth/Cookies-journal",
        "~/.loomy/Partitions/loomy-auth/Cookies-wal",
        "~/.loomy/Partitions/loomy-auth/Cookies-shm",
    ] {
        let _ = sdk::fs_remove(leftover);
    }
    if let Some(imported) = &imported {
        // 优先现换一个新的网站会话（桌面端只认这种 Cookie）；握手失败时退回上次兑换的会话。
        let web_session = match exchange_web_session(&imported.token) {
            Ok(value) => value,
            Err(error) => {
                if !imported.web_session.is_empty() {
                    imported.web_session.clone()
                } else if matches!(error.code.as_deref(), Some("loomy_import_expired")) {
                    return Err(Error::coded(
                        "导入的 Loomy 账号登录已失效，请到 Agent2API 重新登录并导出该账号后再导入",
                        "loomy_import_expired",
                    ));
                } else {
                    return Err(Error::coded(
                        format!("无法为导入的 Loomy 账号换取登录会话：{}", error.message),
                        "loomy_session_exchange_failed",
                    ));
                }
            }
        };
        inject_session_cookie(&web_session)?;
        // 之前账号缓存的界面状态（头像 / 积分 / 工作区）一并清掉，避免串号；切回捕获的账号时快照里自带的会恢复。
        for dir in LEVELDB_DIRS {
            for entry in sdk::fs_list(dir)? {
                let name = entry["name"].as_str().unwrap_or("");
                if name.is_empty() || entry["isDir"].as_bool() == Some(true) || name == "LOCK" {
                    continue;
                }
                let _ = sdk::fs_remove(&format!("{dir}/{name}"));
            }
        }
    }
    for (path, bytes, mode) in &writes {
        sdk::fs_write_bytes(path, bytes, Some(*mode))?;
    }
    let launched = sdk::app_launch(BUNDLE).unwrap_or(false);
    Ok(json!({
        "applied": true,
        "wasRunning": was_running,
        "launched": launched,
        "appliedAt": sdk::now(),
    }))
}

struct ImportedSession {
    /// Agent2API 导出的账号令牌（Bearer），用来在每次切换时现换网站会话。
    token: String,
    /// 上次兑换到的网站会话，握手暂时失败时可以兜底使用。
    web_session: String,
}

fn clean_session(raw: &str, label: &str) -> Result<String> {
    let text = raw.trim();
    if text.is_empty() || text.len() > 4096 || !text.is_ascii() || text.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return Err(Error::coded(format!("{label}缺失或格式不正确"), "loomy_import_invalid"));
    }
    Ok(text.to_string())
}

/// 从快照文件里读出导入的会话（虚拟文件 `switchdock-import.json`）。
fn import_session(files: &[Value]) -> Option<ImportedSession> {
    let file = files.iter().find(|f| f["path"].as_str() == Some(IMPORT_FILE))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(file["data"].as_str()?)
        .ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let token = value["session"].as_str()?.trim();
    if token.is_empty() || !token.is_ascii() || token.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return None;
    }
    let web_session = value["webSession"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty() && text.is_ascii() && !text.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()))
        .unwrap_or("")
        .to_string();
    Some(ImportedSession {
        token: token.to_string(),
        web_session,
    })
}

/// 把网站会话以 Chromium `v10` Cookie 的形式写进本机 Loomy 的 Cookies 库（`loomy_web_session`）。
fn inject_session_cookie(session: &str) -> Result<()> {
    inject_session_cookie_at(COOKIES_FILE, session)
}

/// 与 `inject_session_cookie` 相同，但写入指定的 Cookies 库（多开实例用自己的隔离目录）。
fn inject_session_cookie_at(cookies_path: &str, session: &str) -> Result<()> {
    let password = sdk::keychain_password(KEYCHAIN_SERVICE)?;
    let blob = encrypt_cookie(COOKIE_HOST, session, &password);
    let now_ms = sdk::now();
    let chrome_now = (now_ms.saturating_add(CHROME_EPOCH_OFFSET_MS)).saturating_mul(1000);
    let expires = chrome_now.saturating_add(INJECT_COOKIE_DAYS * 86_400 * 1_000_000);
    let sql = format!(
        "INSERT INTO cookies (creation_utc, host_key, top_frame_site_key, name, value, encrypted_value, path, \
         expires_utc, is_secure, is_httponly, last_access_utc, has_expires, is_persistent, priority, samesite, \
         source_scheme, source_port, last_update_utc, source_type, has_cross_site_ancestor) \
         VALUES ({chrome_now}, '{COOKIE_HOST}', '', '{COOKIE_NAME}', '', X'{hex}', '/', {expires}, 1, 1, {chrome_now}, \
         1, 1, 1, 1, 2, 443, {chrome_now}, 1, 1) \
         ON CONFLICT(host_key, top_frame_site_key, has_cross_site_ancestor, name, path, source_scheme, source_port) \
         DO UPDATE SET encrypted_value = excluded.encrypted_value, value = '', expires_utc = excluded.expires_utc, \
         last_update_utc = excluded.last_update_utc, has_expires = 1, is_persistent = 1",
        chrome_now = chrome_now,
        COOKIE_HOST = COOKIE_HOST,
        COOKIE_NAME = COOKIE_NAME,
        expires = expires,
        hex = hex_encode(&blob),
    );
    sdk::sqlite_exec(cookies_path, &sql)?;
    // 写回后立刻回读校验：能解出同样的令牌才算注入成功。
    match session_token_at(cookies_path) {
        Ok(Some(token)) if token == session => Ok(()),
        Ok(_) => Err(Error::coded("写入的 Loomy 会话 Cookie 校验失败", "loomy_inject_failed")),
        Err(error) => Err(Error::coded(format!("写入的 Loomy 会话 Cookie 无法读取：{}", error.message), "loomy_inject_failed")),
    }
}

// ─────────────────────────── 导入 Agent2API 导出 ───────────────────────────

fn pick_text(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        let found = match &value[*key] {
            Value::String(text) => text.trim().to_string(),
            Value::Number(number) => number.to_string(),
            _ => String::new(),
        };
        if !found.is_empty() {
            return found;
        }
    }
    String::new()
}

fn clean_token(raw: &str) -> Result<String> {
    let mut text = raw.trim();
    while text.len() > 7 && text[..7].eq_ignore_ascii_case("bearer ") {
        text = text[7..].trim();
    }
    clean_session(text, "Loomy 会话")
}

/// `account.import`：把 Agent2API 导出的 Loomy 账号 JSON（`format: "agent2api-account"`）
/// 转换成 SwitchDock 的快照（1 个虚拟会话文件）。会话先向服务端核实有效才接受。
fn account_import(params: &Value) -> Result<Value> {
    let raw = &params["account"];
    if !raw.is_object() {
        return Err(Error::coded("账号数据不是有效的 JSON 对象", "loomy_import_invalid"));
    }
    let format = raw["format"].as_str().unwrap_or("").trim();
    if !format.is_empty() && format != IMPORT_FORMAT {
        return Err(Error::coded(format!("不支持的账号导出格式：{format}"), "unsupported"));
    }
    let provider = raw["provider"].as_str().unwrap_or("").trim();
    if !provider.is_empty() && provider != ID {
        // 不属于 Loomy 的导出：回 `unsupported` 让基座去问别的插件。
        return Err(Error::unsupported());
    }
    let secret = &raw["pluginSecret"];
    let mut raw_session = pick_text(raw, &["session", "accessToken", "token"]);
    if raw_session.is_empty() && secret.is_object() {
        raw_session = pick_text(secret, &["session", "accessToken", "token"]);
    }
    let session = clean_token(&raw_session)?;
    let export_uid = {
        let text = pick_text(raw, &["uid", "userId"]);
        if text.is_empty() { pick_text(secret, &["userId", "uid"]) } else { text }
    };
    let export_phone = {
        let text = pick_text(raw, &["phone"]);
        if text.is_empty() { pick_text(secret, &["phone"]) } else { text }
    };
    let export_name = pick_text(raw, &["name"]);

    // 先走桌面登录握手把令牌换成真正的网站会话（Loomy 桌面端只认这种 Cookie），
    // 同时验证令牌是否还有效；再用网站会话取最新的用户信息。
    let web_session = match exchange_web_session(&session) {
        Ok(value) => value,
        Err(error) if error.code.as_deref() == Some("loomy_import_expired") => {
            return Err(Error::coded(
                "这个 Loomy 会话已失效，请到 Agent2API 里重新登录并导出该账号后再导入",
                "loomy_import_expired",
            ));
        }
        Err(error) if error.code.as_deref() == Some("net_failed") => {
            return Err(Error::coded(
                format!("无法连接 Loomy 服务完成登录握手，请检查网络后重试：{}", error.message),
                "loomy_import_network",
            ));
        }
        Err(error) => return Err(error),
    };
    let profile = match fetch_profile(&web_session) {
        ProfileLookup::Found(profile) => Some(profile),
        ProfileLookup::Unauthorized => {
            return Err(Error::coded(
                "这个 Loomy 会话已失效，请到 Agent2API 里重新登录并导出该账号后再导入",
                "loomy_import_expired",
            ));
        }
        ProfileLookup::Unavailable(_) => None,
    };
    let uid = profile
        .as_ref()
        .map(|p| pick_text(p, &["userId", "uid"]))
        .filter(|text| !text.is_empty())
        .unwrap_or(export_uid);
    if uid.is_empty() {
        return Err(Error::coded("导出数据里缺少账号 UID，无法导入", "loomy_import_invalid"));
    }
    let phone = profile
        .as_ref()
        .map(|p| pick_text(p, &["phone"]))
        .filter(|text| !text.is_empty())
        .unwrap_or(export_phone);
    let pretty = format_phone(&phone);
    let suggested = if !pretty.is_empty() {
        pretty
    } else if !export_name.is_empty() {
        export_name.clone()
    } else {
        format!("Loomy · {}", uid.chars().take(8).collect::<String>())
    };
    let mut detail = vec![format!("UID {uid}")];
    if !phone.is_empty() || !export_name.is_empty() {
        detail.push("手机号登录".to_string());
    }
    detail.push("导入自 Agent2API 导出".to_string());

    let now = sdk::now();
    let meta = json!({
        "version": 2,
        "source": "agent2api",
        "session": session,
        "webSession": web_session,
        "uid": uid,
        "phone": phone,
        "name": suggested,
        "importedAt": now,
    });
    let bytes = serde_json::to_vec(&meta).map_err(|_| Error::new("导入会话序列化失败"))?;
    let mut files = Vec::new();
    push_file(&mut files, IMPORT_FILE, &bytes);
    Ok(json!({
        "account": {
            "uid": uid,
            "suggestedName": suggested,
            "detail": detail.join(" · "),
            "avatarUrl": Value::Null,
            "phone": phone,
        },
        "files": files,
    }))
}

/// 诊断用：逐步报告读取会话令牌的中间结果（不含令牌明文）。
fn debug_session() -> Value {
    let mut out = json!({});
    out["cookie_exists"] = json!(sdk::fs_exists(COOKIES_FILE));
    match sdk::sqlite_query(
        COOKIES_FILE,
        "SELECT host_key, name, value, hex(encrypted_value) AS encrypted FROM cookies WHERE name = 'loomy_web_session'",
    ) {
        Ok(rows) => {
            out["rows"] = json!(rows.len());
            if let Some(row) = rows.first() {
                out["host"] = row["host_key"].clone();
                out["enc_len"] = json!(row["encrypted"].as_str().map(|s| s.len()).unwrap_or(0));
            }
        }
        Err(error) => out["sqlite_error"] = json!(format!("{:?} {}", error.code, error.message)),
    }
    match sdk::keychain_password(KEYCHAIN_SERVICE) {
        Ok(password) => out["keychain_len"] = json!(password.len()),
        Err(error) => out["keychain_error"] = json!(format!("{:?} {}", error.code, error.message)),
    }
    match session_token() {
        Ok(token) => {
            out["token_len"] = json!(token.as_ref().map(|t| t.len()));
            if let Some(token) = token {
                match sdk::http_request(
                    "GET",
                    ME_URL,
                    json!({ "Cookie": format!("{COOKIE_NAME}={token}"), "Accept": "application/json" }),
                ) {
                    Ok((status, body)) => {
                        out["http_status"] = json!(status);
                        out["http_body"] = json!(body.chars().take(200).collect::<String>());
                    }
                    Err(error) => out["http_error"] = json!(format!("{:?} {}", error.code, error.message)),
                }
            }
        }
        Err(error) => out["token_error"] = json!(format!("{:?} {}", error.code, error.message)),
    }
    out
}

fn handle(method: &str, params: Value) -> Result<Value> {
    match method {
        "debug.session" => Ok(debug_session()),
        "init" | "provider.info" => Ok(meta()),
        "ping" => Ok(json!(true)),
        "provider.probe" => probe(),
        "provider.capture" => capture(&params),
        "provider.validate" => validate(&params["snapshot"]),
        "provider.apply" => apply(&params),
        "instance.open" => instance::open(&params),
        "account.import" => account_import(&params),
        "quota.query" => quota::query(&params),
        "checkin.claim" => checkin::claim(&params),
        "sessions.sharing.status" => Ok(sessions::sharing_status()),
        "sessions.sharing.set" => sessions::sharing_set(&params),
        other => Err(Error::coded(
            format!("Loomy 插件不支持此操作: {other}"),
            "unsupported",
        )),
    }
}