//! 小浣熊添加账号：官方网页登录（手动回填回调链接）。
//!
//! 流程与 Agent2API 小浣熊插件的外部网页登录一致：
//! 1. `login.start` 生成 `state=flow` 与回环回调地址，返回 `/authorize` 授权链接；
//! 2. 用户在系统浏览器完成官方登录；服务端会重定向到 `http://127.0.0.1:PORT/...?...`
//!    （本机没有监听，所以浏览器显示无法访问，但地址栏里带着 `code` 与 `state`）；
//! 3. 基座把用户粘贴的完整回调链接交给 `login.callback`，本插件校验 `state`/`code` 后
//!    调 `/api/web/auth/v1/login_with_authorization_code` 换取令牌，再拉取账号资料生成快照。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

use crate::auth;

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

fn load_state() -> Result<Value> {
    match sdk::fs_read_text(auth::LOGIN_STATE_FILE)? {
        Some(text) => Ok(serde_json::from_str(&text).unwrap_or(Value::Null)),
        None => Ok(Value::Null),
    }
}

fn write_state(value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| Error::coded("登录状态无法写入", "login_state"))?;
    sdk::fs_write_bytes(auth::LOGIN_STATE_FILE, &bytes, Some(0o600))
}

fn failed_json(message: &str) -> Value {
    json!({ "state": "failed", "message": message })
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
        _ => json!({
            "state": "pending",
            "hint": "完成官方登录后，把浏览器地址栏里的完整链接粘贴到下方",
        }),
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
                "title": "网页登录",
                "subtitle": "打开小浣熊官方登录页；完成后复制回调地址粘贴回来",
                "action": "打开网页登录",
                "hint": "完成官方登录后，把浏览器地址栏里的完整链接粘贴回来",
            },
            {
                "index": 1,
                "type": "import",
                "title": "导入登录态 JSON",
                "subtitle": "粘贴小浣熊 auth.json 或 Agent2API 导出的账号 JSON",
                "action": "导入账号",
                "placeholder": "粘贴小浣熊 auth.json（含 access_token）或 Agent2API 导出的账号 JSON",
            },
            {
                "index": 2,
                "type": "desktop",
                "title": "导入本机登录态",
                "subtitle": "读取本机小浣熊客户端当前登录的账号",
                "action": "捕获当前账号",
            },
        ],
    })
}

pub fn start(params: &Value) -> Result<Value> {
    let method = text_of(params, "method");
    let index = params["methodIndex"].as_i64().or_else(|| params["methodIndex"].as_u64().map(|v| v as i64));
    let is_browser = match method.as_str() {
        "browser" | "web" | "oauth" | "0" => true,
        "import" | "api" | "desktop" => false,
        _ => index.unwrap_or(0) == 0,
    };
    if !is_browser {
        return Err(Error::coded(
            "该添加方式不需要启动网页登录",
            "login_method_unsupported",
        ));
    }

    let now = sdk::now();
    let supplied = text_of(params, "flow");
    let flow = if supplied.is_empty() {
        auth::random_flow()
    } else if supplied.len() <= 256 && !supplied.chars().any(char::is_control) {
        supplied
    } else {
        return Err(Error::coded("登录流程标识无效", "login_flow_invalid"));
    };

    let port = 50_000 + (now.rem_euclid(9_000));
    let callback = format!("http://127.0.0.1:{port}/api/session/login/remote-callback");
    let redirect = format!("{callback}?state={}", auth::percent_encode(&flow));
    let url = format!(
        "{}/authorize?login_source=web&appname={}&state={}&redirect={}",
        auth::ORIGIN,
        auth::percent_encode("办公小浣熊客户端"),
        auth::percent_encode(&flow),
        auth::percent_encode(&redirect),
    );
    let until = now.saturating_add(TTL_MS);
    let state = json!({
        "flow": flow,
        "phase": "waiting",
        "callback": callback,
        "until": until,
        "startedAt": now,
    });
    write_state(&state)?;

    let instructions = "在打开的官方页面完成登录。登录后浏览器会停在一个打不开的 127.0.0.1 页面（正常现象），请复制地址栏里的完整链接，回到这里粘贴并点「完成登录」。";
    Ok(json!({
        "flow": flow,
        "url": url,
        "pollIntervalMs": 2500,
        "instructions": instructions,
        "manualCallback": true,
        "callbackPlaceholder": "粘贴登录完成后地址栏里的完整链接",
        "allowedHosts": ["xiaohuanxiong.com"],
    }))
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
    Ok(visible(&state))
}

fn invalid_hint(message: &str) -> Value {
    json!({ "state": "pending", "hint": message })
}

