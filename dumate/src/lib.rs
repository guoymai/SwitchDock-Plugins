//! DuMate（百度搭子，com.baidu.qianfan.desktop）账号切换插件。
//!
//! DuMate 是 Electron 应用，用户数据目录是 `~/Library/Application Support/qianfan-desktop-app`
//! （由进程启动参数 `--user-data-dir` 指定）。登录态由两部分组成：
//!
//! * `auth.json`：Electron store 的 `auth` 存储。顶层 `cookies` 是当前账号加密后的 Cookie 数组，
//!   `accountProfiles` 里保存历史账号档案（`bceUserId` / `bceAccountId` / `displayName` /
//!   `lastSuccessfulLoginAt` / `encryptedCookies`），`activeProfileId` 指向当前账号。
//!   密文格式与客户端 JS 一致：`base64( iv(12) || authTag(16) || ciphertext )`，AES-256-GCM，
//!   密钥是 `.cookie-key` 里的 32 字节随机数。
//! * 根目录 `Cookies`（Chromium SQLite）：主窗口 WebView / 弹窗用的 Cookie，客户端切号时
//!   会把旧账号 Cookie 清掉再注入目标账号的 Cookie。本插件切换时同步更新它。
//!
//! 快照只保存一份虚拟文件 `switchdock-dumate.json`（Cookie 数组 + 账号身份 + 校验通过的
//! 接口来源域名）。这样快照不依赖本机 `.cookie-key` 密文，换机 / `.cookie-key` 重建后
//! 也能重新加密写回；从 Agent2API 导出的账号（只有 Cookie）也走同一套结构。
//!
//! 接口沿用 Agent2API duMate 插件的结论：账号身份 `GET /api/dumate/user/info`，额度
//! `GET /api/dumate/points/quota_overview?clientType=desktop&timezone=Asia%2FShanghai&ignoreLoginBonus=true`，
//! 个人账号（BCE）Cookie 对应 `https://console.bce.baidu.com`，网页账号对应
//! `https://www.dumate.cn` / `https://dumate.baidu.com`。

use std::collections::BTreeMap;

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::{Aes256, Block};
use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use sha2::{Digest, Sha256};
use switchdock_plugin_sdk as sdk;

mod checkin;
mod login;
mod models;
mod quota;

sdk::export_provider!(handle);

pub const ID: &str = "dumate";
const BUNDLE: &str = "com.baidu.qianfan.desktop";
const AUTH_FILE: &str = "~/Library/Application Support/qianfan-desktop-app/auth.json";
const AUTH_TMP: &str = "~/Library/Application Support/qianfan-desktop-app/switchdock-auth.tmp";
const KEY_FILE: &str = "~/Library/Application Support/qianfan-desktop-app/.cookie-key";
const COOKIES_DB: &str = "~/Library/Application Support/qianfan-desktop-app/Cookies";
const SNAPSHOT_FILE: &str = "~/Library/Application Support/qianfan-desktop-app/switchdock-dumate.json";
const IMPORT_FORMAT: &str = "agent2api-account";

pub(crate) const WEB: &str = "https://www.dumate.cn";
pub(crate) const WEB_BAIDU: &str = "https://dumate.baidu.com";
pub(crate) const CONSOLE: &str = "https://console.bce.baidu.com";
pub(crate) const USER_PATH: &str = "/api/dumate/user/info";
pub(crate) const QUOTA_PATH: &str =
    "/api/dumate/points/quota_overview?clientType=desktop&timezone=Asia%2FShanghai&ignoreLoginBonus=true";
const WEB_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36";
const CHROME_EPOCH_OFFSET_MS: i64 = 11_644_473_600_000;

fn meta() -> Value {
    json!({
        "id": ID,
        "label": "DuMate",
        "order": 30,
        "client": { "bundleId": BUNDLE, "appName": "DuMate" },
        "capabilities": { "capture": true, "apply": true, "relaunch": true, "login": true, "quota": true, "checkin": true, "models": true, "imports": [IMPORT_FORMAT, "dumate-cookie"] },
        "hint": "点「添加账号」可网页登录（内嵌百度官方登录窗口）、粘贴 Cookie / 登录态 JSON 或导入本机登录态；切换时会自动退出并重新启动 DuMate。每日签到会先查官方状态，已签到会自动跳过。",
        "storage": [AUTH_FILE, KEY_FILE, COOKIES_DB, SNAPSHOT_FILE]
    })
}

// ─────────────────────────── AES-256-GCM（与客户端 JS 互通） ───────────────────────────

fn aes_encrypt_block(cipher: &Aes256, data: &[u8; 16]) -> [u8; 16] {
    let mut block = Block::clone_from_slice(data);
    cipher.encrypt_block(&mut block);
    let mut out = [0u8; 16];
    out.copy_from_slice(&block);
    out
}

/// GF(2^128) 乘法（GCM 的 GHASH，多项式 x^128 + x^7 + x^2 + x + 1）。
fn gf_mul(mut x: u128, mut y: u128) -> u128 {
    let mut z = 0u128;
    for _ in 0..128 {
        if x & (1u128 << 127) != 0 {
            z ^= y;
        }
        let lsb = y & 1;
        y >>= 1;
        if lsb != 0 {
            y ^= 0xE100_0000_0000_0000_0000_0000_0000_0000u128;
        }
        x <<= 1;
    }
    z
}

fn ghash(h: u128, ciphertext: &[u8]) -> u128 {
    let mut y = 0u128;
    let mut offset = 0usize;
    while offset < ciphertext.len() {
        let mut block = [0u8; 16];
        let take = (ciphertext.len() - offset).min(16);
        block[..take].copy_from_slice(&ciphertext[offset..offset + take]);
        y = gf_mul(y ^ u128::from_be_bytes(block), h);
        offset += 16;
    }
    let mut length_block = [0u8; 16];
    let bits = (ciphertext.len() as u64).saturating_mul(8);
    length_block[8..].copy_from_slice(&bits.to_be_bytes());
    gf_mul(y ^ u128::from_be_bytes(length_block), h)
}

fn gctr(cipher: &Aes256, iv: &[u8; 12], input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut counter: u32 = 2;
    for chunk in input.chunks(16) {
        let mut block = [0u8; 16];
        block[..12].copy_from_slice(iv);
        block[12..].copy_from_slice(&counter.to_be_bytes());
        let keystream = aes_encrypt_block(cipher, &block);
        for (index, byte) in chunk.iter().enumerate() {
            out.push(byte ^ keystream[index]);
        }
        counter = counter.wrapping_add(1);
    }
    out
}

fn gcm_encrypt(key: &[u8; 32], iv: &[u8; 12], plaintext: &[u8]) -> Vec<u8> {
    let cipher = Aes256::new_from_slice(key).expect("AES-256 key length");
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(iv);
    j0[15] = 1;
    let h = u128::from_be_bytes(aes_encrypt_block(&cipher, &[0u8; 16]));
    let ciphertext = gctr(&cipher, iv, plaintext);
    let s = ghash(h, &ciphertext);
    let e = u128::from_be_bytes(aes_encrypt_block(&cipher, &j0));
    let tag = (e ^ s).to_be_bytes();
    let mut out = Vec::with_capacity(28 + ciphertext.len());
    out.extend_from_slice(iv);
    out.extend_from_slice(&tag);
    out.extend_from_slice(&ciphertext);
    out
}

