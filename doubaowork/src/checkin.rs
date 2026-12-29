//! 豆包工作每日签到（对齐 Agent2API `providers/doubaowork/checkin.rs` 的口径）。
//!
//! 签到活动由 `/alice/basic/launch` 下发 `ug_campaign_info.campaign_group_code`，
//! 再按活动组读取详情（`v3` 组走 `/alice/ug/campaign/v3/detail/`，其余走
//! `/alice/ug/campaign/list/`）。每日签到任务带 `daily_checkin.checked_in_today`：
//! - 今天已签到 → 直接返回 `done`，不重复提交；
//! - 未签到 → `POST /alice/ug/campaign/landing/checkin`，body `{"scene": group}`，
//!   提交前先把待确认记录落到本机，提交后立刻回查官方活动详情确认到账；
//! - 回查未确认时保留待确认记录，后续点击只查询官方状态，不重复提交；
//! - 返回人机验证/429 时返回 `verification_required`（不带内置验证挑战），
//!   基座会提示用户到官方客户端完成验证并领取。
//!
//! 注意：控制面接口要求带上本机豆包工作客户端的设备号（`Local State` 里
//! `aha.device.device_id`）与 `fp=verify_<device_id>`，否则容易被风控拦截。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

use super::{cookies, session_from_files, USER_AGENT};

const BASE_URL: &str = "https://www.doubao.com";
const CLIENT_VERSION: &str = "2.34.12";
const LAUNCH_PATH: &str = "/alice/basic/launch";
const LEGACY_LAUNCH_PATH: &str = "/alice/user/launch";
const CHECKIN_PATH: &str = "/alice/ug/campaign/landing/checkin";
const V3_GROUP: &str = "pc_incentive_task_mvp_v3";
const LOCAL_STATE: &str = "~/Library/Application Support/Doubao/Local State";
const TMP_DIR: &str = "~/Library/Application Support/SwitchDock/tmp";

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

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn number_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse::<f64>().ok())
        .filter(|number| number.is_finite() && *number >= 0.0)
}

fn number_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_u64().or_else(|| value.as_i64().filter(|n| *n >= 0).map(|n| n as u64)))
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// 从本机豆包工作的 `Local State` 读取设备号（`aha.device.device_id`）。
fn local_device_id() -> Option<String> {
    let text = sdk::fs_read_text(LOCAL_STATE).ok()??;
    let value: Value = serde_json::from_str(&text).ok()?;
    let raw = value.pointer("/aha/device/device_id")?;
    let text = raw
        .as_str()
        .map(str::to_string)
        .or_else(|| raw.as_u64().map(|id| id.to_string()))?;
    let text = text.trim();
    let valid = !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    valid.then(|| text.to_string())
}

pub(crate) fn endpoint(path: &str) -> String {
    let mut query: Vec<(String, String)> = [
        ("aid", "1044603"),
        ("real_aid", "1044603"),
        ("device_platform", "web"),
        ("version_code", "20800"),
        ("samantha_web", "1"),
        ("web_platform", "desktop"),
        ("doubao_device_platform", "desktop"),
        ("client_platform", "pc_client"),
        ("pkg_type", "release_version"),
        ("runtime", "local_web"),
        ("runtime_version", "3.42.2"),
        ("pc_version", CLIENT_VERSION),
        ("doubao_pc_version", CLIENT_VERSION),
        ("use-olympus-account", "1"),
        ("language", "zh"),
        ("region", "CN"),
        ("sys_region", "CN"),
    ]
    .iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect();
    if let Some(device) = local_device_id() {
        query.push(("device_id".into(), device.clone()));
        query.push(("fp".into(), format!("verify_{device}")));
    }
    let query = query
        .iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{BASE_URL}{path}?{query}")
}

fn auth_expired() -> Error {
    Error::coded("豆包工作登录态已失效，无法签到", "checkin_auth_expired").with_hint(
        "在豆包工作客户端重新登录这个账号，再回到切换坞「添加账号 → 导入本机登录态」重新捕获。",
        Some("recapture"),
    )
}

fn verify_required() -> Error {
    Error::coded(
        "豆包工作要求人机验证，请在官方客户端完成验证后重试",
        "checkin_verify",
    )
    .with_hint(
        "打开豆包工作客户端，在活动页完成验证/签到；完成后回到切换坞再点签到查询今日状态。",
        Some("open_client"),
    )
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

fn check_response(status: i64, value: &Value) -> Result<()> {
    let code = response_code(value);
    let message = error_message(value);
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
        return Err(Error::coded(format!("豆包工作签到接口返回 {detail}"), "checkin_failed"));
    }
    if let Some(code) = code {
        if code != 0 && code != 200 {
            let detail = if message.is_empty() { String::new() } else { format!("：{message}") };
            return Err(Error::coded(
                format!("豆包工作接口返回错误（{code}）{detail}"),
                "checkin_failed",
            ));
        }
    }
    if value.get("success") == Some(&Value::Bool(false)) {
        return Err(Error::coded(
            if message.is_empty() { "豆包工作请求失败".to_string() } else { format!("豆包工作请求失败：{message}") },
            "checkin_failed",
        ));
    }
    Ok(())
}

