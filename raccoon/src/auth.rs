//! 小浣熊登录态模型：解析 auth.json / Agent2API 导出 / 网页登录结果，
//! 组装统一的 SwitchDock 快照；所有网络请求也集中在这里。

use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

pub const ID: &str = "raccoon";
pub const BUNDLE: &str = "com.sensetime.desktop.raccoon";
pub const ORIGIN: &str = "https://xiaohuanxiong.com";
pub const AUTH_API: &str = "/api/web/auth/v1";
pub const CLIENT_VERSION: &str = "v1.3.7";
pub const MAX_CREDENTIALS: usize = 256 * 1024;
pub const IMPORT_FORMAT: &str = "agent2api-account";

pub const AUTH_FILE: &str =
    "~/Library/Application Support/office-raccoon/agent/config/auth.json";
pub const AUTH_TMP: &str =
    "~/Library/Application Support/office-raccoon/agent/config/auth.json.switchdock.tmp";
pub const MARKER_FILE: &str =
    "~/Library/Application Support/office-raccoon/.raccoon-lab-client.json";
pub const LEGACY_AUTH_FILE: &str = "~/.box-agent/config/auth.json";
pub const SNAPSHOT_FILE: &str =
    "~/Library/Application Support/office-raccoon/switchdock-raccoon.json";
pub const LOGIN_STATE_FILE: &str =
    "~/Library/Application Support/office-raccoon/.switchdock-login-flow.json";
/// 官方客户端的「设备身份」文件：服务端按 clientDeviceId 判定「同一台设备」。
/// 小浣熊 IAM 会踢掉同一设备上前一个账号的会话，所以切换坞给每个账号分配独立的设备 ID。
pub const DEVICE_ID_FILE: &str =
    "~/Library/Application Support/office-raccoon/desktop-device-identity.json";
pub const DEVICE_ID_TMP: &str =
    "~/Library/Application Support/office-raccoon/desktop-device-identity.json.switchdock.tmp";

#[derive(Clone)]
pub struct AuthData {
    pub access_token: String,
    pub refresh_token: String,
    pub office_identity: String,
    pub office_org_name: String,
    pub office_org_role: String,
    pub user_id: String,
    pub name: String,
    pub phone: String,
    pub expires_at: i64,
    pub is_iam: bool,
    pub source: String,
    /// 该账号在小浣熊客户端里使用的设备 ID（首次切换时生成并随快照保存）。
    pub device_id: String,
}

impl AuthData {
    pub fn org(&self) -> &str {
        let org = self.office_identity.trim();
        if org == "personal" {
            ""
        } else {
            org
        }
    }

    pub fn expired(&self, now: i64) -> bool {
        self.expires_at > 0 && self.expires_at <= now
    }

    /// 与官方客户端 `writeBoxAgentDesktopAuthState` 一致的 auth.json 结构。
    pub fn auth_file_value(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("access_token".into(), json!(self.access_token));
        if !self.is_iam && !self.refresh_token.is_empty() && self.refresh_token != self.access_token
        {
            object.insert("refresh_token".into(), json!(self.refresh_token));
        }
        let identity = if self.org().is_empty() {
            "personal"
        } else {
            self.org()
        };
        object.insert("office_identity".into(), json!(identity));
        if !self.office_org_name.is_empty() {
            object.insert("office_org_name".into(), json!(self.office_org_name));
        }
        if !self.office_org_role.is_empty() {
            object.insert("office_org_role".into(), json!(self.office_org_role));
        }
        Value::Object(object)
    }

    pub fn snapshot_value(&self, now: i64) -> Value {
        let mut auth = self.auth_file_value();
        if let Some(object) = auth.as_object_mut() {
            object.insert("user_id".into(), json!(self.user_id));
            object.insert("name".into(), json!(self.name));
            object.insert("phone".into(), json!(self.phone));
            object.insert("expires_at".into(), json!(self.expires_at));
            object.insert("is_iam".into(), json!(self.is_iam));
        }
        let mut value = json!({
            "version": 1,
            "source": self.source,
            "auth": auth,
            "capturedAt": now,
        });
        if !self.device_id.is_empty() {
            value["deviceId"] = json!(self.device_id);
        }
        value
    }

