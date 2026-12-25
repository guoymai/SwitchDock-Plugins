//! 导入账号的令牌续期（refreshToken → 新 accessToken / refreshToken）。
//!
//! 与 Agent2API 的 workbuddy 插件同一协议：`POST /v2/plugin/auth/token/refresh`，
//! 请求头带 `Authorization: Bearer <当前访问令牌>` 与 `X-Refresh-Token`；
//! 响应 `data` 里返回新的访问令牌，可能同时返回**轮换后**的 refreshToken 与
//! `expiresIn` / `refreshExpiresIn`（或毫秒时间戳）。
//!
//! 只在访问令牌已过期或临近过期（10 分钟内）时才续期，避免无谓消耗一次性
//! 刷新令牌；续期结果由调用方通过 `snapshotUpdate` 交给基座写回 vault。

use crate::import::ImportedAccount;
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

const ORIGIN: &str = "https://www.workbuddy.cn";
const REFRESH_PATH: &str = "/v2/plugin/auth/token/refresh";
const USER_AGENT: &str = "WorkBuddy/5.13.2";
/// 访问令牌距过期不足 10 分钟时提前续期。
pub const LEAD_MS: i64 = 10 * 60 * 1000;

pub fn needs_refresh(imported: &ImportedAccount, now: i64) -> bool {
    imported.expires_at > 0 && imported.expires_at <= now.saturating_add(LEAD_MS)
}

fn reexport(message: &str) -> Error {
    Error::coded(message, "workbuddy_refresh_expired").with_hint(
        "请到 Agent2API 里重新登录这个账号并重新导出，再在切换坞里重新导入。",
        None,
    )
}

fn integer(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().map(|f| f as i64)),
        Value::String(text) => {
            let text = text.trim();
            text.parse::<i64>()
                .ok()
                .or_else(|| text.parse::<f64>().ok().map(|f| f as i64))
        }
        _ => None,
    }
}

fn text(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| value.get(*key))
        .find_map(|item| match item {
            Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

fn payload(value: &Value) -> &Value {
    value
        .get("data")
        .filter(|v| v.is_object())
        .or_else(|| value.pointer("/Response/Data").filter(|v| v.is_object()))
        .or_else(|| value.pointer("/Response").filter(|v| v.is_object()))
        .unwrap_or(value)
}

fn parse_expiry(data: &Value, absolute: &str, relative: &str, token: &str, now: i64) -> Option<i64> {
    integer(data.get(absolute))
        .filter(|v| *v > 0)
        .or_else(|| {
            integer(data.get(relative))
                .filter(|v| *v > 0)
                .and_then(|secs| now.checked_add(secs.checked_mul(1000)?))
        })
        .or_else(|| {
            crate::import::jwt_claims(token)
                .and_then(|claims| integer(claims.get("exp")))
                .filter(|v| *v > 0)
                .and_then(|secs| secs.checked_mul(1000))
        })
}

/// 用 refreshToken 换一组新令牌。成功返回更新后的导入账号（账号资料不变）。
pub fn refresh(imported: &ImportedAccount, now: i64) -> Result<ImportedAccount> {
    let refresh_token = imported.refresh_token.trim();
    if refresh_token.is_empty() {
        return Err(reexport("导入的 WorkBuddy 账号没有刷新凭据，无法自动续期"));
    }
    if imported.refresh_expires_at > 0 && imported.refresh_expires_at <= now {
        return Err(reexport("导入的 WorkBuddy 账号刷新凭据已到期"));
    }
    let uid = imported.account["uid"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let headers = json!({
        "Content-Type": "application/json",
        "Accept": "application/json, text/plain, */*",
        "Authorization": format!("Bearer {}", imported.access_token),
        "X-User-Id": uid,
        "X-Domain": "www.workbuddy.cn",
        "X-Requested-With": "XMLHttpRequest",
        "X-Product": "SaaS",
        "X-Refresh-Token": refresh_token,
        "User-Agent": USER_AGENT,
    });
    let (status, body) = sdk::http_request_ex(
        "POST",
        &format!("{ORIGIN}{REFRESH_PATH}"),
        headers,
        Some("{}"),
        Some(15_000),
    )
    .map_err(|error| {
        Error::coded(
            format!("续期 WorkBuddy 登录态失败：{}", error.message),
            "workbuddy_refresh_network",
        )
    })?;
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let error_code = parsed
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let business_code = integer(parsed.get("code"));
    if status == 401
        || status == 403
        || matches!(error_code.as_str(), "invalid_grant" | "invalid_token" | "unauthorized_client")
        || matches!(business_code, Some(401) | Some(403))
    {
        return Err(reexport("WorkBuddy 刷新凭据已失效"));
    }
    if !(200..300).contains(&status) {
        let detail = parsed
            .get("error_description")
            .and_then(Value::as_str)
            .or_else(|| parsed.get("message").and_then(Value::as_str))
            .or_else(|| parsed.get("msg").and_then(Value::as_str))
            .unwrap_or("");
        return Err(Error::coded(
            if detail.is_empty() {
                format!("WorkBuddy 续期接口返回 HTTP {status}")
            } else {
                format!("WorkBuddy 续期接口返回 HTTP {status}：{detail}")
            },
            "workbuddy_refresh_http",
        ));
    }
    let data = payload(&parsed);
    let access = text(data, &["accessToken", "access_token"]);
    if access.is_empty() {
        if matches!(business_code, Some(401) | Some(403)) {
            return Err(reexport("WorkBuddy 刷新凭据已失效"));
        }
        let detail = parsed
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| parsed.get("msg").and_then(Value::as_str))
            .unwrap_or("");
        return Err(Error::coded(
            if detail.is_empty() {
                "WorkBuddy 续期响应里没有新的访问令牌".to_string()
            } else {
                format!("WorkBuddy 续期失败：{detail}")
            },
            "workbuddy_refresh_bad_response",
        ));
    }
    if !access.is_ascii() || access.len() > 32_768 {
        return Err(Error::coded(
            "WorkBuddy 续期返回的访问令牌格式无效",
            "workbuddy_refresh_bad_response",
        ));
    }
    let new_refresh = {
        let candidate = text(data, &["refreshToken", "refresh_token"]);
        if candidate.is_empty() || !candidate.is_ascii() || candidate.len() > 32_768 {
            refresh_token.to_string()
        } else {
            candidate
        }
    };
    // 续期返回的令牌必须仍属于同一个账号，避免把别的账号令牌写进这份快照。
    if let Some(sub) = crate::import::jwt_claims(&access)
        .and_then(|claims| claims.get("sub").and_then(Value::as_str).map(str::to_string))
    {
        if !uid.is_empty() && sub != uid {
            return Err(Error::coded(
                "WorkBuddy 续期返回了其他账号的令牌，已取消写入",
                "workbuddy_refresh_mismatch",
            ));
        }
    }
    let expires_at =
        parse_expiry(data, "expiresAt", "expiresIn", &access, now).unwrap_or(imported.expires_at);
    let refresh_expires_at = parse_expiry(
        data,
        "refreshExpiresAt",
        "refreshExpiresIn",
        &new_refresh,
        now,
    )
    .unwrap_or(imported.refresh_expires_at);
    if expires_at <= now {
        return Err(Error::coded(
            "WorkBuddy 续期返回的访问令牌已过期",
            "workbuddy_refresh_bad_response",
        ));
    }
    Ok(ImportedAccount {
        access_token: access,
        refresh_token: new_refresh,
        expires_at,
        refresh_expires_at,
        account: imported.account.clone(),
    })
}