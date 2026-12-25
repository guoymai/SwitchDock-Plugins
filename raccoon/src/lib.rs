//! 小浣熊（商汤办公小浣熊 / Raccoon，com.sensetime.desktop.raccoon）账号切换插件。
//!
//! 客户端当前版本（v1.3.7）把登录态保存在
//! `~/Library/Application Support/office-raccoon/agent/config/auth.json`，其中
//! `access_token`（IAM JWT）是权威凭据，`office_identity` 标识个人或企业身份。
//! 切换账号时退出客户端 → 原子写回目标账号的 auth.json → 重新启动客户端。
//!
//! 快照只保存一个虚拟文件 `switchdock-raccoon.json`（包含可重建 auth.json 的最小字段
//! 及账号显示信息），因此不依赖本机路径或其它文件；也支持导入 Agent2API 导出的
//! raccoon 账号 JSON 与官方 auth.json。

mod auth;
mod checkin;
mod login;
mod models;
mod quota;

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

sdk::export_provider!(handle);

const PROFILE_CACHE_FILE: &str =
    "~/Library/Application Support/office-raccoon/.switchdock-profile-cache.json";

fn meta() -> Value {
    json!({
        "id": auth::ID,
        "label": "小浣熊",
        "order": 25,
        "client": { "bundleId": auth::BUNDLE, "appName": "商汤小浣熊" },
        "capabilities": {
            "capture": true,
            "apply": true,
            "relaunch": true,
            "quota": true,
            "checkin": true,
            "login": true,
            "models": true,
            "imports": [auth::IMPORT_FORMAT],
        },
        "hint": "在商汤小浣熊里登录要保存的账号，回到这里点「添加账号」→「导入本机登录态」；切换时会自动退出并重新启动小浣熊。也支持「网页登录」、导入 auth.json 或 Agent2API 导出的 raccoon 账号 JSON；额度显示当前可用积分与钱包分类。每日积分可在切换坞内弹出阿里云安全验证由用户本人手动完成并自动领取；若验证码服务不可用则提示打开客户端领取。",
        "storage": [auth::AUTH_FILE, auth::SNAPSHOT_FILE],
    })
}

fn token_tail(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    let start = chars.len().saturating_sub(16);
    chars[start..].iter().collect()
}

fn read_profile_cache() -> Value {
    sdk::fs_read_text(PROFILE_CACHE_FILE)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null)
}

fn write_profile_cache(auth_data: &auth::AuthData) {
    let cache = json!({
        "tokenTail": token_tail(&auth_data.access_token),
        "userId": auth_data.user_id,
        "name": auth_data.name,
        "phone": auth_data.phone,
        "officeIdentity": auth_data.org(),
        "officeOrgName": auth_data.office_org_name,
        "officeOrgRole": auth_data.office_org_role,
        "expiresAt": auth_data.expires_at,
        "updatedAt": sdk::now(),
    });
    if let Ok(bytes) = serde_json::to_vec(&cache) {
        let _ = sdk::fs_write_bytes(PROFILE_CACHE_FILE, &bytes, Some(0o600));
    }
}

fn cached_auth_for(auth_data: &auth::AuthData) -> Option<auth::AuthData> {
    let cache = read_profile_cache();
    if cache["tokenTail"].as_str() != Some(token_tail(&auth_data.access_token).as_str()) {
        return None;
    }
    let mut next = auth_data.clone();
    if let Some(uid) = cache["userId"].as_str().filter(|v| !v.is_empty()) {
        next.user_id = uid.to_string();
    }
    if let Some(name) = cache["name"].as_str().filter(|v| !v.is_empty()) {
        next.name = name.to_string();
    }
    if let Some(phone) = cache["phone"].as_str().filter(|v| !v.is_empty()) {
        next.phone = phone.to_string();
    }
    if let Some(exp) = cache["expiresAt"].as_i64().filter(|v| *v > 0) {
        next.expires_at = exp;
    }
    Some(next)
}

