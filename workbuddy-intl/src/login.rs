//! 添加账号：WorkBuddy 国际站官方网页登录 + 轮询自动收尾。
//!
//! 与 Agent2API 的 WorkBuddy 插件同一套流程：
//! `auth/state` 生成官方授权地址 → 用户在官方页面完成登录 → 插件轮询
//! `auth/token` 取回令牌 → 用 `/v2/plugin/account`（必要时 `/v2/plugin/accounts`）
//! 拉取账号资料 → 组装成 SwitchDock 账号快照交给基座落库。
//!
//! 下载账号、令牌交换、资料补全全部在本插件里完成；基座只负责打开浏览器、
//! 定时调用 `login.poll` 并把 `done` 返回的快照保存起来。

use sdk::{json, Error, Result, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use switchdock_plugin_sdk as sdk;

const ORIGIN: &str = "https://www.workbuddy.ai";
const USER_AGENT: &str = "workbuddy-ai/5.8.4 WorkBuddy/5.8.4 CLI/2.161.0";
const STATE_URL: &str = "https://www.workbuddy.ai/v2/plugin/auth/state?platform=workbuddy-ai";
const TOKEN_PATH: &str = "/v2/plugin/auth/token?state=";
const LOGIN_ACCOUNT_PATH: &str = "/v2/plugin/login/account?state=";
const ACCOUNTS_PATH: &str = "/v2/plugin/accounts";
const STATE_FILE: &str = "~/.workbuddy-ai/.switchdock-login-flow-ai.json";
const POLL_MS: i64 = 3000;
const TTL_MS: i64 = 600_000;
const ALLOWED_LABEL: &str = "在 WorkBuddy 国际站完成官方授权，切换坞会自动继续，不需要手动回填。";

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

fn request_id() -> String {
    format!("{:x}-{:x}", sdk::now(), next_id())
}

fn text_of(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            value
                .get(*key)
                .and_then(|item| match item {
                    Value::String(text) => Some(text.trim().to_string()),
                    Value::Number(number) => Some(number.to_string()),
                    _ => None,
                })
                .filter(|text| !text.is_empty())
        })
        .unwrap_or_default()
}

fn integer_of(value: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|key| match value.get(*key)? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().filter(|v| v.is_finite()).map(|v| v as i64)),
        Value::String(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| text.trim().parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| v as i64)),
        _ => None,
    })
}

fn strip_bearer(raw: &str) -> String {
    let mut text = raw.trim();
    loop {
        if text.len() < 6 || !text[..6].eq_ignore_ascii_case("bearer") {
            break;
        }
        let rest = &text[6..];
        if rest.is_empty() || rest.trim_start().len() == rest.len() {
            break;
        }
        text = rest.trim_start();
    }
    text.to_string()
}

fn token_ok(token: &str) -> bool {
    let len = token.len();
    (8..=32_768).contains(&len) && token.is_ascii() && !token.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
}

