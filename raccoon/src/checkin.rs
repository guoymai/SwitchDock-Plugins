//! 小浣熊每日积分签到。
//!
//! 桌面端 v1.2.9 的每日积分领取流程是：
//! 1. 先查今日账单，已到账直接按「今日已签到」处理；
//! 2. 未到账时读 `setting_info.daily_point_claim`，`claimable` 则调用
//!    `POST /api/web/points/v2/daily-claim/prepare` 拿一次性 `claim_token`；
//! 3. 返回 `verification_required` 与 `kind: "aliyun-captcha"` 挑战，让基座弹出
//!    阿里云验证码窗口，由用户本人手动完成图形验证；
//! 4. 基座把验证码 SDK 给出的 `captcha_param` 通过 `verification` 传回本插件，
//!    插件调用 `POST /api/web/points/v2/daily-claim` 完成领取，并按官方客户端
//!    相同的错误码映射（验证码失效 / 过期 / 已领取 / 处理中 / 失败）反馈结果。
//!
//! 插件不解析、不伪造验证码参数，所有图形验证均由用户本人在官方验证码组件内完成。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

use crate::auth;

/// 官方客户端（v1.2.9）使用的阿里云验证码场景与资源前缀。
const ALIYUN_SCENE_ID: &str = "1pkmy0x3";
const ALIYUN_PREFIX: &str = "hk1r5l";
const ALIYUN_REGION: &str = "cn";
/// 本地给验证码挑战设置的提示有效期（实际有效期仍以服务端 `claim_token` 为准）。
const VERIFY_TTL_MS: i64 = 10 * 60 * 1000;
const MAX_CAPTCHA_PARAM: usize = 65_536;

fn beijing_date(now_ms: i64) -> String {
    // 北京时间固定 UTC+8：先平移 8 小时，再按 UTC 日切分。
    let shifted = now_ms.saturating_add(8 * 3_600_000);
    let days = shifted.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}")
}

fn bill_day(item: &Value) -> Option<String> {
    let raw = item
        .get("grant_at")
        .or_else(|| item.get("created_at"))
        .and_then(Value::as_str)?;
    raw.get(..10).map(str::to_string)
}

fn grant_points(item: &Value, today: &str) -> Option<i64> {
    let kind = item["biz_type"].as_str().unwrap_or("");
    let name = item["event_name"].as_str().unwrap_or("");
    let points = auth::integer_of(item, &["points"])?;
    if !(kind == "daily_grant" || (kind.is_empty() && name == "每日积分发放")) {
        return None;
    }
    if points <= 0 || bill_day(item).as_deref() != Some(today) {
        return None;
    }
    Some(points)
}

