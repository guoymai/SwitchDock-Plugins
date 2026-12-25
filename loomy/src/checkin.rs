//! Loomy 每日积分签到。
//!
//! 签到入口在官网个人中心：`GET /api/workspace/auth/points-summary` 返回当天的
//! `dailyCheckIn`（`status` / `amount` / `businessDate` / `resetsAt`），
//! `POST /api/workspace/points/daily-check-in` 以 `{ businessDate }` 领取。
//! 两者都用账号快照里的 `loomy_web_session` 网页会话 Cookie 认证，因此捕获账号和
//! 从 Agent2API 导入的账号都能按各自快照独立签到。
//!
//! Loomy 对部分账号会返回 `FREE_REWARD_VERIFICATION_REQUIRED`（附 `verificationId` /
//! `captchaId` / `expiresAt`）。这里不绕过验证：把挑战原样返回给基座（`outcome:
//! "verification_required"` + `verification`），由基座内嵌 Geetest 验证窗口让用户操作；
//! 用户完成后基座把验证材料放进 `verification` 参数再次调用本方法，插件调用
//! `points/reward-verification/verify` 校验，通过后带上 `X-Loomy-Reward-Verification`
//! 重试领取。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

use super::quota;

const DAILY_CHECKIN_URL: &str = "https://loomy.xunfei.cn/api/workspace/points/daily-check-in";
const VERIFY_URL: &str = "https://loomy.xunfei.cn/api/workspace/points/reward-verification/verify";

enum Attempt {
    Claimed { daily: Value },
    Challenge(Value),
}

fn format_credit(value: f64) -> String {
    if value == value.round() {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// 以北京时间（UTC+8）计算 `YYYY-MM-DD`，作为接口未返回 `businessDate` 时的兜底。
fn beijing_date(now_ms: i64) -> String {
    let days = now_ms.saturating_add(8 * 3_600_000).div_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}")
}

fn valid_verification_id(value: &str) -> bool {
    (8..=256).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn valid_captcha_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn text_field(value: &Value, key: &str) -> Option<String> {
    let text = value.get(key)?.as_str()?.trim();
    if text.is_empty() || text.len() > 4096 || text.bytes().any(|b| b < 0x20 || b == 0x7f) {
        None
    } else {
        Some(text.to_string())
    }
}

fn parse_expires_ms(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => {
            let raw = number.as_i64().or_else(|| number.as_f64().map(|f| f as i64))?;
            if raw <= 0 {
                None
            } else {
                Some(if raw > 1_000_000_000_000 { raw } else { raw.saturating_mul(1000) })
            }
        }
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.chars().all(|c| c.is_ascii_digit()) && !trimmed.is_empty() {
                let raw = trimmed.parse::<i64>().ok()?;
                Some(if raw > 1_000_000_000_000 { raw } else { raw.saturating_mul(1000) })
            } else {
                quota::parse_iso_ms(trimmed)
            }
        }
        _ => None,
    }
}

/// Loomy 的 409 响应可能把 `verificationId` / `captchaId` / `expiresAt` 放在顶层或 `data` 里。
fn parse_challenge(parsed: &Value) -> Option<Value> {
    let source = if parsed.get("verificationId").and_then(Value::as_str).is_some() {
        parsed
    } else {
        parsed.get("data")?
    };
    let verification_id = source.get("verificationId")?.as_str()?;
    let captcha_id = source.get("captchaId")?.as_str()?;
    if !valid_verification_id(verification_id) || !valid_captcha_id(captcha_id) {
        return None;
    }
    Some(json!({
        "kind": "geetest4",
        "verificationId": verification_id,
        "captchaId": captcha_id,
        "expiresAt": parse_expires_ms(source.get("expiresAt")),
    }))
}

fn post_web_json(
    url: &str,
    web_session: &str,
    body: &Value,
    extra_headers: &[(&str, &str)],
) -> Result<(i64, Value)> {
    let mut headers = json!({
        "Accept": "application/json, text/plain, */*",
        "Content-Type": "application/json",
        "Cookie": format!("loomy_web_session={web_session}"),
        "Origin": "https://loomy.xunfei.cn",
        "Referer": "https://loomy.xunfei.cn/profile/points",
        "User-Agent": quota::WEB_UA,
    });
    for (name, value) in extra_headers {
        headers[*name] = json!(value);
    }
    let (status, response_body) =
        sdk::http_request_ex("POST", url, headers, Some(&body.to_string()), Some(15_000))
            .map_err(|error| {
                Error::coded(
                    format!("Loomy 签到网络请求失败：{}", error.message),
                    "checkin_network",
                )
            })?;
    let parsed: Value = serde_json::from_str(&response_body).unwrap_or(Value::Null);
    Ok((status, parsed))
}

fn auth_or_not(status: i64, parsed: &Value) -> Result<()> {
    if status == 401 || status == 403 || parsed["code"].as_str() == Some("100002") {
        Err(quota::auth_expired())
    } else {
        Ok(())
    }
}