// ─────────────────────────── 本机状态 ───────────────────────────

fn probe() -> Result<Value> {
    let installed = sdk::app_installed(auth::BUNDLE);
    let running = sdk::app_running(auth::BUNDLE);
    let now = sdk::now();
    let (state, current) = match auth::read_current_auth_raw() {
        Ok(Some(raw)) => match auth::auth_from_local_file(&raw, now) {
            Ok(mut local) => {
                if local.expired(now) {
                    ("signed_out", None)
                } else {
                    match auth::enrich_with_profile(&mut local) {
                        Ok(()) => {
                            write_profile_cache(&local);
                            ("signed_in", Some(local.identity()))
                        }
                        Err(error) if error.code.as_deref() == Some("raccoon_auth_expired") => {
                            ("signed_out", None)
                        }
                        Err(_) => {
                            let fallback = cached_auth_for(&local).unwrap_or(local);
                            let mut identity = fallback.identity();
                            identity["detail"] = json!("小浣熊 · 已登录（暂时无法联网确认）");
                            ("signed_in", Some(identity))
                        }
                    }
                }
            }
            Err(error) if error.code.as_deref() == Some("raccoon_auth_expired") => {
                ("signed_out", None)
            }
            Err(_) => ("corrupt", None),
        },
        Ok(None) => ("signed_out", None),
        Err(_) => ("corrupt", None),
    };
    Ok(json!({
        "installed": installed,
        "running": running,
        "signedIn": state == "signed_in",
        "authState": state,
        "current": current,
        "client": { "bundleId": auth::BUNDLE, "appName": "商汤小浣熊" },
        "checkedAt": now,
    }))
}

fn existing_device_id(existing: &Value, user_id: &str) -> String {
    for item in existing.as_array().into_iter().flatten() {
        let same_uid = item["uid"].as_str() == Some(user_id)
            || item["files"]
                .as_array()
                .and_then(|files| auth::snapshot_from_files(files, 0).ok())
                .map(|snap| snap.user_id == user_id)
                .unwrap_or(false);
        if !same_uid {
            continue;
        }
        if let Some(files) = item["files"].as_array() {
            if let Ok(snap) = auth::snapshot_from_files(files, 0) {
                if !snap.device_id.is_empty() {
                    return snap.device_id;
                }
            }
        }
    }
    String::new()
}

fn capture(params: &Value) -> Result<Value> {
    if !sdk::app_installed(auth::BUNDLE) {
        return Err(Error::coded("没有找到商汤小浣熊客户端", "client_missing"));
    }
    let now = sdk::now();
    let raw = auth::read_current_auth_raw()?.ok_or_else(|| {
        Error::coded("小浣熊还没有登录，请先在客户端登录", "signed_out")
    })?;
    let mut data = auth::auth_from_local_file(&raw, now).map_err(|error| {
        if error.code.as_deref() == Some("raccoon_auth_expired") {
            auth::auth_expired_error()
        } else {
            error
        }
    })?;
    auth::enrich_with_profile(&mut data)?;
    // 重新捕获同一账号时沿用它在 vault 里已有的独立设备 ID，避免每次捕获都换设备。
    data.device_id = existing_device_id(&params["existingSnapshots"], &data.user_id);
    write_profile_cache(&data);
    let files = data.files(now)?;
    Ok(json!({
        "account": data.identity(),
        "files": files,
        "capturedAt": now,
        "relaunched": false,
    }))
}

