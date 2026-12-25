//! WorkBuddy 国际版内置模型列表（只读检测，仅供后续反代功能使用）。
//!
//! - `models.list`：返回 Agent2API 记录的国际版内置兜底清单（只有 `auto`，不联网）。
//! - `models.refresh`：用账号快照凭证调官方 `GET https://www.workbuddy.ai/v3/config`，
//!   按 Agent2API 的口径过滤（排除补全/改写/内部小模型，保留 `maxOutputTokens >= 16000`
//!   的对话模型，以及带图片标签的图片模型）；失败时保留内置兜底清单并在 `message` 里说明原因。
//!
//! 全程只读：不退出客户端、不切换账号、不写任何客户端文件。

use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

use crate::quota::{self, Auth};

const ORIGIN: &str = "https://www.workbuddy.ai";
const DOMAIN: &str = "www.workbuddy.ai";
const CATALOG_PATH: &str = "/v3/config";
const BEARER_UA: &str = "workbuddy-ai/5.8.4 WorkBuddy/5.8.4 CLI/2.161.0";
const WEB_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Safari/537.36";

/// 非对话模型的排除前缀（与 Agent2API workbuddy-intl 插件口径一致）。
const EXCLUDE_PREFIXES: &[&str] = &[
    "completion-",
    "codewise-",
    "hunyuan-image",
    "hunyuan-3b",
    "hunyuan-7b",
    "deepseek-r1-0528",
    "deepseek-v3-0324",
    "kimi-k2-instruct",
    "default-1.",
];

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|v| v != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn is_chat_model(row: &Value) -> bool {
    let Some(id) = row["id"].as_str() else { return false };
    if EXCLUDE_PREFIXES.iter().any(|prefix| id.starts_with(prefix)) {
        return false;
    }
    if row.get("supportsExtra").is_some_and(truthy) {
        return false;
    }
    row["maxOutputTokens"]
        .as_f64()
        .is_some_and(|max| max >= 16_000.0)
}

fn text(row: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| row.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

fn positive_int(row: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|key| {
        row.get(*key)
            .and_then(Value::as_i64)
            .filter(|n| *n > 0 && *n <= 100_000_000)
    })
}

fn image_kind(row: &Value) -> Option<&'static str> {
    let tags: Vec<String> = row["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|tag| tag.trim().to_ascii_lowercase())
        .collect();
    let has = |wanted: &str| tags.iter().any(|tag| tag == wanted);
    if has("text-to-image") || has("image-to-image") {
        Some("image")
    } else if has("text-to-video") || has("image-to-video") {
        Some("video")
    } else {
        None
    }
}

/// 国际版内置兜底只保留 `auto`（Agent2API 口径：国际版不共用国内的静态大清单）。
fn builtin() -> Vec<Value> {
    vec![json!({
        "id": "auto", "name": "Auto", "kind": "chat", "visible": true,
        "supportsToolCall": true, "supportsImages": true,
        "contextWindow": 168_000, "maxOutputTokens": 32_000,
    })]
}

fn cli_picker(payload: &Value) -> Option<Vec<String>> {
    let data = payload.get("data").unwrap_or(payload);
    let agents = &data["agents"];
    let cli = agents
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == "cli"))
        .or_else(|| agents.get("cli"))?;
    let models = cli["models"].as_array()?;
    let ids: Vec<String> = models
        .iter()
        .filter_map(Value::as_str)
        .map(|id| id.trim().to_ascii_lowercase())
        .filter(|id| !id.is_empty())
        .collect();
    if ids.is_empty() { None } else { Some(ids) }
}

