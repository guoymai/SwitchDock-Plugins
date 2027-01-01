//! 豆包工作额度查询（对齐 Agent2API `providers/doubaowork/quota.rs` 的口径）。
//!
//! 控制面接口：
//! * `POST /alice/commerce/sale/subscription/quota/summary/`，body `{"product_line":"membership"}`
//! * 404/405 时回退 `POST /alice/commerce/sale/subscription/overview/`
//!
//! 额度按窗口下发（5 小时 / 近 7 天 / 每月 / 奖励额度），个人订阅与企业订阅二选一。
//! 与签到一样，控制面请求必须带本机豆包工作的设备号（`Local State` 的
//! `aha.device.device_id`）与 `fp=verify_<device_id>`，否则容易触发人机验证。
//! 凭证只取账号快照里保存的 Cookies，不读取客户端当前登录状态，因此可以批量刷新
//! 同一客户端下全部已保存账号。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

use super::{cookies, session_from_files, USER_AGENT};

const BASE_URL: &str = "https://www.doubao.com";
const CLIENT_VERSION: &str = "2.34.12";
const SUMMARY_PATH: &str = "/alice/commerce/sale/subscription/quota/summary/";
const OVERVIEW_PATH: &str = "/alice/commerce/sale/subscription/overview/";

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        // 豆包工作控制面会把大数格式化成带千分位的字符串，例如 "2,142"。
        Value::String(text) => text.trim().replace(',', "").parse::<f64>().ok(),
        _ => None,
    }
    .filter(|value| value.is_finite() && *value >= 0.0)
}

fn stamp(value: Option<&Value>) -> Option<i64> {
    let raw = match value? {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().map(|n| n as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }?;
    if raw <= 0 {
        return None;
    }
    // 兼容秒 / 毫秒时间戳。
    Some(if raw > 1_000_000_000_000 { raw } else { raw.saturating_mul(1000) })
}

fn beijing_datetime(ms: i64) -> String {
    let shifted = ms.saturating_add(8 * 3_600_000);
    let days = shifted.div_euclid(86_400_000);
    let secs = shifted.rem_euclid(86_400_000) / 1000;
    let hour = secs / 3600;
    let minute = (secs % 3600) / 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    format!("{month:02}-{day:02} {hour:02}:{minute:02}")
}

fn error_message(value: &Value) -> String {
    for pointer in [
        "/message",
        "/msg",
        "/error/message",
        "/error/msg",
        "/error_detail/message",
        "/data/message",
        "/data/msg",
    ] {
        if let Some(text) = value.pointer(pointer).and_then(Value::as_str) {
            let text = text.trim();
            if !text.is_empty() {
                return text.chars().take(300).collect();
            }
        }
    }
    String::new()
}

fn response_code(value: &Value) -> Option<i64> {
    for pointer in ["/code", "/error/code", "/error_detail/code"] {
        if let Some(raw) = value.pointer(pointer) {
            if let Some(code) = raw.as_i64().or_else(|| raw.as_str()?.trim().parse::<i64>().ok()) {
                return Some(code);
            }
        }
    }
    None
}

fn auth_expired() -> Error {
    Error::coded(
        "豆包工作登录态已失效，无法查询这个账号的额度",
        "quota_auth_expired",
    )
    .with_hint(
        "在豆包工作客户端重新登录这个账号，再回到切换坞「添加账号 → 导入本机登录态」重新捕获后重试。",
        Some("recapture"),
    )
}

fn verify_required() -> Error {
    Error::coded(
        "豆包工作额度查询触发了安全验证，请打开客户端查看额度",
        "quota_verify",
    )
    .with_hint(
        "打开豆包工作客户端查看额度；稍后回到切换坞再点刷新重试。",
        Some("open_client"),
    )
}

fn post_json(path: &str, cookie_header: &str, body: &Value) -> Result<Value> {
    let headers = json!({
        "Cookie": cookie_header,
        "Origin": BASE_URL,
        "Referer": format!("{BASE_URL}/chat/"),
        "User-Agent": format!("{USER_AGENT} SamanthaDoubaoWork/{CLIENT_VERSION}"),
        "Accept": "application/json, text/plain, */*",
        "Content-Type": "application/json",
        "Agw-Js-Conv": "str",
    });
    let (status, text) = sdk::http_request_ex(
        "POST",
        &super::checkin::endpoint(path),
        headers,
        Some(&body.to_string()),
        Some(15_000),
    )
    .map_err(|error| {
        Error::coded(
            format!("查询豆包工作额度失败：{}", error.message),
            "quota_network",
        )
        .with_hint("请检查网络连接后重试。", None)
    })?;
    let value: Value = serde_json::from_str(&text).map_err(|_| {
        Error::coded(
            format!("豆包工作额度接口未返回有效 JSON（HTTP {status}）"),
            "quota_bad_response",
        )
    })?;
    let code = response_code(&value);
    let message = error_message(&value);
    if status == 401 || status == 403 || code == Some(710012001) {
        return Err(auth_expired());
    }
    let body_text = value.to_string();
    if status == 429
        || code == Some(710022004)
        || body_text.contains("\"type\":\"verify\"")
        || body_text.contains("verify_scene")
        || message.contains("人机验证")
    {
        return Err(verify_required());
    }
    if !(200..300).contains(&status) {
        let detail = if message.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}：{message}")
        };
        return Err(Error::coded(
            format!("豆包工作额度接口返回 {detail}"),
            "quota_http",
        ));
    }
    if let Some(code) = code {
        if code != 0 && code != 200 {
            let detail = if message.is_empty() { String::new() } else { format!("：{message}") };
            return Err(Error::coded(
                format!("豆包工作额度接口返回错误（{code}）{detail}"),
                "quota_bad_response",
            ));
        }
    }
    if value.get("success") == Some(&Value::Bool(false)) {
        return Err(Error::coded(
            if message.is_empty() {
                "豆包工作额度接口请求失败".to_string()
            } else {
                format!("查询豆包工作额度失败：{message}")
            },
            "quota_bad_response",
        ));
    }
    Ok(value)
}

