//! WorkBuddy 国内版每日签到（对齐 Agent2API `wasm/workbuddy/src/billing/checkin.rs`）。
//!
//! 直接 `POST /v2/billing/meter/daily-checkin`（空 JSON `{}`）领取，按返回码判断：
//! - `code == 0` 且返回 `data` 对象 → `claimed`，积分取 `data.credit`（兼容
//!   `daily_credit` / `points` 等别名），连续天数取 `streak_days`；
//! - `code == 1001` / `10001`，或提示「已签到 / 已领取」（且不含「可能 / 未能 / 失败」）→ `done`；
//! - `code == 1002` → 企业账号没有个人每日签到（ineligible）；
//! - `code == 1003` 或提示「活动未开启 / 无此活动」→ 活动未开启。
//!
//! 导入自 Agent2API 的账号用 Bearer 令牌访问 `www.codebuddy.cn`（与 Agent2API 的
//! `BILL` 端点一致）；捕获的本机账号用网页会话 Cookie 访问 `www.workbuddy.cn`。
//! 签到接口幂等，遇到网络抖动会自动重试一次；令牌临期/失效时自动用 refreshToken
//! 续期一次，新快照通过 `snapshotUpdate` 写回 vault。

use crate::import::ImportedAccount;
use crate::quota::Auth;
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

const WEB_ORIGIN: &str = "https://www.workbuddy.cn";
const BILL_ORIGIN: &str = "https://www.codebuddy.cn";
const CLAIM_PATH: &str = "/v2/billing/meter/daily-checkin";
const STATUS_PATH: &str = "/v2/billing/meter/checkin-activity-status";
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

fn response_code(parsed: &Value) -> Option<i64> {
    integer(parsed.get("code"))
        .or_else(|| integer(parsed.pointer("/data/code")))
        .or_else(|| integer(parsed.pointer("/error/code")))
}

fn response_message(parsed: &Value) -> String {
    [
        "/message",
        "/msg",
        "/displayMsg",
        "/error/message",
        "/data/message",
        "/data/msg",
    ]
    .iter()
    .find_map(|pointer| parsed.pointer(pointer).and_then(Value::as_str))
    .map(str::trim)
    .filter(|text| !text.is_empty())
    .unwrap_or("")
    .chars()
    .take(500)
    .collect()
}

