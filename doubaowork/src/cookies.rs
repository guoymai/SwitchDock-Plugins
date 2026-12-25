//! 豆包工作（Doubao / com.bot.pc.doubao）Chromium Cookies 的读取、v10 加解密与写回。
//!
//! 桌面端登录态在 `~/Library/Application Support/Doubao/Default/Cookies`（SQLite），
//! 值用 Chromium macOS `v10` 格式（PBKDF2-HMAC-SHA1 + AES-128-CBC，明文前拼
//! SHA256(host_key)）加密，主口令来自钥匙串「Doubao Browser Safe Storage」。
//! 这里把 Cookie 以**明文快照 JSON**存进 SwitchDock 快照（跨机器可恢复），切换时
//! 再用本机钥匙串密钥重新加密写回 SQLite；读取全程只读，不退出也不重启客户端。

use base64::Engine as _;
use sha2::{Digest, Sha256};
use switchdock_plugin_sdk as sdk;
use sdk::{Error, Result, Value};
use serde_json::json;

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use cbc::{Decryptor, Encryptor};

type Aes128CbcDec = Decryptor<aes::Aes128>;
type Aes128CbcEnc = Encryptor<aes::Aes128>;

pub const COOKIES_FILE: &str = "~/Library/Application Support/Doubao/Default/Cookies";
pub const KEYCHAIN_SERVICES: [&str; 2] = [
    "Doubao Browser Safe Storage",
    "Doubao MAS Browser Safe Storage",
];

const COOKIE_COLUMNS: &str = "host_key, name, value, hex(encrypted_value) AS encrypted, path, \
expires_utc, is_secure, is_httponly, last_access_utc, has_expires, is_persistent, priority, \
samesite, source_scheme, source_port, creation_utc, last_update_utc, source_type, \
has_cross_site_ancestor";

#[derive(Clone, Debug)]
pub struct Cookie {
    pub host: String,
    pub name: String,
    pub value: String,
    pub path: String,
    pub expires_utc: i64,
    pub is_secure: i64,
    pub is_httponly: i64,
    pub last_access_utc: i64,
    pub has_expires: i64,
    pub is_persistent: i64,
    pub priority: i64,
    pub samesite: i64,
    pub source_scheme: i64,
    pub source_port: i64,
    pub creation_utc: i64,
    pub last_update_utc: i64,
    pub source_type: i64,
    pub has_cross_site_ancestor: i64,
}

pub fn now_ms() -> i64 {
    sdk::now()
}

/// Unix 毫秒 → Chromium 时间（1601-01-01 起微秒）。
pub fn chrome_time_from_unix_ms(ms: i64) -> i64 {
    const EPOCH_DELTA_MS: i64 = 11_644_473_600_000;
    ms.saturating_add(EPOCH_DELTA_MS).saturating_mul(1_000)
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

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

pub fn encrypt_cookie(host: &str, plaintext: &str, password: &str) -> Vec<u8> {
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), b"saltysalt", 1003, &mut key);
    let iv = [0x20u8; 16];
    let host_hash = Sha256::digest(host.as_bytes());
    let mut payload = Vec::with_capacity(host_hash.len() + plaintext.len());
    payload.extend_from_slice(&host_hash);
    payload.extend_from_slice(plaintext.as_bytes());
    let ciphertext =
        Aes128CbcEnc::new(&key.into(), &iv.into()).encrypt_padded_vec_mut::<Pkcs7>(&payload);
    let mut out = Vec::with_capacity(3 + ciphertext.len());
    out.extend_from_slice(b"v10");
    out.extend_from_slice(&ciphertext);
    out
}

pub fn decrypt_cookie(host: &str, encrypted: &[u8], password: &str) -> Result<String> {
    if !(encrypted.starts_with(b"v10") || encrypted.starts_with(b"v11")) {
        return String::from_utf8(encrypted.to_vec())
            .map_err(|_| Error::coded("豆包工作 Cookie 不是有效文本", "cookie_decrypt"));
    }
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), b"saltysalt", 1003, &mut key);
    let iv = [0x20u8; 16];
    let plain = Aes128CbcDec::new(&key.into(), &iv.into())
        .decrypt_padded_vec_mut::<Pkcs7>(&encrypted[3..])
        .map_err(|_| Error::coded("豆包工作 Cookie 解密失败", "cookie_decrypt"))?;
    let host_hash = Sha256::digest(host.as_bytes());
    let value = if plain.starts_with(&host_hash) {
        &plain[host_hash.len()..]
    } else {
        &plain[..]
    };
    String::from_utf8(value.to_vec())
        .map_err(|_| Error::coded("豆包工作 Cookie 不是有效文本", "cookie_decrypt"))
}