fn limits(section: &Value) -> Vec<(&Value, &Value)> {
    section["window_limit_groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| {
            group["window_limits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(move |limit| (group, limit))
        })
        .collect()
}

fn usable(section: &Value) -> bool {
    section["usage_exhausted"] != true
        && limits(section)
            .iter()
            .any(|(_, limit)| matches!(number(Some(&limit["window_type"])), Some(value) if (value - 1.0).abs() < 0.01 || (value - 2.0).abs() < 0.01 || (value - 4.0).abs() < 0.01))
}

fn window_type(limit: &Value) -> Option<i64> {
    number(Some(&limit["window_type"])).map(|value| value.round() as i64)
}

fn remaining_percent(limit: &Value) -> Option<f64> {
    number(Some(&limit["used_percent"]))
        .map(|used| (100.0 - used).clamp(0.0, 100.0))
        .or_else(|| {
            let total = number(Some(&limit["total_amount"]))?;
            let used = number(Some(&limit["used_amount"]))?;
            (total > 0.0).then_some(((total - used) / total * 100.0).clamp(0.0, 100.0))
        })
}

fn bucket(limit: &Value) -> (Option<f64>, Option<f64>, Option<f64>) {
    let total = number(Some(&limit["total_amount"]));
    let used = number(Some(&limit["used_amount"]));
    (
        total.zip(used).map(|(total, used)| (total - used).max(0.0)),
        total,
        used,
    )
}

fn plan_name(summary: &Value, overview: Option<&Value>) -> Option<String> {
    let candidates = [
        overview.and_then(|value| {
            let data = value.get("data").unwrap_or(value);
            data.get("membership_display_name").or_else(|| {
                data.pointer("/current_subscription/display/short_name")
                    .or_else(|| data.pointer("/current_subscription/display/product_name"))
                    .or_else(|| data.pointer("/subscription/display/short_name"))
            })
        }),
        Some(&summary["data"]["membership_display_name"]),
        Some(&summary["data"]["current_subscription"]["display"]["short_name"]),
        Some(&summary["data"]["current_subscription"]["display"]["product_name"]),
        Some(&summary["data"]["subscription"]["display"]["short_name"]),
    ];
    candidates
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .map(str::trim)
        .find(|text| !text.is_empty())
        .map(str::to_string)
}