fn parse_catalog(payload: &Value) -> Result<Vec<Value>> {
    let data = payload.get("data").unwrap_or(payload);
    let rows = data["models"]
        .as_array()
        .ok_or_else(|| Error::coded("WorkBuddy 国际版模型目录缺少 models 数组", "workbuddy_bad_catalog"))?;
    let picker = cli_picker(payload);
    let mut models: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for row in rows {
        if !row.is_object() || row["disabled"] == true {
            continue;
        }
        let id = text(row, &["id"]);
        if id.is_empty() || id.len() > 256 {
            continue;
        }
        let lower = id.to_ascii_lowercase();
        if seen.contains(&lower) {
            continue;
        }
        let kind = image_kind(row);
        if kind == Some("video") {
            continue;
        }
        if kind.is_none() && !is_chat_model(row) {
            continue;
        }
        let name = text(row, &["name"]);
        let visible = match &picker {
            Some(picker) => picker.contains(&lower),
            None => true,
        };
        let mut model = json!({
            "id": id,
            "name": if name.is_empty() { id.clone() } else { name },
            "kind": kind.unwrap_or("chat"),
            "visible": visible,
            "supportsToolCall": row.get("supportsToolCall").and_then(Value::as_bool).unwrap_or(false),
            "supportsReasoning": row.get("supportsReasoning").and_then(Value::as_bool).unwrap_or(false),
            "supportsImages": row.get("supportsImages").and_then(Value::as_bool).unwrap_or(false),
        });
        if let Some(context) = positive_int(row, &["maxInputTokens", "contextWindow"]) {
            model["contextWindow"] = json!(context);
        }
        if let Some(output) = positive_int(row, &["maxOutputTokens"]) {
            model["maxOutputTokens"] = json!(output);
        }
        let credits = text(row, &["credits"]);
        if !credits.is_empty() {
            model["credits"] = json!(credits);
        }
        seen.push(lower);
        models.push(model);
    }
    if picker.is_some() {
        models.sort_by_key(|model| if model["visible"] == true { 0 } else { 1 });
    }
    Ok(models)
}

fn get_catalog(auth: &Auth) -> Result<Value> {
    let headers = match auth {
        Auth::Cookie(cookie) => json!({
            "Accept": "application/json, text/plain, */*",
            "Accept-Language": "en-US,en;q=0.9",
            "X-Requested-With": "XMLHttpRequest",
            "X-Product": "SaaS",
            "X-Domain": DOMAIN,
            "X-Client-Platform": "web",
            "User-Agent": WEB_UA,
            "Origin": ORIGIN,
            "Referer": format!("{ORIGIN}/"),
            "Cookie": cookie,
        }),
        Auth::Bearer { token, uid, enterprise_id, department, .. } => {
            let mut headers = json!({
                "Accept": "application/json, text/plain, */*",
                "Accept-Language": "en",
                "X-Requested-With": "XMLHttpRequest",
                "X-Product": "SaaS",
                "Authorization": format!("Bearer {token}"),
                "X-User-Id": uid,
                "X-Domain": DOMAIN,
                "User-Agent": BEARER_UA,
                "Origin": ORIGIN,
                "Referer": format!("{ORIGIN}/"),
            });
            if !enterprise_id.is_empty() {
                headers["X-Enterprise-Id"] = json!(enterprise_id);
                headers["X-Tenant-Id"] = json!(enterprise_id);
            }
            if !department.is_empty() {
                headers["X-Department-Info"] = json!(department);
            }
            headers
        }
    };
    let (status, body) = sdk::http_request_ex(
        "GET",
        &format!("{ORIGIN}{CATALOG_PATH}"),
        headers,
        None,
        Some(20_000),
    )
    .map_err(|error| Error::coded(format!("读取 WorkBuddy 国际版模型目录失败：{}", error.message), "models_network"))?;
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if status == 401
        || status == 403
        || parsed.get("error").and_then(Value::as_str) == Some("invalid_token")
    {
        return Err(match auth {
            Auth::Bearer { .. } => quota::bearer_expired(),
            Auth::Cookie(_) => Error::coded(
                "WorkBuddy 国际版网页会话已失效，无法读取模型目录",
                "models_auth_expired",
            )
            .with_hint("重新在 WorkBuddy AI 客户端登录并捕获账号后再点「检测」。", None),
        });
    }
    if !(200..300).contains(&status) {
        return Err(Error::coded(
            format!("WorkBuddy 国际版模型目录接口返回 HTTP {status}"),
            "models_http",
        ));
    }
    if parsed.get("code").and_then(Value::as_i64).is_some_and(|code| code != 0) {
        let detail = text(&parsed, &["msg", "message"]);
        return Err(Error::coded(
            format!(
                "WorkBuddy 国际版模型目录返回错误：{}",
                if detail.is_empty() { "未知错误".to_string() } else { detail }
            ),
            "models_business",
        ));
    }
    Ok(parsed)
}

