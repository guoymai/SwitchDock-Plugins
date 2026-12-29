//! 外部账号导入：Agent2API 导出的 `doubaowork` 账号 JSON → 可切换快照。
//!
//! 豆包工作桌面端认证靠 Chromium Cookies（`sessionid` / `sessionid_ss` 等），
//! Agent2API 导出里带的是 Cookie 数组或 Cookie 头。导入时解析成解密后的 Cookie
//! 快照，并用豆包官方账号接口核对身份；切换时写回 Cookies 并清空旧账号的
//! Local Storage，让客户端按新会话重新初始化。

use crate::cookies::{self, Cookie};
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

use crate::{identity_json, identity_lookup, IdentityLookup, Profile, IMPORT_FORMAT};

pub const IMPORT_FILE: &str = "~/.switchdock/doubaowork/import.json";

const DEFAULT_IMPORT_DAYS: i64 = 30;

fn is_own_provider(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "" | "doubaowork" | "doubao"
    )
}

fn object_at<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    root.get(key).filter(|value| value.is_object())
}

fn nested_text(root: &Value, groups: &[&str], keys: &[&str]) -> String {
    for group in groups {
        if let Some(container) = object_at(root, group) {
            for key in keys {
                let text = match container.get(*key) {
                    Some(Value::String(text)) => text.trim().to_string(),
                    Some(Value::Number(number)) => number.to_string(),
                    _ => String::new(),
                };
                if !text.is_empty() && !text.bytes().any(|b| b.is_ascii_control()) {
                    return text.chars().take(256).collect();
                }
            }
        }
    }
    String::new()
}

fn top_or_nested(root: &Value, groups: &[&str], keys: &[&str]) -> String {
    for key in keys {
        if let Some(raw) = root.get(*key) {
            let text = match raw {
                Value::String(text) => text.trim().to_string(),
                Value::Number(number) => number.to_string(),
                _ => String::new(),
            };
            if !text.is_empty() && !text.bytes().any(|b| b.is_ascii_control()) {
                return text.chars().take(256).collect();
            }
        }
    }
    nested_text(root, groups, keys)
}

fn valid_name_value(name: &str, value: &str) -> bool {
    !name.is_empty()
        && !value.is_empty()
        && !name
            .bytes()
            .any(|b| b.is_ascii_control() || b"=;, \"".contains(&b))
        && !value.bytes().any(|b| b.is_ascii_control() || b == b';')
}

fn allowed_import_host(host: &str) -> bool {
    let domain = host.trim().trim_start_matches('.').to_ascii_lowercase();
    domain == "doubao.com" || domain == "www.doubao.com" || domain.ends_with(".doubao.com")
}

fn chrome_time(ms: i64) -> i64 {
    cookies::chrome_time_from_unix_ms(ms)
}

fn default_import_cookie(host: &str, name: &str, value: &str, path: &str) -> Result<Cookie> {
    if !valid_name_value(name, value) {
        return Err(Error::coded(
            format!("Cookie {name} 含有非法字符"),
            "doubaowork_import_invalid",
        ));
    }
    let now = sdk::now();
    let expires_ms = now + DEFAULT_IMPORT_DAYS * 24 * 3600 * 1000;
    let stamp = chrome_time(now);
    Ok(Cookie {
        host: host.to_string(),
        name: name.to_string(),
        value: value.to_string(),
        path: path.to_string(),
        expires_utc: chrome_time(expires_ms),
        is_secure: 0,
        is_httponly: 1,
        last_access_utc: stamp,
        has_expires: 1,
        is_persistent: 1,
        priority: 1,
        samesite: -1,
        source_scheme: 2,
        source_port: 443,
        creation_utc: stamp,
        last_update_utc: stamp,
        source_type: 0,
        has_cross_site_ancestor: 0,
    })
}