fn quota_data(value: &Value) -> Result<&Value> {
    let data = value.get("data").unwrap_or(value);
    if !data.is_object()
        || ![
            "member_info",
            "window_limit_section",
            "enterprise_window_limit_section",
            "quota_package_section",
            "incentive_quota_section",
        ]
        .iter()
        .any(|key| data.get(*key).is_some())
    {
        return Err(Error::coded(
            "豆包工作未返回可识别的额度汇总，请稍后重新查询",
            "quota_bad_response",
        ));
    }
    Ok(data)
}

struct Window {
    key: String,
    label: String,
    remaining: Option<f64>,
    total: Option<f64>,
    used: Option<f64>,
    unlimited: bool,
    percent: Option<f64>,
    reset_at: Option<i64>,
    expire_at: Option<i64>,
}

pub fn query(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let session = session_from_files(Some(&files)).map_err(|_| {
        auth_expired().with_hint(
            "没有找到豆包工作账号的登录快照，请重新捕获当前账号或导入登录态后重试。",
            Some("recapture"),
        )
    })?;
    if !cookies::has_session(&session.cookies) {
        return Err(auth_expired());
    }
    match query_with_cookies(&session.cookies, &session.uid) {
        Ok(result) => Ok(result),
        Err(error) if error.code.as_deref() == Some("quota_auth_expired") => {
            // 已保存快照里的登录态过期时，如果本机客户端当前登录的正是这个账号，
            // 只读读取客户端已经续期的 Cookies 重试，并把新凭证通过 snapshotUpdate 写回快照；
            // 其它已保存账号仍严格使用各自快照，不会被当前账号的凭据串号。
            let Some((live_cookies, update)) = fresh_live_session(&files, &session.uid) else {
                return Err(error);
            };
            let mut result = query_with_cookies(&live_cookies, &session.uid)?;
            result["snapshotUpdate"] = update;
            Ok(result)
        }
        Err(error) => Err(error),
    }
}

/// 只读读取本机豆包工作当前登录的 Cookies：仅当当前登录账号与快照 uid 一致时，
/// 生成一份更新后的会话快照（保持原快照文件路径与附加字段），供基座写回 vault。
fn fresh_live_session(files: &[Value], session_uid: &str) -> Option<(Vec<cookies::Cookie>, Value)> {
    let session_file = files.iter().find(|file| {
        matches!(
            file["path"].as_str(),
            Some(path) if path == crate::SESSION_FILE || path == crate::import::IMPORT_FILE
        )
    })?;
    let path = session_file["path"].as_str()?;
    let live = cookies::read_live_cookies().ok()?;
    if !cookies::has_session(&live) {
        return None;
    }
    let profile = match crate::identity_lookup(&live) {
        crate::IdentityLookup::Found(profile) => profile,
        _ => return None,
    };
    let identity = crate::identity_json(&profile);
    if identity["uid"].as_str() != Some(session_uid) {
        return None;
    }

    let mode = session_file["mode"].as_u64().unwrap_or(384);
    let now = sdk::now();
    let existing = cookies::base64_decode(session_file["data"].as_str().unwrap_or(""))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "version": 1 }));
    let mut payload = existing;
    payload["version"] = json!(1);
    if payload["source"].as_str().is_none() {
        payload["source"] = json!(if path == crate::SESSION_FILE { "desktop" } else { "live" });
    }
    payload["uid"] = json!(session_uid);
    payload["name"] = identity["suggestedName"].clone();
    payload["cookies"] = json!(live.iter().map(cookies::cookie_to_json).collect::<Vec<_>>());
    payload["capturedAt"] = json!(now);
    if path == crate::import::IMPORT_FILE {
        payload["refreshedAt"] = json!(now);
    }
    let bytes = serde_json::to_vec(&payload).ok()?;
    let mut update = json!({
        "files": [{
            "path": path,
            "encoding": "base64",
            "data": cookies::base64_encode(&bytes),
            "mode": mode,
        }],
    });
    if let Some(expires_at) = session_expiry_ms(&live) {
        update["expiresAt"] = json!(expires_at);
    }
    Some((live, update))
}