fn today_grants(session: &auth::AuthData, today: &str) -> Result<(Vec<i64>, bool)> {
    // 只取最新一页即可覆盖今天；如果整页都还是今天则继续翻页（最多 5 页）。
    let mut cursor = String::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut found = Vec::new();
    let mut reached_past = false;
    for _ in 0..5 {
        let mut path = String::from("/api/web/points/v2/bills?paging.limit=20&type=all");
        if !cursor.is_empty() {
            path.push_str("&cursor=");
            path.push_str(&auth::percent_encode(&cursor));
        }
        let data = auth::api_checked(
            "GET",
            &path,
            &session.access_token,
            session.org(),
            None,
            25_000,
        )?;
        let rows = data["items"]
            .as_array()
            .cloned()
            .ok_or_else(|| sdk::Error::coded("小浣熊积分账单缺少 items", "raccoon_bad_response"))?;
        for row in &rows {
            if let Some(day) = bill_day(row) {
                if day.as_str() < today {
                    reached_past = true;
                }
            }
            if let Some(points) = grant_points(row, today) {
                found.push(points);
            }
        }
        let next = data
            .get("next_cursor")
            .or_else(|| data.get("cursor"))
            .or_else(|| data.pointer("/paging/next_cursor"))
            .or_else(|| data.pointer("/paging/cursor"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let more = data
            .get("has_more")
            .or_else(|| data.pointer("/paging/has_more"))
            .and_then(Value::as_bool)
            .unwrap_or(!next.is_empty());
        if reached_past || rows.is_empty() || !more || next.is_empty() || !seen.insert(next.to_string()) {
            break;
        }
        cursor = next.to_string();
    }
    Ok((found, reached_past))
}

fn done(today: &str, points: i64, message: String) -> Value {
    json!({
        "outcome": "done",
        "credit": if points > 0 { json!(points as f64) } else { Value::Null },
        "message": message,
        "businessDate": today,
    })
}

fn claimed(today: &str, points: i64) -> Value {
    let message = if points > 0 {
        format!("已领取今日 {points} 积分")
    } else {
        "今日积分已领取".to_string()
    };
    json!({
        "outcome": "claimed",
        "credit": if points > 0 { json!(points as f64) } else { Value::Null },
        "message": message,
        "businessDate": today,
    })
}

/// 返回「需要用户手动完成阿里云安全验证」的挑战；`claim_token` 作为 `verificationId`
/// 原样回传，基座在用户完成验证后把它连同 `captcha_param` 一起交回本插件。
fn challenge(today: &str, claim_token: &str, message: String, now: i64) -> Value {
    json!({
        "outcome": "verification_required",
        "message": message,
        "businessDate": today,
        "verification": {
            "kind": "aliyun-captcha",
            "verificationId": claim_token,
            "captchaId": ALIYUN_SCENE_ID,
            "prefix": ALIYUN_PREFIX,
            "region": ALIYUN_REGION,
            "expiresAt": now.saturating_add(VERIFY_TTL_MS),
        }
    })
}

/// 无法在切换坞内继续（验证码服务不可用 / 领取失败）时退回「打开客户端」提示。
fn open_client(today: &str, message: String) -> Value {
    json!({
        "outcome": "verification_required",
        "message": message,
        "businessDate": today,
    })
}

fn error_text(value: &Value) -> String {
    for key in ["details", "message", "msg", "biz_code"] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            let text = text.trim();
            if !text.is_empty() {
                return text.chars().take(120).collect();
            }
        }
    }
    String::new()
}

fn valid_claim_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 4096
        && !token
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\')
}

/// 调领取准备接口，返回 `(claim_token, 今日积分数)`。
fn prepare(session: &auth::AuthData) -> Result<Value> {
    let (status, value) = auth::api_raw(
        "POST",
        "/api/web/points/v2/daily-claim/prepare",
        &session.access_token,
        session.org(),
        Some("{}"),
        20_000,
    )?;
    let code = auth::code_of(&value).unwrap_or(if (200..300).contains(&status) { 0 } else { -1 });
    if code == 0 && (200..300).contains(&status) {
        let data = value.get("data").cloned().unwrap_or_else(|| json!({}));
        let token = data["claim_token"].as_str().unwrap_or("").trim().to_string();
        if !valid_claim_token(&token) {
            return Err(Error::coded(
                "小浣熊领取准备接口没有返回有效凭证，请稍后重试",
                "raccoon_bad_response",
            ));
        }
        return Ok(json!({
            "claim_token": token,
            "points": auth::integer_of(&data, &["points"]).unwrap_or(0),
        }));
    }
    if code == 100_020_4 {
        return Ok(json!({ "already": true }));
    }
    if matches!(code, 100_020_3 | 100_020_7) {
        return Err(Error::coded(
            "今日积分领取入口已过期，请重新点击签到",
            "raccoon_claim_expired",
        ));
    }
    let detail = error_text(&value);
    let message = if detail.is_empty() {
        format!("准备工作中的每日积分领取失败（HTTP {status}）")
    } else {
        format!("每日积分领取准备失败：{detail}")
    };
    if matches!(status, 401 | 403) || matches!(code, 200_901 | 200_035) {
        return Err(Error::coded(
            "小浣熊登录态已失效，请重新导入或切换账号",
            "raccoon_auth_expired",
        ));
    }
    Err(Error::coded(message, "raccoon_claim_prepare"))
}