fn post_json(path: &str, cookie_header: &str, body: &Value) -> Result<Value> {
    let referer = if path.starts_with("/alice/ug/") {
        format!("{BASE_URL}/pc/agent-explore")
    } else {
        format!("{BASE_URL}/chat/")
    };
    let headers = json!({
        "Cookie": cookie_header,
        "Origin": BASE_URL,
        "Referer": referer,
        "User-Agent": format!("{USER_AGENT} SamanthaDoubaoWork/{CLIENT_VERSION}"),
        "Accept": "application/json, text/plain, */*",
        "Content-Type": "application/json",
        "Agw-Js-Conv": "str",
    });
    let (status, text) = sdk::http_request_ex(
        "POST",
        &endpoint(path),
        headers,
        Some(&body.to_string()),
        Some(15_000),
    )
    .map_err(|error| {
        Error::coded(
            format!("豆包工作签到网络请求失败：{}", error.message),
            "checkin_network",
        )
    })?;
    let value: Value = serde_json::from_str(&text).map_err(|_| {
        Error::coded(
            format!("豆包工作签到接口未返回有效 JSON（HTTP {status}）"),
            "checkin_failed",
        )
    })?;
    check_response(status, &value)?;
    Ok(value)
}

fn campaign_detail(cookie_header: &str, group: &str) -> Result<Value> {
    let path = if group == V3_GROUP {
        "/alice/ug/campaign/v3/detail/"
    } else {
        "/alice/ug/campaign/list/"
    };
    post_json(path, cookie_header, &json!({ "campaign_group_code": group }))
}

fn campaign_group(cookie_header: &str) -> Result<Option<String>> {
    let launch = match post_json(LAUNCH_PATH, cookie_header, &json!({})) {
        Ok(value) => value,
        Err(error) if error.message.contains("HTTP 404") || error.message.contains("HTTP 405") => {
            post_json(LEGACY_LAUNCH_PATH, cookie_header, &json!({}))?
        }
        Err(error) => return Err(error),
    };
    let data = launch["data"]
        .as_object()
        .ok_or_else(|| Error::coded("豆包工作未返回有效的活动配置，请稍后重试", "checkin_failed"))?;
    Ok(data
        .get("ug_campaign_info")
        .and_then(|info| text(info, "campaign_group_code"))
        .map(str::to_string))
}

#[derive(Clone, Debug)]
struct DailyTask {
    group: String,
    item: String,
    checked: Option<bool>,
    points: Option<f64>,
    streak: Option<u32>,
}

fn collect_tasks(value: &Value, inherited_group: &str, out: &mut Vec<DailyTask>, depth: usize) {
    if depth > 8 {
        return;
    }
    let group = text(value, "campaign_group_code")
        .or_else(|| text(value, "campaign_code"))
        .unwrap_or(inherited_group)
        .to_string();
    for key in ["tasks", "campaigns", "milestones"] {
        if let Some(rows) = value[key].as_array() {
            for row in rows {
                let Some(item) = text(row, "campaign_code") else {
                    continue;
                };
                let daily = row["daily_checkin"]["checked_in_today"].is_boolean()
                    || row["task_kind"].as_str() == Some("daily_signin");
                if !daily {
                    continue;
                }
                let checked = row["daily_checkin"]["checked_in_today"].as_bool();
                let task_group = text(row, "campaign_group_code")
                    .unwrap_or(&group)
                    .to_string();
                let points = number_f64(&row["daily_checkin"]["reward"]["reward_amount"])
                    .or_else(|| number_f64(&row["reward_summaries"][0]["reward_amount"]));
                let streak = number_u64(&row["daily_checkin"]["continuous_days"])
                    .and_then(|days| u32::try_from(days).ok());
                if !out
                    .iter()
                    .any(|old| old.item == item && old.group == task_group)
                {
                    out.push(DailyTask {
                        group: task_group,
                        item: item.to_string(),
                        checked,
                        points,
                        streak,
                    });
                }
            }
        }
    }
    if let Some(child) = value.get("campaign_group") {
        collect_tasks(child, &group, out, depth + 1);
    }
    if let Some(rows) = value["campaign_groups"].as_array() {
        for child in rows {
            collect_tasks(child, &group, out, depth + 1);
        }
    }
}