/// 依次尝试钥匙串里的两个加密口令（普通版 / App Store 版）。
pub fn keychain_passwords() -> Vec<String> {
    let mut out = Vec::new();
    for service in KEYCHAIN_SERVICES {
        if let Ok(password) = sdk::keychain_password(service) {
            if !password.is_empty() && !out.contains(&password) {
                out.push(password);
            }
        }
    }
    out
}

fn decrypt_with(host: &str, blob: &[u8], passwords: &[String]) -> Result<String> {
    if !(blob.starts_with(b"v10") || blob.starts_with(b"v11")) {
        return decrypt_cookie(host, blob, "");
    }
    if passwords.is_empty() {
        return Err(Error::coded(
            "钥匙串里没有找到豆包工作的 Cookie 加密密钥（Doubao Browser Safe Storage）",
            "keychain_unavailable",
        ));
    }
    let mut last_error = None;
    for password in passwords {
        match decrypt_cookie(host, blob, password) {
            Ok(value) => return Ok(value),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| Error::coded("豆包工作 Cookie 解密失败", "cookie_decrypt")))
}

fn i64_field(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
        .unwrap_or(0)
}

/// 只读读取当前客户端 Cookies 库，返回全部已解密 Cookie（按 host/name 排序）。
pub fn read_live_cookies() -> Result<Vec<Cookie>> {
    if !sdk::fs_exists(COOKIES_FILE) {
        return Err(Error::coded(
            "没有找到豆包工作的本地登录数据，请先打开豆包工作并登录",
            "signed_out",
        ));
    }
    let rows = sdk::sqlite_query(
        COOKIES_FILE,
        &format!("SELECT {COOKIE_COLUMNS} FROM cookies ORDER BY host_key, name, path"),
    )?;
    let mut passwords: Option<Vec<String>> = None;
    let mut cookies = Vec::new();
    for row in rows {
        let host = row["host_key"].as_str().unwrap_or("").trim().to_string();
        let name = row["name"].as_str().unwrap_or("").trim().to_string();
        let path = row["path"].as_str().unwrap_or("/").trim().to_string();
        if host.is_empty() || name.is_empty() || path.is_empty() {
            continue;
        }
        if !path.starts_with('/') {
            continue;
        }
        let mut value = row["value"].as_str().unwrap_or("").to_string();
        if value.is_empty() {
            let encrypted_hex = row["encrypted"].as_str().unwrap_or("");
            if encrypted_hex.is_empty() {
                continue;
            }
            let Some(blob) = hex_decode(encrypted_hex) else {
                continue;
            };
            if passwords.is_none() {
                passwords = Some(keychain_passwords());
            }
            match decrypt_with(&host, &blob, passwords.as_deref().unwrap_or(&[])) {
                Ok(plain) => value = plain,
                Err(error) => {
                    // 单个 Cookie 解不开（比如旧版未加密空值）跳过；若是钥匙串不可用直接报错。
                    if error.code.as_deref() == Some("keychain_unavailable") {
                        return Err(error);
                    }
                    continue;
                }
            }
        }
        if value.is_empty() {
            continue;
        }
        cookies.push(Cookie {
            host,
            name,
            value,
            path,
            expires_utc: i64_field(&row["expires_utc"]),
            is_secure: i64_field(&row["is_secure"]),
            is_httponly: i64_field(&row["is_httponly"]),
            last_access_utc: i64_field(&row["last_access_utc"]),
            has_expires: i64_field(&row["has_expires"]),
            is_persistent: i64_field(&row["is_persistent"]),
            priority: i64_field(&row["priority"]),
            samesite: i64_field(&row["samesite"]),
            source_scheme: i64_field(&row["source_scheme"]),
            source_port: i64_field(&row["source_port"]),
            creation_utc: i64_field(&row["creation_utc"]),
            last_update_utc: i64_field(&row["last_update_utc"]),
            source_type: i64_field(&row["source_type"]),
            has_cross_site_ancestor: i64_field(&row["has_cross_site_ancestor"]),
        });
    }
    Ok(cookies)
}

fn is_doubao_host(host: &str) -> bool {
    let domain = host.trim_start_matches('.').to_ascii_lowercase();
    domain == "doubao.com" || domain == "www.doubao.com" || domain.ends_with(".doubao.com")
}

pub fn has_session(cookies: &[Cookie]) -> bool {
    cookies.iter().any(|c| {
        (c.name == "sessionid" || c.name == "sessionid_ss") && !c.value.trim().is_empty()
    })
}

