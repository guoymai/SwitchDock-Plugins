//! WorkBuddy 国际版每日签到（每日活跃奖励：状态探测 + 领取）。
//!
//! 对齐 Agent2API `wasm/workbuddy-intl/src/activity/billing.rs`：
//! - 状态：`POST /billing/meter/checkin-activity-status`（注意国际版状态路径
//!   不带 `/v2`），读取 `active` 与 `today_checked_in` / `todayCheckedIn`；
//! - 领取：`POST /v2/billing/meter/daily-checkin`（空 JSON `{}`），返回 `code == 0`
//!   且 `data` 为对象时视为成功，积分取 `data.credit` / `data.points`，连续天数取
//!   `continuous_days`；
//! - 今日已领取（`today_checked_in == true`）直接返回 `done`，不重复提交；
//! - 提示里带「已领取 / 已签到 / already claimed / already checked in」且不含
//!   否定词时按 `done` 处理；`code == 12302` 或提示活动未开启按 `inactive` 报错；
//! - 领取结果不明确时回查一次状态，积分已到账就按 `done` 返回，否则提示稍后重试
//!   （下次会先查到已签到，自动跳过，不会重复领取）。
//!
//! 导入自 Agent2API 的账号使用 Bearer 令牌 + UID（令牌临期/失效时自动用
//! refreshToken 续期一次，结果通过 `snapshotUpdate` 写回 vault）；捕获的本机账号
//! 优先使用明文令牌，令牌被加密时退回快照里的 workbuddy.ai 网页会话 Cookie。
//! 本模块只做签到状态与领取，不调用模型保活或网页会话活跃上报。

use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

use crate::import::ImportedAccount;
use crate::quota::Auth;

const ORIGIN: &str = "https://www.workbuddy.ai";
const DOMAIN: &str = "www.workbuddy.ai";
const STATUS_PATH: &str = "/billing/meter/checkin-activity-status";
const CLAIM_PATH: &str = "/v2/billing/meter/daily-checkin";
const WEB_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Safari/537.36";
const BEARER_UA: &str = "workbuddy-ai/5.8.4 WorkBuddy/5.8.4 CLI/2.161.0";
const AUTH_EXPIRED_CODE: &str = "checkin_auth_expired";

fn integer(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    if let Some(number) = value.as_f64() {
        if number.is_finite() && number.abs() < i64::MAX as f64 {
            return Some(number as i64);
        }
    }
    if let Some(text) = value.as_str() {
        let text = text.trim();
        return text.parse::<i64>().ok().or_else(|| {
            text.parse::<f64>()
                .ok()
                .filter(|number| number.is_finite() && number.abs() < i64::MAX as f64)
                .map(|number| number as i64)
        });
    }
    None
}

fn number(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse::<f64>().ok())
        .filter(|number| number.is_finite() && *number >= 0.0)
}

fn pick_number(data: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| number(data.get(*key)))
}

fn pick_integer(data: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|key| integer(data.get(*key)))
}