/// 用用户手动完成的阿里云验证结果换取今日积分。
fn claim_with_captcha(
    session: &auth::AuthData,
    today: &str,
    now: i64,
    claim_token: &str,
    captcha_param: &str,
) -> Result<Value> {
    if !valid_claim_token(claim_token) {
        return Err(Error::coded(
            "安全验证参数已失效，请重新点击签到",
            "raccoon_claim_invalid_token",
        ));
    }
    let captcha_param = captcha_param.trim();
    if captcha_param.is_empty() || captcha_param.len() > MAX_CAPTCHA_PARAM {
        return Err(Error::coded(
            "安全验证结果无效，请重新完成验证",
            "raccoon_captcha_invalid",
        ));
    }
    let body = json!({
        "claim_token": claim_token,
        "captcha_param": captcha_param,
    })
    .to_string();
    let (status, value) = auth::api_raw(
        "POST",
        "/api/web/points/v2/daily-claim",
        &session.access_token,
        session.org(),
        Some(&body),
        25_000,
    )?;
    let code = auth::code_of(&value).unwrap_or(if (200..300).contains(&status) { 0 } else { -1 });
    if code == 0 && (200..300).contains(&status) {
        let data = value.get("data").cloned().unwrap_or_else(|| json!({}));
        let points = auth::integer_of(&data, &["granted_points", "points"]).unwrap_or(0);
        return Ok(claimed(today, points));
    }
    match code {
        // 验证码无效 / 过期：官方客户端允许用同一 claim_token 重新完成验证。
        100_020_1 => Ok(challenge(
            today,
            claim_token,
            "验证未通过，请重新完成安全验证".into(),
            now,
        )),
        // 今日已领取（例如在其它端刚领过）。
        100_020_4 => {
            let points = match today_grants(session, today) {
                Ok((grants, _)) if !grants.is_empty() => grants.iter().sum(),
                _ => 0,
            };
            Ok(done(
                today,
                points,
                if points > 0 {
                    format!("今日已签到，已到账 {points} 积分")
                } else {
                    "今日已签到，积分已发放".into()
                },
            ))
        }
        // claim_token 过期：重新准备一个，并提示重新验证。
        100_020_3 | 100_020_7 => {
            let prep = prepare(session)?;
            if prep["already"].as_bool() == Some(true) {
                return Ok(done(today, 0, "今日已签到，积分已发放".into()));
            }
            let fresh = prep["claim_token"].as_str().unwrap_or("");
            Ok(challenge(
                today,
                fresh,
                "安全验证已过期，请重新完成安全验证".into(),
                now,
            ))
        }
        // 服务端处理中：以账单为准，没到账就保留原 token 让用户稍后重试。
        100_020_5 => {
            if let Ok((grants, _)) = today_grants(session, today) {
                if !grants.is_empty() {
                    let sum: i64 = grants.iter().sum();
                    let text = if sum > 0 {
                        format!("今日已签到，已到账 {sum} 积分")
                    } else {
                        "今日已签到".into()
                    };
                    return Ok(done(today, sum, text));
                }
            }
            Ok(challenge(
                today,
                claim_token,
                "今日积分领取处理中，请稍后重新验证或查看积分到账".into(),
                now,
            ))
        }
        // 验证码服务暂不可用 / 领取失败：退回打开客户端的兜底提示。
        100_020_2 => Ok(open_client(
            today,
            "安全验证暂不可用，请打开小浣熊客户端领取今日积分".into(),
        )),
        100_020_6 => Ok(open_client(
            today,
            "今日积分领取失败，请稍后重试，或打开小浣熊客户端领取".into(),
        )),
        _ => {
            if matches!(status, 401 | 403) || matches!(code, 200_901 | 200_035) {
                return Err(Error::coded(
                    "小浣熊登录态已失效，请重新导入或切换账号",
                    "raccoon_auth_expired",
                ));
            }
            let detail = error_text(&value);
            let message = if detail.is_empty() {
                format!("领取今日积分失败（HTTP {status}）")
            } else {
                format!("领取今日积分失败：{detail}")
            };
            Err(Error::coded(message, "raccoon_claim_failed"))
        }
    }
}