fn encode_query(raw: &str) -> String {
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

fn allowed_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if host.is_empty() || host.contains(|c: char| c.is_whitespace() || c == '\\') {
        return false;
    }
    ["workbuddy.ai", "codebuddy.ai", "tencent.com", "qq.com", "wechat.com", "tenpay.com"]
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

/// 只接受 HTTPS 官方授权地址；拒绝 userinfo、非 443 端口和带控制字符的地址。
fn allowed_auth_url(raw: &str) -> bool {
    let text = raw.trim();
    if text.is_empty() || text.len() > 4096 || text.chars().any(char::is_control) {
        return false;
    }
    let Some(rest) = text.strip_prefix("https://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => (host, Some(port)),
        _ => (authority, None),
    };
    if let Some(port) = port {
        if port != "443" {
            return false;
        }
    }
    allowed_host(host)
}

fn framework_headers() -> Value {
    json!({
        "Accept": "application/json, text/plain, */*",
        "X-Requested-With": "XMLHttpRequest",
        "X-Request-ID": request_id(),
        "X-Product": "SaaS",
        "User-Agent": USER_AGENT,
    })
}

fn login_headers(with_state: bool) -> Value {
    let mut headers = framework_headers();
    for key in ["X-No-Authorization", "X-No-User-Id", "X-No-Enterprise-Id", "X-No-Department-Info"] {
        headers[key] = json!("true");
    }
    if with_state {
        headers["X-Domain"] = json!("www.workbuddy.ai");
        headers["X-Custom-Channel-Id"] = json!("unknown");
    }
    headers
}

fn account_headers(auth: &Value, initial: bool) -> Value {
    let mut headers = framework_headers();
    let token = text_of(auth, &["accessToken"]);
    if !token.is_empty() {
        headers["Authorization"] = json!(format!("Bearer {token}"));
    }
    if initial {
        for key in ["X-No-User-Id", "X-No-Enterprise-Id", "X-No-Department-Info"] {
            headers[key] = json!("true");
        }
    }
    let uid = text_of(auth, &["uid"]);
    if !initial && !uid.is_empty() {
        headers["X-User-Id"] = json!(uid);
    }
    let enterprise = text_of(auth, &["enterpriseId"]);
    if !enterprise.is_empty() {
        headers["X-Enterprise-Id"] = json!(enterprise);
        headers["X-Tenant-Id"] = json!(enterprise);
    }
    let department = text_of(auth, &["departmentFullName"]);
    if !department.is_empty() {
        headers["X-Department-Info"] = json!(department);
    }
    let domain = text_of(auth, &["domain"]);
    headers["X-Domain"] = json!(if domain.is_empty() { "www.workbuddy.ai" } else { domain.as_str() });
    headers
}

fn load_state() -> Result<Value> {
    match sdk::fs_read_text(STATE_FILE)? {
        Some(text) => Ok(serde_json::from_str(&text).unwrap_or(Value::Null)),
        None => Ok(Value::Null),
    }
}

fn write_state(value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| Error::coded("登录状态无法写入", "login_state"))?;
    sdk::fs_write_bytes(STATE_FILE, &bytes, Some(0o600))
}

fn flow_param(params: &Value) -> Result<String> {
    let flow = params["flow"].as_str().unwrap_or("").trim().to_string();
    if flow.is_empty() || flow.len() > 256 || flow.chars().any(char::is_control) {
        return Err(Error::coded("缺少有效的登录流程标识", "login_flow_invalid"));
    }
    Ok(flow)
}

fn visible(state: &Value) -> Value {
    match state["phase"].as_str() {
        Some("done") => json!({
            "state": "done",
            "account": state["account"],
            "files": state["files"],
        }),
        Some("cancelled") => json!({ "state": "failed", "message": "登录已取消" }),
        Some("failed") => json!({
            "state": "failed",
            "message": state["message"].as_str().filter(|text| !text.is_empty()).unwrap_or("国际版登录失败，请重新发起"),
        }),
        _ => json!({ "state": "pending", "hint": "等待国际站授权或账号资料就绪" }),
    }
}

fn fail_flow(state: &mut Value, message: &str) -> Result<Value> {
    state["phase"] = json!("failed");
    state["message"] = json!(message);
    if state["until"].as_i64().unwrap_or(0) <= 0 {
        state["until"] = json!(sdk::now().saturating_add(TTL_MS));
    }
    write_state(state)?;
    Ok(visible(state))
}

/// 添加账号弹窗里列出的方式（`index` 与 Agent2API 的 `auth.methods` 顺序保持一致）。
pub fn methods() -> Value {
    json!({
        "methods": [
            {
                "index": 0,
                "type": "browser",
                "title": "网页登录",
                "subtitle": "打开 WorkBuddy 国际站官方登录页，完成授权后自动添加账号",
                "action": "打开网页登录",
                "hint": ALLOWED_LABEL,
            },
            {
                "index": 1,
                "type": "import",
                "title": "导入登录态 JSON",
                "subtitle": "粘贴国际版官方 .info 文件或 Agent2API 导出的账号 JSON",
                "action": "导入账号",
                "placeholder": "粘贴 WorkBuddy 国际版登录态 JSON，或点「从文件读取…」",
            },
            {
                "index": 2,
                "type": "desktop",
                "title": "导入本机登录态",
                "subtitle": "读取本机 WorkBuddy AI 当前登录的账号；客户端运行时需要先退出",
                "action": "捕获当前账号",
            },
        ],
    })
}