/// 会话 Cookie 的到期时间（Unix 毫秒）；忽略已过期或会话级 Cookie。
fn session_expiry_ms(items: &[cookies::Cookie]) -> Option<i64> {
    let now = sdk::now();
    items
        .iter()
        .filter(|cookie| {
            (cookie.name == "sessionid" || cookie.name == "sessionid_ss")
                && cookie.expires_utc > 0
        })
        .map(|cookie| cookie.expires_utc / 1000 - 11_644_473_600_000)
        .filter(|ms| *ms > now)
        .min()
}

fn query_with_cookies(session_cookies: &[cookies::Cookie], uid: &str) -> Result<Value> {
    let cookie_header = cookies::cookie_header(session_cookies);
    let body = json!({"product_line": "membership"});

    let summary = match post_json(SUMMARY_PATH, &cookie_header, &body) {
        Ok(value) => match quota_data(&value) {
            Ok(_) => Some(value),
            Err(error) => return Err(error),
        },
        Err(error) if error.message.contains("HTTP 404") || error.message.contains("HTTP 405") => {
            None
        }
        Err(error) => return Err(error),
    };
    let (quota_value, overview) = match summary {
        Some(value) => {
            let overview = post_json(OVERVIEW_PATH, &cookie_header, &body).ok();
            (value, overview)
        }
        None => {
            let overview = post_json(OVERVIEW_PATH, &cookie_header, &body)?;
            (overview.clone(), Some(overview))
        }
    };
    let data = quota_data(&quota_value)?;
    let personal = &data["window_limit_section"];
    let enterprise = &data["enterprise_window_limit_section"];
    let has_personal = data["member_info"]["hasActiveSubscription"] == true;
    let has_enterprise = data["member_info"]["hasEnterpriseSubscription"] == true;
    let enterprise_selected =
        has_enterprise && (usable(enterprise) || !has_personal || !usable(personal));
    let section = if enterprise_selected {
        enterprise
    } else if has_personal {
        personal
    } else {
        &Value::Null
    };

    let mut windows: Vec<Window> = Vec::new();
    for (index, (group, limit)) in limits(section).into_iter().enumerate() {
        let Some(kind) = window_type(limit) else { continue };
        if !matches!(kind, 1 | 2 | 4) {
            continue;
        }
        let (code, label) = match kind {
            1 => ("5h", "5 小时"),
            2 => ("weekly", "近 7 天"),
            4 => ("monthly", "每月"),
            _ => ("subscription", "订阅额度"),
        };
        let group_name = group["feature_group_name"].as_str().unwrap_or("").trim();
        let full_label = if group_name.is_empty() {
            label.to_string()
        } else {
            format!("{group_name} {label}")
        };
        let unlimited = limit["unlimited"] == true
            || (code == "5h" && limit["exemption"]["active"] == true);
        let (remain, total, used) = bucket(limit);
        let percent = remaining_percent(limit);
        let reset_at = if code == "5h" && limit["exemption"]["active"] == true {
            stamp(limit.pointer("/exemption/end_time"))
        } else {
            stamp(limit.get("end_time"))
        };
        windows.push(Window {
            key: format!("{code}-{index}"),
            label: full_label,
            remaining: if unlimited { None } else { remain },
            total: if unlimited { None } else { total },
            used: if unlimited { None } else { used },
            unlimited,
            percent,
            reset_at,
            expire_at: None,
        });
    }
    if !enterprise_selected {
        for (group, limit) in limits(&data["quota_package_section"]) {
            if window_type(limit) != Some(3) {
                continue;
            }
            let group_name = group["feature_group_name"].as_str().unwrap_or("").trim();
            let label = if group_name.is_empty() {
                "额度包".to_string()
            } else {
                format!("{group_name} 额度包")
            };
            let (remain, total, used) = bucket(limit);
            windows.push(Window {
                key: format!("package-{}", windows.len()),
                label,
                remaining: remain,
                total,
                used,
                unlimited: limit["unlimited"] == true,
                percent: remaining_percent(limit),
                reset_at: None,
                expire_at: stamp(limit.get("end_time")),
            });
        }
        let bonus = limits(&data["incentive_quota_section"])
            .into_iter()
            .find(|(_, limit)| window_type(limit) == Some(3))
            .map(|(_, limit)| limit.clone());
        if let Some(bonus) = bonus {
            let (remain, total, used) = bucket(&bonus);
            windows.push(Window {
                key: "bonus".to_string(),
                label: "奖励额度".to_string(),
                remaining: remain,
                total,
                used,
                unlimited: bonus["unlimited"] == true,
                percent: remaining_percent(&bonus),
                reset_at: None,
                expire_at: stamp(bonus.get("end_time")),
            });
        }
    }

    let now = sdk::now();
    let plan = plan_name(&quota_value, overview.as_ref()).unwrap_or_else(|| "豆包工作".to_string());
    let expire_at = stamp(quota_value.pointer("/data/current_subscription/end_time"))
        .or_else(|| overview.as_ref().and_then(|value| stamp(value.pointer("/data/current_subscription/end_time"))));
    let plan_label = if enterprise_selected {
        "企业订阅"
    } else if has_personal {
        "个人订阅"
    } else {
        "暂无有效订阅"
    };
    let finite: Vec<&Window> = windows
        .iter()
        .filter(|window| !window.unlimited && window.remaining.is_some())
        .collect();
    let total_sum: Option<f64> = if finite.is_empty() {
        None
    } else {
        Some(finite.iter().filter_map(|window| window.total).sum())
    };
    let left_sum: Option<f64> = if finite.is_empty() {
        None
    } else {
        Some(finite.iter().filter_map(|window| window.remaining).sum())
    };
    let used_sum: Option<f64> = if finite.is_empty() {
        None
    } else {
        Some(finite.iter().filter_map(|window| window.used).sum())
    };
    let any_unlimited = windows.iter().any(|window| window.unlimited);
    let all_unlimited = any_unlimited && finite.is_empty();
    let mut packs = Vec::new();
    for window in &windows {
        let mut pack = json!({
            "id": window.key,
            "name": window.label,
            "packageCode": window.key,
            "isDaily": false,
            "total": window.total,
            "left": window.remaining,
            "used": window.used,
            "grantReason": Value::Null,
        });
        if window.unlimited {
            // 不限量窗口在详情里仍作为一条显示；把说明写进 grantReason，避免显示成长期有效余额。
            pack["name"] = json!(format!("{} · 不限量", window.label));
            pack["total"] = Value::Null;
            pack["left"] = Value::Null;
            pack["used"] = Value::Null;
            pack["grantReason"] = json!("当前窗口不限量");
        } else if let Some(reset) = window.reset_at {
            pack["grantReason"] = json!(format!("{} 重置", beijing_datetime(reset)));
        } else if let Some(expire) = window.expire_at {
            pack["expireAt"] = json!(expire);
            pack["grantReason"] = json!("到期额度");
        } else if let Some(percent) = window.percent {
            pack["grantReason"] = json!(format!("剩余 {:.0}%", percent));
        }
        packs.push(pack);
    }

    let mut result = json!({
        "supported": true,
        "fetchedAt": now,
        "kind": if enterprise_selected { "enterprise" } else { "personal" },
        "unlimited": all_unlimited,
        "editionType": "doubaowork",
        "isPro": has_personal || has_enterprise,
        "isTrial": false,
        "planName": plan,
        "planLabel": plan_label,
        "status": plan_label,
        "expireAt": expire_at,
        "refreshAt": Value::Null,
        "autoRenew": false,
        "total": total_sum,
        "left": left_sum,
        "used": used_sum,
        "packs": packs,
        "uid": uid,
    });
    if windows.is_empty() {
        // 没有可用订阅也没有额度包：返回明确的 0 余额结构，避免被当成网络失败。
        result["left"] = json!(0.0);
        result["total"] = json!(0.0);
        result["used"] = json!(0.0);
        result["planLabel"] = json!("暂无可用额度");
        result["status"] = json!("暂无可用额度");
        result["packs"] = json!([]);
    }
    Ok(result)
}