fn request_daily_checkin(
    web_session: &str,
    business_date: &str,
    verification_id: Option<&str>,
) -> Result<Attempt> {
    let mut extra: Vec<(&str, &str)> = Vec::new();
    if let Some(id) = verification_id {
        extra.push(("X-Loomy-Reward-Verification", id));
    }
    let (status, parsed) = post_web_json(
        DAILY_CHECKIN_URL,
        web_session,
        &json!({ "businessDate": business_date }),
        &extra,
    )?;
    auth_or_not(status, &parsed)?;
    let code = parsed["code"].as_str().unwrap_or("");

    if (200..300).contains(&status) && parsed["success"].as_bool() == Some(true) {
        let mut daily = parsed
            .pointer("/data/dailyCheckIn")
            .cloned()
            .unwrap_or(Value::Null);
        let mut claimed = daily["status"].as_str() == Some("claimed");
        // 有些账号签到接口只回 success/amount；再读一次汇总确认当天的签到状态。
        if !claimed {
            if let Ok(refreshed) = quota::points_summary(web_session) {
                let check = refreshed
                    .pointer("/data/dailyCheckIn")
                    .cloned()
                    .unwrap_or(Value::Null);
                if check["status"].as_str() == Some("claimed") {
                    daily = check;
                    claimed = true;
                }
            }
        }
        if !claimed {
            return Err(Error::coded(
                "签到请求已提交，但 Loomy 尚未确认今日签到状态",
                "checkin_uncertain",
            )
            .with_hint(
                "请稍后重新签到，或点「刷新该客户端账号额度」确认积分是否到账。",
                None,
            ));
        }
        return Ok(Attempt::Claimed { daily });
    }

    if status == 409 || code == "FREE_REWARD_VERIFICATION_REQUIRED" {
        if let Some(challenge) = parse_challenge(&parsed) {
            return Ok(Attempt::Challenge(challenge));
        }
        return Err(Error::coded(
            "今日签到需要安全验证，但 Loomy 没有返回验证信息",
            "checkin_verification_required",
        )
        .with_hint(
            "请打开 Loomy 客户端，在「积分」页完成验证并领取；完成后回到切换坞刷新额度。",
            Some("open_client"),
        ));
    }

    let detail = parsed["error"]
        .as_str()
        .or_else(|| parsed["desc"].as_str())
        .unwrap_or("");
    Err(Error::coded(
        if detail.is_empty() {
            format!("Loomy 签到接口返回 HTTP {status}")
        } else {
            format!("Loomy 签到失败：{detail}")
        },
        "checkin_failed",
    ))
}

fn claimed_result(daily: &Value, fallback_amount: Option<f64>, fallback_date: &str) -> Value {
    let credit = quota::number(daily.get("amount")).or(fallback_amount);
    let date = daily["businessDate"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback_date.to_string());
    let message = credit
        .map(|value| format!("签到成功，获得 {} 积分", format_credit(value)))
        .unwrap_or_else(|| "签到成功".to_string());
    json!({
        "outcome": "claimed",
        "credit": credit,
        "message": message,
        "businessDate": date,
    })
}

fn verification_result(challenge: Value, business_date: &str, message: &str) -> Value {
    json!({
        "outcome": "verification_required",
        "credit": Value::Null,
        "message": message,
        "businessDate": business_date,
        "verification": challenge,
    })
}

fn attach_update(result: &mut Value, snapshot_update: Option<Value>) {
    if let Some(update) = snapshot_update {
        if update.is_object() {
            result["snapshotUpdate"] = update;
        }
    }
}