fn gcm_decrypt(key: &[u8; 32], raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() < 28 {
        return None;
    }
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&raw[..12]);
    let tag = &raw[12..28];
    let ciphertext = &raw[28..];
    let cipher = Aes256::new_from_slice(key).ok()?;
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(&iv);
    j0[15] = 1;
    let h = u128::from_be_bytes(aes_encrypt_block(&cipher, &[0u8; 16]));
    let s = ghash(h, ciphertext);
    let e = u128::from_be_bytes(aes_encrypt_block(&cipher, &j0));
    let expected = (e ^ s).to_be_bytes();
    let mut diff = 0u8;
    for index in 0..16 {
        diff |= expected[index] ^ tag[index];
    }
    if diff != 0 {
        return None;
    }
    Some(gctr(&cipher, &iv, ciphertext))
}

// ─────────────────────────── Cookie 解析与匹配 ───────────────────────────

fn trim_quotes(text: &str) -> &str {
    if text.len() >= 2
        && ((text.starts_with('"') && text.ends_with('"'))
            || (text.starts_with('\'') && text.ends_with('\'')))
    {
        &text[1..text.len() - 1]
    } else {
        text
    }
}

fn valid_cookie_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

fn valid_cookie_value(value: &str) -> bool {
    value.len() <= 16 * 1024 && !value.bytes().any(|byte| byte.is_ascii_control())
}

fn domain_ok(domain: &str) -> bool {
    ["dumate.cn", "baidu.com"]
        .iter()
        .any(|root| domain == *root || domain.ends_with(&format!(".{root}")))
}

fn infer_cookie_domain(name: &str) -> &'static str {
    if name.starts_with("bce") || name.starts_with("__bce") || name.starts_with("x-bce") || name.starts_with("BCE") {
        ".bce.baidu.com"
    } else if name.starts_with("HISTORY")
        || name == "UBI"
        || name == "HOSUPPORT"
        || name == "SAVEUSERID"
        || name == "PTOKEN"
        || name == "STOKEN"
    {
        ".passport.baidu.com"
    } else {
        ".baidu.com"
    }
}

fn pick_string(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        let found = match value.get(*key) {
            Some(Value::String(text)) => text.trim().to_string(),
            Some(Value::Number(number)) => number.to_string(),
            _ => String::new(),
        };
        if !found.is_empty() {
            return found;
        }
    }
    String::new()
}

fn timestamp_ms(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().map(|f| f as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
    .map(|raw| if raw > 1_000_000_000_000 { raw } else { raw.saturating_mul(1000) })
}

fn expiry_ms(row: &Value) -> Option<i64> {
    if row["session"].as_bool() == Some(true) {
        return None;
    }
    timestamp_ms(row.get("expirationDate").or_else(|| row.get("expires")))
}

fn normalize_row(source: &Value, default_domain: &str) -> Option<Value> {
    if !source.is_object() {
        return None;
    }
    let name = source["name"].as_str().unwrap_or("").trim().to_string();
    let value = source["value"].as_str().unwrap_or("").trim().to_string();
    if !valid_cookie_name(&name) || value.is_empty() || !valid_cookie_value(&value) {
        return None;
    }
    let mut row = json!({ "name": name, "value": value });
    let raw_domain = source["domain"]
        .as_str()
        .or_else(|| source["host"].as_str())
        .unwrap_or(default_domain)
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    let host_only = source["hostOnly"].as_bool().unwrap_or(false);
    let domain = if raw_domain.is_empty() { default_domain.trim_start_matches('.').to_string() } else { raw_domain };
    let host_key = if host_only { domain.clone() } else { format!(".{domain}") };
    row["domain"] = json!(host_key);
    row["hostOnly"] = json!(host_only);
    let path = source["path"].as_str().filter(|p| p.starts_with('/')).unwrap_or("/");
    row["path"] = json!(path);
    if let Some(secure) = source.get("secure").or_else(|| source.get("isSecure")).and_then(Value::as_bool) {
        row["secure"] = json!(secure);
    }
    if let Some(http_only) = source.get("httpOnly").or_else(|| source.get("isHttpOnly")).and_then(Value::as_bool) {
        row["httpOnly"] = json!(http_only);
    }
    if let Some(expires) = source.get("expirationDate").or_else(|| source.get("expires")) {
        if let Some(ms) = timestamp_ms(Some(expires)) {
            row["expirationDate"] = json!(ms / 1000);
        }
    }
    if let Some(session) = source.get("session").and_then(Value::as_bool) {
        row["session"] = json!(session);
    }
    if let Some(same_site) = source.get("sameSite").and_then(Value::as_str) {
        row["sameSite"] = json!(same_site);
    }
    Some(row)
}

/// 把 Agent2API 导出里可能出现的 Cookie 形态（Cookie 头字符串 / 行数组 / 单账号 JSON）统一成行数组。
fn rows_from_cookie_value(value: &Value, depth: usize) -> Result<Vec<Value>> {
    if depth > 4 {
        return Err(Error::coded("Cookie 数据嵌套过深", "dumate_import_invalid"));
    }
    match value {
        Value::Array(list) => {
            let mut rows = Vec::new();
            for item in list.iter().take(512) {
                if let Some(row) = normalize_row(item, ".baidu.com") {
                    rows.push(row);
                }
            }
            if rows.is_empty() {
                return Err(Error::coded("Cookie 数组里没有有效条目", "dumate_import_invalid"));
            }
            Ok(rows)
        }
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.starts_with('[') || trimmed.starts_with('{') {
                let parsed: Value = serde_json::from_str(trimmed)
                    .map_err(|_| Error::coded("Cookie JSON 格式不正确", "dumate_import_invalid"))?;
                return rows_from_cookie_value(&parsed, depth + 1);
            }
            let body = if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("cookie:") {
                trimmed[7..].trim()
            } else {
                trimmed
            };
            let mut rows = Vec::new();
            for segment in body.split([';', '\r', '\n']).map(str::trim).filter(|part| !part.is_empty()) {
                let Some((name, raw_value)) = segment.split_once('=') else {
                    return Err(Error::coded("Cookie 字符串格式不正确", "dumate_import_invalid"));
                };
                let name = name.trim();
                let value = trim_quotes(raw_value.trim());
                if name.is_empty() {
                    return Err(Error::coded("Cookie 字符串包含无效条目", "dumate_import_invalid"));
                }
                // Agent2API 的 Cookie 头里偶尔会带空值项（如 `bce-ctl-client-headers=`），直接忽略。
                if value.is_empty() {
                    continue;
                }
                if !valid_cookie_name(name) || !valid_cookie_value(value) || value.contains(';') {
                    return Err(Error::coded("Cookie 字符串包含无效条目", "dumate_import_invalid"));
                }
                rows.push(json!({
                    "name": name,
                    "value": value,
                    "domain": infer_cookie_domain(name),
                    "hostOnly": false,
                    "path": "/",
                }));
            }
            if rows.is_empty() {
                return Err(Error::coded("Cookie 字符串为空", "dumate_import_invalid"));
            }
            Ok(rows)
        }
        Value::Object(map) => {
            for key in ["cookies", "cookie", "cookieHeader", "header", "raw"] {
                if let Some(nested) = map.get(key) {
                    if let Ok(rows) = rows_from_cookie_value(nested, depth + 1) {
                        return Ok(rows);
                    }
                }
            }
            Err(Error::coded("对象里没有找到 Cookie 字段", "dumate_import_invalid"))
        }
        _ => Err(Error::coded("不支持的 Cookie 数据格式", "dumate_import_invalid")),
    }
}