fn catalog(models: Vec<Value>, remote: bool, refreshed_at: i64) -> Value {
    json!({ "models": models, "meta": { "remote": remote, "refreshed_at": refreshed_at } })
}

fn fallback_with_message(message: String) -> Value {
    let models = builtin();
    let mut value = catalog(models, false, 0);
    value["refreshed"] = json!(false);
    value["count"] = json!(value["models"].as_array().map(Vec::len).unwrap_or(0));
    value["message"] = json!(message);
    value
}

pub fn list(_params: &Value) -> Result<Value> {
    let models = builtin();
    let count = models.len();
    Ok(json!({ "models": models, "meta": { "remote": false, "refreshed_at": 0 }, "count": count }))
}

pub fn refresh(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        return Ok(fallback_with_message(
            "还没有可用的 WorkBuddy 国际版账号快照，先显示内置兜底清单；添加账号后再点「检测」。".to_string(),
        ));
    }
    let now = sdk::now();
    let mut imported_state = crate::import::parse_snapshot(&files);
    let mut token_refreshed = false;
    let auth_mode = if let Some(mut current) = imported_state.clone() {
        if crate::token::needs_refresh(&current, now) {
            match crate::token::refresh(&current, now) {
                Ok(next) => {
                    current = next;
                    imported_state = Some(current.clone());
                    token_refreshed = true;
                }
                Err(error) => return Ok(fallback_with_message(error.message)),
            }
        }
        let pseudo = json!({ "auth": { "expiresAt": current.expires_at }, "account": current.account });
        let who = crate::identity(&pseudo);
        let uid = who["uid"].as_str().unwrap_or("").to_string();
        if uid.is_empty() {
            return Ok(fallback_with_message("快照里没有 WorkBuddy 国际版账号 UID".to_string()));
        }
        quota::bearer_mode(&current.access_token, &current.account, uid)
    } else {
        let Some(auth_file) = files.iter().find(|f| {
            f["path"]
                .as_str()
                .is_some_and(|path| crate::canonical_path(path) == crate::AUTH_FILE)
        }) else {
            return Ok(fallback_with_message("这份账号快照里没有 WorkBuddy 国际版登录文件".to_string()));
        };
        let Some(auth_raw) = base64::engine::general_purpose::STANDARD
            .decode(auth_file["data"].as_str().unwrap_or(""))
            .ok()
        else {
            return Ok(fallback_with_message("快照里的登录文件不是有效 base64".to_string()));
        };
        let auth_text = match String::from_utf8(auth_raw) {
            Ok(text) => text,
            Err(_) => return Ok(fallback_with_message("WorkBuddy 国际版登录文件不是有效 UTF-8".to_string())),
        };
        let auth = match crate::parse_auth(&auth_text) {
            Ok(auth) => auth,
            Err(error) => return Ok(fallback_with_message(error.message)),
        };
        let who = crate::identity(&auth);
        let uid = who["uid"].as_str().unwrap_or("").to_string();
        let plain_token = auth["auth"]["accessToken"]
            .as_str()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string);
        if let Some(token) = plain_token {
            quota::bearer_mode(&token, &auth["account"], uid)
        } else {
            match quota::cookie_header(&files, now) {
                Ok(cookie) => Auth::Cookie(cookie),
                Err(error) => return Ok(fallback_with_message(error.message)),
            }
        }
    };

    let payload = match get_catalog(&auth_mode) {
        Ok(payload) => payload,
        Err(error) => return Ok(fallback_with_message(error.message)),
    };
    match parse_catalog(&payload) {
        Ok(models) => {
            let count = models.len();
            let mut value = catalog(models, true, now);
            value["refreshed"] = json!(true);
            value["count"] = json!(count);
            if token_refreshed {
                if let Some(current) = imported_state.as_ref() {
                    value["snapshotUpdate"] =
                        crate::import::snapshot_update(&files, current, now);
                }
            }
            Ok(value)
        }
        Err(error) => Ok(fallback_with_message(error.message)),
    }
}