fn parse_callback(state: &Value, flow: &str, raw: &str) -> std::result::Result<String, Value> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.len() > 8192
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid_hint("请粘贴完整的小浣熊登录回调地址（不要包含空格）"));
    }
    let callback = state["callback"].as_str().unwrap_or("");
    let Some((base, query)) = raw.split_once('?') else {
        return Err(invalid_hint("回调地址缺少参数，请复制登录完成后地址栏里的完整链接"));
    };
    if callback.is_empty() || base != callback || raw.contains('#') {
        return Err(invalid_hint("这不是本次小浣熊登录的回调地址，请重新复制地址栏里的完整链接"));
    }
    let mut fields: Vec<(String, String)> = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = auth::percent_decode(key);
        let value = auth::percent_decode(value);
        if key.is_empty() || value.len() > 8192 || value.chars().any(char::is_control) {
            return Err(invalid_hint("回调参数无效，请重新复制完整链接"));
        }
        if fields.iter().any(|(existing, _)| existing == &key) {
            return Err(invalid_hint("回调参数重复，请重新复制完整链接"));
        }
        fields.push((key, value));
    }
    let get = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    if get("state") != flow {
        return Err(invalid_hint("回调不属于当前登录流程，请重新复制完整链接"));
    }
    if !get("error").is_empty() {
        return Err(json!({ "state": "failed", "message": "小浣熊官方授权已取消" }));
    }
    let code = get("code");
    let authorization_code = get("authorization_code");
    if !code.is_empty() && !authorization_code.is_empty() {
        return Err(invalid_hint("回调里包含多个授权码，请重新复制完整链接"));
    }
    let code = if !code.is_empty() { code } else { authorization_code };
    if code.trim().is_empty() || code.len() > 4096 || code.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid_hint("回调里缺少授权码，请确认官方登录已经完成"));
    }
    Ok(code.to_string())
}

fn exchange(code: &str) -> Result<auth::AuthData> {
    let body = json!({ "authorization_code": code }).to_string();
    let (status, reply) = auth::api_raw(
        "POST",
        &format!("{}/login_with_authorization_code", auth::AUTH_API),
        "",
        "",
        Some(&body),
        20_000,
    )?;
    let code_value = auth::code_of(&reply).unwrap_or(if (200..300).contains(&status) { 0 } else { -1 });
    if code_value == 200_035 {
        return Err(Error::coded(
            "授权码已失效，请重新发起网页登录",
            "login_code_expired",
        ));
    }
    if !(200..300).contains(&status) || code_value != 0 {
        let detail = auth::text_of(&reply, &["message", "msg"]);
        let message = if detail.is_empty() {
            format!("小浣熊登录失败（HTTP {status}）")
        } else {
            format!("小浣熊登录失败：{}", detail.chars().take(120).collect::<String>())
        };
        return Err(Error::coded(message, "login_exchange_failed"));
    }
    let data = reply
        .get("data")
        .filter(|v| v.is_object())
        .cloned()
        .ok_or_else(|| Error::coded("小浣熊登录响应缺少令牌", "login_exchange_failed"))?;
    let now = sdk::now();
    auth::normalize_payload(&data, "web_login", now)
}

pub fn callback(params: &Value) -> Result<Value> {
    let flow = flow_param(params)?;
    let state = load_state()?;
    if state["flow"].as_str() != Some(flow.as_str()) {
        return Err(Error::coded(
            "登录流程不存在或已结束，请重新发起",
            "login_flow_not_found",
        ));
    }
    if state["phase"].as_str() != Some("waiting") {
        return poll(params);
    }
    if state["until"].as_i64().unwrap_or(0) <= sdk::now() {
        return fail_flow(&state, "登录已过期，请重新发起");
    }
    let raw = text_of(params, "url");
    let code = match parse_callback(&state, &flow, &raw) {
        Ok(code) => code,
        Err(value) => {
            if value["state"].as_str() == Some("failed") {
                let message = value["message"].as_str().unwrap_or("小浣熊官方授权已取消");
                return fail_flow(&state, message);
            }
            return Ok(value);
        }
    };

    // 先标记为 exchanging，避免重复回调并发换取同一个一次性授权码。
    let mut reserved = state.clone();
    reserved["phase"] = json!("exchanging");
    write_state(&reserved)?;
    let result = exchange(&code);
    let next = match result {
        Ok(auth) => {
            let now = sdk::now();
            match auth.files(now) {
                Ok(files) => json!({
                    "flow": flow,
                    "phase": "done",
                    "account": auth.identity(),
                    "files": files,
                    "until": state["until"],
                }),
                Err(error) => json!({
                    "flow": flow,
                    "phase": "failed",
                    "message": error.message,
                    "until": state["until"],
                }),
            }
        }
        Err(error) => {
            if error.code.as_deref() == Some("raccoon_network") {
                // 网络抖动时保留等待状态，允许用户重新提交同一个回调地址。
                write_state(&state)?;
                return Ok(invalid_hint("无法连接小浣熊服务，请检查网络后重新粘贴回调链接重试"));
            }
            json!({
                "flow": flow,
                "phase": "failed",
                "message": error.message,
                "until": state["until"],
            })
        }
    };
    write_state(&next)?;
    Ok(visible(&next))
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
    Ok(Value::Null)
}