fn parse_cookie_header(text: &str) -> Result<Vec<Cookie>> {
    let mut text = text.trim();
    if text.to_ascii_lowercase().starts_with("cookie:") {
        text = text[7..].trim();
    }
    if text.is_empty() {
        return Err(Error::coded(
            "导出数据里的 Cookie 为空",
            "doubaowork_import_invalid",
        ));
    }
    let mut cookies = Vec::new();
    for part in text.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((name, value)) = part.split_once('=') else {
            return Err(Error::coded(
                "Cookie 头格式不正确（应形如 name=value; ...）",
                "doubaowork_import_invalid",
            ));
        };
        let name = name.trim();
        let value = value.trim();
        if !valid_name_value(name, value) {
            return Err(Error::coded(
                format!("Cookie {name} 含有非法字符"),
                "doubaowork_import_invalid",
            ));
        }
        cookies.push(default_import_cookie(".doubao.com", name, value, "/")?);
    }
    Ok(cookies)
}

fn parse_cookie_array(rows: &[Value]) -> Result<Vec<Cookie>> {
    let now = sdk::now();
    let now_secs = (now / 1000) as f64;
    let mut cookies = Vec::new();
    for row in rows {
        if !row.is_object() {
            continue;
        }
        let host = row["domain"]
            .as_str()
            .or_else(|| row["host"].as_str())
            .or_else(|| row["host_key"].as_str())
            .unwrap_or("")
            .trim();
        if host.is_empty() || !allowed_import_host(host) {
            continue;
        }
        let path = row["path"].as_str().unwrap_or("/").trim();
        if path != "/" {
            continue;
        }
        let name = row["name"].as_str().unwrap_or("").trim();
        let value = row["value"].as_str().unwrap_or("").trim();
        if name.is_empty() || value.is_empty() {
            // 加密值无法跨机导入，直接跳过。
            continue;
        }
        if !valid_name_value(name, value) {
            return Err(Error::coded(
                format!("Cookie {name} 含有非法字符"),
                "doubaowork_import_invalid",
            ));
        }
        let expires_utc = if let Some(raw) = row
            .get("expiresUtc")
            .or_else(|| row.get("expires_utc"))
            .and_then(Value::as_i64)
        {
            if raw > 0 {
                let chrome_now = chrome_time(now);
                if raw <= chrome_now {
                    continue;
                }
                raw
            } else {
                0
            }
        } else {
            let expires_secs = row["expires"]
                .as_f64()
                .or_else(|| row["expirationDate"].as_f64())
                .unwrap_or(0.0);
            if expires_secs > 0.0 {
                if expires_secs <= now_secs {
                    continue;
                }
                chrome_time((expires_secs * 1000.0) as i64)
            } else {
                0
            }
        };
        let mut cookie = default_import_cookie(host, name, value, "/")?;
        if expires_utc > 0 {
            cookie.expires_utc = expires_utc;
            cookie.has_expires = 1;
            cookie.is_persistent = 1;
        }
        // 保留导出里可能带的属性（只影响浏览器行为，不改变账号身份）。
        if let Some(secure) = row["secure"].as_bool().or_else(|| row["is_secure"].as_bool()) {
            cookie.is_secure = i64::from(secure);
        } else if let Some(secure) = row["secure"].as_i64().or_else(|| row["is_secure"].as_i64()) {
            cookie.is_secure = secure;
        }
        if let Some(httponly) = row["httpOnly"].as_bool().or_else(|| row["is_httponly"].as_bool()) {
            cookie.is_httponly = i64::from(httponly);
        }
        cookies.push(cookie);
    }
    Ok(cookies)
}

fn parse_cookie_value(value: &Value, depth: usize) -> Result<Vec<Cookie>> {
    if depth > 4 {
        return Err(Error::coded(
            "Cookie 数据嵌套层数过深",
            "doubaowork_import_invalid",
        ));
    }
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.starts_with('[') || trimmed.starts_with('{') {
                let parsed: Value = serde_json::from_str(trimmed).map_err(|_| {
                    Error::coded("导出数据里的 Cookie JSON 无法解析", "doubaowork_import_invalid")
                })?;
                parse_cookie_value(&parsed, depth + 1)
            } else {
                parse_cookie_header(trimmed)
            }
        }
        Value::Array(rows) => parse_cookie_array(rows),
        Value::Object(map) => {
            let mut cookies = Vec::new();
            for (name, raw) in map {
                let Some(value) = raw.as_str() else { continue };
                let value = value.trim();
                if !valid_name_value(name.trim(), value) {
                    continue;
                }
                cookies.push(default_import_cookie(".doubao.com", name.trim(), value, "/")?);
            }
            Ok(cookies)
        }
        _ => Ok(Vec::new()),
    }
}

