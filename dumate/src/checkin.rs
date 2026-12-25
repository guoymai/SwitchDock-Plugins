//! DuMate（百度搭子）每日登录积分签到（对齐 Agent2API `wasm/dumate/src/checkin.rs`）。
//!
//! - 状态：`GET /api/dumate/points/loginBonusInfo`，读取 `hasIssued`（兼容
//!   `has_issued`）、`signInDays`、`totalPoints`、`totalTimes`、`monthPoints`；
//! - 今日已发放（`hasIssued == true`）直接返回 `done`，不重复提交；
//! - 未发放时 `POST /api/dumate/points/loginBonus`（空 JSON `{}`），成功（接口返回
//!   `true` 或 `hasIssued` 回查为 `true`）返回 `claimed`；
//! - 提交后始终回查一次官方状态；接口明确拒绝时返回失败原因，结果不明确时提示
//!   稍后重试（下次会先查到 `hasIssued`，自动跳过，不会重复领取）。
//!
//! 凭证直接从账号快照的 Cookie 数组取（不读客户端当前状态），因此只对界面选中的
//! 当前账号调用；支持捕获账号与 Agent2API 导出的账号。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

const BONUS_INFO_PATH: &str = "/api/dumate/points/loginBonusInfo";
const BONUS_PATH: &str = "/api/dumate/points/loginBonus";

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