    pub fn files(&self, now: i64) -> Result<Value> {
        let bytes = serde_json::to_vec(&self.snapshot_value(now))
            .map_err(|_| Error::coded("小浣熊快照序列化失败", "bad_snapshot"))?;
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok(json!([{
            "path": SNAPSHOT_FILE,
            "encoding": "base64",
            "data": data,
            "mode": 384
        }]))
    }

    pub fn identity(&self) -> Value {
        json!({
            "uid": self.user_id,
            "suggestedName": display_name(self),
            "detail": detail(self),
            "avatarUrl": Value::Null,
            "expiresAt": self.expires_at,
            "phone": self.phone,
        })
    }
}

pub fn display_name(auth: &AuthData) -> String {
    let name = auth.name.trim();
    if !name.is_empty() {
        name.to_string()
    } else if !auth.user_id.trim().is_empty() {
        format!("账号 {}", auth.user_id.trim())
    } else {
        "小浣熊账号".into()
    }
}

pub fn mask_phone(phone: &str) -> String {
    let digits: String = phone.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 7 {
        format!("{}****{}", &digits[..3], &digits[digits.len() - 4..])
    } else {
        digits
    }
}

fn detail(auth: &AuthData) -> String {
    let org = auth.org();
    if !org.is_empty() {
        if !auth.office_org_name.trim().is_empty() {
            return format!("小浣熊 · 组织 {}", auth.office_org_name.trim());
        }
        return format!("小浣熊 · 企业身份 {}", org);
    }
    let masked = mask_phone(&auth.phone);
    if !masked.is_empty() {
        format!("小浣熊 · 手机 {}", masked)
    } else {
        "小浣熊 · 个人账号".into()
    }
}

pub fn auth_expired_error() -> Error {
    Error::coded(
        "小浣熊登录已过期或已失效",
        "raccoon_auth_expired",
    )
    .with_hint(
        "请在「添加账号 → 网页登录」重新授权，或在小浣熊客户端重新登录后捕获当前账号。",
        None,
    )
}