fn extract_cookie_value(raw: &Value, secret: &Value) -> Option<Value> {
    for container in [secret, raw] {
        if !container.is_object() {
            continue;
        }
        for key in ["cookies", "cookieHeader", "cookie", "cookie_header"] {
            if let Some(value) = container.get(key).filter(|value| !value.is_null()) {
                return Some(value.clone());
            }
        }
    }
    // 有些导出会把 pluginSecret 直接存成 Cookie 字符串。
    if let Some(Value::String(text)) = raw.get("pluginSecret") {
        if !text.trim().is_empty() {
            return Some(json!(text));
        }
    }
    if let Some(Value::String(text)) = secret.get("token") {
        if !text.trim().is_empty() {
            return Some(json!(text));
        }
    }
    None
}

fn looks_like_account_export(value: &Value) -> bool {
    let Some(map) = value.as_object() else { return false };
    ["pluginSecret", "pluginPublic", "provider", "cookies", "cookie", "cookieHeader", "cookie_header"]
        .iter()
        .any(|key| map.contains_key(*key))
}

/// 把 Agent2API 导出的账号对象、账号导出 JSON 文本或直接粘贴的 Cookie 头转换成 SwitchDock 快照（虚拟文件）。
pub fn account_import(params: &Value) -> Result<Value> {
    let raw_item = &params["account"];
    if !raw_item.is_object() {
        return Err(Error::coded(
            "这不是一个豆包工作账号导出对象",
            "doubaowork_import_invalid",
        ));
    }
    // 添加账号弹窗对非 JSON 文本（Cookie 头 / Cookie JSON 字符串）会包成 {"rawText": "..."} 传进来；
    // 若 rawText 本身是一段完整的账号导出 JSON 对象，则还原成导出对象继续走标准导入流程。
    let raw_text = raw_item["rawText"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let mut parsed_export: Option<Value> = None;
    let mut cookie_text: Option<String> = None;
    if let Some(text) = raw_text {
        let mut treated_as_export = false;
        if text.starts_with('{') {
            if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                if looks_like_account_export(&parsed) {
                    parsed_export = Some(parsed);
                    treated_as_export = true;
                }
            }
        }
        if !treated_as_export {
            cookie_text = Some(text.to_string());
        }
    }
    let item = parsed_export.as_ref().unwrap_or(raw_item);
    let format = item["format"].as_str().unwrap_or("").trim();
    if !format.is_empty() && format != IMPORT_FORMAT {
        return Err(Error::unsupported());
    }
    let mut providers = Vec::new();
    for key in ["provider", "platform", "providerId"] {
        if let Some(text) = item[key].as_str() {
            if !text.trim().is_empty() {
                providers.push(text.trim().to_string());
            }
        }
    }
    for group in ["pluginPublic", "pluginSecret", "public", "secret"] {
        if let Some(container) = object_at(item, group) {
            for key in ["provider", "platform", "providerId"] {
                if let Some(text) = container[key].as_str() {
                    if !text.trim().is_empty() {
                        providers.push(text.trim().to_string());
                    }
                }
            }
        }
    }
    if providers.iter().any(|provider| !is_own_provider(provider)) {
        // 不是豆包工作的导出：回 unsupported，让基座去询问其它插件。
        return Err(Error::unsupported());
    }

    // 解析 pluginSecret（对象或 JSON 字符串），兼容直接把账号对象当 secret 传进来的情况。
    let mut secret = item.clone();
    let mut secret_as_text: Option<String> = None;
    for key in ["pluginSecret", "secret"] {
        match item.get(key) {
            Some(Value::Object(_)) => {
                secret = item[key].clone();
                break;
            }
            Some(Value::String(text)) => {
                let trimmed = text.trim();
                if trimmed.starts_with('{') {
                    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                        secret = parsed;
                        break;
                    }
                } else if !trimmed.is_empty() && trimmed.contains("sessionid") {
                    secret_as_text = Some(trimmed.to_string());
                    break;
                }
            }
            _ => {}
        }
    }

    let from_agent_export = item.get("pluginSecret").is_some()
        || item.get("pluginPublic").is_some()
        || format == IMPORT_FORMAT
        || (item["provider"].as_str().is_some() && cookie_text.is_none());
    let cookie_value = extract_cookie_value(item, &secret)
        .or_else(|| secret_as_text.as_ref().map(|text| json!(text)))
        .or_else(|| cookie_text.as_ref().map(|text| json!(text)));
    let Some(cookie_value) = cookie_value else {
        let hint = if from_agent_export {
            "请在 Agent2API 里导出包含 Cookie 的豆包工作账号 JSON。"
        } else {
            "请粘贴包含 sessionid 的豆包工作 Cookie 头（例如 sessionid=…; …），或到 Agent2API 重新导出账号 JSON。"
        };
        return Err(Error::coded(
            "导入内容里缺少豆包工作登录 Cookie（sessionid）",
            "doubaowork_import_invalid",
        )
        .with_hint(hint, None));
    };
    let cookies = parse_cookie_value(&cookie_value, 0)?;
    if cookies.is_empty() || !cookies::has_session(&cookies) {
        let hint = if from_agent_export {
            "请在 Agent2API 里重新读取/导出豆包工作账号，确保包含 sessionid。"
        } else {
            "请确认粘贴的 Cookie 里包含豆包工作登录会话 sessionid（或 sessionid_ss）。"
        };
        return Err(Error::coded(
            "导入内容里缺少豆包工作登录 Cookie（sessionid）",
            "doubaowork_import_invalid",
        )
        .with_hint(hint, None));
    }

    let export_user = top_or_nested(
        item,
        &["pluginSecret", "pluginPublic", "account", "public", "secret", "data"],
        &["userId", "uid", "user_id_str", "user_id"],
    );
    // 如果顶层只有 provider/format，没有 userId，也要查 secret 内部。
    let export_user = if export_user.is_empty() {
        top_or_nested(
            &secret,
            &["pluginPublic", "account", "data"],
            &["userId", "uid", "user_id_str", "user_id"],
        )
    } else {
        export_user
    };
    let export_enterprise = top_or_nested(
        item,
        &["pluginSecret", "pluginPublic", "account", "public", "secret", "data"],
        &["enterpriseType", "enterprise_type"],
    );
    let export_enterprise = if export_enterprise.is_empty() {
        top_or_nested(
            &secret,
            &["pluginPublic", "account", "data"],
            &["enterpriseType", "enterprise_type"],
        )
    } else {
        export_enterprise
    };
    let export_name = top_or_nested(
        item,
        &["pluginPublic", "pluginSecret", "account", "public", "secret", "data"],
        &["name", "nickname"],
    );
    let export_email = top_or_nested(
        item,
        &["pluginSecret", "pluginPublic", "account", "public", "secret", "data"],
        &["email"],
    );
    let export_avatar = top_or_nested(
        item,
        &["pluginSecret", "pluginPublic", "account", "public", "secret", "data"],
        &["avatar", "avatar_url", "avatarUrl"],
    );

    // 用官方身份接口核对导入会话；401 直接判失效；离线时若导出带 userId 仍允许导入。
    let online = match identity_lookup(&cookies) {
        IdentityLookup::Found(profile) => Some(profile),
        IdentityLookup::Unauthorized => {
            return Err(Error::coded(
                if from_agent_export {
                    "这个豆包工作导入会话已失效，请到 Agent2API 重新登录并导出该账号后再导入"
                } else {
                    "这个豆包工作 Cookie 已失效，请重新登录豆包工作并复制最新的 sessionid 后再导入"
                },
                "doubaowork_import_expired",
            )
            .with_hint("在 Agent2API 中重新登录豆包工作账号，重新导出后再导入；或粘贴最新的豆包工作 Cookie。", None));
        }
        IdentityLookup::Unavailable(message) => {
            if export_user.is_empty() {
                return Err(Error::coded(
                    format!("无法联网核对豆包工作导入会话：{message}"),
                    "doubaowork_import_network",
                )
                .with_hint("请检查网络后重试，或粘贴带有账号 UID 的 Agent2API 导出 JSON。", None));
            }
            None
        }
    };
    if let Some(profile) = &online {
        if !export_user.is_empty() && export_user != profile.user {
            return Err(Error::coded(
                "导出里的账号 UID 和 Cookie 对应的账号不一致，已拒绝导入",
                "doubaowork_import_invalid",
            ));
        }
        if !export_enterprise.is_empty() && export_enterprise != profile.enterprise {
            return Err(Error::coded(
                "导出里的企业类型和 Cookie 对应的账号不一致，已拒绝导入",
                "doubaowork_import_invalid",
            ));
        }
    }

    let user = online
        .as_ref()
        .map(|p| p.user.clone())
        .filter(|value| !value.is_empty())
        .unwrap_or(export_user);
    if user.is_empty() {
        return Err(Error::coded(
            "导出数据里缺少账号 UID，无法导入",
            "doubaowork_import_invalid",
        ));
    }
    let enterprise = online
        .as_ref()
        .map(|p| p.enterprise.clone())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| if export_enterprise.is_empty() { "0".to_string() } else { export_enterprise });
    let profile = Profile {
        user,
        enterprise,
        name: online
            .as_ref()
            .map(|p| p.name.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or(export_name),
        email: online
            .as_ref()
            .map(|p| p.email.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or(export_email),
        avatar: online
            .as_ref()
            .map(|p| p.avatar.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or(export_avatar),
    };
    let mut account = identity_json(&profile);
    let base_detail = account["detail"].as_str().unwrap_or("").to_string();
    let import_label = if from_agent_export { "导入自 Agent2API 导出" } else { "手动导入登录态" };
    let mut detail = format!("{base_detail} · {import_label}");
    if online.is_none() {
        detail.push_str("（暂未联网核对）");
    }
    account["detail"] = json!(detail);

    let now = sdk::now();
    let payload = json!({
        "version": 1,
        "source": if from_agent_export { "agent2api" } else { "cookie" },
        "uid": account["uid"],
        "name": account["suggestedName"],
        "cookies": cookies.iter().map(cookies::cookie_to_json).collect::<Vec<_>>(),
        "importedAt": now,
    });
    let bytes = serde_json::to_vec(&payload).map_err(|_| Error::new("导入会话序列化失败"))?;
    let files = vec![json!({
        "path": IMPORT_FILE,
        "encoding": "base64",
        "data": cookies::base64_encode(&bytes),
        "mode": 384,
    })];
    Ok(json!({ "account": account, "files": files }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cookie_header_roundtrip() {
        let cookies = parse_cookie_header(
            "Cookie: sessionid=abc123; sessionid_ss=abc123; uid_tt=xyz",
        )
        .unwrap();
        assert_eq!(cookies.len(), 3);
        assert!(cookies::has_session(&cookies));
        assert_eq!(cookies[0].host, ".doubao.com");
        assert!(cookies[0].has_expires == 1 && cookies[0].expires_utc > 0);
    }

    #[test]
    fn parse_cookie_header_rejects_garbage() {
        let error = parse_cookie_header("sessionid").err().unwrap();
        assert_eq!(error.code.as_deref(), Some("doubaowork_import_invalid"));
    }

    #[test]
    fn parse_export_with_cookie_array() {
        let item = json!({
            "format": "agent2api-account",
            "provider": "doubaowork",
            "pluginPublic": { "name": "豆包账号" },
            "pluginSecret": {
                "userId": "42",
                "enterpriseType": "0",
                "cookies": [
                    { "domain": ".doubao.com", "path": "/", "name": "sessionid", "value": "sess", "expires": 4102444800.0 },
                    { "domain": ".doubao.com", "path": "/", "name": "uid_tt", "value": "uid", "expiresUtc": 1 },
                    { "domain": "evil.example.com", "path": "/", "name": "sessionid", "value": "evil" }
                ]
            }
        });
        let secret = &item["pluginSecret"];
        let value = extract_cookie_value(&item, secret).unwrap();
        let cookies = parse_cookie_value(&value, 0).unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].name, "sessionid");
    }

    #[test]
    fn unsupported_other_provider() {
        let item = json!({ "format": "agent2api-account", "provider": "workbuddy" });
        let error = account_import(&json!({ "account": item })).err().unwrap();
        assert_eq!(error.code.as_deref(), Some("unsupported"));
    }

    #[test]
    fn missing_cookie_is_invalid() {
        let item = json!({
            "format": "agent2api-account",
            "provider": "doubaowork",
            "pluginSecret": { "userId": "42" }
        });
        let error = account_import(&json!({ "account": item })).err().unwrap();
        assert_eq!(error.code.as_deref(), Some("doubaowork_import_invalid"));
    }
}