/// 供访问豆包接口使用的 Cookie 头：只用豆包域的 Cookie，按名字稳定排序。
pub fn cookie_header(cookies: &[Cookie]) -> String {
    let mut pairs: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for cookie in cookies.iter().filter(|c| is_doubao_host(&c.host)) {
        if cookie.value.is_empty()
            || cookie.value.bytes().any(|b| b.is_ascii_control() || b == b';')
            || cookie.name.bytes().any(|b| b.is_ascii_control() || b == b';')
        {
            continue;
        }
        pairs.insert(cookie.name.clone(), cookie.value.clone());
    }
    pairs
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn valid_cookie_pair(name: &str, value: &str) -> bool {
    !name.is_empty()
        && !value.is_empty()
        && !name
            .bytes()
            .any(|b| b.is_ascii_control() || b"=;, \"".contains(&b))
        && !value.bytes().any(|b| b.is_ascii_control() || b == b';')
}

fn clean_sql_text(text: &str) -> Option<String> {
    // host/name/path 只允许常见可见字符，防止把 SQL 弄坏或注入。
    if text.is_empty()
        || text.len() > 512
        || text
            .bytes()
            .any(|b| b.is_ascii_control() || b == b'\'' || b == b';')
    {
        return None;
    }
    Some(text.to_string())
}

pub fn cookie_to_json(c: &Cookie) -> Value {
    json!({
        "host": c.host,
        "name": c.name,
        "value": c.value,
        "path": c.path,
        "expiresUtc": c.expires_utc,
        "secure": c.is_secure,
        "httponly": c.is_httponly,
        "lastAccessUtc": c.last_access_utc,
        "hasExpires": c.has_expires,
        "persistent": c.is_persistent,
        "priority": c.priority,
        "samesite": c.samesite,
        "sourceScheme": c.source_scheme,
        "sourcePort": c.source_port,
        "creationUtc": c.creation_utc,
        "lastUpdateUtc": c.last_update_utc,
        "sourceType": c.source_type,
        "hasCrossSiteAncestor": c.has_cross_site_ancestor,
    })
}

fn field_i64(value: &Value, keys: &[&str], default: i64) -> i64 {
    for key in keys {
        if let Some(raw) = value.get(*key) {
            if let Some(num) = raw.as_i64() {
                return num;
            }
            if let Some(num) = raw.as_f64() {
                return num as i64;
            }
            if let Some(text) = raw.as_str().and_then(|s| s.parse::<i64>().ok()) {
                return text;
            }
        }
    }
    default
}

pub fn cookie_from_json(value: &Value) -> Result<Cookie> {
    let host = value["host"]
        .as_str()
        .or_else(|| value["host_key"].as_str())
        .or_else(|| value["domain"].as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let name = value["name"].as_str().unwrap_or("").trim().to_string();
    let raw_value = value["value"].as_str().unwrap_or("").to_string();
    let path = value["path"].as_str().unwrap_or("/").trim().to_string();
    let host = clean_sql_text(&host)
        .ok_or_else(|| Error::coded("快照里的 Cookie 域不合法", "bad_snapshot"))?;
    let name = clean_sql_text(&name)
        .ok_or_else(|| Error::coded("快照里的 Cookie 名不合法", "bad_snapshot"))?;
    let path = clean_sql_text(&path)
        .ok_or_else(|| Error::coded("快照里的 Cookie 路径不合法", "bad_snapshot"))?;
    if !valid_cookie_pair(&name, &raw_value) {
        return Err(Error::coded("快照里的 Cookie 值不合法", "bad_snapshot"));
    }
    Ok(Cookie {
        host,
        name,
        value: raw_value,
        path,
        expires_utc: field_i64(value, &["expiresUtc", "expires_utc", "expires"], 0),
        is_secure: field_i64(value, &["secure", "is_secure"], 0),
        is_httponly: field_i64(value, &["httponly", "is_httponly"], 1),
        last_access_utc: field_i64(value, &["lastAccessUtc", "last_access_utc"], 0),
        has_expires: field_i64(value, &["hasExpires", "has_expires"], 0),
        is_persistent: field_i64(value, &["persistent", "is_persistent"], 0),
        priority: field_i64(value, &["priority"], 1),
        samesite: field_i64(value, &["samesite", "sameSite"], -1),
        source_scheme: field_i64(value, &["sourceScheme", "source_scheme"], 2),
        source_port: field_i64(value, &["sourcePort", "source_port"], 443),
        creation_utc: field_i64(value, &["creationUtc", "creation_utc"], 0),
        last_update_utc: field_i64(value, &["lastUpdateUtc", "last_update_utc"], 0),
        source_type: field_i64(value, &["sourceType", "source_type"], 0),
        has_cross_site_ancestor: field_i64(
            value,
            &["hasCrossSiteAncestor", "has_cross_site_ancestor"],
            0,
        ),
    })
}

fn sql_text(text: &str) -> String {
    text.replace('\'', "''")
}

/// 把快照里的 Cookie 用本机钥匙串密钥重新加密并覆盖写入客户端 Cookies 库。
/// 调用前客户端必须已退出（由 apply 保证），并已清掉 journal/WAL。
pub fn write_cookies_to_db(cookies: &[Cookie]) -> Result<()> {
    if cookies.is_empty() || !has_session(cookies) {
        return Err(Error::coded("快照里没有可用的豆包工作登录 Cookie", "bad_snapshot"));
    }
    if !sdk::fs_exists(COOKIES_FILE) {
        return Err(Error::coded(
            "本机还没有豆包工作的本地 Cookie 存储，请先打开豆包工作并登录一次，再回来切换",
            "doubao_cookie_store_missing",
        ));
    }
    let passwords = keychain_passwords();
    let Some(password) = passwords.first() else {
        return Err(Error::coded(
            "无法读取钥匙串里的豆包工作加密密钥（Doubao Browser Safe Storage）",
            "keychain_unavailable",
        ));
    };
    for suffix in ["-journal", "-wal", "-shm"] {
        let _ = sdk::fs_remove(&format!("{COOKIES_FILE}{suffix}"));
    }
    sdk::sqlite_exec(COOKIES_FILE, "DELETE FROM cookies")?;
    for cookie in cookies {
        if clean_sql_text(&cookie.host).is_none()
            || clean_sql_text(&cookie.name).is_none()
            || clean_sql_text(&cookie.path).is_none()
            || !valid_cookie_pair(&cookie.name, &cookie.value)
        {
            return Err(Error::coded(
                format!("Cookie {} 含有不支持的字符，无法写回", cookie.name),
                "bad_snapshot",
            ));
        }
        let blob = encrypt_cookie(&cookie.host, &cookie.value, password);
        let encrypted_hex = hex_encode(&blob);
        let now = chrome_time_from_unix_ms(now_ms());
        let creation = if cookie.creation_utc > 0 { cookie.creation_utc } else { now };
        let last_access = if cookie.last_access_utc > 0 { cookie.last_access_utc } else { now };
        let last_update = if cookie.last_update_utc > 0 { cookie.last_update_utc } else { now };
        let sql = format!(
            "INSERT OR REPLACE INTO cookies (creation_utc, host_key, top_frame_site_key, name, \
value, encrypted_value, path, expires_utc, is_secure, is_httponly, last_access_utc, \
has_expires, is_persistent, priority, samesite, source_scheme, source_port, last_update_utc, \
source_type, has_cross_site_ancestor) VALUES ({creation}, '{host}', '', '{name}', '', \
X'{encrypted}', '{path}', {expires}, {secure}, {httponly}, {last_access}, {has_expires}, \
{persistent}, {priority}, {samesite}, {source_scheme}, {source_port}, {last_update}, \
{source_type}, {has_cross_site_ancestor})",
            host = sql_text(&cookie.host),
            name = sql_text(&cookie.name),
            path = sql_text(&cookie.path),
            encrypted = encrypted_hex,
            expires = cookie.expires_utc,
            secure = cookie.is_secure,
            httponly = cookie.is_httponly,
            last_access = last_access,
            has_expires = cookie.has_expires,
            persistent = cookie.is_persistent,
            priority = cookie.priority,
            samesite = cookie.samesite,
            source_scheme = cookie.source_scheme,
            source_port = cookie.source_port,
            last_update = last_update,
            source_type = cookie.source_type,
            has_cross_site_ancestor = cookie.has_cross_site_ancestor,
        );
        sdk::sqlite_exec(COOKIES_FILE, &sql)?;
    }
    Ok(())
}

pub fn base64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub fn base64_decode(text: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|_| Error::coded("快照数据不是有效 base64", "bad_snapshot"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let host = ".doubao.com";
        let blob = encrypt_cookie(host, "session-value-123", "password");
        assert!(blob.starts_with(b"v10"));
        let value = decrypt_cookie(host, &blob, "password").unwrap();
        assert_eq!(value, "session-value-123");
    }

    #[test]
    fn cookie_json_roundtrip() {
        let original = Cookie {
            host: ".doubao.com".into(),
            name: "sessionid".into(),
            value: "abc".into(),
            path: "/".into(),
            expires_utc: 13_477_127_911_586_934,
            is_secure: 0,
            is_httponly: 1,
            last_access_utc: 1,
            has_expires: 1,
            is_persistent: 1,
            priority: 1,
            samesite: -1,
            source_scheme: 2,
            source_port: 443,
            creation_utc: 2,
            last_update_utc: 3,
            source_type: 0,
            has_cross_site_ancestor: 0,
        };
        let back = cookie_from_json(&cookie_to_json(&original)).unwrap();
        assert_eq!(back.value, original.value);
        assert_eq!(back.expires_utc, original.expires_utc);
    }
}
