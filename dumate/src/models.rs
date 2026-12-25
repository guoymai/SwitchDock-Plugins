//! DuMate 内置模型列表（只读检测，仅供后续反代功能使用）。
//!
//! 来源是 Agent2API duMate 插件记录的云端路由清单：参考项目记录 `/models` 404、
//! `/model/list` 400、`/gateway/v2/models` 404，尚未确认新版在线目录接口，
//! 因此这里不发起网络请求、不读写客户端文件，只返回这份参考清单。

use sdk::{json, Result, Value};
use switchdock_plugin_sdk as sdk;

fn rows() -> Vec<Value> {
    let mut rows: Vec<Value> = [
        ("model-text", "DuMate 默认文本档"),
        ("kimi-k31", "Kimi K3.1 Pro · DuMate 路由"),
        ("glm-53", "GLM 5.3 · DuMate 路由"),
        ("glm-53-flash", "GLM 5.3 Flash · DuMate 路由"),
        ("deepseek-v4-pro", "DeepSeek V4 Pro · DuMate 路由"),
        ("deepseek-v41-flash", "DeepSeek V4.1 Flash · DuMate 路由"),
        ("qwen38-flash", "Qwen 3.8 Flash · DuMate 路由"),
    ]
    .iter()
    .map(|(id, name)| {
        json!({
            "id": id, "name": name, "kind": "chat", "visible": true,
            "supportsToolCall": true, "supportsReasoning": true, "supportsImages": true,
        })
    })
    .collect();
    for row in &mut rows {
        if matches!(
            row["id"].as_str(),
            Some("model-text" | "deepseek-v41-flash")
        ) {
            row["contextWindow"] = json!(1_048_576);
            row["maxOutputTokens"] = json!(393_216);
        }
    }
    rows.push(json!({
        "id": "qianfan/qwen3.5-35b-a3b", "name": "Qwen 3.5 35B A3B · DuMate 千帆模式",
        "kind": "chat", "visible": true,
        "supportsToolCall": true, "supportsReasoning": true, "supportsImages": true,
        "contextWindow": 258_048, "maxOutputTokens": 65_536,
    }));
    rows.push(json!({
        "id": "dumate-image2.2", "name": "DuMate 文生图 2.2",
        "kind": "image", "visible": true,
        "supportsToolCall": false, "supportsReasoning": false, "supportsImages": false,
    }));
    rows
}

fn catalog() -> Value {
    let models = rows();
    json!({ "models": models, "meta": { "remote": false, "refreshed_at": 0 } })
}

pub fn list(_params: &Value) -> Result<Value> {
    let mut value = catalog();
    value["count"] = json!(value["models"].as_array().map(Vec::len).unwrap_or(0));
    Ok(value)
}

pub fn refresh(_params: &Value) -> Result<Value> {
    let mut result = catalog();
    result["refreshed"] = json!(false);
    result["count"] = json!(result["models"].as_array().map(Vec::len).unwrap_or(0));
    result["message"] = json!(
        "DuMate 目前使用参考项目记录的云端路由清单（未确认在线模型目录接口），未执行远程刷新；清单仅供后续反代参考。"
    );
    Ok(result)
}