pub fn text_of(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        let Some(item) = value.get(*key) else { continue };
        let text = match item {
            Value::String(text) => text.trim().to_string(),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
            _ => continue,
        };
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

pub fn integer_of(value: &Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        let Some(item) = value.get(*key) else { continue };
        match item {
            Value::Number(number) => {
                if let Some(v) = number.as_i64() {
                    return Some(v);
                }
                if let Some(v) = number.as_f64().filter(|v| v.is_finite()) {
                    return Some(v as i64);
                }
            }
            Value::String(text) => {
                if let Ok(v) = text.trim().parse::<i64>() {
                    return Some(v);
                }
                if let Some(v) = text.trim().parse::<f64>().ok().filter(|v| v.is_finite()) {
                    return Some(v as i64);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn number_of(value: &Value, keys: &[&str]) -> Option<f64> {
    for key in keys {
        let Some(item) = value.get(*key) else { continue };
        match item {
            Value::Number(number) => {
                if let Some(v) = number.as_f64().filter(|v| v.is_finite()) {
                    return Some(v);
                }
            }
            Value::String(text) => {
                if let Some(v) = text.trim().parse::<f64>().ok().filter(|v| v.is_finite()) {
                    return Some(v);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn strip_bearer(raw: &str) -> String {
    let mut text = raw.trim();
    loop {
        let bytes = text.as_bytes();
        if bytes.len() < 6 || !bytes[..6].eq_ignore_ascii_case(b"bearer") {
            break;
        }
        if bytes.len() == 6 || !bytes[6].is_ascii_whitespace() {
            break;
        }
        let rest = text[6..].trim_start();
        if rest.is_empty() {
            return String::new();
        }
        text = rest;
    }
    text.to_string()
}

pub fn token_shape_ok(token: &str) -> bool {
    let len = token.len();
    (8..=MAX_CREDENTIALS).contains(&len)
        && token.is_ascii()
        && !token
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
}

pub fn jwt_claims(token: &str) -> Option<Value> {
    let token = strip_bearer(token);
    let mut parts = token.split('.');
    let header = parts.next()?;
    let payload = parts.next()?;
    if header.is_empty() || payload.is_empty() {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.is_object().then_some(value)
}

pub fn jwt_exp_ms(claims: &Value) -> Option<i64> {
    let value = number_of(claims, &["exp"])?;
    if value <= 0.0 || !value.is_finite() {
        return None;
    }
    let ms = if value > 100_000_000_000.0 {
        value
    } else {
        value * 1000.0
    };
    (ms < i64::MAX as f64).then_some(ms as i64)
}

pub fn is_iam_claims(claims: &Value) -> bool {
    claims["iss"]
        .as_str()
        .is_some_and(|issuer| issuer.ends_with("/iam"))
}

fn legacy_uid(claims: &Value) -> String {
    for key in ["sid", "iss"] {
        if let Some(raw) = claims.get(key) {
            let text = match raw {
                Value::String(s) => s.trim().to_string(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            if !text.is_empty() && text.len() <= 256 {
                if text.bytes().all(|b| b.is_ascii_digit()) {
                    return text;
                }
                let hex = text
                    .strip_prefix("0x")
                    .or_else(|| text.strip_prefix("0X"))
                    .unwrap_or(&text);
                if !hex.is_empty()
                    && hex.len() <= 128
                    && hex.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    if let Ok(number) = u128::from_str_radix(hex, 16) {
                        return number.to_string();
                    }
                }
            }
        }
    }
    let uid = text_of(claims, &["sub", "id", "user_id"]);
    if uid.is_empty() {
        "unknown".into()
    } else {
        uid
    }
}

fn parse_basic(token: &str, now: i64) -> Result<(Value, i64, bool)> {
    let token = strip_bearer(token);
    if token.is_empty() || !token_shape_ok(&token) {
        return Err(Error::coded("小浣熊登录凭据缺失或格式无效", "raccoon_import_invalid"));
    }
    let claims = jwt_claims(&token)
        .ok_or_else(|| Error::coded("小浣熊凭据不是有效的 JWT", "raccoon_import_invalid"))?;
    let iam = is_iam_claims(&claims);
    if iam {
        let issuer_ok = claims["iss"].as_str() == Some("xiaohuanxiong.com/iam");
        let subject_ok = claims["sub"]
            .as_str()
            .is_some_and(|sub| !sub.trim().is_empty());
        if !issuer_ok || !subject_ok {
            return Err(auth_expired_error());
        }
    }
    let expires_at = jwt_exp_ms(&claims).ok_or_else(auth_expired_error)?;
    if expires_at <= now {
        return Err(auth_expired_error());
    }
    if iam && expires_at <= sdk::now() {
        return Err(auth_expired_error());
    }
    Ok((claims, expires_at, iam))
}

// ─────────────────────────── HTTP ───────────────────────────

pub fn page_headers(token: Option<&str>, org: &str, has_body: bool) -> Result<Value> {
    let mut headers = json!({
        "Accept": "application/json",
        "X-Raccoon-Language": "zh",
        "X-Client-Name": "raccoon-work",
        "X-Client-Platform": "desktop-macos",
        "X-Client-Version": CLIENT_VERSION,
    });
    if let Some(token) = token.filter(|t| !t.is_empty()) {
        headers["Authorization"] = json!(format!("Bearer {}", strip_bearer(token)));
    }
    if !org.is_empty() && org != "personal" {
        if org.len() > 256
            || !org.is_ascii()
            || org.bytes().any(|b| b < 32 || b == 127)
        {
            return Err(Error::coded(
                "小浣熊组织身份格式无效，请重新导入登录态",
                "raccoon_import_invalid",
            ));
        }
        headers["X-Org-Code"] = json!(org);
    }
    if has_body {
        headers["Content-Type"] = json!("application/json");
    }
    Ok(headers)
}

pub fn code_of(value: &Value) -> Option<i64> {
    integer_of(value, &["code"])
}

fn raw_http(
    method: &str,
    path: &str,
    token: Option<&str>,
    org: &str,
    body: Option<&str>,
    timeout_ms: u64,
) -> Result<(i64, Value)> {
    let headers = page_headers(token, org, body.is_some())?;
    let url = format!("{ORIGIN}{path}");
    let (status, text) = sdk::http_request_ex(method, &url, headers, body, Some(timeout_ms))
        .map_err(|error| {
            Error::coded(
                format!("无法连接小浣熊服务，请检查网络后重试（{}）", error.message),
                "raccoon_network",
            )
        })?;
    let value: Value = serde_json::from_str(&text).map_err(|_| {
        Error::coded(
            format!("小浣熊服务返回了无法识别的数据（HTTP {status}）"),
            "raccoon_bad_response",
        )
    })?;
    if !value.is_object() {
        return Err(Error::coded(
            format!("小浣熊服务返回了无法识别的数据（HTTP {status}）"),
            "raccoon_bad_response",
        ));
    }
    Ok((status, value))
}

/// 发送官方 API 请求；遇到 IAM 200901 自动确认一次并重试。
pub fn api_raw(
    method: &str,
    path: &str,
    token: &str,
    org: &str,
    body: Option<&str>,
    timeout_ms: u64,
) -> Result<(i64, Value)> {
    let mut reply = raw_http(method, path, Some(token), org, body, timeout_ms)?;
    if !token.is_empty() && code_of(&reply.1) == Some(200_901) {
        let _ = raw_http(
            "POST",
            &format!("{AUTH_API}/iam/confirm"),
            Some(token),
            org,
            Some("{}"),
            8_000,
        )?;
        reply = raw_http(method, path, Some(token), org, body, timeout_ms)?;
    }
    Ok(reply)
}

fn looks_like_auth_failure(status: i64, value: &Value) -> bool {
    if matches!(status, 401 | 403) {
        return true;
    }
    let code = code_of(value);
    if matches!(code, Some(200_901) | Some(200_035)) {
        return true;
    }
    let message = text_of(value, &["message", "msg", "biz_code"]).to_ascii_lowercase();
    message.contains("token")
        || message.contains("unauthorized")
        || message.contains("login")
        || message.contains("登录")
        || message.contains("鉴权")
        || message.contains("凭证")
}

/// 成功时返回 `data`（不存在则返回整个响应）；业务失败映射为可读错误。
pub fn api_checked(
    method: &str,
    path: &str,
    token: &str,
    org: &str,
    body: Option<&str>,
    timeout_ms: u64,
) -> Result<Value> {
    let (status, value) = api_raw(method, path, token, org, body, timeout_ms)?;
    let code = code_of(&value).unwrap_or(if (200..300).contains(&status) { 0 } else { -1 });
    if looks_like_auth_failure(status, &value) {
        return Err(auth_expired_error());
    }
    if !(200..300).contains(&status) || code != 0 {
        let detail = text_of(&value, &["message", "msg"]);
        let message = if detail.is_empty() {
            format!("小浣熊服务暂时不可用（HTTP {status}）")
        } else {
            format!("小浣熊服务返回错误：{}", detail.chars().take(120).collect::<String>())
        };
        return Err(Error::coded(message, "raccoon_api"));
    }
    Ok(value.get("data").filter(|d| !d.is_null()).cloned().unwrap_or(value))
}

pub struct Profile {
    pub id: String,
    pub name: String,
    pub phone: String,
    pub office_identity: String,
    pub office_org_name: String,
    pub office_org_role: String,
}

pub fn profile(token: &str, org: &str, timeout_ms: u64) -> Result<Profile> {
    let data = api_checked("GET", &format!("{AUTH_API}/user_info"), token, org, None, timeout_ms)?;
    let id = text_of(&data, &["id", "user_id", "uid"]);
    if id.is_empty() || id.len() > 256 {
        return Err(Error::coded(
            "小浣熊账号资料缺少平台用户 ID",
            "raccoon_bad_profile",
        ));
    }
    let raw_org = text_of(&data, &["office_identity", "officeIdentity"]);
    Ok(Profile {
        id,
        name: text_of(&data, &["name", "nickname"]),
        phone: text_of(&data, &["phone", "mobile"]),
        office_identity: if raw_org == "personal" { String::new() } else { raw_org },
        office_org_name: text_of(&data, &["office_org_name", "officeOrgName"]),
        office_org_role: text_of(&data, &["office_org_role", "officeOrgRole"]),
    })
}

// ─────────────────────────── 解析 / 归一 ───────────────────────────

fn token_from(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return strip_bearer(text);
    }
    strip_bearer(&text_of(
        value,
        &["accessToken", "access_token", "token", "auth_token"],
    ))
}

/// 把手工凭据 / 导出对象归一为 AuthData。`verify_online` 时调用 user_info 确认身份。
pub fn normalize_payload(payload: &Value, source: &str, now: i64) -> Result<AuthData> {
    let mut cred = payload.clone();
    if cred.as_str().is_some() {
        cred = json!({ "accessToken": cred });
    }
    if !cred.is_object() {
        return Err(Error::coded(
            "小浣熊登录态不是有效的 JSON 对象",
            "raccoon_import_invalid",
        ));
    }
    // 嵌套 auth（例如本插件的快照或其它导出器包了一层）
    let nested = cred.get("auth").filter(|auth| {
        auth.is_object()
            && (!token_from(auth).is_empty()
                || !text_of(auth, &["accessToken", "access_token", "token", "auth_token"]).is_empty())
    });
    let token = token_from(&cred);
    let token = if token.is_empty() {
        nested.map(token_from).unwrap_or_default()
    } else {
        token
    };
    let token = strip_bearer(&token);
    if token.is_empty() {
        return Err(Error::coded(
            "没有找到小浣熊 Access Token，请粘贴 auth.json 或 Agent2API 导出的账号 JSON",
            "raccoon_import_invalid",
        ));
    }
    let (claims, expires_at, is_iam) = parse_basic(&token, now)?;

    let field = |keys: &[&str]| -> String {
        let direct = text_of(&cred, keys);
        if !direct.is_empty() {
            return direct;
        }
        nested.map(|n| text_of(n, keys)).unwrap_or_default()
    };

    let raw_refresh = field(&["refreshToken", "refresh_token"]);
    let refresh_token = if is_iam {
        String::new()
    } else {
        let r = strip_bearer(&raw_refresh);
        if r == token || !token_shape_ok(&r) {
            String::new()
        } else {
            r
        }
    };
    let mut office_identity = field(&["officeIdentity", "office_identity"]);
    if office_identity == "personal" {
        office_identity.clear();
    }
    if office_identity.len() > 256
        || !office_identity.is_ascii()
        || office_identity.bytes().any(|b| b < 32 || b == 127)
    {
        return Err(Error::coded(
            "小浣熊组织身份格式无效，请重新导入登录态",
            "raccoon_import_invalid",
        ));
    }
    let mut office_org_name = field(&["officeOrgName", "office_org_name"]);
    let mut office_org_role = field(&["officeOrgRole", "office_org_role"]);
    let mut user_id = if is_iam {
        text_of(&claims, &["sub"])
    } else {
        field(&["userId", "user_id", "uid"])
    };
    if !is_iam && user_id.is_empty() {
        user_id = legacy_uid(&claims);
    }
    let mut name = field(&["name", "nickname"]);
    let phone = field(&["phone", "mobile"]);
    let mut expires = expires_at;
    if let Some(raw) = integer_of(&cred, &["expiresAt", "tokenExpiresAt", "expires_at"]) {
        let ms = if raw > 0 && raw < 100_000_000_000 { raw * 1000 } else { raw };
        if ms > 0 {
            expires = ms;
        }
    }

    let device_id = clean_device_id(&field(&[
        "deviceId",
        "device_id",
        "clientDeviceId",
        "client_device_id",
    ]));
    let mut auth = AuthData {
        access_token: token.clone(),
        refresh_token,
        office_identity,
        office_org_name: String::new(),
        office_org_role: String::new(),
        user_id,
        name: String::new(),
        phone,
        expires_at: expires,
        is_iam,
        source: source.to_string(),
        device_id,
    };

    // 向官方 user_info 确认身份（也会识别已失效的令牌）。
    match profile(&token, auth.org(), 10_000) {
        Ok(info) => {
            auth.user_id = info.id;
            if !info.name.is_empty() {
                name = info.name;
            }
            if !info.phone.is_empty() {
                auth.phone = info.phone;
            }
            if auth.org().is_empty() && !info.office_identity.is_empty() {
                auth.office_identity = info.office_identity;
            }
            if office_org_name.is_empty() {
                office_org_name = info.office_org_name;
            }
            if office_org_role.is_empty() {
                office_org_role = info.office_org_role;
            }
        }
        Err(error) if error.code.as_deref() == Some("raccoon_auth_expired") => {
            return Err(auth_expired_error());
        }
        Err(error) => {
            if is_iam {
                return Err(error);
            }
            // 旧版非 IAM 令牌在离线时仍允许按 JWT 声明导入/捕获。
            if auth.user_id.is_empty() {
                auth.user_id = legacy_uid(&claims);
            }
            if name.is_empty() {
                name = text_of(&claims, &["name"]);
            }
        }
    }
    if auth.user_id.is_empty() || auth.user_id.len() > 256 || auth.user_id.contains('\0') {
        return Err(Error::coded(
            "小浣熊账号资料缺少平台用户 ID",
            "raccoon_bad_profile",
        ));
    }
    auth.office_org_name = office_org_name;
    auth.office_org_role = office_org_role;
    auth.name = if name.trim().is_empty() {
        display_name(&auth)
    } else {
        name.trim().to_string()
    };
    auth.expires_at = expires;
    if auth.expired(now) {
        return Err(auth_expired_error());
    }
    Ok(auth)
}

pub fn snapshot_from_files(files: &[Value], now: i64) -> Result<AuthData> {
    let file = files
        .iter()
        .find(|file| file["path"].as_str() == Some(SNAPSHOT_FILE))
        .ok_or_else(|| Error::coded("快照里缺少小浣熊登录凭据文件", "bad_snapshot"))?;
    let data = file["data"].as_str().unwrap_or("");
    if data.is_empty() {
        return Err(Error::coded("小浣熊快照内容为空", "bad_snapshot"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| Error::coded("小浣熊快照不是有效 base64", "bad_snapshot"))?;
    let snapshot: Value = serde_json::from_slice(&bytes)
        .map_err(|_| Error::coded("小浣熊快照不是有效 JSON", "bad_snapshot"))?;
    if !snapshot.is_object() || snapshot["version"].as_i64() != Some(1) {
        return Err(Error::coded("不支持的小浣熊快照版本", "bad_snapshot"));
    }
    let auth = snapshot.get("auth").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    let token = strip_bearer(&text_of(
        &auth,
        &["accessToken", "access_token", "token", "auth_token"],
    ));
    let (claims, exp, is_iam) = parse_basic(&token, now)?;
    let mut office_identity = text_of(&auth, &["officeIdentity", "office_identity"]);
    if office_identity == "personal" {
        office_identity.clear();
    }
    let minted_expires = jwt_exp_ms(&claims).unwrap_or(exp);
    let user_id = if is_iam {
        text_of(&auth, &["userId", "user_id", "uid"])
    } else {
        text_of(&auth, &["userId", "user_id", "uid"])
    };
    let user_id = if user_id.is_empty() {
        if is_iam {
            text_of(&claims, &["sub"])
        } else {
            legacy_uid(&claims)
        }
    } else {
        user_id
    };
    let refresh_raw = if is_iam {
        String::new()
    } else {
        strip_bearer(&text_of(&auth, &["refreshToken", "refresh_token"]))
    };
    let refresh_token = if refresh_raw == token || !token_shape_ok(&refresh_raw) {
        String::new()
    } else {
        refresh_raw
    };
    let mut data = AuthData {
        access_token: token,
        refresh_token,
        office_identity,
        office_org_name: text_of(&auth, &["officeOrgName", "office_org_name"]),
        office_org_role: text_of(&auth, &["officeOrgRole", "office_org_role"]),
        user_id,
        name: text_of(&auth, &["name", "nickname"]),
        phone: text_of(&auth, &["phone", "mobile"]),
        expires_at: minted_expires,
        is_iam,
        source: snapshot["source"].as_str().unwrap_or("desktop").to_string(),
        device_id: clean_device_id(snapshot["deviceId"].as_str().unwrap_or("")),
    };
    if data.expired(now) {
        return Err(auth_expired_error());
    }
    if data.name.trim().is_empty() {
        data.name = display_name(&data);
    }
    Ok(data)
}

// ─────────────────────────── 本机 auth.json ───────────────────────────

pub fn active_auth_path() -> &'static str {
    if sdk::fs_exists(AUTH_FILE)
        || sdk::fs_exists(MARKER_FILE)
        || !sdk::fs_exists(LEGACY_AUTH_FILE)
    {
        AUTH_FILE
    } else {
        LEGACY_AUTH_FILE
    }
}

pub fn read_current_auth_raw() -> Result<Option<Value>> {
    let path = active_auth_path();
    let Some(text) = sdk::fs_read_text(path)? else {
        return Ok(None);
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| Error::coded("小浣熊 auth.json 不是有效的 JSON", "auth_corrupt"))?;
    if !value.is_object() {
        return Err(Error::coded("小浣熊 auth.json 结构异常", "auth_corrupt"));
    }
    let token = strip_bearer(&text_of(
        &value,
        &["access_token", "accessToken", "token", "auth_token"],
    ));
    if token.is_empty() {
        Ok(None)
    } else {
        Ok(Some(value))
    }
}

/// 从本机 auth.json 解析出离线可用的 AuthData（不联网）。
pub fn auth_from_local_file(value: &Value, now: i64) -> Result<AuthData> {
    let token = strip_bearer(&text_of(
        value,
        &["access_token", "accessToken", "token", "auth_token"],
    ));
    let (claims, exp, is_iam) = parse_basic(&token, now)?;
    let mut office_identity = text_of(value, &["office_identity", "officeIdentity"]);
    if office_identity == "personal" {
        office_identity.clear();
    }
    let refresh_raw = if is_iam {
        String::new()
    } else {
        strip_bearer(&text_of(value, &["refresh_token", "refreshToken"]))
    };
    let refresh_token = if refresh_raw == token || !token_shape_ok(&refresh_raw) {
        String::new()
    } else {
        refresh_raw
    };
    let user_id = if is_iam {
        text_of(&claims, &["sub"])
    } else {
        let supplied = text_of(value, &["userId", "user_id", "uid"]);
        if supplied.is_empty() {
            legacy_uid(&claims)
        } else {
            supplied
        }
    };
    let mut data = AuthData {
        access_token: token,
        refresh_token,
        office_identity,
        office_org_name: text_of(value, &["office_org_name", "officeOrgName"]),
        office_org_role: text_of(value, &["office_org_role", "officeOrgRole"]),
        user_id,
        name: text_of(value, &["name", "nickname"]),
        phone: text_of(value, &["phone", "mobile"]),
        expires_at: exp,
        is_iam,
        source: "desktop".into(),
        device_id: String::new(),
    };
    if data.name.trim().is_empty() {
        data.name = display_name(&data);
    }
    Ok(data)
}

/// 捕获 / 网页登录 / 导入后，用官方资料刷新显示信息。
pub fn enrich_with_profile(auth: &mut AuthData) -> Result<()> {
    let info = profile(&auth.access_token, auth.org(), 10_000)?;
    auth.user_id = info.id;
    if !info.name.trim().is_empty() {
        auth.name = info.name;
    }
    if !info.phone.trim().is_empty() {
        auth.phone = info.phone;
    }
    if auth.org().is_empty() && !info.office_identity.is_empty() {
        auth.office_identity = info.office_identity;
    }
    if auth.office_org_name.is_empty() {
        auth.office_org_name = info.office_org_name;
    }
    if auth.office_org_role.is_empty() {
        auth.office_org_role = info.office_org_role;
    }
    if auth.name.trim().is_empty() {
        auth.name = display_name(auth);
    }
    Ok(())
}


// ─────────────────────────── 设备身份（每账号独立） ───────────────────────────

/// 服务端设备 ID 需为可打印 ASCII、长度 1..=128。
pub fn clean_device_id(raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty()
        || text.len() > 128
        || !text.is_ascii()
        || text.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return String::new();
    }
    text.to_string()
}

/// 生成与 rfc4122 外观一致的 UUID v4（WASM 环境无系统随机源，用时间 + 账号令牌混合）。
pub fn generate_device_id(token: &str) -> String {
    let mut hi: u64 = 0xcbf29ce484222325;
    let mut lo: u64 = 0x9e3779b97f4a7c15;
    let feed = |hi: &mut u64, lo: &mut u64, bytes: &[u8]| {
        for byte in bytes {
            *hi ^= *byte as u64;
            *hi = hi.wrapping_mul(0x100000001b3);
            *lo = lo.rotate_left(7) ^ (*hi);
            *lo = lo.wrapping_mul(0x2545f4914f6cdd1d);
        }
    };
    feed(&mut hi, &mut lo, token.as_bytes());
    feed(&mut hi, &mut lo, sdk::now().to_string().as_bytes());
    let mut counter_seed = 0u64;
    if let Ok(ancestors) = sdk::process_ancestors() {
        counter_seed = ancestors.len() as u64;
    }
    feed(&mut hi, &mut lo, &counter_seed.to_be_bytes());
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn iso8601_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{d:02}T{h:02}:{m:02}:{s:02}.000Z")
}

/// 写入官方「设备身份」文件（保留 CreatedAt 形式，仅切换 clientDeviceId）。
pub fn write_local_device_id(id: &str) -> Result<()> {
    let id = clean_device_id(id);
    if id.is_empty() {
        return Err(Error::coded("小浣熊设备 ID 无效", "raccoon_device_id"));
    }
    let existing: Option<Value> = sdk::fs_read_text(DEVICE_ID_FILE)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|value| value.is_object());
    let created_at = existing
        .as_ref()
        .and_then(|value| value["createdAt"].as_str())
        .filter(|text| !text.trim().is_empty())
        .map(|text| text.to_string())
        .unwrap_or_else(|| iso8601_utc(sdk::now()));
    let value = json!({
        "schemaVersion": 1,
        "clientDeviceId": id,
        "createdAt": created_at,
    });
    let mut bytes = serde_json::to_vec_pretty(&value)
        .map_err(|_| Error::coded("小浣熊设备身份序列化失败", "raccoon_device_id"))?;
    bytes.push(b'\n');
    sdk::fs_write_bytes(DEVICE_ID_TMP, &bytes, Some(0o600))?;
    match sdk::host("fs.rename", json!({ "from": DEVICE_ID_TMP, "to": DEVICE_ID_FILE })) {
        Ok(_) => Ok(()),
        Err(_) => {
            let _ = sdk::fs_remove(DEVICE_ID_TMP);
            sdk::fs_write_bytes(DEVICE_ID_FILE, &bytes, Some(0o600))
        }
    }
}

pub fn write_auth_file_atomic(bytes: &[u8]) -> Result<()> {
    let path = active_auth_path();
    let tmp = if path == AUTH_FILE {
        AUTH_TMP.to_string()
    } else {
        format!("{path}.switchdock.tmp")
    };
    sdk::fs_write_bytes(&tmp, bytes, Some(0o600))?;
    match sdk::host("fs.rename", json!({ "from": tmp, "to": path })) {
        Ok(_) => Ok(()),
        Err(_) => {
            let _ = sdk::fs_remove(&tmp);
            sdk::fs_write_bytes(path, bytes, Some(0o600))
        }
    }
}

pub fn account_import(params: &Value) -> Result<Value> {
    let raw = &params["account"];
    if !raw.is_object() {
        return Err(Error::coded(
            "账号数据不是有效的 JSON 对象",
            "raccoon_import_invalid",
        ));
    }
    let format = raw["format"].as_str().unwrap_or("").trim();
    if !format.is_empty() && format != IMPORT_FORMAT {
        return Err(Error::unsupported());
    }
    let provider = raw["provider"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    if !provider.is_empty()
        && !matches!(provider.as_str(), "raccoon" | "raccoon-work" | "xiaohuanxiong")
    {
        return Err(Error::unsupported());
    }
    let credential: Value = {
        let mut chosen: Option<Value> = None;
        for key in ["pluginSecret", "secret"] {
            match raw.get(key) {
                Some(Value::Object(_)) => {
                    chosen = Some(raw[key].clone());
                    break;
                }
                Some(Value::String(text)) if !text.trim().is_empty() => {
                    chosen = Some(json!({ "accessToken": text }));
                    break;
                }
                _ => {}
            }
        }
        if let Some(auth) = raw.get("auth").filter(|v| v.is_object()) {
            if !token_from(auth).is_empty() {
                chosen = Some(auth.clone());
            }
        }
        chosen.unwrap_or_else(|| raw.clone())
    };
    let now = sdk::now();
    let auth = normalize_payload(&credential, "agent2api", now)?;
    let files = auth.files(now)?;
    Ok(json!({
        "account": auth.identity(),
        "files": files,
    }))
}

pub fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (
                    char::from(bytes[i + 1]).to_digit(16),
                    char::from(bytes[i + 2]).to_digit(16),
                ) {
                    out.push((hi * 16 + lo) as u8);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn random_flow() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("rc-{:x}-{:x}", sdk::now(), n)
}