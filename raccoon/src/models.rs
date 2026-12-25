//! 小浣熊内置模型列表（只读检测，仅供后续反代功能使用）。
//!
//! - `models.list`：返回 Agent2API 记录的静态兜底清单（不联网、不读客户端）。
//! - `models.refresh`：用账号快照里的 `access_token` 调
//!   `GET https://xiaohuanxiong.com/api/web/llm/v2/model_catalog`
//!   （`data.categories[type=chat].models`），成功时返回官方目录并把 `meta.remote` 置为 `true`；
//!   失败（例如登录态已过期）时保留兜底清单，并在 `message` 里说明原因。
//!
//! 全部是只读检测：不退出客户端、不切换账号、不写任何客户端文件。

use sdk::{json, Result, Value};
use switchdock_plugin_sdk as sdk;

use crate::auth;

const CATALOG_PATH: &str = "/api/web/llm/v2/model_catalog";
const IMAGE_MODEL: &str = "raccoon-image";

fn reasoning_supported(model: &str) -> bool {
    let name = model.rsplit('/').next().unwrap_or(model).trim().to_ascii_lowercase();
    name == "sn-deepseek-v4-1-flash-1017"
        || ["sn-deepseek-", "deepseek-", "sn-doubao-", "doubao-"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || name.starts_with("sn-glm-5-3")
        || name.starts_with("sn-kimi-k3")
        || name.starts_with("sn-sensenova-")
        || name.starts_with("raccoon-")
}

fn image_model() -> Value {
    json!({
        "id": IMAGE_MODEL, "name": "Raccoon Image", "kind": "image", "visible": true,
        "supportsImages": true, "supportsToolCall": false, "supportsReasoning": false,
    })
}

/// Agent2API raccoon 插件记录的注册目录快照，只作冷启动兜底（不把限免写成永久倍率）。
fn fallback() -> Vec<Value> {
    let mut rows: Vec<Value> = [
        ("raccoon-8c4485", "Raccoon-Work", 1_000_000, 100_000, true, 1.0),
        ("raccoon-19b265", "Raccoon-Work-260817-A", 1_000_000, 100_000, false, 1.0),
        ("raccoon-405a1c", "Raccoon-Work-260817-B", 1_000_000, 100_000, false, 1.0),
        ("sn-sensenova-6-8-flash", "SenseNova-6.8-Flash", 256_000, 63_999, true, 0.5),
        ("sn-sensenova-6-8-flash-lite", "SenseNova-6.8-Flash-Lite", 256_000, 63_999, true, 0.5),
        ("sn-glm-5-3", "GLM-5-3", 1_000_000, 100_000, false, 0.75),
        ("sn-kimi-k3", "Kimi-K3", 1_000_000, 100_000, true, 1.0),
        ("sn-glm-5-3-flash", "GLM-5-3-Flash", 1_000_000, 100_000, true, 0.2),
        ("sn-deepseek-v4-1-flash-1017", "DeepSeek-V4.1-Flash-1017", 1_000_000, 100_000, true, 0.25),
    ]
    .iter()
    .map(|(id, name, context, output, vision, rate)| {
        let hidden = id.starts_with("raccoon-");
        json!({
            "id": id, "name": name, "kind": "chat", "visible": !hidden,
            "supportsToolCall": *id == "sn-glm-5-3",
            "supportsReasoning": reasoning_supported(id),
            "supportsImages": vision,
            "contextWindow": context, "maxOutputTokens": output,
            "credits": format_rate(*rate),
        })
    })
    .collect();
    rows.push(image_model());
    rows
}

fn format_rate(rate: f64) -> String {
    let text = format!("{rate:.2}");
    format!("x{} credits", text.trim_end_matches('0').trim_end_matches('.'))
}

fn text_of(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

fn number_of(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| match value.get(*key)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    })
    .filter(|value| value.is_finite())
}

fn positive_int(value: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_i64)
            .filter(|n| *n > 0)
            .or_else(|| {
                value
                    .get("params")
                    .and_then(|params| params.get(*key))
                    .and_then(Value::as_i64)
                    .filter(|n| *n > 0)
            })
            .filter(|n| *n <= 100_000_000)
    })
}