fn detail_tasks(detail: &Value, group: &str) -> Vec<DailyTask> {
    let root = detail.get("data").unwrap_or(detail);
    let mut out = Vec::new();
    collect_tasks(root, group, &mut out, 0);
    out
}

enum DailyState {
    Inactive(String),
    Task(DailyTask),
}

fn fetch_daily(cookie_header: &str) -> Result<DailyState> {
    let Some(group) = campaign_group(cookie_header)? else {
        return Ok(DailyState::Inactive(
            "当前账号没有豆包工作每日签到活动，无需签到".to_string(),
        ));
    };
    let detail = campaign_detail(cookie_header, &group)?;
    let mut daily: Vec<_> = detail_tasks(&detail, &group)
        .into_iter()
        .filter(|task| task.checked.is_some() || task.item == "daily_signin")
        .collect();
    if daily.len() > 1 {
        return Err(Error::coded(
            "豆包工作返回了多个每日签到任务，无法确定领取对象，未提交领取",
            "checkin_failed",
        ));
    }
    match daily.pop() {
        Some(task) => Ok(DailyState::Task(task)),
        None => Ok(DailyState::Inactive("当前活动未提供每日签到任务".to_string())),
    }
}

// ───────────────────────── 待确认记录（防止重复提交） ─────────────────────────

fn ledger_path(uid: &str, cookies: &[cookies::Cookie]) -> String {
    use sha2::{Digest, Sha256};
    let safe: String = uid
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' })
        .take(64)
        .collect();
    let key = if safe.is_empty() {
        let header = cookies::cookie_header(cookies);
        let digest = Sha256::digest(header.as_bytes());
        digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
    } else {
        safe
    };
    format!("{TMP_DIR}/doubaowork-checkin-{key}.json")
}

fn load_pending(path: &str, today: &str) -> Option<Value> {
    let text = sdk::fs_read_text(path).ok()??;
    let value: Value = serde_json::from_str(&text).ok()?;
    (value["day"].as_str() == Some(today)).then_some(value)
}

fn save_pending(path: &str, day: &str, group: &str, item: &str) -> Result<()> {
    let value = json!({
        "day": day,
        "group": group,
        "item": item,
        "submittedAt": sdk::now(),
    });
    sdk::fs_write_bytes(path, value.to_string().as_bytes(), Some(0o600)).map_err(|error| {
        Error::coded(
            format!("保存豆包工作签到待确认记录失败，未提交领取：{}", error.message),
            "checkin_failed",
        )
    })
}

fn clear_pending(path: &str) {
    let _ = sdk::fs_remove(path);
}

// ───────────────────────────────── 入口 ─────────────────────────────────

fn done_message(task: &DailyTask) -> String {
    let streak = task
        .streak
        .filter(|days| *days > 0)
        .map(|days| format!("，连续 {days} 天"))
        .unwrap_or_default();
    format!("今日已签到{streak}，已由官方确认")
}

fn done_result(message: String, today: &str) -> Value {
    json!({
        "outcome": "done",
        "credit": Value::Null,
        "message": message,
        "businessDate": today,
    })
}

fn claimed_result(task: &DailyTask, detail_after: Option<&DailyTask>, today: &str) -> Value {
    let credit = detail_after.and_then(|t| t.points).or(task.points);
    let streak = detail_after
        .and_then(|t| t.streak)
        .or(task.streak)
        .filter(|days| *days > 0)
        .map(|days| format!("，连续 {days} 天"))
        .unwrap_or_default();
    let message = match credit {
        Some(value) => {
            let text = if value == value.round() {
                format!("{value:.0}")
            } else {
                format!("{value:.2}")
            };
            format!("签到成功，获得 {text} 额度{streak}")
        }
        None => format!("签到成功{streak}"),
    };
    json!({
        "outcome": "claimed",
        "credit": credit,
        "message": message,
        "businessDate": today,
    })
}

