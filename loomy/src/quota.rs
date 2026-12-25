//! Loomy 模型额度（积分）查询。
//!
//! 额度来自 Loomy 官网个人中心的只读汇总接口
//! `GET https://loomy.xunfei.cn/api/workspace/auth/points-summary`
//! （用 `loomy_web_session` 网页会话 Cookie 认证，返回 `{ permanent, daily, dailyCheckIn }`）。
//!
//! 两种快照的凭证来源：
//! - **导入自 Agent2API 的账号**：快照的虚拟文件里缓存着 `webSession`；失效时用导出里的
//!   桌面令牌经官方握手重新兑换，并把新的 `webSession` 通过 `snapshotUpdate` 写回 vault。
//! - **捕获的账号**：从账号自己的快照里取出 `Cookies` 库，解出该账号的
//!   `loomy_web_session`（不读取客户端当前登录的 Cookies，因此可整批刷新该客户端全部账号）。

use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

const POINTS_URL: &str = "https://loomy.xunfei.cn/api/workspace/auth/points-summary";
const IMPORT_FILE: &str = "~/.loomy/Partitions/loomy-auth/switchdock-import.json";
pub(crate) const WEB_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Safari/537.36";

pub(crate) fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|value| value.is_finite())
}

pub(crate) fn auth_expired() -> Error {
    Error::coded("Loomy 网页会话已失效", "quota_auth_expired").with_hint(
        "请在 Loomy 客户端重新登录该账号后再点「刷新状态」重试。",
        None,
    )
}

fn valid_cookie(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 4096
        && text.is_ascii()
        && !text.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
}

/// `GET /api/workspace/auth/points-summary`，返回整个 JSON（`{success, data}`）。
pub(crate) fn points_summary(web_session: &str) -> Result<Value> {
    if !valid_cookie(web_session) {
        return Err(auth_expired());
    }
    let headers = json!({
        "Accept": "application/json, text/plain, */*",
        "Cookie": format!("loomy_web_session={web_session}"),
        "Referer": "https://loomy.xunfei.cn/profile/points",
        "User-Agent": WEB_UA,
    });
    let (status, body) = sdk::http_request_ex("GET", POINTS_URL, headers, None, Some(15_000))
        .map_err(|error| {
            Error::coded(
                format!("查询 Loomy 额度失败：{}", error.message),
                "quota_network",
            )
        })?;
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let code = parsed
        .get("code")
        .map(|code| match code {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    if status == 401 || status == 403 || code == "100002" {
        return Err(auth_expired());
    }
    if !(200..300).contains(&status) {
        return Err(Error::coded(
            format!("Loomy 额度接口返回 HTTP {status}"),
            "quota_http",
        ));
    }
    if parsed.get("success").and_then(Value::as_bool) != Some(true) {
        let detail = parsed
            .get("error")
            .and_then(Value::as_str)
            .or_else(|| parsed.get("desc").and_then(Value::as_str))
            .unwrap_or("");
        return Err(Error::coded(
            if detail.is_empty() {
                "Loomy 额度接口返回了无法识别的数据".to_string()
            } else {
                format!("查询 Loomy 额度失败：{detail}")
            },
            "quota_bad_response",
        ));
    }
    Ok(parsed)
}

/// `YYYY-MM-DDTHH:MM:SS[.sss]Z` → 毫秒时间戳（只接受 UTC）。
pub(crate) fn parse_iso_ms(text: &str) -> Option<i64> {
    let bytes = text.trim().as_bytes();
    if bytes.len() < 20 || *bytes.last()? != b'Z' {
        return None;
    }
    let num = |start: usize, end: usize| -> Option<i64> {
        let slice = text.get(start..end)?;
        slice.parse::<i64>().ok()
    };
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut millis = 0i64;
    if text.as_bytes().get(19) == Some(&b'.') {
        let frac: String = text
            .chars()
            .skip(20)
            .take_while(|c| c.is_ascii_digit())
            .take(3)
            .collect();
        if !frac.is_empty() {
            let padded = format!("{frac:0<3}");
            millis = padded.parse::<i64>().ok()?;
        }
    }
    // 公历日期 → Unix 天数（Howard Hinnant 的 days_from_civil）。
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + if month > 2 { -3 } else { 9 }) as i64;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)?;
    Some(secs * 1000 + millis)
}

/// 下一个北京时间（UTC+8）零点，作为每日积分的重置时间兜底。
fn next_reset_ms(now: i64) -> i64 {
    let offset = 8 * 3_600_000i64;
    ((now.saturating_add(offset)).div_euclid(86_400_000) + 1)
        .saturating_mul(86_400_000)
        .saturating_sub(offset)
}