fn format_count(value: f64) -> String {
    if value == value.round() {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

/// 账期日（UTC+8）字符串，用于跨零点检查与 `businessDate`。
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

fn response_message(parsed: &Value) -> String {
    ["/message", "/msg", "/error/message", "/result/message", "/result/msg"]
        .iter()
        .find_map(|pointer| parsed.pointer(pointer).and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("")
        .chars()
        .take(300)
        .collect()
}

fn auth_expired() -> Error {
    Error::coded("DuMate 登录已过期，无法签到", "checkin_auth_expired").with_hint(
        "请在 DuMate 客户端重新登录这个账号，再点「刷新状态」重试；若仍失败，请重新捕获当前账号或重新导入 Agent2API 导出的账号。",
        None,
    )
}

fn bad_status(detail: &str) -> Error {
    let message = if detail.is_empty() {
        "DuMate 未返回明确的今日签到状态，未提交签到".to_string()
    } else {
        format!("DuMate 未返回明确的今日签到状态（{detail}），未提交签到")
    };
    Error::coded(message, "checkin_bad_response").with_hint(
        "请稍后重试；若持续出现，请在 DuMate 客户端打开积分页面确认账号状态。",
        Some("open_client"),
    )
}

struct CheckinStatus {
    issued: bool,
    total_times: Option<f64>,
}

impl CheckinStatus {
    fn total_suffix(&self) -> String {
        match self.total_times.filter(|times| *times > 0.0) {
            Some(times) => format!(" · 累计 {} 天", format_count(times)),
            None => String::new(),
        }
    }
}

fn parse_status(parsed: &Value) -> Result<CheckinStatus> {
    let data = super::response_result(parsed);
    if !data.is_object() {
        return Err(bad_status("返回数据不是有效对象"));
    }
    let issued = data
        .get("hasIssued")
        .or_else(|| data.get("has_issued"))
        .and_then(Value::as_bool)
        .ok_or_else(|| bad_status("缺少 hasIssued 字段"))?;
    Ok(CheckinStatus {
        issued,
        total_times: pick_number(&data, &["totalTimes", "total_times"]),
    })
}

fn fetch_status(rows: &[Value], origin: &str) -> Result<CheckinStatus> {
    let (status_code, parsed) = match super::api_get(rows, origin, BONUS_INFO_PATH) {
        Ok(reply) => reply,
        Err(error) if error.code.as_deref() == Some("cookie_missing") => return Err(auth_expired()),
        Err(error) => {
            return Err(Error::coded(
                format!("查询 DuMate 签到状态失败：{}", error.message),
                "checkin_network",
            )
            .with_hint(
                "请检查网络后重试；也可以打开 DuMate 客户端在积分页面手动签到。",
                Some("open_client"),
            ));
        }
    };
    if status_code == 401 || status_code == 403 || super::looks_unauthorized(status_code, &parsed) {
        return Err(auth_expired());
    }
    if !(200..300).contains(&status_code) {
        let message = response_message(&parsed);
        let detail = if message.is_empty() {
            format!("HTTP {status_code}")
        } else {
            format!("HTTP {status_code}：{message}")
        };
        return Err(Error::coded(
            format!("查询 DuMate 签到状态失败：{detail}"),
            "checkin_http",
        ));
    }
    if parsed["success"].as_bool() == Some(false) {
        let message = response_message(&parsed);
        return Err(bad_status(&message));
    }
    parse_status(&parsed)
}

/// 主入口：`params.files` 为快照文件数组（`{path, data(base64)}`）。
pub fn claim(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let snapshot = super::snapshot_from_files(&files).map_err(|_| {
        Error::coded(
            "没有找到 DuMate 账号的本地快照，请重新捕获或重新导入",
            "bad_snapshot",
        )
    })?;
    let now = sdk::now();
    let today = day_string(now);
    let before = fetch_status(&snapshot.cookies, &snapshot.origin)?;
    if day_string(sdk::now()) != today {
        return Err(Error::coded(
            "签到查询跨过了零点，未提交签到，请刷新后重试",
            "checkin_day_changed",
        ));
    }

    if before.issued {
        return Ok(json!({
            "outcome": "done",
            "credit": Value::Null,
            "message": format!("今日已签到{}", before.total_suffix()),
            "businessDate": today,
        }));
    }

    let mut explicit_error: Option<String> = None;
    let mut submitted_true = false;
    // 官方客户端签到请求体必须带 `riskContext` 字段（由客户端风控 SDK 填充）；
    // 缺失时服务端会返回 410105「当前版本无法参加此活动」。这里按官方协议带上该字段。
    let body = json!({ "riskContext": "" });
    match super::api_post(&snapshot.cookies, &snapshot.origin, BONUS_PATH, &body) {
        Ok((status_code, parsed)) => {
            if status_code == 401
                || status_code == 403
                || super::looks_unauthorized(status_code, &parsed)
            {
                return Err(auth_expired());
            }
            let message = response_message(&parsed);
            if !(200..300).contains(&status_code) {
                explicit_error = Some(if message.is_empty() {
                    format!("HTTP {status_code}")
                } else {
                    message
                });
            } else if parsed["success"].as_bool() == Some(false) {
                explicit_error = Some(if message.is_empty() {
                    "接口返回失败".to_string()
                } else {
                    message
                });
            } else {
                let result = super::response_result(&parsed);
                submitted_true = parsed == Value::Bool(true)
                    || parsed.get("result").is_some_and(|value| value == &Value::Bool(true))
                    || parsed.get("data").is_some_and(|value| value == &Value::Bool(true))
                    || result == Value::Bool(true)
                    || result.get("success").and_then(Value::as_bool) == Some(true);
            }
        }
        Err(error) if error.code.as_deref() == Some("cookie_missing") => {
            return Err(auth_expired());
        }
        // 网络失败 / 超时：结果不明确，下面回查官方状态再决定。
        Err(_) => {}
    }

    if day_string(sdk::now()) != today {
        return Err(Error::coded(
            "签到过程中跨过了零点，结果待确认，请刷新后重试",
            "checkin_day_changed",
        ));
    }

    let after = fetch_status(&snapshot.cookies, &snapshot.origin);
    if let Ok(after) = &after {
        if after.issued {
            let message = if explicit_error.is_none() {
                format!("签到成功，今日登录积分已发放{}", after.total_suffix())
            } else {
                format!("今日已签到{}", after.total_suffix())
            };
            return Ok(json!({
                "outcome": "claimed",
                "credit": Value::Null,
                "message": message,
                "businessDate": today,
            }));
        }
    }
    if submitted_true && explicit_error.is_none() {
        return Ok(json!({
            "outcome": "claimed",
            "credit": Value::Null,
            "message": "签到成功，今日登录积分已发放",
            "businessDate": today,
        }));
    }
    if let Some(detail) = explicit_error {
        return Err(Error::coded(
            format!("DuMate 签到失败：{detail}"),
            "checkin_failed",
        )
        .with_hint(
            "请稍后重试；若持续失败，可在 DuMate 客户端打开积分页面手动签到。",
            Some("open_client"),
        ));
    }
    Err(Error::coded(
        "DuMate 签到结果尚未确认，未重复领取",
        "checkin_uncertain",
    )
    .with_hint(
        "请稍后重试；如果积分已到账，下次会自动识别为已签到，不会重复领取。",
        None,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_string_uses_utc8_business_day() {
        let ms = 1_798_216_200_000;
        assert_eq!(day_string(ms), "2026-12-26");
        assert_eq!(day_string(ms - 3_600_000), "2026-12-25");
    }

    #[test]
    fn parses_login_bonus_status() {
        let issued = parse_status(&json!({
            "success": true,
            "result": { "hasIssued": true, "totalTimes": 12, "totalPoints": 120 }
        }))
        .unwrap();
        assert!(issued.issued);
        assert_eq!(issued.total_suffix(), " · 累计 12 天");

        let pending = parse_status(&json!({
            "success": true,
            "result": { "has_issued": false }
        }))
        .unwrap();
        assert!(!pending.issued);
        assert_eq!(pending.total_suffix(), "");

        assert!(parse_status(&json!({ "success": true, "result": {} })).is_err());
        assert!(parse_status(&json!({ "success": true, "result": "bad" })).is_err());
    }
}