fn validate(snapshot: &Value) -> Result<Value> {
    let files = snapshot["files"].as_array().cloned().unwrap_or_default();
    let mut problems: Vec<String> = Vec::new();
    let mut has_snapshot = false;
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        if path == auth::SNAPSHOT_FILE {
            has_snapshot = true;
            match auth::snapshot_from_files(std::slice::from_ref(file), sdk::now()) {
                Ok(data) => {
                    if data.access_token.is_empty() {
                        problems.push("小浣熊快照缺少 access_token".to_string());
                    }
                    if data.user_id.trim().is_empty() {
                        problems.push("小浣熊快照缺少账号用户 ID".to_string());
                    }
                }
                Err(error) => problems.push(error.message),
            }
        } else {
            problems.push(format!("包含未知路径：{path}"));
        }
    }
    if !has_snapshot {
        problems.push("缺少小浣熊登录凭据快照".to_string());
    }
    Ok(json!({ "valid": problems.is_empty(), "problems": problems }))
}

fn apply(params: &Value) -> Result<Value> {
    let files = params["snapshot"]["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        return Err(Error::coded("凭证快照为空，无法切换", "bad_snapshot"));
    }
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        if path != auth::SNAPSHOT_FILE {
            return Err(Error::coded(
                format!("快照包含不支持的路径: {path}"),
                "bad_snapshot",
            ));
        }
    }
    let now = sdk::now();
    let mut data = auth::snapshot_from_files(&files, now)?;

    // 联网核实一次令牌；401/403 直接拒绝切换，离线时沿用快照里的身份继续切换。
    match auth::enrich_with_profile(&mut data) {
        Ok(()) => write_profile_cache(&data),
        Err(error) if error.code.as_deref() == Some("raccoon_auth_expired") => {
            return Err(auth::auth_expired_error());
        }
        Err(_) => {}
    }

    // 小浣熊 IAM 服务端按「设备 ID」维持每个设备只保留一个活跃账号会话：
    // 同一设备上登录新账号会把前一个账号的会话踢下线（token 变成 401/200003）。
    // 所以给每个账号分配并记住独立的设备 ID，切换时连同 auth.json 一起写入客户端。
    if data.device_id.is_empty() {
        data.device_id = auth::generate_device_id(&data.access_token);
    }

    // 先完成 auth.json 序列化再退出客户端，缩短客户端被中断的时间。
    let mut bytes = serde_json::to_vec_pretty(&data.auth_file_value())
        .map_err(|_| Error::coded("小浣熊 auth.json 序列化失败", "auth_write"))?;
    bytes.push(b'\n');

    let was_running = sdk::app_running(auth::BUNDLE);
    if was_running && sdk::app_quit(auth::BUNDLE)? {
        return Err(Error::coded(
            "小浣熊没有响应退出请求，请手动退出客户端后重试",
            "client_busy",
        ));
    }
    auth::write_local_device_id(&data.device_id)?;
    auth::write_auth_file_atomic(&bytes)?;
    let launched = sdk::app_launch(auth::BUNDLE).unwrap_or(false);
    Ok(json!({
        "applied": true,
        "wasRunning": was_running,
        "launched": launched,
        "appliedAt": now,
        "deviceId": data.device_id,
        // 把首次生成的设备 ID 写回 vault 里的账号快照，后续切换直接复用。
        "snapshotUpdate": { "files": data.files(now)? },
    }))
}

fn handle(method: &str, params: Value) -> Result<Value> {
    match method {
        "init" | "provider.info" => Ok(meta()),
        "ping" => Ok(json!(true)),
        "provider.probe" => probe(),
        "provider.capture" => capture(&params),
        "provider.validate" => validate(&params["snapshot"]),
        "provider.apply" => apply(&params),
        "account.import" => auth::account_import(&params),
        "quota.query" => quota::query(&params),
        "checkin.claim" => checkin::claim(&params),
        "models.list" => models::list(&params),
        "models.refresh" => models::refresh(&params),
        "login.methods" => Ok(login::methods()),
        "login.start" => login::start(&params),
        "login.poll" => login::poll(&params),
        "login.callback" => login::callback(&params),
        "login.cancel" => login::cancel(&params),
        _ => Err(Error::unsupported()),
    }
}