fn pick_bool(data: &Value, keys: &[&str]) -> Option<bool> {
    fn to_bool(value: &Value) -> Option<bool> {
        match value {
            Value::Bool(value) => Some(*value),
            Value::Number(number) => number.as_i64().map(|value| value != 0),
            Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => Some(true),
                "false" | "0" | "no" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }
    keys.iter().find_map(|key| data.get(*key).and_then(to_bool))
}

fn format_credit(value: f64) -> String {
    if value == value.round() {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// 账期日（UTC+8）字符串，用于 `businessDate`。
fn day_string(now_ms: i64) -> String {
    let days = (now_ms + 8 * 3_600_000).div_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

struct Reply {
    status: i64,
    value: Value,
}

fn data_of(parsed: &Value) -> &Value {
    for candidate in [
        parsed.get("data"),
        parsed.pointer("/Response/Data"),
        parsed.pointer("/Response"),
    ] {
        if let Some(value) = candidate {
            if !value.is_null() {
                return value;
            }
        }
    }
    &Value::Null
}

/// 与 Agent2API 一致：嵌套业务节点里的 `>= 1000` 业务码优先于顶层码。
fn response_code(parsed: &Value) -> Option<i64> {
    let top = integer(parsed.get("code"));
    if top.is_some_and(|code| code >= 1000) {
        return top;
    }
    for pointer in ["/data/code", "/error/code", "/response/data/code"] {
        if let Some(code) = integer(parsed.pointer(pointer)) {
            if code >= 1000 {
                return Some(code);
            }
        }
    }
    top.or_else(|| integer(parsed.pointer("/Response/Error/Code")))
}

fn message_of_node(node: &Value) -> String {
    ["msg", "message", "displayMsg", "error_message", "detail"]
        .iter()
        .find_map(|key| node.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("")
        .chars()
        .take(500)
        .collect()
}

fn response_message(parsed: &Value) -> String {
    let nested_business = |pointer: &str| -> Option<String> {
        let node = parsed.pointer(pointer)?;
        let code = integer(node.get("code"));
        if code.is_some_and(|code| code >= 1000) {
            let message = message_of_node(node);
            if !message.is_empty() {
                return Some(message);
            }
        }
        None
    };
    nested_business("/data")
        .or_else(|| nested_business("/error"))
        .or_else(|| nested_business("/response/data"))
        .or_else(|| {
            [
                "/msg",
                "/message",
                "/displayMsg",
                "/error/message",
                "/data/msg",
                "/data/message",
                "/response/data/msg",
                "/response/data/message",
            ]
            .iter()
            .find_map(|pointer| {
                parsed
                    .pointer(pointer)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
            })
            .map(|text| text.chars().take(500).collect())
        })
        .unwrap_or_default()
}

fn auth_headers(auth: &Auth) -> Value {
    match auth {
        Auth::Cookie(cookie) => json!({
            "Content-Type": "application/json",
            "Accept": "application/json, text/plain, */*",
            "Accept-Language": "en-US,en;q=0.9",
            "Language": "en-US",
            "X-Client-Platform": "web",
            "X-Domain": DOMAIN,
            "X-Requested-With": "XMLHttpRequest",
            "X-Product": "SaaS",
            "X-Request-ID": format!("switchdock-{}", sdk::now()),
            "User-Agent": WEB_UA,
            "Origin": ORIGIN,
            "Referer": format!("{ORIGIN}/profile/growth-center"),
            "Cookie": cookie,
        }),
        Auth::Bearer {
            token,
            uid,
            enterprise_id,
            department,
            ..
        } => {
            let mut headers = json!({
                "Content-Type": "application/json",
                "Accept": "application/json, text/plain, */*",
                "Accept-Language": "en",
                "Authorization": format!("Bearer {token}"),
                "X-User-Id": uid,
                "X-Domain": DOMAIN,
                "X-Requested-With": "XMLHttpRequest",
                "X-Product": "SaaS",
                "X-Request-ID": format!("switchdock-{}", sdk::now()),
                "User-Agent": BEARER_UA,
                "Origin": ORIGIN,
                "Referer": format!("{ORIGIN}/profile/growth-center"),
            });
            if !enterprise_id.is_empty() {
                headers["X-Enterprise-Id"] = json!(enterprise_id);
                headers["X-Tenant-Id"] = json!(enterprise_id);
            }
            if !department.is_empty() {
                headers["X-Department-Info"] = json!(department);
            }
            headers
        }
    }
}

fn post(auth: &Auth, path: &str, body: &Value) -> Result<Reply> {
    let headers = auth_headers(auth);
    let (status, text) = sdk::http_request_ex(
        "POST",
        &format!("{ORIGIN}{path}"),
        headers,
        Some(&body.to_string()),
        Some(20_000),
    )
    .map_err(|error| {
        Error::coded(
            format!("WorkBuddy 国际版签到网络请求失败：{}", error.message),
            "checkin_network",
        )
        .with_hint(
            "请检查网络后重试；也可以打开 WorkBuddy AI 客户端在「积分 / 成长中心」手动签到。",
            Some("open_client"),
        )
    })?;
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok(Reply {
        status,
        value: parsed,
    })
}

fn is_auth_error(reply: &Reply) -> bool {
    if reply.status == 401 || reply.status == 403 || response_code(&reply.value) == Some(12153) {
        return true;
    }
    reply
        .value
        .get("error")
        .and_then(Value::as_str)
        .is_some_and(|text| {
            matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "invalid_token" | "unauthorized" | "unauthorized_client" | "invalid_grant"
            )
        })
}

fn auth_expired_for(auth: &Auth) -> Error {
    match auth {
        Auth::Bearer { .. } => Error::coded(
            "WorkBuddy 国际版导出令牌已失效",
            AUTH_EXPIRED_CODE,
        )
        .with_hint(
            "请到 Agent2API 里重新登录这个国际版账号并重新导出，再在切换坞里重新导入。",
            None,
        ),
        Auth::Cookie(_) => Error::coded("WorkBuddy 国际版网页会话已失效", AUTH_EXPIRED_CODE)
            .with_hint(
                "在 WorkBuddy AI 客户端里打开「积分 / 成长中心」页面（看到积分数字即可）→ 回到切换坞点「重新捕获当前账号」，或重新导入 Agent2API 导出的带令牌账号。",
                Some("recapture"),
            ),
    }
}

fn inactive_error() -> Error {
    Error::coded("WorkBuddy 国际版今日签到活动未开启", "checkin_inactive").with_hint(
        "当前账号没有开启国际版每日活跃奖励，暂时没有可领取的积分。",
        None,
    )
}

fn session_missing_error() -> Error {
    Error::coded(
        "这份 WorkBuddy 国际版快照里没有可用的登录令牌或网页会话",
        "checkin_session_missing",
    )
    .with_hint(
        "请在 WorkBuddy AI 客户端打开「积分 / 成长中心」页面后重新捕获当前账号，或从 Agent2API 导出这个国际版账号后重新导入。",
        Some("recapture"),
    )
}

fn done_result() -> Value {
    json!({
        "outcome": "done",
        "credit": Value::Null,
        "message": "今日已签到",
    })
}

/// 与 Agent2API 一致：只有明确「已签到 / 已领取」且不含推测词才算重复签到。
fn already_claimed(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    !["失败", "未能", "可能", "failed", "unable"]
        .iter()
        .any(|part| lower.contains(part))
        && [
            "已领取",
            "已签到",
            "already claimed",
            "already checked in",
            "already checked-in",
        ]
        .iter()
        .any(|part| lower.contains(part))
}

struct Status {
    available: bool,
    active: Option<bool>,
    checked: Option<bool>,
    inactive: bool,
    message: String,
}

fn parse_status(reply: &Reply) -> Status {
    let code = response_code(&reply.value);
    let http_ok = (200..300).contains(&reply.status);
    let error_present = reply
        .value
        .get("error")
        .is_some_and(|error| !error.is_null());
    let ok = http_ok && code.map(|code| code == 0).unwrap_or(true) && !error_present;
    let inactive = http_ok && code == Some(12302);
    let data = data_of(&reply.value);
    let data_ok = ok && data.is_object();
    Status {
        available: data_ok,
        active: if inactive {
            Some(false)
        } else if data_ok {
            pick_bool(data, &["active"])
        } else {
            None
        },
        checked: if data_ok {
            pick_bool(data, &["today_checked_in", "todayCheckedIn"])
        } else {
            None
        },
        inactive,
        message: response_message(&reply.value),
    }
}

fn recheck_done(auth: &Auth) -> Result<Option<Value>> {
    let reply = post(auth, STATUS_PATH, &json!({}))?;
    if is_auth_error(&reply) {
        return Err(auth_expired_for(auth));
    }
    let status = parse_status(&reply);
    if status.checked == Some(true) {
        return Ok(Some(json!({
            "outcome": "done",
            "credit": Value::Null,
            "message": "今日已签到（已核对官方状态）",
            "businessDate": day_string(sdk::now()),
        })));
    }
    Ok(None)
}

fn run_flow(auth: &Auth, now: i64) -> Result<Value> {
    let reply = post(auth, STATUS_PATH, &json!({}))?;
    if is_auth_error(&reply) {
        return Err(auth_expired_for(auth));
    }
    let status = parse_status(&reply);
    if status.inactive || status.active == Some(false) {
        return Err(inactive_error());
    }
    if status.checked == Some(true) {
        let mut result = done_result();
        result["businessDate"] = json!(day_string(now));
        return Ok(result);
    }
    if !status.available || status.active != Some(true) || status.checked != Some(false) {
        let detail = if status.message.is_empty() {
            "官方未返回明确的今日签到状态".to_string()
        } else {
            format!("官方未返回明确的今日签到状态：{}", status.message)
        };
        return Err(Error::coded(
            format!("{detail}，未提交领取"),
            "checkin_bad_response",
        )
        .with_hint(
            "请稍后重试；若持续出现，请在 WorkBuddy AI 客户端打开「积分 / 成长中心」确认账号状态。",
            Some("open_client"),
        ));
    }

    let claim_reply = match post(auth, CLAIM_PATH, &json!({})) {
        Ok(reply) => reply,
        // 网络结果不明确：先回查状态，积分已到账按 done 返回，不重复提交。
        Err(error) if error.code.as_deref() == Some("checkin_network") => {
            if let Ok(Some(done)) = recheck_done(auth) {
                return Ok(done);
            }
            return Err(Error::coded(
                "WorkBuddy 国际版签到请求结果尚未确认，未重复领取",
                "checkin_uncertain",
            )
            .with_hint(
                "请稍后重试；如果积分已到账，下次会自动识别为已签到，不会重复领取。",
                None,
            ));
        }
        Err(error) => return Err(error),
    };
    if is_auth_error(&claim_reply) {
        return Err(auth_expired_for(auth));
    }

    let code = response_code(&claim_reply.value);
    let message = response_message(&claim_reply.value);
    let data = data_of(&claim_reply.value);
    let http_ok = (200..300).contains(&claim_reply.status);
    let error_present = claim_reply
        .value
        .get("error")
        .is_some_and(|error| !error.is_null());
    let ok = http_ok && code.map(|code| code == 0).unwrap_or(true) && !error_present;
    let already = matches!(claim_reply.status, 200 | 400 | 409) && already_claimed(&message);
    let certain_rejection = ((400..500).contains(&claim_reply.status)
        && claim_reply.status != 408)
        || (http_ok && code.is_some_and(|code| code != 0));
    let success = ok && data.is_object() && !already;

    if success {
        let amount = pick_number(data, &["credit", "points"]).filter(|value| *value >= 0.0);
        let days = pick_integer(
            data,
            &["continuous_days", "continuousDays", "streak_days", "streakDays"],
        )
        .filter(|days| *days > 0);
        let mut text = match amount {
            Some(value) => format!("签到成功，获得 {} 积分", format_credit(value)),
            None => "签到成功，今日奖励已领取".to_string(),
        };
        if let Some(days) = days {
            text.push_str(&format!(" · 连续 {days} 天"));
        }
        return Ok(json!({
            "outcome": "claimed",
            "credit": amount,
            "message": text,
            "businessDate": day_string(now),
        }));
    }
    if already {
        let mut result = done_result();
        result["businessDate"] = json!(day_string(now));
        return Ok(result);
    }
    if code == Some(12302)
        || message.to_ascii_lowercase().contains("activity is offline")
        || message.contains("活动未开启")
        || message.contains("无此活动")
    {
        return Err(inactive_error());
    }
    if certain_rejection {
        if let Ok(Some(done)) = recheck_done(auth) {
            return Ok(done);
        }
        let detail = if message.is_empty() {
            format!("错误码 {}", code.unwrap_or(claim_reply.status))
        } else {
            message
        };
        return Err(Error::coded(
            format!("WorkBuddy 国际版签到失败：{detail}"),
            "checkin_failed",
        )
        .with_hint(
            "请稍后重试；若持续失败，可在 WorkBuddy AI 客户端打开「积分 / 成长中心」手动签到。",
            Some("open_client"),
        ));
    }
    // 结果不明确（5xx、空响应等）：回查一次状态再决定，避免已签到却报失败。
    if let Ok(Some(done)) = recheck_done(auth) {
        return Ok(done);
    }
    Err(Error::coded(
        "WorkBuddy 国际版签到结果尚未确认，未重复领取",
        "checkin_uncertain",
    )
    .with_hint(
        "请稍后重试；如果积分已到账，下次会自动识别为已签到，不会重复领取。",
        None,
    ))
}

/// 解析签到认证：导入账号走 Bearer + UID（临期自动续期）；捕获账号优先明文令牌，
/// 令牌被客户端加密时退回快照里的 workbuddy.ai 网页会话 Cookie。
fn resolve_auth(files: &[Value], now: i64) -> Result<(Auth, Option<ImportedAccount>, bool)> {
    let mut imported_state = crate::import::parse_snapshot(files);
    let mut refreshed = false;
    let auth = if let Some(current) = imported_state.clone() {
        let current = if crate::token::needs_refresh(&current, now) {
            let next = crate::token::refresh(&current, now)?;
            refreshed = true;
            imported_state = Some(next.clone());
            next
        } else {
            current
        };
        let who = crate::identity(&json!({
            "auth": { "expiresAt": current.expires_at },
            "account": current.account,
        }));
        let uid = who["uid"].as_str().unwrap_or("").trim().to_string();
        if uid.is_empty() {
            return Err(Error::coded(
                "快照里没有 WorkBuddy 国际版账号 UID",
                "bad_snapshot",
            ));
        }
        crate::quota::bearer_mode(&current.access_token, &current.account, uid)
    } else {
        let Some(auth_file) = files.iter().find(|file| {
            file["path"]
                .as_str()
                .is_some_and(|path| crate::canonical_path(path) == crate::AUTH_FILE)
        }) else {
            return Err(Error::coded(
                "这份账号快照里没有 WorkBuddy 国际版登录文件",
                "bad_snapshot",
            ));
        };
        let raw = base64::engine::general_purpose::STANDARD
            .decode(auth_file["data"].as_str().unwrap_or(""))
            .map_err(|_| Error::coded("快照里的登录文件不是有效 base64", "bad_snapshot"))?;
        let text = String::from_utf8(raw)
            .map_err(|_| Error::coded("WorkBuddy 国际版登录文件不是有效 UTF-8", "auth_corrupt"))?;
        let auth_json = crate::parse_auth(&text)?;
        let who = crate::identity(&auth_json);
        let uid = who["uid"].as_str().unwrap_or("").trim().to_string();
        if uid.is_empty() {
            return Err(Error::coded(
                "快照里没有 WorkBuddy 国际版账号 UID",
                "bad_snapshot",
            ));
        }
        let token_raw = &auth_json["auth"]["accessToken"];
        if let Some(token) = token_raw
            .as_str()
            .map(str::trim)
            .filter(|token| !token.is_empty())
        {
            crate::quota::bearer_mode(token, &auth_json["account"], uid)
        } else {
            match crate::quota::cookie_header(files, now) {
                Ok(cookie) => Auth::Cookie(cookie),
                Err(error) if error.code.as_deref() == Some("quota_session_missing") => {
                    if token_raw.is_object() {
                        return Err(session_missing_error());
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        }
    };
    Ok((auth, imported_state, refreshed))
}

/// 主入口：`params.files` 为快照文件数组（`{path, data(base64)}`）。
pub fn claim(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let now = sdk::now();
    let (auth, mut imported_state, mut refreshed) = resolve_auth(&files, now)?;

    let mut result = match run_flow(&auth, now) {
        Ok(value) => value,
        // 导入账号的访问令牌被提前作废：用 refreshToken 续期一次再重试。
        Err(error)
            if error.code.as_deref() == Some(AUTH_EXPIRED_CODE)
                && imported_state.is_some()
                && !refreshed =>
        {
            let Some(current) = imported_state.clone() else {
                return Err(error);
            };
            let next = crate::token::refresh(&current, now)?;
            let who = crate::identity(&json!({
                "auth": { "expiresAt": next.expires_at },
                "account": next.account,
            }));
            let uid = who["uid"].as_str().unwrap_or("").trim().to_string();
            let next_auth =
                crate::quota::bearer_mode(&next.access_token, &next.account, uid);
            imported_state = Some(next);
            refreshed = true;
            run_flow(&next_auth, now)?
        }
        Err(error) => return Err(error),
    };

    if refreshed {
        if let Some(current) = imported_state.as_ref() {
            result["snapshotUpdate"] = crate::import::snapshot_update(&files, current, now);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_string_uses_utc8_business_day() {
        // 2026-12-26 00:30:00 +08:00 == 2026-12-25 16:30:00 UTC
        let ms = 1_798_216_200_000;
        assert_eq!(day_string(ms), "2026-12-26");
        // 2026-12-25 23:30:00 +08:00
        assert_eq!(day_string(ms - 3_600_000), "2026-12-25");
    }

    #[test]
    fn already_claimed_requires_positive_confirmation() {
        assert!(already_claimed("今日已签到"));
        assert!(already_claimed("Already checked in"));
        assert!(already_claimed("奖励已领取"));
        assert!(!already_claimed("签到失败，可能已领取"));
        assert!(!already_claimed("未能签到"));
        assert!(!already_claimed("服务繁忙"));
    }

    #[test]
    fn parses_status_shape() {
        let reply = Reply {
            status: 200,
            value: json!({
                "code": 0,
                "data": { "active": true, "today_checked_in": false, "daily_credit": 30 }
            }),
        };
        let status = parse_status(&reply);
        assert!(status.available);
        assert_eq!(status.active, Some(true));
        assert_eq!(status.checked, Some(false));
        assert!(!status.inactive);

        let done = Reply {
            status: 200,
            value: json!({
                "code": 0,
                "data": { "active": true, "todayCheckedIn": true }
            }),
        };
        assert_eq!(parse_status(&done).checked, Some(true));

        let offline = Reply {
            status: 200,
            value: json!({ "code": 12302, "msg": "activity is offline" }),
        };
        let status = parse_status(&offline);
        assert!(status.inactive);
        assert_eq!(status.active, Some(false));
    }
}