pub fn start(params: &Value) -> Result<Value> {
    let method = params["method"].as_str().unwrap_or("");
    let index = integer_of(params, &["methodIndex"]);
    let browser = match method {
        "browser" | "web" | "oauth" | "0" => true,
        "import" | "api" | "desktop" => false,
        _ => index.unwrap_or(0) == 0,
    };
    if !browser {
        return Err(Error::coded("该添加方式不需要启动网页登录", "login_method_unsupported"));
    }

    let supplied = params["flow"].as_str().unwrap_or("").trim();
    let flow = if supplied.is_empty() {
        format!("wb-{:x}-{:x}", sdk::now(), next_id())
    } else if supplied.len() <= 256 && !supplied.chars().any(char::is_control) {
        supplied.to_string()
    } else {
        return Err(Error::coded("登录流程标识无效", "login_flow_invalid"));
    };

    let now = sdk::now();
    let (status, body) = sdk::http_request_ex(
        "POST",
        STATE_URL,
        login_headers(true),
        Some("{}"),
        Some(20_000),
    )
    .map_err(|error| Error::coded(format!("无法连接 WorkBuddy 国际站登录服务，请稍后重试（{}）", error.message), "workbuddy_login_network"))?;
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let code = integer_of(&parsed, &["code"]);
    if !(200..300).contains(&status) || code.unwrap_or(0) != 0 {
        let detail = text_of(&parsed, &["message", "msg"]);
        let message = if detail.is_empty() {
            "WorkBuddy 国际站登录服务暂时不可用，请稍后重试".to_string()
        } else {
            format!("WorkBuddy 国际站登录服务暂时不可用：{}", detail.chars().take(120).collect::<String>())
        };
        return Err(Error::coded(message, "workbuddy_login_start"));
    }
    let data = &parsed["data"];
    let login_state = text_of(data, &["state", "authState"]);
    let url = text_of(data, &["authUrl", "url", "loginUrl"]);
    if login_state.is_empty() || !allowed_auth_url(&url) {
        return Err(Error::coded("国际站没有返回有效的官方授权地址，请稍后重试", "workbuddy_login_start"));
    }

    let until = now.saturating_add(TTL_MS);
    let state = json!({
        "flow": flow,
        "phase": "waiting",
        "state": login_state,
        "until": until,
        "nextPoll": now,
        "startedAt": now,
    });
    write_state(&state)?;

    Ok(json!({
        "flow": flow,
        "url": url,
        "pollIntervalMs": POLL_MS,
        "instructions": ALLOWED_LABEL,
        "allowedHosts": ["workbuddy.ai", "codebuddy.ai", "tencent.com", "qq.com", "wechat.com", "tenpay.com"],
    }))
}

fn expiry_from(data: &Value, absolute: &str, relative: &str, token: &str, now: i64) -> i64 {
    if let Some(value) = integer_of(data, &[absolute]).filter(|value| *value > 0) {
        return value;
    }
    if let Some(seconds) = integer_of(data, &[relative]).filter(|value| *value > 0) {
        if let Some(value) = now.checked_add(seconds.checked_mul(1000).unwrap_or(0)) {
            return value;
        }
    }
    if let Some(claims) = crate::import::jwt_claims(token) {
        if let Some(seconds) = integer_of(&claims, &["exp"]).filter(|value| *value > 0) {
            return seconds.saturating_mul(1000);
        }
    }
    0
}

fn reply_ok(status: i64, value: &Value) -> bool {
    (200..300).contains(&status) && integer_of(value, &["code"]).unwrap_or(0) == 0
}

fn fetch_accounts(auth: &Value) -> Value {
    match sdk::http_request_ex(
        "GET",
        &format!("{ORIGIN}{ACCOUNTS_PATH}"),
        account_headers(auth, false),
        None,
        Some(4_000),
    ) {
        Ok((status, body)) if (200..300).contains(&status) => {
            let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            if reply_ok(status, &value) && value["data"].is_object() {
                value["data"].clone()
            } else {
                Value::Null
            }
        }
        _ => Value::Null,
    }
}

fn last_login(row: &Value) -> bool {
    match &row["lastLogin"] {
        Value::Bool(value) => *value,
        Value::String(value) => !value.trim().is_empty(),
        Value::Number(value) => value.as_f64().is_some_and(|value| value > 0.0),
        _ => false,
    }
}