fn valid_origin(text: &str) -> Option<&'static str> {
    let trimmed = text.trim().trim_end_matches('/');
    if trimmed == WEB {
        Some(WEB)
    } else if trimmed == WEB_BAIDU {
        Some(WEB_BAIDU)
    } else if trimmed == CONSOLE {
        Some(CONSOLE)
    } else {
        None
    }
}

fn infer_origin(rows: &[Value]) -> &'static str {
    let has = |name: &str| {
        rows.iter().any(|row| {
            row["name"].as_str() == Some(name)
                && row["value"].as_str().is_some_and(|value| !value.trim().is_empty())
        })
    };
    if has("bce-long-term-sessionid") {
        return CONSOLE;
    }
    let bduss_for = |host: &str| {
        rows.iter().any(|row| {
            matches!(row["name"].as_str(), Some("BDUSS" | "BDUSS_BFESS"))
                && row["value"].as_str().is_some_and(|value| !value.trim().is_empty())
                && host_matches(&row["domain"].as_str().unwrap_or("").to_ascii_lowercase(), host)
        })
    };
    if bduss_for("www.dumate.cn") {
        return WEB;
    }
    if bduss_for("dumate.baidu.com") {
        return WEB_BAIDU;
    }
    if rows.iter().any(|row| {
        row["name"]
            .as_str()
            .is_some_and(|name| name.starts_with("bce") || name.starts_with("__bce"))
    }) {
        return CONSOLE;
    }
    WEB
}

fn host_matches(domain: &str, host: &str) -> bool {
    let domain = domain.trim_start_matches('.').trim().to_ascii_lowercase();
    !domain.is_empty() && (host == domain || host.ends_with(&format!(".{domain}")))
}

fn origin_candidates(preferred: &str) -> Vec<&'static str> {
    let mut list = Vec::new();
    if let Some(origin) = valid_origin(preferred) {
        list.push(origin);
    }
    for origin in [CONSOLE, WEB, WEB_BAIDU] {
        if !list.contains(&origin) {
            list.push(origin);
        }
    }
    list
}

fn host_of(origin: &str) -> &str {
    origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap_or(origin)
        .split('/')
        .next()
        .unwrap_or("")
}