fn parse_entry(raw: &Value) -> Option<Value> {
    if !raw.is_object() {
        return None;
    }
    let id = ["name", "model_name"]
        .iter()
        .map(|key| text_of(raw, &[key]))
        .find(|name| !name.is_empty() && name.len() <= 512)?;
    let codename = text_of(raw, &["description"]);
    let display = text_of(raw, &["display_name"]);
    let name = if !display.is_empty() {
        display
    } else if !codename.is_empty() && codename.chars().count() <= 64 {
        codename
    } else {
        id.clone()
    };
    let tags: Vec<String> = raw["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|tag| tag.trim().to_ascii_lowercase())
        .filter(|tag| !tag.is_empty())
        .collect();
    let images = raw
        .get("supports_images")
        .or_else(|| raw.get("supportImage"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            tags.iter()
                .any(|tag| ["vision", "image", "image-understanding"].contains(&tag.as_str()))
        });
    let tools = raw
        .get("supports_tool_call")
        .or_else(|| raw.get("supportToolCall"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            ["glm-5.3", "sn-glm-5-3"]
                .iter()
                .any(|model| id.eq_ignore_ascii_case(model))
                || tags
                    .iter()
                    .any(|tag| ["function_call", "function-calling", "tool_call"].contains(&tag.as_str()))
        });
    let thinking = raw
        .get("supports_reasoning")
        .or_else(|| raw.get("supportThinking"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| reasoning_supported(&id));
    let base = number_of(raw, &["billing_multiplier"]).filter(|rate| *rate >= 0.0);
    let rate = number_of(raw, &["billing_effective_multiplier"])
        .filter(|rate| *rate >= 0.0)
        .or(base);
    let visible = raw.get("visible") != Some(&Value::Bool(false));
    let mut model = json!({
        "id": id, "name": name, "kind": "chat", "visible": visible,
        "supportsToolCall": tools, "supportsReasoning": thinking, "supportsImages": images,
    });
    if let Some(context) = positive_int(raw, &["context_window", "contextWindow"]) {
        model["contextWindow"] = json!(context);
    }
    if let Some(output) = positive_int(raw, &["max_tokens", "maxTokens"]) {
        model["maxOutputTokens"] = json!(output);
    }
    if let Some(rate) = rate {
        model["credits"] = json!(format_rate(rate));
    }
    Some(model)
}

/// 解析 `/model_catalog` 的 `data.categories`：只取 chat 分类，按 id 去重，末尾补图片模型。
fn parse_catalog(data: &Value) -> Result<Vec<Value>> {
    let categories = data["categories"]
        .as_array()
        .ok_or_else(|| sdk::Error::coded("小浣熊模型目录缺少 categories", "raccoon_bad_catalog"))?;
    let mut models: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for category in categories {
        if !category.is_object() {
            continue;
        }
        if category["type"]
            .as_str()
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("chat"))
        {
            continue;
        }
        for raw in category["models"].as_array().into_iter().flatten() {
            if let Some(model) = parse_entry(raw) {
                let id = model["id"].as_str().unwrap_or("").to_string();
                if !seen.iter().any(|existing| existing == &id) {
                    seen.push(id);
                    models.push(model);
                }
            }
        }
    }
    if !models.iter().any(|model| model["id"] == IMAGE_MODEL) {
        models.push(image_model());
    }
    Ok(models)
}

fn catalog(models: Vec<Value>, remote: bool, refreshed_at: i64) -> Value {
    json!({ "models": models, "meta": { "remote": remote, "refreshed_at": refreshed_at } })
}

fn fallback_with_message(message: String) -> Value {
    let models = fallback();
    let mut value = catalog(models, false, 0);
    value["refreshed"] = json!(false);
    value["count"] = json!(value["models"].as_array().map(Vec::len).unwrap_or(0));
    value["message"] = json!(message);
    value
}

pub fn list(_params: &Value) -> Result<Value> {
    let models = fallback();
    let count = models.len();
    Ok(json!({ "models": models, "meta": { "remote": false, "refreshed_at": 0 }, "count": count }))
}

pub fn refresh(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        return Ok(fallback_with_message(
            "还没有可用的小浣熊账号快照，先显示内置兜底清单；添加账号后再点「检测」。".to_string(),
        ));
    }
    let now = sdk::now();
    let session = match auth::snapshot_from_files(&files, now) {
        Ok(session) => session,
        Err(error) => return Ok(fallback_with_message(error.message)),
    };
    let data = match auth::api_checked(
        "GET",
        CATALOG_PATH,
        &session.access_token,
        session.org(),
        None,
        15_000,
    ) {
        Ok(data) => data,
        Err(error) => return Ok(fallback_with_message(error.message)),
    };
    match parse_catalog(&data) {
        Ok(models) => {
            let count = models.len();
            let mut value = catalog(models, true, now);
            value["refreshed"] = json!(true);
            value["count"] = json!(count);
            Ok(value)
        }
        Err(error) => Ok(fallback_with_message(error.message)),
    }
}