pub fn claim(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let now = sdk::now();
    let session = auth::snapshot_from_files(&files, now)?;
    let today = beijing_date(now);

    // 携带用户验证结果回来：直接尝试领取（不必再查一次 setting_info）。
    if let Some(verification) = params.get("verification").filter(|v| v.is_object()) {
        let token = verification["verificationId"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        let captcha_param = verification["captcha_param"]
            .as_str()
            .or_else(|| verification["captchaParam"].as_str())
            .unwrap_or("")
            .to_string();
        if token.is_empty() || captcha_param.trim().is_empty() {
            return Err(Error::coded(
                "安全验证结果不完整，请重新完成验证",
                "raccoon_captcha_invalid",
            ));
        }
        // 先确认今日账单：若已经到账（例如验证期间客户端也领了），直接跳过领取。
        if let Ok((grants, _)) = today_grants(&session, &today) {
            if !grants.is_empty() {
                let sum: i64 = grants.iter().sum();
                return Ok(done(
                    &today,
                    sum,
                    format!("今日已签到，已到账 {sum} 积分"),
                ));
            }
        }
        return claim_with_captcha(&session, &today, now, &token, &captcha_param);
    }

    let (already, _) = today_grants(&session, &today)?;
    if !already.is_empty() {
        let points: i64 = already.iter().sum();
        return Ok(done(
            &today,
            points,
            format!("今日已签到，已到账 {points} 积分"),
        ));
    }

    let setting_path = if session.org().is_empty() {
        "/api/web/office/v3/setting_info"
    } else {
        "/api/web/org/user/office/v1/setting_info"
    };
    let settings = auth::api_checked(
        "GET",
        setting_path,
        &session.access_token,
        session.org(),
        None,
        20_000,
    )?;
    let qualification = settings
        .get("daily_point_claim")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let enabled = qualification["enabled"].as_bool().unwrap_or(false);
    let status = qualification["status"].as_str().unwrap_or("");
    let points = auth::number_of(&qualification, &["points"]).unwrap_or(0.0);
    let points_i = points.round() as i64;

    if enabled && status == "claimable" {
        let prep = prepare(&session)?;
        if prep["already"].as_bool() == Some(true) {
            return Ok(done(&today, points_i, "今日已签到，积分已发放".into()));
        }
        let token = prep["claim_token"].as_str().unwrap_or("");
        let prep_points = prep["points"].as_i64().unwrap_or(points_i);
        let shown = if prep_points > 0 { prep_points } else { points_i };
        let text = if shown > 0 {
            format!("今日 {shown} 积分待领取，完成安全验证后到账")
        } else {
            "今日积分待领取，完成安全验证后到账".to_string()
        };
        return Ok(challenge(&today, token, text, now));
    }

    // 状态不是 claimable 时，再查一次账单确认今天是否已经到账。
    if let Ok((grants, _)) = today_grants(&session, &today) {
        if !grants.is_empty() {
            let sum: i64 = grants.iter().sum();
            return Ok(done(&today, sum, format!("今日已签到，已到账 {sum} 积分")));
        }
    }
    if enabled && matches!(status, "claimed" | "done" | "received") {
        return Ok(done(
            &today,
            points_i,
            if points_i > 0 {
                format!("今日已签到，已领取 {points_i} 积分")
            } else {
                "今日已签到".into()
            },
        ));
    }
    Ok(done(
        &today,
        0,
        "今日暂无可领取的每日积分".into(),
    ))
}
