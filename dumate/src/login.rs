//! DuMate 添加账号（参考 Agent2API dumate 插件）。
//!
//! 1. 网页登录：基座在弹窗内嵌百度官方登录页（`login.bce.baidu.com`），用户在窗口里扫码或
//!    手机号验证码登录；基座每隔 `pollIntervalMs` 采集该窗口内 `baidu.com` / `dumate.cn` 的
//!    Cookie 调 `login.poll`，插件用 DuMate 的 `/api/dumate/user/info` 核对账号身份后生成快照。
//! 2. 粘贴 Cookie / 登录态 JSON：走基座的导入登录态流程，最终交给 `account.import`。
//! 3. 导入本机登录态：由基座复用「捕获当前账号」流程。

use std::sync::atomic::{AtomicU64, Ordering};

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

use crate::{
    infer_origin, lookup_profile, push_file, rows_from_cookie_value, snapshot_bytes, Lookup,
    SNAPSHOT_FILE,
};

const LOGIN_URL: &str =
    "https://login.bce.baidu.com/?from=oa_dumate&redirect=https%3A%2F%2Fconsole.bce.baidu.com%2F";
const LOGIN_STATE_FILE: &str =
    "~/Library/Application Support/qianfan-desktop-app/.switchdock-login-flow.json";
const TTL_MS: i64 = 10 * 60 * 1000;

fn text_of(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or("").trim().to_string()
}

fn flow_param(params: &Value) -> Result<String> {
    let flow = text_of(params, "flow");
    if flow.is_empty() || flow.len() > 256 || flow.chars().any(char::is_control) {
        return Err(Error::coded("缺少有效的登录流程标识", "login_flow_invalid"));
    }
    Ok(flow)
}

fn random_flow() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("dm-{:x}-{:x}", sdk::now(), n)
}

fn load_state() -> Result<Value> {
    match sdk::fs_read_text(LOGIN_STATE_FILE)? {
        Some(text) => Ok(serde_json::from_str(&text).unwrap_or(Value::Null)),
        None => Ok(Value::Null),
    }
}

fn write_state(value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| Error::coded("登录状态无法写入", "login_state"))?;
    sdk::fs_write_bytes(LOGIN_STATE_FILE, &bytes, Some(0o600))
}

fn failed_json(message: &str) -> Value {
    json!({ "state": "failed", "message": message })
}

fn pending_json(hint: &str) -> Value {
    json!({ "state": "pending", "hint": hint })
}

fn visible(state: &Value) -> Value {
    match state["phase"].as_str() {
        Some("done") => json!({
            "state": "done",
            "account": state["account"],
            "files": state["files"],
        }),
        Some("cancelled") => failed_json("登录已取消"),
        Some("failed") => failed_json(
            state["message"]
                .as_str()
                .filter(|text| !text.is_empty())
                .unwrap_or("登录失败，请重新发起"),
        ),
        _ => pending_json("请在官方登录窗口完成扫码或手机号验证码登录，成功后会自动保存账号"),
    }
}

fn fail_flow(state: &Value, message: &str) -> Result<Value> {
    let mut next = state.clone();
    next["phase"] = json!("failed");
    next["message"] = json!(message);
    next["until"] = json!(state["until"].as_i64().unwrap_or_else(|| sdk::now().saturating_add(TTL_MS)));
    write_state(&next)?;
    Ok(visible(&next))
}

pub fn methods() -> Value {
    json!({
        "methods": [
            {
                "index": 0,
                "type": "browser",
                "title": "网页登录（官方登录窗口）",
                "subtitle": "在切换坞内打开百度官方登录页，扫码或手机验证码登录后自动添加账号",
                "action": "打开登录窗口",
                "hint": "请在下方的官方登录窗口完成扫码或手机号验证码登录，成功后会自动保存账号",
            },
            {
                "index": 1,
                "type": "import",
                "title": "粘贴 Cookie / 登录态 JSON",
                "subtitle": "粘贴 DuMate Cookie（如 BDUSS=…; STOKEN=…），或 Agent2API 导出的 duMate 账号 JSON",
                "action": "导入账号",
                "placeholder": "粘贴 Cookie 头（BDUSS=…; STOKEN=…）或 Agent2API 导出的 duMate 账号 JSON",
            },
            {
                "index": 2,
                "type": "desktop",
                "title": "导入本机登录态",
                "subtitle": "读取本机 DuMate 客户端当前登录的账号",
                "action": "捕获当前账号",
            },
        ],
    })
}