pub fn poll(params: &Value) -> Result<Value> {
    let flow = flow_param(params)?;
    let mut state = load_state()?;
    if state["flow"].as_str() != Some(flow.as_str()) {
        return Err(Error::coded("国际版登录流程不存在或已结束，请重新发起", "login_flow_not_found"));
    }
    if matches!(state["phase"].as_str(), Some("done" | "failed" | "cancelled")) {
        return Ok(visible(&state));
    }
    let now = sdk::now();
    if state["until"].as_i64().unwrap_or(0) <= now {
        return fail_flow(&mut state, "国际版登录已过期，请重新发起");
    }
    // 节流：基座每 3 秒轮询一次；更频繁的调用直接返回当前状态。
    if state["nextPoll"].as_i64().unwrap_or(0) > now {
        return Ok(visible(&state));
    }
    state["nextPoll"] = json!(now.saturating_add(POLL_MS));
    write_state(&state)?;

    if !state["auth"].is_object() {
        let login_state = text_of(&state, &["state"]);
        let url = format!("{ORIGIN}{TOKEN_PATH}{}", encode_query(&login_state));
        let reply = match sdk::http_request_ex("GET", &url, login_headers(false), None, Some(10_000)) {
            Ok((status, body)) => Some((status, serde_json::from_str::<Value>(&body).unwrap_or(Value::Null))),
            Err(_) => None,
        };
        let Some((status, value)) = reply else {
            return Ok(visible(&state));
        };
        let code = integer_of(&value, &["code"]);
        // 11217 = 用户还没有在官方页面完成登录；其余网络/业务抖动也继续等待下一次轮询。
        if code == Some(11217) || !reply_ok(status, &value) {
            return Ok(visible(&state));
        }
        let data = &value["data"];
        let access = strip_bearer(&text_of(data, &["accessToken", "access_token", "token"]));
        if !token_ok(&access) {
            return fail_flow(&mut state, "国际站返回的访问凭据无效，请重新登录");
        }
        let refresh = strip_bearer(&text_of(data, &["refreshToken", "refresh_token"]));
        if !refresh.is_empty() && !token_ok(&refresh) {
            return fail_flow(&mut state, "国际站返回的刷新凭据无效，请重新登录");
        }
        let now = sdk::now();
        let expires_at = {
            let value = expiry_from(data, "expiresAt", "expiresIn", &access, now);
            if value > 0 { value } else { now.saturating_add(28 * 24 * 3600 * 1000) }
        };
        let refresh_expires_at = {
            let value = if refresh.is_empty() {
                0
            } else {
                expiry_from(data, "refreshExpiresAt", "refreshExpiresIn", &refresh, now)
            };
            if value > 0 || refresh.is_empty() {
                value
            } else {
                now.saturating_add(30 * 24 * 3600 * 1000)
            }
        };
        state["phase"] = json!("profile");
        state["auth"] = json!({
            "accessToken": access,
            "refreshToken": refresh,
            "expiresAt": expires_at,
            "refreshExpiresAt": refresh_expires_at,
            "uid": text_of(data, &["uid"]),
            "domain": "www.workbuddy.ai",
        });
        state["profileAttempts"] = json!(0);
        write_state(&state)?;
    }

    let auth = state["auth"].clone();
    let token = text_of(&auth, &["accessToken"]);
    let expected = crate::import::jwt_claims(&token)
        .map(|claims| text_of(&claims, &["sub", "userId", "uid"]))
        .unwrap_or_default();
    let mut profile = Value::Null;
    let mut list = Value::Null;

    let login_state = text_of(&state, &["state"]);
    let profile_url = format!("{ORIGIN}{LOGIN_ACCOUNT_PATH}{}", encode_query(&login_state));
    match sdk::http_request_ex(
        "GET",
        &profile_url,
        account_headers(&auth, true),
        None,
        Some(4_000),
    ) {
        Ok((status, body)) if (200..300).contains(&status) => {
            let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let code = integer_of(&value, &["code"]);
            if code == Some(12151) {
                let attempts = state["profileAttempts"].as_u64().unwrap_or(0);
                if attempts < 5 {
                    state["profileAttempts"] = json!(attempts + 1);
                    write_state(&state)?;
                    return Ok(visible(&state));
                }
            } else if reply_ok(status, &value) && !text_of(&value["data"], &["uid"]).is_empty() {
                profile = value["data"].clone();
            }
        }
        _ => {}
    }

    if text_of(&profile, &["uid"]).is_empty() {
        list = fetch_accounts(&auth);
        let rows: Vec<Value> = list["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| expected.is_empty() || text_of(row, &["uid"]) == expected)
            .cloned()
            .collect();
        let last: Vec<&Value> = rows.iter().filter(|row| last_login(row)).collect();
        profile = if last.len() == 1 {
            last[0].clone()
        } else if rows.len() == 1 {
            rows[0].clone()
        } else {
            Value::Null
        };
    }
    if text_of(&profile, &["uid"]).is_empty() && !expected.is_empty() {
        let claims = crate::import::jwt_claims(&token).unwrap_or(Value::Null);
        profile = json!({
            "uid": expected,
            "nickname": text_of(&claims, &["nickname", "name", "preferred_username", "email"]),
        });
    }

    let profile_type = text_of(&profile, &["type"]);
    let enterprise = text_of(&profile, &["enterpriseId"]);
    if !enterprise.is_empty() && text_of(&profile, &["enterpriseName"]).is_empty()
        || enterprise.is_empty() && !profile_type.is_empty() && !profile_type.eq_ignore_ascii_case("personal")
    {
        if list.is_null() {
            list = fetch_accounts(&auth);
        }
        let uid = text_of(&profile, &["uid"]);
        let rows: Vec<Value> = list["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| {
                text_of(row, &["uid"]) == uid
                    && !text_of(row, &["enterpriseId"]).is_empty()
                    && (enterprise.is_empty() || text_of(row, &["enterpriseId"]) == enterprise)
            })
            .cloned()
            .collect();
        let typed: Vec<&Value> = rows
            .iter()
            .filter(|row| text_of(row, &["type"]).eq_ignore_ascii_case(&profile_type))
            .collect();
        let selected = if rows.len() == 1 {
            Some(&rows[0])
        } else if enterprise.is_empty() && typed.len() == 1 {
            Some(typed[0])
        } else {
            None
        };
        if let Some(selected) = selected {
            for key in [
                "enterpriseId",
                "enterpriseName",
                "departmentFullName",
                "oneidAccountId",
                "idp",
                "type",
            ] {
                if text_of(&profile, &[key]).is_empty() {
                    let value = text_of(selected, &[key]);
                    if !value.is_empty() {
                        profile[key] = json!(value);
                    }
                }
            }
        }
        if enterprise.is_empty() && text_of(&profile, &["enterpriseId"]).is_empty() {
            return fail_flow(
                &mut state,
                "官方已选择国际企业账号，但所属企业无法唯一确认；请重新登录或导入完整登录态",
            );
        }
    }

    let uid = text_of(&profile, &["uid"]);
    if uid.is_empty() || (!expected.is_empty() && uid != expected) {
        return fail_flow(&mut state, "授权成功但国际账号身份无法确认，请重新登录");
    }
    let refresh = text_of(&auth, &["refreshToken"]);
    let bundle = crate::import::bundle_snapshot(
        &token,
        &refresh,
        integer_of(&auth, &["expiresAt"]).unwrap_or(0),
        integer_of(&auth, &["refreshExpiresAt"]).unwrap_or(0),
        profile,
        "web_login",
        "网页登录",
        sdk::now(),
    );
    match bundle {
        Ok(bundle) => {
            state["phase"] = json!("done");
            state["account"] = bundle["account"].clone();
            state["files"] = bundle["files"].clone();
            state["until"] = json!(state["until"].as_i64().unwrap_or_else(|| sdk::now().saturating_add(TTL_MS)));
            write_state(&state)?;
            Ok(visible(&state))
        }
        Err(error) => fail_flow(&mut state, &error.message),
    }
}

pub fn cancel(params: &Value) -> Result<Value> {
    let flow = flow_param(params)?;
    let state = load_state()?;
    if state["flow"].as_str() != Some(flow.as_str()) {
        return Err(Error::coded("登录流程不存在或已结束", "login_flow_not_found"));
    }
    if matches!(state["phase"].as_str(), Some("done" | "failed" | "cancelled")) {
        return Ok(Value::Null);
    }
    write_state(&json!({
        "flow": flow,
        "phase": "cancelled",
        "until": sdk::now().saturating_add(TTL_MS),
    }))?;
    Ok(Value::Null)
}
