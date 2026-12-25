//! DuMate（百度搭子）模型额度（搭子积分）查询。
//!
//! 接口与 Agent2API duMate 插件一致：
//! `GET {origin}/api/dumate/points/quota_overview?clientType=desktop&timezone=Asia%2FShanghai&ignoreLoginBonus=true`
//! 返回 `result`：`{ isSubscribed, totalPoints, usedPoints, subscription[], incremental[], modelThrottleInfo }`，
//! 每个积分包 `status == "active"` 才计入；剩余积分 = `totalPoints - usedPoints`。
//!
//! 凭证直接从账号快照的 Cookie 数组取（不读客户端当前状态），因此只对界面选中的当前账号调用。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|value| value.is_finite())
}

/// 积分包时间字段：可能是秒/毫秒时间戳（数字或字符串），统一成毫秒。
fn timestamp_ms(value: Option<&Value>) -> Option<i64> {
    let raw = match value? {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().map(|f| f as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }?;
    if raw <= 0 {
        return None;
    }
    Some(if raw > 1_000_000_000_000 { raw } else { raw.saturating_mul(1000) })
}

fn package_name(source: &str, package_type: &str, kind: &str) -> String {
    match source {
        "daily_login_grant" => "每日登录赠送积分".to_string(),
        "login_bonus" => "登录赠送积分".to_string(),
        "growth_plan_2026_bonus" => "成长计划奖励积分".to_string(),
        "event_bonus" => "活动奖励积分".to_string(),
        _ => match package_type {
            "subscription" => "订阅积分".to_string(),
            "grant_point" => "赠送积分".to_string(),
            "event_bonus" => "活动奖励积分".to_string(),
            "purchase" | "paid" => "购买积分".to_string(),
            _ if kind == "subscription" => "订阅积分".to_string(),
            _ if !source.is_empty() => format!("赠送积分 · {source}"),
            _ => "搭子积分".to_string(),
        },
    }
}

fn packages(data: &Value, now: i64) -> Vec<Value> {
    let mut packs = Vec::new();
    for (key, kind) in [("subscription", "subscription"), ("incremental", "incremental")] {
        let Some(list) = data.get(key).and_then(Value::as_array) else {
            continue;
        };
        for (index, package) in list.iter().take(512).enumerate() {
            if package["status"].as_str().is_some_and(|status| status != "active") {
                continue;
            }
            let expire_ms = timestamp_ms(package.get("expireDate"));
            if expire_ms.is_some_and(|at| at <= now) {
                continue;
            }
            let total = number(package.get("totalPoints")).filter(|value| *value >= 0.0);
            let used = number(package.get("usedPoints")).filter(|value| *value >= 0.0);
            let left = total.zip(used).map(|(total, used)| (total - used).max(0.0));
            let source = package["source"].as_str().unwrap_or("");
            let package_type = package["packageType"].as_str().unwrap_or("");
            let name = package_name(source, package_type, kind);
            let is_daily = source == "daily_login_grant" || package_type.to_ascii_lowercase().contains("daily");
            let mut pack = json!({
                "id": format!("{key}:{index}"),
                "name": name,
                "packageCode": if !package_type.is_empty() { package_type } else { source },
                "isDaily": is_daily,
                "total": total,
                "left": left,
                "used": used,
                "startAt": timestamp_ms(package.get("startDate")),
                "expireAt": expire_ms,
                "grantReason": source,
            });
            if source.is_empty() {
                pack["grantReason"] = Value::Null;
            }
            packs.push(pack);
        }
    }
    packs
}

pub fn query(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let snapshot = super::snapshot_from_files(&files).map_err(|_| {
        Error::coded(
            "没有找到 DuMate 账号的本地快照，请重新捕获或重新导入",
            "quota_bad_snapshot",
        )
    })?;
    let (status, parsed) = match super::api_get(&snapshot.cookies, &snapshot.origin, super::QUOTA_PATH) {
        Ok(reply) => reply,
        Err(error) if error.code.as_deref() == Some("cookie_missing") => {
            return Err(auth_expired());
        }
        Err(error) => {
            return Err(Error::coded(
                format!("查询 DuMate 额度失败：{}", error.message),
                "quota_network",
            )
            .with_hint("请检查网络连接后重试。", None));
        }
    };
    if super::looks_unauthorized(status, &parsed) {
        return Err(auth_expired());
    }
    if !(200..300).contains(&status) {
        let message = parsed["message"].as_str().unwrap_or("");
        return Err(Error::coded(
            format!("DuMate 额度接口返回 HTTP {status} {message}"),
            "quota_http",
        ));
    }
    if parsed["success"].as_bool() == Some(false) {
        let message = parsed["message"].as_str().unwrap_or("");
        return Err(Error::coded(
            if message.is_empty() {
                "DuMate 额度接口返回了无法识别的数据".to_string()
            } else {
                format!("查询 DuMate 额度失败：{message}")
            },
            "quota_bad_response",
        ));
    }
    let data = super::response_result(&parsed);
    if !data.is_object() {
        return Err(Error::coded(
            "DuMate 额度接口没有返回有效对象",
            "quota_bad_response",
        ));
    }

    let now = sdk::now();
    let total = number(data.get("totalPoints")).filter(|value| *value >= 0.0);
    let used = number(data.get("usedPoints")).filter(|value| *value >= 0.0);
    let left = total
        .zip(used)
        .map(|(total, used)| (total - used).max(0.0));
    let is_subscribed = data["isSubscribed"].as_bool();
    let plan_name = match is_subscribed {
        Some(true) => "搭子订阅账号",
        Some(false) => "搭子体验账号",
        None => "百度搭子账号",
    };
    let packs = packages(&data, now);
    let throttled = data["modelThrottleInfo"]["throttled"].as_bool().unwrap_or(false);

    let mut result = json!({
        "supported": true,
        "fetchedAt": now,
        "kind": "personal",
        "unlimited": false,
        "editionType": "dumate",
        "isPro": is_subscribed.unwrap_or(false),
        "isTrial": !is_subscribed.unwrap_or(false),
        "planName": plan_name,
        "planLabel": Value::Null,
        "status": if throttled { "账号受限" } else { "个人版" },
        "expireAt": Value::Null,
        "refreshAt": Value::Null,
        "autoRenew": false,
        "total": total,
        "left": left,
        "used": used,
        "packs": packs,
        "uid": snapshot.identity["uid"],
        "planLeft": Value::Null,
        "bonusLeft": Value::Null,
    });
    if left.is_none() {
        return Err(Error::coded(
            "DuMate 接口没有返回完整的总积分与已用积分，剩余积分未知",
            "quota_bad_response",
        )
        .with_hint("请稍后重试；若持续出现，请更新 DuMate 客户端后再试。", None));
    }
    if let Some(uid) = snapshot.identity["uid"].as_str() {
        if !uid.is_empty() {
            result["uid"] = json!(uid);
        }
    }
    Ok(result)
}

fn auth_expired() -> Error {
    Error::coded(
        "DuMate 登录已过期，无法查询这个账号的额度",
        "quota_auth_expired",
    )
    .with_hint(
        "请在 DuMate 客户端重新登录这个账号，再点「刷新状态」重试；若仍失败，请重新捕获当前账号。",
        None,
    )
}