pub fn claim(params: &Value) -> Result<Value> {
    let session = session_from_files(params["files"].as_array())?;
    let cookies = &session.cookies;
    if cookies.is_empty() || !cookies::has_session(cookies) {
        return Err(Error::coded(
            "快照里没有可用的豆包工作登录 Cookie",
            "checkin_auth_expired",
        ));
    }
    let header = cookies::cookie_header(cookies);
    if header.is_empty() {
        return Err(auth_expired());
    }
    let today = beijing_date(sdk::now());
    let ledger = ledger_path(&session.uid, cookies);

    // 已有今日待确认记录：只向官方查询结果，不重复提交领取。
    if let Some(pending) = load_pending(&ledger, &today) {
        match fetch_daily(&header) {
            Ok(DailyState::Task(task)) if task.checked == Some(true) => {
                clear_pending(&ledger);
                return Ok(done_result(done_message(&task), &today));
            }
            Ok(DailyState::Task(_)) => {
                let item = pending["item"].as_str().unwrap_or("签到");
                return Err(Error::coded(
                    format!("今日签到（{item}）已提交，但官方暂未确认到账；为避免重复提交，本次未再次领取"),
                    "checkin_pending",
                )
                .with_hint(
                    "稍后再点一次签到只会查询官方状态；也可以打开豆包工作客户端查看今日签到记录。",
                    Some("open_client"),
                ));
            }
            Ok(DailyState::Inactive(_)) => {
                clear_pending(&ledger);
                return Ok(json!({
                    "outcome": "inactive",
                    "credit": Value::Null,
                    "message": "当前账号没有豆包工作每日签到活动，无需签到",
                    "businessDate": today,
                }));
            }
            Err(error) => return Err(error),
        }
    }

    let state = fetch_daily(&header)?;
    let task = match state {
        DailyState::Inactive(message) => {
            return Ok(json!({
                "outcome": "inactive",
                "credit": Value::Null,
                "message": message,
                "businessDate": today,
            }));
        }
        DailyState::Task(task) => task,
    };
    if task.checked == Some(true) {
        return Ok(done_result(done_message(&task), &today));
    }
    if task.checked != Some(false) {
        return Err(Error::coded(
            "豆包工作每日签到状态未知，未提交领取，请稍后重试",
            "checkin_failed",
        ));
    }

    // 提交前落盘待确认记录；保存失败就不发写请求，避免重复领取。
    save_pending(&ledger, &today, &task.group, &task.item)?;
    let response = match post_json(&CHECKIN_PATH, &header, &json!({ "scene": task.group })) {
        Ok(value) => value,
        Err(error) => {
            if error.code.as_deref() == Some("checkin_verify")
                || error.code.as_deref() == Some("checkin_auth_expired")
                || error.message.contains("提交")
            {
                if error.code.as_deref() == Some("checkin_auth_expired") {
                    clear_pending(&ledger);
                }
                return Err(error);
            }
            // 明确被拒绝（非超时/网络）才清除待确认记录；网络错误保留，下次只查询状态。
            if error.code.as_deref() == Some("checkin_failed") {
                clear_pending(&ledger);
            }
            return Err(error);
        }
    };

    // 回查官方活动详情确认到账（签到接口本身可能只返回“确认中”）。
    let after = fetch_daily(&header).ok();
    let confirmed = match &after {
        Some(DailyState::Task(task)) => task.checked == Some(true),
        _ => false,
    };
    if confirmed {
        clear_pending(&ledger);
        let after_task = match after {
            Some(DailyState::Task(task)) => Some(task),
            _ => None,
        };
        return Ok(claimed_result(&task, after_task.as_ref(), &today));
    }

    // 回执里明确 checked_in=true 但回查恰好还没刷新时，也保留待确认记录，下次只查询。
    let receipt_data = response.get("data").cloned().unwrap_or(Value::Null);
    if receipt_data.get("biz_error").is_some_and(|e| !e.is_null()) {
        if number_u64(&receipt_data["biz_error"]["code"]).unwrap_or(0) != 0 {
            clear_pending(&ledger);
            let message = error_message(&receipt_data["biz_error"]);
            return Err(Error::coded(
                if message.is_empty() {
                    "豆包工作签到被拒绝".to_string()
                } else {
                    format!("豆包工作签到被拒绝：{message}")
                },
                "checkin_failed",
            ));
        }
    }
    let accepted = receipt_data.get("checked_in") == Some(&Value::Bool(true))
        || receipt_data.get("idempotent") == Some(&Value::Bool(true))
        || receipt_data.get("checked_in_today") == Some(&Value::Bool(true))
        || receipt_data.get("success") == Some(&Value::Bool(true));
    if accepted {
        return Err(Error::coded(
            "签到请求已提交，官方暂未确认到账；稍后再点一次签到只会查询结果，不会重复领取",
            "checkin_pending",
        )
        .with_hint(
            "请稍候再点签到查询官方状态，或打开豆包工作客户端查看今日签到记录。",
            Some("open_client"),
        ));
    }
    clear_pending(&ledger);
    let message = error_message(&response);
    Err(Error::coded(
        if message.is_empty() {
            "豆包工作未完成签到，请稍后重试".to_string()
        } else {
            format!("豆包工作未完成签到：{message}")
        },
        "checkin_failed",
    ))
}