/// 按目标域名拼 Cookie 头（与客户端 `buildCookieHeader` 一致：按域名/路径匹配并过滤过期项）。
fn cookie_header(rows: &[Value], origin: &str) -> (String, String) {
    let host = host_of(origin);
    let now = sdk::now();
    let mut selected: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for row in rows {
        let name = row["name"].as_str().unwrap_or("").trim();
        let value = row["value"].as_str().unwrap_or("").trim();
        if !valid_cookie_name(name) || value.is_empty() {
            continue;
        }
        if expiry_ms(row).is_some_and(|at| at <= now) {
            continue;
        }
        let domain = row["domain"].as_str().unwrap_or("").trim().trim_start_matches('.').to_ascii_lowercase();
        if domain.is_empty() || !domain_ok(&domain) || !host_matches(&domain, host) {
            continue;
        }
        let path = row["path"].as_str().filter(|p| p.starts_with('/')).unwrap_or("/");
        if !("/api/dumate/user/info".starts_with(path) || path == "/api/dumate") {
            continue;
        }
        let priority = domain.len() + path.len();
        match selected.get(name) {
            Some((old, _)) if *old > priority => {}
            Some((old, previous)) if *old == priority && previous == value => {}
            _ => {
                selected.insert(name.to_string(), (priority, value.to_string()));
            }
        }
    }
    let header = selected
        .iter()
        .map(|(name, (_, value))| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ");
    let csrf = selected
        .get("bce-user-info")
        .map(|(_, value)| trim_quotes(value).to_string())
        .unwrap_or_default();
    (header, csrf)
}

// ─────────────────────────── HTTP 与账号身份 ───────────────────────────

fn web_headers(origin: &str, cookie: &str, csrf: &str) -> Value {
    let mut headers = json!({
        "Accept": "application/json, text/plain, */*",
        "Accept-Language": "zh-CN,zh;q=0.9",
        "X-Dumate-Client-Type": "web",
        "Referer": format!("{origin}/app"),
        "Origin": origin,
        "Content-Type": "application/json",
        "User-Agent": WEB_UA,
        "Cookie": cookie,
    });
    if !csrf.is_empty() {
        headers["csrftoken"] = json!(csrf);
    }
    headers
}

/// 调用 DuMate 网页接口，返回 `(HTTP 状态码, JSON)`；网络失败返回 `net_failed`。
pub(crate) fn api_get(rows: &[Value], origin: &str, path: &str) -> Result<(i64, Value)> {
    let (cookie, csrf) = cookie_header(rows, origin);
    if cookie.is_empty() {
        return Err(Error::coded("没有可用于该域名的 DuMate 登录 Cookie", "cookie_missing"));
    }
    let url = format!("{origin}{path}");
    let (status, body) = sdk::http_request_ex(
        "GET",
        &url,
        web_headers(origin, &cookie, &csrf),
        None,
        Some(18_000),
    )
    .map_err(|error| {
        Error::coded(
            format!("无法连接百度搭子服务：{}", error.message),
            "net_failed",
        )
    })?;
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    Ok((status, parsed))
}

/// 调用 DuMate 网页 POST 接口（JSON 请求体），返回 `(HTTP 状态码, JSON)`。
pub(crate) fn api_post(
    rows: &[Value],
    origin: &str,
    path: &str,
    body: &Value,
) -> Result<(i64, Value)> {
    let (cookie, csrf) = cookie_header(rows, origin);
    if cookie.is_empty() {
        return Err(Error::coded("没有可用于该域名的 DuMate 登录 Cookie", "cookie_missing"));
    }
    let url = format!("{origin}{path}");
    let (status, text) = sdk::http_request_ex(
        "POST",
        &url,
        web_headers(origin, &cookie, &csrf),
        Some(&body.to_string()),
        Some(18_000),
    )
    .map_err(|error| {
        Error::coded(
            format!("无法连接百度搭子服务：{}", error.message),
            "net_failed",
        )
    })?;
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok((status, parsed))
}

fn response_result(parsed: &Value) -> Value {
    parsed
        .get("result")
        .filter(|value| value.is_object())
        .or_else(|| parsed.get("data").filter(|value| value.is_object()))
        .cloned()
        .unwrap_or_else(|| parsed.clone())
}

fn looks_unauthorized(status: i64, parsed: &Value) -> bool {
    if status == 401 || status == 403 {
        return true;
    }
    let code = parsed["code"].as_i64().unwrap_or(0);
    matches!(code, 40001 | 40003 | 40100 | 40101 | 40102 | 40103 | 10002)
        || parsed["success"].as_bool() == Some(false)
            && parsed["message"]
                .as_str()
                .is_some_and(|message| message.contains("登录") || message.to_ascii_lowercase().contains("login"))
}

fn short_uid(uid: &str) -> String {
    uid.chars().take(8).collect()
}

fn identity_from_result(result: &Value) -> Option<Value> {
    if !result.is_object() {
        return None;
    }
    let bce_user = pick_string(result, &["bceUserId"]);
    let bce_account = pick_string(result, &["bceAccountId"]);
    if bce_user.is_empty() || bce_account.is_empty() {
        return None;
    }
    let uid = {
        let value = pick_string(result, &["userId", "uid", "user_id"]);
        if value.is_empty() { bce_user.clone() } else { value }
    };
    let display_name = pick_string(result, &["displayName", "nickname", "name"]);
    let suggested = if display_name.is_empty() {
        format!("DuMate · {}", short_uid(&uid))
    } else {
        display_name.clone()
    };
    let avatar = pick_string(result, &["avatarUrl", "avatar", "headImg", "portrait"]);
    Some(json!({
        "uid": uid,
        "userId": uid,
        "bceUserId": bce_user,
        "bceAccountId": bce_account,
        "displayName": display_name,
        "suggestedName": suggested,
        "detail": format!("百度搭子 · UID {}", short_uid(&uid)),
        "avatarUrl": if avatar.is_empty() { Value::Null } else { json!(avatar) },
    }))
}

fn fallback_identity(profile: &Value) -> Option<Value> {
    let bce_user = pick_string(profile, &["bceUserId"]);
    let bce_account = pick_string(profile, &["bceAccountId"]);
    if bce_user.is_empty() || bce_account.is_empty() {
        return None;
    }
    let display = pick_string(profile, &["displayName", "name"]);
    let suggested = if display.is_empty() {
        format!("DuMate · {}", short_uid(&bce_user))
    } else {
        display
    };
    Some(json!({
        "uid": bce_user,
        "userId": bce_user,
        "bceUserId": bce_user,
        "bceAccountId": bce_account,
        "displayName": pick_string(profile, &["displayName"]),
        "suggestedName": suggested,
        "detail": format!("百度搭子 · UID {}", short_uid(&bce_user)),
        "avatarUrl": Value::Null,
    }))
}

pub(crate) enum Lookup {
    Found { identity: Value, origin: String },
    Unauthorized,
    Unavailable(String),
}

/// 用一组 Cookie 查询账号身份，自动尝试三个官方域名。
pub(crate) fn lookup_profile(rows: &[Value], preferred_origin: &str) -> Lookup {
    if rows.is_empty() {
        return Lookup::Unauthorized;
    }
    let mut saw_unauthorized = false;
    let mut saw_cookie = false;
    let mut last_error = String::new();
    for origin in origin_candidates(preferred_origin) {
        match api_get(rows, origin, USER_PATH) {
            Ok((status, parsed)) => {
                saw_cookie = true;
                if (200..300).contains(&status) && parsed["success"].as_bool() != Some(false) {
                    if let Some(identity) = identity_from_result(&response_result(&parsed)) {
                        return Lookup::Found {
                            identity,
                            origin: origin.to_string(),
                        };
                    }
                    last_error = format!("接口没有返回完整账号身份（HTTP {status}）");
                } else if looks_unauthorized(status, &parsed) {
                    saw_unauthorized = true;
                } else {
                    let message = parsed["message"].as_str().unwrap_or("");
                    last_error = format!("DuMate 接口返回 HTTP {status} {message}");
                }
            }
            Err(error) if error.code.as_deref() == Some("cookie_missing") => {}
            Err(error) => {
                last_error = error.message;
                break;
            }
        }
    }
    if saw_unauthorized || !saw_cookie {
        Lookup::Unauthorized
    } else {
        Lookup::Unavailable(if last_error.is_empty() {
            "无法确认 DuMate 账号身份".to_string()
        } else {
            last_error
        })
    }
}

// ─────────────────────────── 本机 auth.json 读写 ───────────────────────────

fn read_key() -> Result<[u8; 32]> {
    let bytes = sdk::fs_read_bytes(KEY_FILE)?
        .ok_or_else(|| {
            Error::coded("本机还没有 DuMate 的 Cookie 加密密钥", "cookie_key_missing").with_hint(
                "请先启动并登录一次 DuMate 客户端，让它生成 .cookie-key 后再试。",
                None,
            )
        })?;
    if bytes.len() != 32 {
        return Err(Error::coded("DuMate 的 .cookie-key 长度不是 32 字节", "cookie_key_missing").with_hint(
            "请启动一次 DuMate 客户端让本地密钥恢复，或重新登录后再试。",
            None,
        ));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Ok(key)
}

fn decrypt_auth_blob(encrypted: &str, key: &[u8; 32]) -> Result<Vec<Value>> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encrypted.trim())
        .map_err(|_| Error::coded("DuMate auth.json 里的 Cookie 密文不是有效 base64", "cookie_corrupt"))?;
    let plain = gcm_decrypt(key, &raw)
        .ok_or_else(|| Error::coded("DuMate 登录 Cookie 解密失败", "cookie_corrupt"))?;
    let parsed: Value = serde_json::from_slice(&plain)
        .map_err(|_| Error::coded("DuMate 登录 Cookie 明文不是有效 JSON", "cookie_corrupt"))?;
    let rows = parsed
        .as_array()
        .ok_or_else(|| Error::coded("DuMate 登录 Cookie 明文格式异常", "cookie_corrupt"))?
        .iter()
        .filter_map(|item| normalize_row(item, ".baidu.com"))
        .collect::<Vec<_>>();
    Ok(rows)
}

fn read_auth_json() -> Result<Option<Value>> {
    let Some(text) = sdk::fs_read_text(AUTH_FILE)? else {
        return Ok(None);
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| Error::coded("DuMate 的 auth.json 不是有效 JSON", "auth_corrupt"))?;
    if !value.is_object() {
        return Err(Error::coded("DuMate 的 auth.json 结构异常", "auth_corrupt"));
    }
    Ok(Some(value))
}

fn active_profile(auth: &Value) -> Option<Value> {
    let active_id = auth["activeProfileId"].as_str().unwrap_or("");
    let profiles = auth["accountProfiles"].as_array()?;
    profiles
        .iter()
        .find(|profile| profile["profileId"].as_str() == Some(active_id))
        .or_else(|| profiles.last())
        .cloned()
}