fn format_credit(value: f64) -> String {
    if value == value.round() {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// 与 Agent2API 一致：只有明确「已签到 / 已领取」且不含推测词才算重复签到。
fn already_checked_in(message: &str) -> bool {
    !["可能", "未能", "失败"]
        .iter()
        .any(|part| message.contains(part))
        && (message.contains("已签到") || message.contains("已领取"))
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

const CHECKED_FLAGS: &[&str] = &[
    "today_checked_in",
    "todayCheckedIn",
    "checked_in",
    "checkedIn",
    "is_checked_in",
    "isCheckedIn",
    "signed",
    "is_signed",
    "today_checked",
];
const STREAK_KEYS: &[&str] = &[
    "streak_days",
    "continuous_days",
    "continuousDays",
    "continuous_checkin_days",
    "serial_days",
    "cumulative_days",
];

fn auth_expired_for(auth: &Auth) -> Error {
    match auth {
        Auth::Bearer { .. } => Error::coded(
            "WorkBuddy 导出令牌已失效",
            AUTH_EXPIRED_CODE,
        )
        .with_hint(
            "请到 Agent2API 里重新登录这个账号并重新导出，再在切换坞里重新导入。",
            None,
        ),
        Auth::Cookie(_) => Error::coded("WorkBuddy 网页会话已失效", AUTH_EXPIRED_CODE)
            .with_hint(
                "在 WorkBuddy 客户端里点开「积分 / 成长中心」页面（看到积分数字即可）→ 回到切换坞点「重新捕获当前账号」。",
                Some("recapture"),
            ),
    }
}

fn ineligible_error() -> Error {
    Error::coded(
        "WorkBuddy 企业账号没有个人每日签到",
        "checkin_ineligible",
    )
    .with_hint("这个账号是企业 / 团队席位，个人每日签到积分不适用，请改用个人账号。", None)
}

fn inactive_error() -> Error {
    Error::coded("WorkBuddy 今日签到活动未开启", "checkin_inactive").with_hint(
        "当前账号的每日签到活动未开启或已结束，暂时没有可领取的积分。",
        None,
    )
}

fn origin_for(auth: &Auth) -> &'static str {
    match auth {
        Auth::Bearer { .. } => BILL_ORIGIN,
        Auth::Cookie(_) => WEB_ORIGIN,
    }
}

fn post_with_timeout(auth: &Auth, path: &str, body: &Value, timeout_ms: u64) -> Result<(i64, Value)> {
    let url = format!("{}{}", origin_for(auth), path);
    crate::quota::raw_request_with_timeout(&url, auth, body, timeout_ms).map_err(|message| {
        Error::coded(
            format!("WorkBuddy 签到网络请求失败：{message}"),
            "checkin_network",
        )
        .with_hint(
            "请检查网络后重试；如果只是签到接口不可达，也可以打开 WorkBuddy 客户端在成长中心手动签到。",
            Some("open_client"),
        )
    })
}

fn post(auth: &Auth, path: &str, body: &Value) -> Result<(i64, Value)> {
    post_with_timeout(auth, path, body, 20_000)
}

fn done_result(streak: Option<i64>) -> Value {
    let message = match streak {
        Some(days) if days > 0 => format!("今日已签到 · 连续 {days} 天"),
        _ => "今日已签到".to_string(),
    };
    json!({
        "outcome": "done",
        "credit": Value::Null,
        "message": message,
    })
}

/// 从 `checkin-activity-status` 的响应判断今天是否已经签到（积分已到账）。
/// 优先看官方 `today_checked_in` 等标志；没有标志时退回「今日积分已到账」。
fn checked_in_from_status(parsed: &Value) -> Option<Value> {
    let data = parsed.get("data").filter(|value| value.is_object())?;
    let flag = pick_bool(data, CHECKED_FLAGS);
    let credited = pick_number(data, &["today_credit", "todayCredit"]).filter(|value| *value > 0.0);
    let done = match flag {
        Some(value) => value,
        None => credited.is_some(),
    };
    if !done {
        return None;
    }
    let streak = pick_integer(data, STREAK_KEYS).filter(|days| *days > 0);
    Some(done_result(streak))
}

/// `POST /v2/billing/meter/checkin-activity-status` 查询今日签到状态（只读）。
fn checkin_status(auth: &Auth) -> Result<Value> {
    // 状态预检只做加速与自动跳过：网络慢时尽快退回正式领取流程，不在这里长时间阻塞。
    let (status, parsed) = post_with_timeout(auth, STATUS_PATH, &json!({}), 6_000)?;
    if crate::quota::is_auth_error(status, &parsed) {
        return Err(auth_expired_for(auth));
    }
    if !(200..300).contains(&status) {
        return Err(Error::coded(
            format!("WorkBuddy 签到状态接口返回 HTTP {status}"),
            "checkin_status",
        ));
    }
    if let Some(code) = response_code(&parsed) {
        if code != 0 {
            let message = response_message(&parsed);
            let detail = if message.is_empty() {
                format!("错误码 {code}")
            } else {
                message
            };
            return Err(Error::coded(
                format!("WorkBuddy 签到状态接口返回异常：{detail}"),
                "checkin_status",
            ));
        }
    }
    if !parsed.get("data").is_some_and(Value::is_object) {
        return Err(Error::coded(
            "WorkBuddy 签到状态缺少资料",
            "checkin_status",
        ));
    }
    Ok(parsed)
}

fn status_done(auth: &Auth) -> Result<Option<Value>> {
    let parsed = checkin_status(auth)?;
    Ok(checked_in_from_status(&parsed))
}

fn interpret_claim(status: i64, parsed: &Value) -> Result<Value> {
    let code = response_code(parsed);
    let message = response_message(parsed);
    let duplicate = (code == Some(1001) || code == Some(10001) || already_checked_in(&message))
        && (matches!(status, 400 | 409) || (200..300).contains(&status));
    let ineligible = code == Some(1002);
    let inactive = code == Some(1003)
        || message.contains("活动未开启")
        || message.contains("无此活动");
    if ineligible {
        return Err(ineligible_error());
    }
    if inactive {
        return Err(inactive_error());
    }
    if duplicate {
        let streak = parsed
            .get("data")
            .filter(|data| data.is_object())
            .and_then(|data| {
                pick_integer(
                    data,
                    &[
                        "streak_days",
                        "continuous_days",
                        "continuousDays",
                        "continuous_checkin_days",
                        "serial_days",
                    ],
                )
            })
            .filter(|days| *days > 0);
        return Ok(done_result(streak));
    }

    let ok = (200..300).contains(&status) && code == Some(0);
    if ok {
        let Some(data) = parsed.get("data").filter(|value| value.is_object()) else {
            return Err(Error::coded(
                "WorkBuddy 签到接口没有返回结果",
                "checkin_uncertain",
            )
            .with_hint(
                "请稍后重新签到，或点「刷新该客户端账号额度」确认积分是否到账。",
                None,
            ));
        };
        let credit = pick_number(
            data,
            &[
                "credit",
                "points",
                "daily_credit",
                "today_credit",
                "reward_points",
                "rewardPoints",
                "daily_points",
            ],
        );
        let streak = pick_integer(
            data,
            &[
                "streak_days",
                "continuous_days",
                "continuousDays",
                "continuous_checkin_days",
                "serial_days",
            ],
        )
        .filter(|days| *days > 0);
        let mut text = match credit {
            Some(value) => format!("签到成功，获得 {} 积分", format_credit(value)),
            None => "签到成功".to_string(),
        };
        if let Some(days) = streak {
            text.push_str(&format!(" · 连续 {days} 天"));
        }
        return Ok(json!({
            "outcome": "claimed",
            "credit": credit,
            "message": text,
        }));
    }

    let detail = if message.is_empty() {
        format!("接口返回 HTTP {status}")
    } else {
        format!("{message}（HTTP {status}）")
    };
    Err(
        Error::coded(format!("WorkBuddy 签到失败：{detail}"), "checkin_failed").with_hint(
            "如果反复失败，请打开 WorkBuddy 客户端，在「积分 / 成长中心」里手动签到。",
            Some("open_client"),
        ),
    )
}

fn run_flow(auth: &Auth) -> Result<Value> {
    // 先查今天的签到状态：今天已经签到 / 积分已到账时直接跳过领取请求。
    match status_done(auth) {
        Ok(Some(done)) => return Ok(done),
        Ok(None) => {}
        Err(error) if error.code.as_deref() == Some(AUTH_EXPIRED_CODE) => return Err(error),
        Err(error) => sdk::log(
            "warn",
            &format!("WorkBuddy 签到状态预检失败，继续尝试签到：{}", error.message),
        ),
    }
    let mut attempt = 0;
    let claimed = loop {
        attempt += 1;
        match post(auth, CLAIM_PATH, &json!({})) {
            Ok((status, parsed)) => {
                if crate::quota::is_auth_error(status, &parsed) {
                    break Err(auth_expired_for(auth));
                }
                break interpret_claim(status, &parsed);
            }
            // 每日签到接口是幂等的（重复请求会返回已签到），网络抖动时重试一次。
            Err(error) if error.code.as_deref() == Some("checkin_network") && attempt < 2 => {
                continue;
            }
            Err(error) => break Err(error),
        }
    };
    match claimed {
        Ok(value) => Ok(value),
        Err(error) => {
            let code = error.code.as_deref();
            let definitive = code == Some(AUTH_EXPIRED_CODE)
                || code == Some("checkin_ineligible")
                || code == Some("checkin_inactive");
            if !definitive {
                // 领取请求超时或返回不明确时，再查一次签到状态：今天积分已到账就算完成，
                // 不再让已经签到成功的账号误报「未完成」。
                match status_done(auth) {
                    Ok(Some(done)) => return Ok(done),
                    _ => {}
                }
            }
            Err(error)
        }
    }
}

fn resolve_auth(
    files: &[Value],
    now: i64,
) -> Result<(Auth, Option<ImportedAccount>, bool)> {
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
        let uid = current.account["uid"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        if uid.is_empty() {
            return Err(Error::coded(
                "快照里没有 WorkBuddy 账号 UID",
                "bad_snapshot",
            ));
        }
        Auth::Bearer {
            token: current.access_token,
            uid,
        }
    } else {
        let cookie = crate::quota::cookie_header(files, now)?;
        Auth::Cookie(cookie)
    };
    Ok((auth, imported_state, refreshed))
}

/// 主入口：`params.files` 为快照文件数组（`{path, data(base64)}`）。
pub fn claim(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let now = sdk::now();
    let (auth, mut imported_state, mut refreshed) = resolve_auth(&files, now)?;

    let mut result = match run_flow(&auth) {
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
            let uid = next.account["uid"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_string();
            let next_auth = Auth::Bearer {
                token: next.access_token.clone(),
                uid,
            };
            imported_state = Some(next);
            refreshed = true;
            run_flow(&next_auth)?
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
    fn claim_success_reads_credit_and_streak() {
        let parsed = json!({
            "code": 0,
            "msg": "OK",
            "data": { "credit": 100, "daily_credit": 100, "bonus_credit": 0, "streak_days": 52 }
        });
        let result = interpret_claim(200, &parsed).unwrap();
        assert_eq!(result["outcome"], "claimed");
        assert_eq!(result["credit"], 100.0);
        assert_eq!(result["message"], "签到成功，获得 100 积分 · 连续 52 天");
    }

    #[test]
    fn duplicate_codes_and_messages_map_to_done() {
        let code_dup = json!({ "code": 1001, "msg": "今日已签到" });
        let result = interpret_claim(400, &code_dup).unwrap();
        assert_eq!(result["outcome"], "done");
        assert_eq!(result["message"], "今日已签到");

        let duplicate_10001 = json!({ "code": 10001, "msg": "今天已签到，请明天再来" });
        let result = interpret_claim(400, &duplicate_10001).unwrap();
        assert_eq!(result["outcome"], "done");

        let message_dup = json!({ "msg": "今日已签到" });
        let result = interpret_claim(200, &message_dup).unwrap();
        assert_eq!(result["outcome"], "done");

        let with_streak = json!({ "code": 10001, "msg": "今天已签到", "data": { "streak_days": 51 } });
        let result = interpret_claim(400, &with_streak).unwrap();
        assert_eq!(result["message"], "今日已签到 · 连续 51 天");

        let uncertain = json!({ "msg": "可能已签到" });
        assert!(interpret_claim(200, &uncertain).is_err());
    }

    #[test]
    fn ineligible_and_inactive_map_to_coded_errors() {
        let ineligible = json!({ "code": 1002, "msg": "企业账号不支持" });
        assert_eq!(
            interpret_claim(200, &ineligible).unwrap_err().code.as_deref(),
            Some("checkin_ineligible")
        );
        let inactive = json!({ "code": 1003, "msg": "活动未开启" });
        assert_eq!(
            interpret_claim(200, &inactive).unwrap_err().code.as_deref(),
            Some("checkin_inactive")
        );
    }

    #[test]
    fn checked_in_status_uses_flag_or_credited_points() {
        let flag = json!({ "code": 0, "data": { "today_checked_in": true, "today_credit": 100, "streak_days": 52 } });
        let done = checked_in_from_status(&flag).unwrap();
        assert_eq!(done["outcome"], "done");
        assert_eq!(done["message"], "今日已签到 · 连续 52 天");

        let alias = json!({ "code": 0, "data": { "checkedIn": 1, "continuousDays": 7 } });
        assert_eq!(checked_in_from_status(&alias).unwrap()["message"], "今日已签到 · 连续 7 天");

        let credited_only = json!({ "code": 0, "data": { "today_credit": 100 } });
        assert_eq!(checked_in_from_status(&credited_only).unwrap()["outcome"], "done");

        let not_yet = json!({ "code": 0, "data": { "today_checked_in": false, "today_credit": 100 } });
        assert!(checked_in_from_status(&not_yet).is_none());

        let never = json!({ "code": 0, "data": { "today_checked_in": false, "today_credit": 0 } });
        assert!(checked_in_from_status(&never).is_none());
    }
}