pub fn claim(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let (web_session, summary, snapshot_update) = quota::resolve_web_session(&files)?;

    let checkin = summary
        .pointer("/data/dailyCheckIn")
        .cloned()
        .unwrap_or(Value::Null);
    let status = checkin["status"].as_str().unwrap_or("");
    let amount = quota::number(checkin.get("amount"));
    let mut business_date = checkin["businessDate"].as_str().unwrap_or("").trim().to_string();
    if business_date.is_empty() {
        business_date = beijing_date(sdk::now());
    }

    let mut result = if status == "claimed" {
        json!({
            "outcome": "done",
            "credit": Value::Null,
            "message": "今日已签到",
            "businessDate": business_date,
        })
    } else if status == "available" {
        let verification = params.get("verification").filter(|value| value.is_object());
        if let Some(verification) = verification {
            let verification_id = verification["verificationId"].as_str().unwrap_or("");
            if !valid_verification_id(verification_id) {
                return Err(Error::coded(
                    "安全验证信息无效，请重新点击签到",
                    "checkin_verification_invalid",
                ));
            }
            let materials = [
                "lot_number",
                "captcha_output",
                "pass_token",
                "gen_time",
            ]
            .iter()
            .map(|key| text_field(verification, key).map(|value| (*key, value)))
            .collect::<Option<Vec<_>>>();
            let Some(materials) = materials else {
                return Err(Error::coded(
                    "安全验证结果不完整，请重新验证",
                    "checkin_verification_invalid",
                ));
            };
            let mut body = serde_json::Map::new();
            body.insert("verificationId".to_string(), json!(verification_id));
            for (key, value) in materials {
                body.insert(key.to_string(), json!(value));
            }
            let (verify_status, verify_parsed) = post_web_json(
                VERIFY_URL,
                &web_session,
                &Value::Object(body),
                &[],
            )?;
            auth_or_not(verify_status, &verify_parsed)?;
            let verify_code = verify_parsed["code"].as_str().unwrap_or("").to_string();
            let verify_ok = (200..300).contains(&verify_status)
                && verify_parsed["success"].as_bool() == Some(true);

            if verify_ok {
                match request_daily_checkin(&web_session, &business_date, Some(verification_id))? {
                    Attempt::Claimed { daily } => {
                        claimed_result(&daily, amount, &business_date)
                    }
                    Attempt::Challenge(challenge) => verification_result(
                        challenge,
                        &business_date,
                        "安全验证已通过，但 Loomy 仍要求再验证一次，请重新验证",
                    ),
                }
            } else {
                let invalid = verify_status == 400
                    || verify_status == 409
                    || matches!(
                        verify_code.as_str(),
                        "FREE_REWARD_VERIFICATION_INVALID" | "FREE_REWARD_VERIFICATION_REQUIRED"
                    );
                if invalid {
                    // 验证码过期/失败：重新向领取接口要一个新的挑战，交给基座再次弹出验证窗。
                    match request_daily_checkin(&web_session, &business_date, None) {
                        Ok(Attempt::Claimed { daily }) => {
                            claimed_result(&daily, amount, &business_date)
                        }
                        Ok(Attempt::Challenge(challenge)) => verification_result(
                            challenge,
                            &business_date,
                            "安全验证未通过或已过期，请重新验证",
                        ),
                        Err(_) => {
                            return Err(Error::coded(
                                "安全验证未通过或已过期，请重新点击签到",
                                "checkin_verification_failed",
                            )
                            .with_hint("如果多次失败，请打开 Loomy 客户端在「积分」页完成验证。", Some("open_client")));
                        }
                    }
                } else {
                    let detail = verify_parsed["error"]
                        .as_str()
                        .or_else(|| verify_parsed["desc"].as_str())
                        .unwrap_or("");
                    return Err(Error::coded(
                        if detail.is_empty() {
                            format!("Loomy 安全验证接口返回 HTTP {verify_status}")
                        } else {
                            format!("Loomy 安全验证失败：{detail}")
                        },
                        "checkin_verification_failed",
                    ));
                }
            }
        } else {
            match request_daily_checkin(&web_session, &business_date, None)? {
                Attempt::Claimed { daily } => claimed_result(&daily, amount, &business_date),
                Attempt::Challenge(challenge) => {
                    verification_result(challenge, &business_date, "今日签到需要完成安全验证")
                }
            }
        }
    } else {
        return Err(Error::coded(
            "今天没有可领取的 Loomy 签到积分",
            "checkin_unavailable",
        )
        .with_hint("当前账号的每日签到暂未开放或已领取，可稍后刷新积分汇总再试。", None));
    };

    attach_update(&mut result, snapshot_update);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beijing_date_rolls_over_at_utc_16() {
        assert_eq!(beijing_date(1_798_214_399_000), "2026-12-25");
        assert_eq!(beijing_date(1_798_214_400_000), "2026-12-26");
        assert_eq!(beijing_date(0), "1970-01-01");
    }

    #[test]
    fn credit_formatting_omits_decimal_for_integers() {
        assert_eq!(format_credit(2000.0), "2000");
        assert_eq!(format_credit(12.5), "12.50");
    }

    #[test]
    fn parses_challenge_from_top_level_or_data() {
        let top = json!({
            "verificationId": "verif_1234567890",
            "captchaId": "captcha_abc-123",
            "expiresAt": "2026-12-26T16:30:00.000Z"
        });
        let challenge = parse_challenge(&top).unwrap();
        assert_eq!(challenge["kind"], "geetest4");
        assert_eq!(challenge["verificationId"], "verif_1234567890");
        assert_eq!(challenge["captchaId"], "captcha_abc-123");
        assert!(challenge["expiresAt"].as_i64().is_some());

        let nested = json!({
            "code": "FREE_REWARD_VERIFICATION_REQUIRED",
            "data": {
                "verificationId": "verif_1234567890",
                "captchaId": "captcha_abc-123",
                "expiresAt": 1_798_214_400
            }
        });
        let challenge = parse_challenge(&nested).unwrap();
        assert_eq!(challenge["expiresAt"], 1_798_214_400_000i64);
    }

    #[test]
    fn rejects_unsafe_challenge_ids() {
        let bad = json!({ "verificationId": "short", "captchaId": "ok" });
        assert!(parse_challenge(&bad).is_none());
        let bad = json!({
            "verificationId": "verif_1234567890",
            "captchaId": "bad;script"
        });
        assert!(parse_challenge(&bad).is_none());
    }
}