/// 读取当前登录账号的 Cookie 数组；未登录返回 `Ok(None)`。
fn current_cookies() -> Result<Option<Vec<Value>>> {
    let Some(auth) = read_auth_json()? else {
        return Ok(None);
    };
    let encrypted = auth["cookies"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| {
            active_profile(&auth)
                .and_then(|profile| profile["encryptedCookies"].as_str().map(str::to_string))
        });
    let Some(encrypted) = encrypted else {
        return Ok(None);
    };
    let key = read_key()?;
    let rows = decrypt_auth_blob(&encrypted, &key)?;
    if rows.is_empty() {
        Ok(None)
    } else {
        Ok(Some(rows))
    }
}

fn derive_profile_id(bce_account: &str, bce_user: &str) -> String {
    let digest = Sha256::digest(format!("switchdock-dumate:{bce_account}:{bce_user}").as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-4{}-8{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

fn derive_iv(rows_json: &str, old_auth: &str, now: i64) -> [u8; 12] {
    let mut hasher = Sha256::new();
    hasher.update(b"switchdock-dumate-iv-v1\0");
    hasher.update(rows_json.as_bytes());
    hasher.update(old_auth.as_bytes());
    hasher.update(now.to_le_bytes());
    let digest = hasher.finalize();
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&digest[..12]);
    iv
}

fn encrypt_cookies(rows: &[Value], old_auth: &str, now: i64) -> Result<String> {
    let key = read_key()?;
    let plaintext = serde_json::to_string(rows)
        .map_err(|_| Error::coded("DuMate Cookie 序列化失败", "bad_snapshot"))?;
    let iv = derive_iv(&plaintext, old_auth, now);
    let sealed = gcm_encrypt(&key, &iv, plaintext.as_bytes());
    Ok(base64::engine::general_purpose::STANDARD.encode(sealed))
}

fn build_auth_json(
    old_auth: &str,
    identity: &Value,
    encrypted: &str,
    now: i64,
) -> Result<Vec<u8>> {
    let mut auth: Value = serde_json::from_str(old_auth).unwrap_or_else(|_| json!({}));
    if !auth.is_object() {
        auth = json!({});
    }
    let bce_user = identity["bceUserId"].as_str().unwrap_or("").trim().to_string();
    let bce_account = identity["bceAccountId"].as_str().unwrap_or("").trim().to_string();
    if bce_user.is_empty() || bce_account.is_empty() {
        return Err(Error::coded("快照缺少 DuMate 账号身份，无法切换", "bad_snapshot"));
    }
    let display = {
        let raw = identity["displayName"]
            .as_str()
            .or_else(|| identity["suggestedName"].as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if raw.is_empty() {
            format!("DuMate · {}", short_uid(&bce_user))
        } else {
            raw
        }
    };
    let mut profiles = auth["accountProfiles"].as_array().cloned().unwrap_or_default();
    let same_identity = |profile: &Value| -> bool {
        profile["loginType"].as_str() == Some("bce")
            && profile["bceAccountId"].as_str() == Some(bce_account.as_str())
            && profile["bceUserId"].as_str() == Some(bce_user.as_str())
    };
    let profile_id = profiles
        .iter()
        .find(|profile| same_identity(profile))
        .and_then(|profile| profile["profileId"].as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| derive_profile_id(&bce_account, &bce_user));
    profiles.retain(|profile| {
        profile["profileId"].as_str() != Some(profile_id.as_str()) && !same_identity(profile)
    });
    profiles.push(json!({
        "profileId": profile_id,
        "loginType": "bce",
        "bceUserId": bce_user,
        "bceAccountId": bce_account,
        "displayName": display,
        "lastLogin": now,
        "lastSuccessfulLoginAt": now,
        "encryptedCookies": encrypted,
    }));
    let object = auth.as_object_mut().expect("auth object");
    object.insert("activeProviderType".to_string(), json!("bce"));
    object.insert("accountProfiles".to_string(), json!(profiles));
    object.insert("activeProfileId".to_string(), json!(profile_id));
    object.insert("cookies".to_string(), json!(encrypted));
    object.remove("enterpriseApiBaseUrl");
    object.remove("vpcSvcUrl");
    object.remove("pendingLoginAt");
    object.remove("accountHandoff");
    serde_json::to_vec(&auth).map_err(|_| Error::coded("DuMate auth.json 序列化失败", "auth_write"))
}

fn write_auth_atomic(bytes: &[u8]) -> Result<()> {
    sdk::fs_write_bytes(AUTH_TMP, bytes, Some(0o600))?;
    match sdk::host("fs.rename", json!({ "from": AUTH_TMP, "to": AUTH_FILE })) {
        Ok(_) => Ok(()),
        Err(_) => {
            let _ = sdk::fs_remove(AUTH_TMP);
            sdk::fs_write_bytes(AUTH_FILE, bytes, Some(0o600))
        }
    }
}

// ─────────────────────────── Chromium Cookies 同步（主窗口 WebView） ───────────────────────────

fn chrome_us(ms: i64) -> i64 {
    (ms.saturating_add(CHROME_EPOCH_OFFSET_MS)).saturating_mul(1000)
}

fn chrome_expires_us(seconds: i64) -> i64 {
    seconds.saturating_mul(1_000_000).saturating_add(CHROME_EPOCH_OFFSET_MS * 1000)
}

fn sql_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn same_site_code(row: &Value) -> i64 {
    match row["sameSite"].as_str().unwrap_or("") {
        "no_restriction" | "none" => 0,
        "lax" => 1,
        "strict" => 2,
        "unspecified" => -1,
        _ => 1,
    }
}

/// 让根目录 Cookies（主窗口会话）也切到目标账号：先清掉百度系旧 Cookie，再逐条写入。
/// 主接口认证读的是 auth.json，这里失败不影响主流程，只记录日志。
fn sync_chromium_cookies(rows: &[Value], fallback_host: &str) -> Result<()> {
    if !sdk::fs_exists(COOKIES_DB) {
        return Ok(());
    }
    sdk::sqlite_exec(
        COOKIES_DB,
        "DELETE FROM cookies WHERE host_key LIKE '%baidu.com' OR host_key LIKE '%dumate.cn'",
    )?;
    let now = sdk::now();
    let now_chrome = chrome_us(now);
    for row in rows {
        let name = row["name"].as_str().unwrap_or("").trim();
        let value = row["value"].as_str().unwrap_or("").trim();
        if !valid_cookie_name(name) || value.is_empty() || value.contains(';') || !valid_cookie_value(value) {
            continue;
        }
        if expiry_ms(row).is_some_and(|at| at <= now) {
            continue;
        }
        let raw_domain = row["domain"].as_str().unwrap_or("").trim().to_ascii_lowercase();
        let host_only = row["hostOnly"].as_bool().unwrap_or(false);
        let domain = raw_domain.trim_start_matches('.');
        if !domain_ok(domain) && !host_matches(domain, fallback_host) {
            continue;
        }
        let host_key = if raw_domain.is_empty() {
            fallback_host.to_string()
        } else if host_only {
            domain.to_string()
        } else {
            format!(".{domain}")
        };
        let path = row["path"].as_str().filter(|p| p.starts_with('/')).unwrap_or("/");
        let secure = row["secure"].as_bool().unwrap_or(false);
        let http_only = row["httpOnly"].as_bool().unwrap_or(false);
        let expires = row
            .get("expirationDate")
            .or_else(|| row.get("expires"))
            .and_then(|value| timestamp_ms(Some(value)))
            .map(|ms| chrome_expires_us(ms / 1000));
        let persistent = if expires.is_some() { 1 } else { 0 };
        let expires_us = expires.unwrap_or(0);
        let sql = format!(
            "INSERT OR REPLACE INTO cookies (creation_utc, host_key, top_frame_site_key, name, value, encrypted_value, path, expires_utc, is_secure, is_httponly, last_access_utc, has_expires, is_persistent, priority, samesite, source_scheme, source_port, last_update_utc, source_type, has_cross_site_ancestor) VALUES ({now_chrome}, {}, '', {}, {}, X'', {}, {expires_us}, {}, {}, {now_chrome}, {persistent}, {persistent}, 1, {}, 2, 443, {now_chrome}, 3, 1)",
            sql_quote(&host_key),
            sql_quote(name),
            sql_quote(value),
            sql_quote(path),
            if secure { 1 } else { 0 },
            if http_only { 1 } else { 0 },
            same_site_code(row),
        );
        if let Err(error) = sdk::sqlite_exec(COOKIES_DB, &sql) {
            sdk::log("warn", format!("写入 DuMate 主窗口 Cookie 失败：{}", error.message));
        }
    }
    Ok(())
}

// ─────────────────────────── 快照解析与生成 ───────────────────────────

pub(crate) struct SnapshotData {
    pub cookies: Vec<Value>,
    pub identity: Value,
    pub origin: String,
}

fn snapshot_bytes(identity: &Value, rows: &[Value], origin: &str, source: &str, now: i64) -> Result<Vec<u8>> {
    let snapshot = json!({
        "version": 1,
        "source": source,
        "origin": origin,
        "cookies": rows,
        "identity": {
            "uid": identity["uid"],
            "userId": identity["userId"],
            "bceUserId": identity["bceUserId"],
            "bceAccountId": identity["bceAccountId"],
            "displayName": identity["displayName"],
            "suggestedName": identity["suggestedName"],
            "avatarUrl": identity["avatarUrl"],
        },
        "capturedAt": now,
    });
    serde_json::to_vec(&snapshot).map_err(|_| Error::coded("DuMate 快照序列化失败", "bad_snapshot"))
}

fn snapshot_from_files(files: &[Value]) -> Result<SnapshotData> {
    let file = files
        .iter()
        .find(|file| file["path"].as_str() == Some(SNAPSHOT_FILE))
        .ok_or_else(|| Error::coded("快照里缺少 DuMate 登录凭据文件", "bad_snapshot"))?;
    let data = file["data"].as_str().unwrap_or("");
    if data.is_empty() {
        return Err(Error::coded("DuMate 快照内容为空", "bad_snapshot"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| Error::coded("DuMate 快照不是有效 base64", "bad_snapshot"))?;
    let snapshot: Value = serde_json::from_slice(&bytes)
        .map_err(|_| Error::coded("DuMate 快照不是有效 JSON", "bad_snapshot"))?;
    if !snapshot.is_object() || snapshot["version"].as_i64() != Some(1) {
        return Err(Error::coded("不支持的 DuMate 快照版本", "bad_snapshot"));
    }
    let cookies = snapshot["cookies"]
        .as_array()
        .ok_or_else(|| Error::coded("DuMate 快照缺少 Cookie", "bad_snapshot"))?
        .iter()
        .filter_map(|item| normalize_row(item, ".baidu.com"))
        .collect::<Vec<_>>();
    if cookies.is_empty() {
        return Err(Error::coded("DuMate 快照里没有有效 Cookie", "bad_snapshot"));
    }
    let identity = snapshot["identity"].clone();
    if identity["bceUserId"].as_str().unwrap_or("").trim().is_empty()
        || identity["bceAccountId"].as_str().unwrap_or("").trim().is_empty()
    {
        return Err(Error::coded("DuMate 快照缺少账号身份", "bad_snapshot"));
    }
    let origin = valid_origin(snapshot["origin"].as_str().unwrap_or(""))
        .unwrap_or_else(|| infer_origin(&cookies))
        .to_string();
    Ok(SnapshotData {
        cookies,
        identity,
        origin,
    })
}

fn allowed_path(path: &str) -> bool {
    path == SNAPSHOT_FILE || path == AUTH_FILE || path == KEY_FILE || path == COOKIES_DB
}

fn push_file(files: &mut Vec<Value>, path: &str, bytes: &[u8]) {
    files.push(json!({
        "path": path,
        "encoding": "base64",
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
        "mode": 384,
    }));
}

// ─────────────────────────── provider.* 方法 ───────────────────────────

fn probe() -> Result<Value> {
    let installed = sdk::app_installed(BUNDLE);
    let running = sdk::app_running(BUNDLE);
    let (state, current) = match current_cookies() {
        Ok(Some(rows)) => {
            let origin = infer_origin(&rows);
            match lookup_profile(&rows, origin) {
                Lookup::Found { identity, .. } => ("signed_in", Some(identity)),
                Lookup::Unauthorized => ("signed_out", None),
                Lookup::Unavailable(_) => {
                    let profile = read_auth_json().ok().flatten().and_then(|auth| active_profile(&auth));
                    match profile.as_ref().and_then(fallback_identity) {
                        Some(mut identity) => {
                            identity["detail"] = json!(format!(
                                "百度搭子 · UID {} · 离线（暂无法确认账号状态）",
                                short_uid(identity["uid"].as_str().unwrap_or(""))
                            ));
                            ("signed_in", Some(identity))
                        }
                        None => ("signed_in", Some(json!({
                            "uid": "dumate-session",
                            "suggestedName": "DuMate 已登录账号",
                            "detail": "已登录 · 暂时无法联网确认账号",
                        }))),
                    }
                }
            }
        }
        Ok(None) => ("signed_out", None),
        Err(_) => ("corrupt", None),
    };
    Ok(json!({
        "installed": installed,
        "running": running,
        "signedIn": state == "signed_in",
        "authState": state,
        "current": current,
        "client": { "bundleId": BUNDLE, "appName": "DuMate" },
        "checkedAt": sdk::now(),
    }))
}

fn capture() -> Result<Value> {
    if !sdk::app_installed(BUNDLE) {
        return Err(Error::coded("没有找到 DuMate 客户端", "client_missing"));
    }
    // 客户端登录成功后会把完整 Cookie 加密写进 auth.json，直接读取即可，无需退出客户端。
    let rows = current_cookies()?
        .ok_or_else(|| Error::coded("DuMate 还没有登录，请先在客户端登录", "signed_out"))?;
    let preferred = infer_origin(&rows);
    let (identity, origin) = match lookup_profile(&rows, preferred) {
        Lookup::Found { identity, origin } => (identity, origin),
        Lookup::Unauthorized => {
            return Err(Error::coded(
                "DuMate 的登录已过期，请先在客户端重新登录",
                "signed_out",
            ));
        }
        Lookup::Unavailable(message) => {
            let auth = read_auth_json()?.unwrap_or_else(|| json!({}));
            let profile = active_profile(&auth)
                .ok_or_else(|| Error::coded(format!("无法联网确认 DuMate 账号身份：{message}"), "net_failed"))?;
            let identity = fallback_identity(&profile)
                .ok_or_else(|| Error::coded(format!("无法联网确认 DuMate 账号身份：{message}"), "net_failed"))?;
            (identity, preferred.to_string())
        }
    };
    let now = sdk::now();
    let bytes = snapshot_bytes(&identity, &rows, &origin, "desktop", now)?;
    let mut files = Vec::new();
    push_file(&mut files, SNAPSHOT_FILE, &bytes);
    Ok(json!({
        "account": {
            "uid": identity["uid"],
            "suggestedName": identity["suggestedName"],
            "detail": identity["detail"],
            "avatarUrl": identity["avatarUrl"],
        },
        "files": files,
        "capturedAt": now,
        "relaunched": false,
    }))
}

fn validate(snapshot: &Value) -> Result<Value> {
    let files = snapshot["files"].as_array().cloned().unwrap_or_default();
    let mut problems = Vec::new();
    let mut has_snapshot = false;
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        if path == SNAPSHOT_FILE {
            has_snapshot = true;
            match snapshot_from_files(std::slice::from_ref(file)) {
                Ok(data) => {
                    if !data.cookies.iter().any(|row| {
                        let name = row["name"].as_str().unwrap_or("");
                        name == "BDUSS"
                            || name == "BDUSS_BFESS"
                            || name == "bce-long-term-sessionid"
                    }) {
                        problems.push("DuMate 快照里缺少百度登录 Cookie（BDUSS / bce-long-term-sessionid）".to_string());
                    }
                }
                Err(error) => problems.push(error.message),
            }
        } else if !allowed_path(path) {
            problems.push(format!("包含未知路径：{path}"));
        }
    }
    if !has_snapshot {
        problems.push("缺少 DuMate 登录凭据快照".to_string());
    }
    Ok(json!({ "valid": problems.is_empty(), "problems": problems }))
}

fn apply(params: &Value) -> Result<Value> {
    let files = params["snapshot"]["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        return Err(Error::coded("凭证快照为空，无法切换", "bad_snapshot"));
    }
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        if !allowed_path(path) {
            return Err(Error::coded(
                format!("快照包含不支持的路径: {path}"),
                "bad_snapshot",
            ));
        }
    }
    let mut snapshot = snapshot_from_files(&files)?;
    let now = sdk::now();
    // 只保留仍有效的 Cookie，避免把过期项写进 auth.json / Cookies。
    let rows: Vec<Value> = snapshot
        .cookies
        .iter()
        .filter(|row| expiry_ms(row).is_none_or(|at| at > now))
        .cloned()
        .collect();
    if rows.is_empty() {
        return Err(Error::coded(
            "这个 DuMate 账号的登录信息已过期，请重新捕获或重新导入",
            "dumate_session_expired",
        ));
    }
    // 能联网就先向官方接口核实一次，同时用最新身份；离线时沿用快照里的身份继续切换。
    match lookup_profile(&rows, &snapshot.origin) {
        Lookup::Found { identity, origin } => {
            snapshot.identity = identity;
            snapshot.origin = origin;
        }
        Lookup::Unauthorized => {
            return Err(Error::coded(
                "这个 DuMate 账号的登录已过期，请先在客户端重新登录该账号并重新捕获",
                "dumate_session_expired",
            )
            .with_hint(
                "在 DuMate 客户端登录这个账号后，回到切换坞点「捕获当前账号」覆盖旧快照；Agent2API 导入的账号请重新登录并导出。",
                None,
            ));
        }
        Lookup::Unavailable(_) => {}
    }
    let old_auth = sdk::fs_read_text(AUTH_FILE)?.unwrap_or_default();
    // 先确认本机有 .cookie-key 并完成所有计算，再退出客户端，减少失败时用户被打断的时间。
    let encrypted = encrypt_cookies(&rows, &old_auth, now)?;
    let auth_bytes = build_auth_json(&old_auth, &snapshot.identity, &encrypted, now)?;

    let was_running = sdk::app_running(BUNDLE);
    if was_running && sdk::app_quit(BUNDLE)? {
        return Err(Error::coded(
            "DuMate 没有响应退出请求，请手动退出客户端后重试",
            "client_busy",
        ));
    }
    write_auth_atomic(&auth_bytes)?;
    for leftover in [
        "~/Library/Application Support/qianfan-desktop-app/Cookies-journal",
        "~/Library/Application Support/qianfan-desktop-app/Cookies-wal",
        "~/Library/Application Support/qianfan-desktop-app/Cookies-shm",
    ] {
        let _ = sdk::fs_remove(leftover);
    }
    let fallback_host = host_of(&snapshot.origin).to_string();
    if let Err(error) = sync_chromium_cookies(&rows, &fallback_host) {
        sdk::log("warn", format!("同步 DuMate 主窗口 Cookie 失败：{}", error.message));
    }
    let launched = sdk::app_launch(BUNDLE).unwrap_or(false);
    Ok(json!({
        "applied": true,
        "wasRunning": was_running,
        "launched": launched,
        "appliedAt": now,
    }))
}

// ─────────────────────────── account.import（Agent2API 导出） ───────────────────────────

fn lookup_export_origin(raw: &Value, secret: Option<&Value>, rows: &[Value]) -> String {
    for source in [Some(raw), secret].into_iter().flatten() {
        for key in ["webOrigin", "origin"] {
            if let Some(origin) = source[key].as_str().and_then(valid_origin) {
                return origin.to_string();
            }
        }
    }
    infer_origin(rows).to_string()
}

/// `account.import`：把 Agent2API 导出的 duMate 账号 JSON、Cookie 头文本或 Cookie JSON
/// 转成 SwitchDock 快照（虚拟文件）。支持 `pluginSecret.cookies`（行数组）、
/// `pluginSecret.cookie`（Cookie 头）、顶层 `cookies` / `cookie`，以及基座对非 JSON 文本
/// 包装的 `rawText`。
fn account_import(params: &Value) -> Result<Value> {
    let input = &params["account"];
    let was_raw_text = input.is_string()
        || input.get("rawText").is_some()
        || (input.get("text").is_some() && input.get("cookie").is_none());
    let wrapped;
    let raw: &Value = if was_raw_text {
        let text = input
            .as_str()
            .or_else(|| input["rawText"].as_str())
            .or_else(|| input["text"].as_str())
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            return Err(Error::coded("粘贴的 Cookie 内容为空", "dumate_import_invalid"));
        }
        wrapped = json!({ "cookie": text });
        &wrapped
    } else {
        input
    };
    if !raw.is_object() {
        return Err(Error::coded("账号数据不是有效的 JSON 对象", "dumate_import_invalid"));
    }
    let format = raw["format"].as_str().unwrap_or("").trim();
    if !format.is_empty() && format != IMPORT_FORMAT {
        return Err(Error::coded(format!("不支持的账号导出格式：{format}"), "unsupported"));
    }
    let provider = raw["provider"].as_str().unwrap_or("").trim();
    if !provider.is_empty() && provider != ID {
        return Err(Error::unsupported());
    }
    let secret = raw
        .get("pluginSecret")
        .filter(|value| value.is_object())
        .or_else(|| raw.get("secret").filter(|value| value.is_object()));
    let mut rows: Vec<Value> = Vec::new();
    for source in [raw, secret.unwrap_or(&Value::Null)] {
        for key in ["cookies", "cookie", "cookieHeader", "cookieStr"] {
            if let Some(value) = source.get(key) {
                if let Ok(found) = rows_from_cookie_value(value, 0) {
                    if !found.is_empty() {
                        rows = found;
                        break;
                    }
                }
            }
        }
        if !rows.is_empty() {
            break;
        }
    }
    if rows.is_empty() {
        return Err(Error::coded(
            "数据里没有可用的 DuMate 登录 Cookie",
            "dumate_import_invalid",
        )
        .with_hint(
            "请粘贴 DuMate 的完整 Cookie（如 BDUSS=…; STOKEN=…），或 Agent2API 导出的 duMate 账号 JSON。",
            None,
        ));
    }
    let preferred = lookup_export_origin(raw, secret, &rows);
    let (identity, origin) = match lookup_profile(&rows, &preferred) {
        Lookup::Found { identity, origin } => (identity, origin),
        Lookup::Unauthorized => {
            return Err(Error::coded(
                "这个 DuMate 账号的登录已失效，请重新登录后再导入",
                "dumate_import_expired",
            )
            .with_hint(
                "请在 DuMate 客户端或百度官方登录页重新登录该账号，再重新捕获、导出或粘贴最新 Cookie 导入。",
                None,
            ));
        }
        Lookup::Unavailable(message) => {
            return Err(Error::coded(
                format!("无法连接 DuMate 服务校验账号，请检查网络后重试：{message}"),
                "dumate_import_network",
            ));
        }
    };
    let now = sdk::now();
    let is_agent2api = format == IMPORT_FORMAT;
    let bytes = snapshot_bytes(
        &identity,
        &rows,
        &origin,
        if is_agent2api { "agent2api" } else { "cookie" },
        now,
    )?;
    let mut files = Vec::new();
    push_file(&mut files, SNAPSHOT_FILE, &bytes);
    let suffix = if is_agent2api { " · 导入自 Agent2API 导出" } else { " · 导入自登录态" };
    let detail = format!(
        "{}{}",
        identity["detail"].as_str().unwrap_or("百度搭子"),
        suffix
    );
    Ok(json!({
        "account": {
            "uid": identity["uid"],
            "suggestedName": identity["suggestedName"],
            "detail": detail,
            "avatarUrl": identity["avatarUrl"],
            "phone": "",
        },
        "files": files,
    }))
}

fn handle(method: &str, params: Value) -> Result<Value> {
    match method {
        "init" | "provider.info" => Ok(meta()),
        "ping" => Ok(json!(true)),
        "provider.probe" => probe(),
        "provider.capture" => capture(),
        "provider.validate" => validate(&params["snapshot"]),
        "provider.apply" => apply(&params),
        "login.methods" => Ok(login::methods()),
        "login.start" => login::start(&params),
        "login.poll" => login::poll(&params),
        "login.cancel" => login::cancel(&params),
        "account.import" => account_import(&params),
        "quota.query" => quota::query(&params),
        "checkin.claim" => checkin::claim(&params),
        "models.list" => models::list(&params),
        "models.refresh" => models::refresh(&params),
        other => Err(Error::coded(format!("未知方法: {other}"), "unknown_method")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes256_gcm_matches_nist_vectors() {
        let key = [0u8; 32];
        let iv = [0u8; 12];
        // NIST GCM test case 13：空明文
        let empty = gcm_encrypt(&key, &iv, b"");
        assert_eq!(
            &empty[..12],
            &iv[..]
        );
        assert_eq!(
            empty[12..28]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "530f8afbc74536b9a963b4f1c4cb738b"
        );
        // NIST GCM test case 14：16 字节全零明文
        let plain = [0u8; 16];
        let sealed = gcm_encrypt(&key, &iv, &plain);
        assert_eq!(
            sealed[28..].iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "cea7403d4d606b6e074ec5d3baf39d18"
        );
        assert_eq!(
            sealed[12..28].iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "d0d1c8a799996bf0265b98b5d48ab919"
        );
        assert_eq!(gcm_decrypt(&key, &sealed).unwrap(), plain);
    }

    #[test]
    fn auth_json_keeps_other_profiles_when_switching() {
        let old = json!({
            "accountProfiles": [{
                "profileId": "aaa", "loginType": "bce", "bceUserId": "uA", "bceAccountId": "aA",
                "displayName": "账号A", "lastLogin": 1, "lastSuccessfulLoginAt": 1,
                "encryptedCookies": "encA"
            }],
            "activeProfileId": "aaa", "activeProviderType": "bce", "cookies": "encA"
        });
        let id_a = json!({ "uid": "uidA", "bceUserId": "uA", "bceAccountId": "aA", "displayName": "账号A" });
        let id_b = json!({ "uid": "uidB", "bceUserId": "uB", "bceAccountId": "aB", "displayName": "账号B" });
        let first = build_auth_json(&old.to_string(), &id_b, "encB", 1000).unwrap();
        let first_json: Value = serde_json::from_slice(&first).unwrap();
        let profiles = first_json["accountProfiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 2);
        assert_eq!(first_json["cookies"], "encB");
        assert_eq!(first_json["activeProfileId"], profiles[1]["profileId"]);
        let still_a = profiles.iter().find(|p| p["bceUserId"] == "uA").unwrap();
        assert_eq!(still_a["encryptedCookies"], "encA");
        let second = build_auth_json(&String::from_utf8(first).unwrap(), &id_a, "encA2", 2000).unwrap();
        let second_json: Value = serde_json::from_slice(&second).unwrap();
        let profiles = second_json["accountProfiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 2);
        assert_eq!(second_json["cookies"], "encA2");
        let a = profiles.iter().find(|p| p["bceUserId"] == "uA").unwrap();
        assert_eq!(a["encryptedCookies"], "encA2");
        assert_eq!(a["profileId"], "aaa");
        let b = profiles.iter().find(|p| p["bceUserId"] == "uB").unwrap();
        assert_eq!(b["encryptedCookies"], "encB");
    }
}