/// 兑换到新的 webSession 后更新虚拟导入快照，供基座写回 vault。
fn updated_import_file(files: &[Value], web_session: &str, now: i64) -> Value {
    let existing = files
        .iter()
        .find(|f| f["path"].as_str() == Some(IMPORT_FILE));
    let mode = existing.and_then(|f| f["mode"].as_u64()).unwrap_or(384);
    let mut meta = existing
        .and_then(|f| {
            base64::engine::general_purpose::STANDARD
                .decode(f["data"].as_str()?)
                .ok()
        })
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "version": 2, "source": "agent2api" }));
    meta["webSession"] = json!(web_session);
    meta["webSessionAt"] = json!(now);
    let bytes = serde_json::to_vec(&meta).unwrap_or_default();
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    json!({
        "files": [{ "path": IMPORT_FILE, "encoding": "base64", "data": data, "mode": mode }]
    })
}

/// 从账号快照解析可用的 `loomy_web_session` 并读取积分汇总；导入账号的缓存会话失效时
/// 用导出令牌经官方桌面握手重新兑换（返回需要写回 vault 的 `snapshotUpdate`）。
pub(crate) fn resolve_web_session(files: &[Value]) -> Result<(String, Value, Option<Value>)> {
    let now = sdk::now();
    if let Some(imported) = super::import_session(files) {
        let cached = if imported.web_session.is_empty() {
            Err(auth_expired())
        } else {
            points_summary(&imported.web_session)
        };
        match cached {
            Ok(summary) => Ok((imported.web_session, summary, None)),
            Err(error) if error.code.as_deref() != Some("quota_auth_expired") => Err(error),
            Err(_) => match super::exchange_web_session(&imported.token) {
                Ok(web_session) => {
                    let summary = points_summary(&web_session)?;
                    let update = updated_import_file(files, &web_session, now);
                    Ok((web_session, summary, Some(update)))
                }
                Err(error) => {
                    if error.code.as_deref() == Some("loomy_import_expired") {
                        Err(Error::coded(
                            "Loomy 登录已失效，请到 Agent2API 重新登录并导出该账号后再导入",
                            "loomy_import_expired",
                        )
                        .with_hint(
                            "请到 Agent2API 里重新登录这个账号并重新导出，再在切换坞里重新导入。",
                            None,
                        ))
                    } else {
                        Err(Error::coded(
                            format!("无法为导入的 Loomy 账号换取登录会话：{}", error.message),
                            "loomy_quota_session_expired",
                        )
                        .with_hint(
                            "请确认网络可用后重试；若仍失败，请到 Agent2API 重新登录并重新导出该账号。",
                            None,
                        ))
                    }
                }
            },
        }
    } else {
        let Some(web_session) = super::snapshot_session_token(files)? else {
            return Err(Error::coded(
                "这个账号的快照里没有 Loomy 登录会话",
                "quota_auth_expired",
            )
            .with_hint("请切换到该账号重新登录 Loomy，再点「刷新状态」重新捕获。", Some("recapture")));
        };
        let summary = points_summary(&web_session).map_err(|error| {
            if error.code.as_deref() == Some("quota_auth_expired") {
                Error::coded("这个账号的 Loomy 网页会话已失效", "quota_auth_expired")
                    .with_hint(
                        "请切换到该账号重新登录 Loomy 并重新捕获；若该账号仍能正常使用，也可以稍后重试。",
                        Some("recapture"),
                    )
            } else {
                error
            }
        })?;
        Ok((web_session, summary, None))
    }
}

pub fn query(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let now = sdk::now();
    let (_web_session, summary, snapshot_update) = resolve_web_session(&files)?;

    let data = summary.get("data").cloned().unwrap_or(json!({}));
    let permanent = number(data.get("permanent")).unwrap_or(0.0).max(0.0);
    let daily = number(data.get("daily")).unwrap_or(0.0).max(0.0);
    let resets_at = data
        .pointer("/dailyCheckIn/resetsAt")
        .and_then(Value::as_str)
        .and_then(parse_iso_ms)
        .unwrap_or_else(|| next_reset_ms(now));
    let left = permanent + daily;
    let mut packs = Vec::new();
    if permanent > 0.0 || daily <= 0.0 {
        packs.push(json!({
            "name": "永久积分",
            "packageCode": "loomy_permanent",
            "isDaily": false,
            "left": permanent,
            "total": permanent,
        }));
    }
    packs.push(json!({
        "name": "每日赠送积分",
        "packageCode": "loomy_daily",
        "isDaily": true,
        "left": daily,
        "total": daily,
        "refreshAt": resets_at,
        "expireAt": resets_at,
    }));

    let mut result = json!({
        "supported": true,
        "fetchedAt": now,
        "kind": "personal",
        "unlimited": false,
        "editionType": "loomy",
        "isPro": false,
        "isTrial": false,
        "planName": "Loomy 积分",
        "planLabel": Value::Null,
        "status": "个人版",
        "expireAt": Value::Null,
        "refreshAt": resets_at,
        "autoRenew": false,
        "total": Value::Null,
        "left": left,
        "used": Value::Null,
        "packs": packs,
    });
    if let Some(update) = snapshot_update {
        result["snapshotUpdate"] = update;
    }
    Ok(result)
}