pub fn start(params: &Value) -> Result<Value> {
    let method = text_of(params, "method");
    let index = params["methodIndex"]
        .as_i64()
        .or_else(|| params["methodIndex"].as_u64().map(|value| value as i64));
    let is_browser = match method.as_str() {
        "browser" | "web" | "oauth" | "0" => true,
        "import" | "api" | "token" | "json" | "desktop" => false,
        _ => index.unwrap_or(0) == 0,
    };
    if !is_browser {
        return Err(Error::coded(
            "该添加方式不需要启动网页登录",
            "login_method_unsupported",
        ));
    }
    let now = sdk::now();
    let flow = random_flow();
    let state = json!({
        "flow": flow,
        "phase": "pending",
        "until": now.saturating_add(TTL_MS),
    });
    write_state(&state)?;
    Ok(json!({
        "flow": flow,
        "url": LOGIN_URL,
        "pollIntervalMs": 2000,
        "instructions": "请在下方官方登录窗口完成扫码或手机号验证码登录；登录成功后会自动核对账号并保存",
        "allowedHosts": [
            "login.bce.baidu.com",
            "console.bce.baidu.com",
            "passport.baidu.com",
            "wappass.baidu.com",
            "www.dumate.cn",
        ],
        "embedded": true,
        "cookieDomains": ["baidu.com", "dumate.cn"],
    }))
}

fn has_login_cookie(rows: &[Value]) -> bool {
    rows.iter().any(|row| {
        matches!(
            row["name"].as_str(),
            Some("BDUSS" | "BDUSS_BFESS" | "bce-long-term-sessionid")
        ) && row["value"].as_str().is_some_and(|value| !value.trim().is_empty())
    })
}

pub fn poll(params: &Value) -> Result<Value> {
    let flow = flow_param(params)?;
    let state = load_state()?;
    if state["flow"].as_str() != Some(flow.as_str()) {
        return Err(Error::coded(
            "登录流程不存在或已结束，请重新发起",
            "login_flow_not_found",
        ));
    }
    if matches!(state["phase"].as_str(), Some("done" | "failed" | "cancelled")) {
        return Ok(visible(&state));
    }
    if state["until"].as_i64().unwrap_or(0) <= sdk::now() {
        return fail_flow(&state, "登录已过期，请重新发起");
    }
    let Some(cookie_values) = params["cookies"].as_array() else {
        return Ok(pending_json("请在官方登录窗口完成扫码或手机号验证码登录"));
    };
    if cookie_values.is_empty() {
        return Ok(pending_json("还没有读取到登录 Cookie，请继续在官方登录窗口完成登录"));
    }
    let rows = match rows_from_cookie_value(&Value::Array(cookie_values.clone()), 0) {
        Ok(rows) if !rows.is_empty() => rows,
        _ => return Ok(pending_json("还没有读取到有效登录 Cookie，请继续在窗口内完成登录")),
    };
    if !has_login_cookie(&rows) {
        return Ok(pending_json("还没有检测到登录完成，请继续在官方登录窗口完成扫码或验证码登录"));
    }
    let preferred = infer_origin(&rows);
    match lookup_profile(&rows, preferred) {
        Lookup::Found { identity, origin } => {
            let now = sdk::now();
            let bytes = snapshot_bytes(&identity, &rows, &origin, "web", now)?;
            let mut files = Vec::new();
            push_file(&mut files, SNAPSHOT_FILE, &bytes);
            let account = json!({
                "uid": identity["uid"],
                "suggestedName": identity["suggestedName"],
                "detail": identity["detail"],
                "avatarUrl": identity["avatarUrl"],
            });
            let next = json!({
                "flow": flow,
                "phase": "done",
                "until": state["until"],
                "account": account,
                "files": files,
            });
            write_state(&next)?;
            Ok(visible(&next))
        }
        Lookup::Unauthorized => Ok(pending_json(
            "已读取到登录 Cookie，但 DuMate 还没有确认登录完成，请稍等几秒…",
        )),
        Lookup::Unavailable(message) => {
            let short: String = message.chars().take(80).collect();
            Ok(pending_json(&format!(
                "暂时无法连接 DuMate 服务校验登录状态，稍后自动重试：{short}"
            )))
        }
    }
}

pub fn cancel(params: &Value) -> Result<Value> {
    let flow = flow_param(params)?;
    let state = load_state()?;
    if state["flow"].as_str() == Some(flow.as_str()) {
        let next = json!({
            "flow": flow,
            "phase": "cancelled",
            "until": state["until"],
        });
        write_state(&next)?;
    }
    Ok(json!({ "cancelled": true }))
}