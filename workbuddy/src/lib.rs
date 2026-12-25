//! WorkBuddy（com.tencent.workbuddy.mac）账号切换插件。
//!
//! 登录态位于 `~/.workbuddy/auth/workbuddy-desktop.info`（字段用本机密钥加密的
//! `$wbEncrypted` 信封，解密密钥由客户端/钥匙串保管，因此插件只做整文件搬运，
//! 不解析令牌本身）。同目录的 `.logged-out` 标记会让客户端忽略已保存的会话，
//! 所以写回快照后需要把它清掉。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

mod checkin;
mod import;
mod login;
mod models;
mod quota;
mod token;

sdk::export_provider!(handle);

pub const ID: &str = "workbuddy";
const BUNDLE: &str = "com.tencent.workbuddy.mac";
const AUTH_FILE: &str = "~/.workbuddy/auth/workbuddy-desktop.info";
const LOGOUT_MARKER: &str = "~/.workbuddy/auth/workbuddy-desktop.info.logged-out";
/// 快照里的虚拟路径：存的是捕获时从客户端 Electron 会话里提取的 workbuddy.cn 网页会话 Cookie，
/// 只用于查询模型额度，切换账号时不写回磁盘。
pub(crate) const WEB_SESSION_FILE: &str = "~/.workbuddy/auth/workbuddy-web-session.json";
/// WorkBuddy 桌面客户端 Electron 会话的 Cookie 数据库（明文存储 workbuddy.cn 的 session Cookie）。
const COOKIE_DB: &str = "~/.workbuddy/app/session/Cookies";
/// 客户端本机会话/项目数据库与侧栏缓存所在的数据目录。
const DATA_DIR: &str = "~/.workbuddy";

fn meta() -> Value {
    json!({
        "id": ID,
        "label": "WorkBuddy",
        "order": 10,
        "client": { "bundleId": BUNDLE, "appName": "WorkBuddy" },
        "capabilities": {
            "capture": true, "apply": true, "relaunch": true, "quota": true, "checkin": true,
            "sessionMigration": true, "sessionSharing": true, "login": true, "models": true,
            "imports": ["agent2api-account"],
        },
        "hint": "点右上角「添加账号」通过 WorkBuddy 官方网页登录，或导入登录态 JSON；也可以从更多菜单捕获当前登录的账号。切换时会自动退出并重新启动 WorkBuddy。",
        "storage": [AUTH_FILE, import::IMPORT_FILE, WEB_SESSION_FILE],
        "quota": { "unit": "积分", "label": "可用积分" }
    })
}

fn short(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

pub(crate) fn identity(auth: &Value) -> Value {
    let account = &auth["account"];
    let uid = account["uid"].as_str().unwrap_or("").trim().to_string();
    let uin = match &account["uin"] {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    };
    let login_method = account["loginMethod"].as_str().unwrap_or("").trim();
    let method_label = match login_method {
        "phone" => "手机号登录",
        "wechat" => "微信登录",
        "wecom" => "企业微信登录",
        "sso" => "企业 SSO 登录",
        "" => "",
        other => other,
    };
    // 昵称在写入时被客户端加密（$wbEncrypted），读不到明文时退回到 UID 短码。
    let nickname = account["nickname"].as_str().unwrap_or("").trim();
    let avatar = account["avatarUrl"].as_str().unwrap_or("").trim();
    let mut detail = Vec::new();
    if !uin.is_empty() {
        detail.push(format!("UIN {uin}"));
    }
    if !method_label.is_empty() {
        detail.push(method_label.to_string());
    }
    if !uid.is_empty() {
        detail.push(format!("UID {}", short(&uid, 8)));
    }
    let suggested = if !nickname.is_empty() {
        nickname.to_string()
    } else if !uid.is_empty() {
        format!("WorkBuddy · {}", short(&uid, 8))
    } else {
        "WorkBuddy 账号".to_string()
    };
    json!({
        "uid": uid,
        "suggestedName": suggested,
        "detail": detail.join(" · "),
        "avatarUrl": if avatar.is_empty() { Value::Null } else { json!(avatar) },
        "expiresAt": auth["auth"]["expiresAt"].as_i64(),
        "refreshExpiresAt": auth["auth"]["refreshExpiresAt"].as_i64(),
        "lastRefreshTime": auth["auth"]["lastRefreshTime"].as_i64(),
    })
}

pub(crate) fn parse_auth(text: &str) -> Result<Value> {
    serde_json::from_str::<Value>(text).map_err(|_| Error::coded("WorkBuddy 登录文件不是有效 JSON", "auth_corrupt"))
}

fn has_token(auth: &Value) -> bool {
    let token = &auth["auth"]["accessToken"];
    // 正常捕获到的是 `$wbEncrypted` 加密信封；导入的账号是明文字符串，客户端同样认。
    token.is_object() || token.as_str().is_some_and(|text| !text.trim().is_empty())
}

fn probe() -> Result<Value> {
    let installed = sdk::app_installed(BUNDLE);
    let running = sdk::app_running(BUNDLE);
    let logout_marker = sdk::fs_exists(LOGOUT_MARKER);
    let raw = sdk::fs_read_text(AUTH_FILE)?;

    let (state, current) = match raw {
        Some(text) if !logout_marker => match parse_auth(&text) {
            Ok(auth) if has_token(&auth) => ("signed_in", Some(identity(&auth))),
            Ok(_) => ("signed_out", None),
            Err(_) => ("corrupt", None),
        },
        Some(_) => ("signed_out", None),
        None => ("missing", None),
    };

    Ok(json!({
        "installed": installed,
        "running": running,
        "signedIn": state == "signed_in",
        "authState": state,
        "current": current,
        "client": { "bundleId": BUNDLE, "appName": "WorkBuddy" },
        "checkedAt": sdk::now(),
    }))
}

fn snapshot_uid(files: &[Value]) -> Option<String> {
    if let Some(imported) = import::parse_snapshot(files) {
        let pseudo = json!({ "account": imported.account });
        let uid = identity(&pseudo)["uid"].as_str().unwrap_or("").trim().to_string();
        if !uid.is_empty() {
            return Some(uid);
        }
    }
    let auth_file = files
        .iter()
        .find(|f| f["path"].as_str() == Some(AUTH_FILE))?;
    use base64::Engine as _;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(auth_file["data"].as_str().unwrap_or(""))
        .ok()?;
    let text = String::from_utf8(raw).ok()?;
    let auth = parse_auth(&text).ok()?;
    let uid = identity(&auth)["uid"].as_str().unwrap_or("").trim().to_string();
    (!uid.is_empty()).then_some(uid)
}

/// 捕获时保留同账号上一份快照里「只用于查额度」的文件：
/// - `switchdock-import.json`：Agent2API 导入的明文令牌（客户端加密后的登录文件无法解密，
///   丢了它这个账号就再也查不了额度）；
/// - `workbuddy-web-session.json`：只有当本次没有捕获到新的网页会话时才沿用旧的。
fn preserved_quota_files(existing_snapshots: &[Value], captured_uid: &str, fresh_web: bool) -> Vec<Value> {
    let mut kept = Vec::new();
    if captured_uid.is_empty() {
        return kept;
    }
    let Some(existing) = existing_snapshots.iter().find_map(|snapshot| {
        let files = snapshot["files"].as_array()?;
        let uid = snapshot["uid"].as_str().unwrap_or("").trim();
        if !uid.is_empty() && uid == captured_uid {
            return Some(files);
        }
        (snapshot_uid(files).as_deref() == Some(captured_uid)).then_some(files)
    }) else {
        return kept;
    };
    if let Some(file) = existing
        .iter()
        .find(|f| f["path"].as_str() == Some(import::IMPORT_FILE))
    {
        let data = file["data"].as_str().unwrap_or("");
        if !data.is_empty() && import::snapshot_is_valid(existing) {
            let mut copy = file.clone();
            copy["path"] = json!(import::IMPORT_FILE);
            kept.push(copy);
        }
    }
    if !fresh_web {
        if let Some(file) = existing
            .iter()
            .find(|f| f["path"].as_str() == Some(WEB_SESSION_FILE))
        {
            let data = file["data"].as_str().unwrap_or("");
            if !data.is_empty() && valid_web_session(data) {
                let mut copy = file.clone();
                copy["path"] = json!(WEB_SESSION_FILE);
                kept.push(copy);
            }
        }
    }
    kept
}

fn capture(params: &Value) -> Result<Value> {
    if !sdk::app_installed(BUNDLE) {
        return Err(Error::coded("没有找到 WorkBuddy 客户端", "client_missing"));
    }
    if sdk::fs_exists(LOGOUT_MARKER) {
        return Err(Error::coded(
            "WorkBuddy 当前是已退出登录状态，请先在客户端登录要保存的账号",
            "signed_out",
        ));
    }
    let raw = sdk::fs_read_bytes(AUTH_FILE)?
        .ok_or_else(|| Error::coded("WorkBuddy 还没有登录，请先在客户端登录", "signed_out"))?;
    let text = String::from_utf8(raw.clone())
        .map_err(|_| Error::coded("WorkBuddy 登录文件不是有效 UTF-8", "auth_corrupt"))?;
    let auth = parse_auth(&text)?;
    if !has_token(&auth) {
        return Err(Error::coded(
            "WorkBuddy 登录文件里没有访问令牌，请重新登录后再捕获",
            "signed_out",
        ));
    }
    let stay_closed = params["options"]["stayClosed"].as_bool().unwrap_or(false);
    // 客户端正在运行时，先退出再读，避免读到写了一半的令牌。
    let was_running = sdk::app_running(BUNDLE);
    if was_running && sdk::app_quit(BUNDLE)? {
        return Err(Error::coded(
            "WorkBuddy 没有响应退出请求，请手动退出客户端后重试",
            "client_busy",
        ));
    }
    // 退出过程中客户端可能刷新过令牌，退出后再读一次最新内容。
    let latest = sdk::fs_read_bytes(AUTH_FILE)?.unwrap_or(raw);
    let mut account = identity(&auth);
    if let Ok(latest_text) = std::str::from_utf8(&latest) {
        if let Ok(latest_auth) = parse_auth(latest_text) {
            if has_token(&latest_auth) {
                account = identity(&latest_auth);
            }
        }
    }
    let now = sdk::now();
    let web_session = capture_web_session(now);
    let relaunched = if was_running && !stay_closed {
        sdk::app_launch(BUNDLE).unwrap_or(false)
    } else {
        false
    };
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    let mut files = vec![json!({
        "path": AUTH_FILE,
        "encoding": "base64",
        "data": engine.encode(&latest),
        "mode": 384,
    })];
    if let Some(session) = &web_session {
        files.push(json!({
            "path": WEB_SESSION_FILE,
            "encoding": "base64",
            "data": engine.encode(session),
            "mode": 384,
        }));
    }
    // 基座会把该供应商已保存账号的快照放在 `existingSnapshots` 里；同账号已有的导入凭据 /
    // 网页会话只用于查额度，不能被这次捕获覆盖掉（否则切一次账号额度就没了）。
    let existing = params["existingSnapshots"].as_array().cloned().unwrap_or_default();
    let captured_uid = account["uid"].as_str().unwrap_or("").trim().to_string();
    files.extend(preserved_quota_files(&existing, &captured_uid, web_session.is_some()));
    Ok(json!({
        "account": account,
        "files": files,
        "hasWebSession": web_session.is_some(),
        "capturedAt": now,
        "relaunched": relaunched,
    }))
}

/// Chromium 的 WebKit 时间戳（1601 起的微秒）→ Unix 毫秒；≤0 视为会话 Cookie（无过期）。
fn chrome_time_ms(webkit_micros: i64) -> Option<i64> {
    if webkit_micros <= 0 {
        return None;
    }
    Some(webkit_micros / 1000 - 11_644_473_600_000)
}

/// 从客户端 Electron 会话的 Cookie 库里提取 workbuddy.cn 的网页会话 Cookie（明文 `value`）。
fn capture_web_session(now: i64) -> Option<Vec<u8>> {
    let sql = "select name, value, expires_utc, creation_utc from cookies \
               where host_key in ('www.workbuddy.cn', '.workbuddy.cn', 'workbuddy.cn') \
               and name in ('session', 'session_2') and length(value) > 0 order by name";
    let rows = sdk::sqlite_query(COOKIE_DB, sql).ok()?;
    let mut cookies = Vec::new();
    for row in rows {
        let name = row["name"].as_str().unwrap_or("").trim().to_string();
        let value = row["value"].as_str().unwrap_or("").trim().to_string();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        let mut cookie = json!({ "name": name, "value": value });
        if let Some(expires) = chrome_time_ms(row["expires_utc"].as_i64().unwrap_or(0)) {
            cookie["expiresAt"] = json!(expires);
        }
        if let Some(created) = chrome_time_ms(row["creation_utc"].as_i64().unwrap_or(0)) {
            cookie["createdAt"] = json!(created);
        }
        cookies.push(cookie);
    }
    if cookies.is_empty() {
        return None;
    }
    serde_json::to_vec(&json!({ "version": 1, "savedAt": now, "cookies": cookies })).ok()
}

fn validate(snapshot: &Value) -> Result<Value> {
    let files = snapshot["files"].as_array().cloned().unwrap_or_default();
    let mut problems = Vec::new();
    let mut has_auth = false;
    let mut has_import = false;
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        let data = file["data"].as_str().unwrap_or("");
        if path == AUTH_FILE {
            has_auth = true;
            if data.is_empty() {
                problems.push("登录文件内容为空".to_string());
            }
        } else if path == import::IMPORT_FILE {
            has_import = true;
            if data.is_empty() {
                problems.push("导入的账号资料为空".to_string());
            }
        } else if path == WEB_SESSION_FILE {
            if !valid_web_session(data) {
                problems.push("网页会话文件不是有效的 Cookie 快照".to_string());
            }
        } else {
            problems.push(format!("包含未知路径：{path}"));
        }
    }
    if has_import && !import::snapshot_is_valid(&files) {
        problems.push("导入的 WorkBuddy 账号资料不完整".to_string());
    }
    if !has_auth && !has_import {
        problems.push(format!("缺少登录文件 {AUTH_FILE}"));
    }
    Ok(json!({ "valid": problems.is_empty(), "problems": problems }))
}

fn valid_web_session(data: &str) -> bool {
    use base64::Engine as _;
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(data) else {
        return false;
    };
    let Ok(session) = serde_json::from_slice::<Value>(&raw) else {
        return false;
    };
    session["cookies"]
        .as_array()
        .is_some_and(|cookies| cookies.iter().any(|c| c["name"].as_str() == Some("session") && c["value"].as_str().is_some_and(|v| !v.is_empty())))
}

fn apply(params: &Value) -> Result<Value> {
    let snapshot = &params["snapshot"];
    let files = snapshot["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        return Err(Error::coded("凭证快照为空，无法切换", "bad_snapshot"));
    }
    // 先校验，再动客户端，避免写一半失败。
    let mut writes: Vec<(String, String, u32)> = Vec::new();
    let mut has_auth = false;
    let mut has_import = false;
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        let data = file["data"].as_str().unwrap_or("");
        if path == WEB_SESSION_FILE {
            // 网页会话 Cookie 只用于查额度，不写回客户端目录。
            continue;
        }
        if path == import::IMPORT_FILE {
            has_import = true;
            continue;
        }
        if path != AUTH_FILE {
            return Err(Error::coded(format!("快照包含不支持的路径: {path}"), "bad_snapshot"));
        }
        if data.is_empty() {
            return Err(Error::coded("快照里的登录文件为空", "bad_snapshot"));
        }
        has_auth = true;
        let mode = file["mode"].as_u64().unwrap_or(0o600) as u32;
        writes.push((path.to_string(), data.to_string(), mode));
    }
    let mut snapshot_update = Value::Null;
    if has_import && !has_auth {
        let imported = import::parse_snapshot(&files)
            .ok_or_else(|| Error::coded("导入的 WorkBuddy 账号资料不完整，请重新导入", "bad_snapshot"))?;
        let now = sdk::now();
        // 访问令牌已过期或临期：先用 refreshToken 自动续期，再写回客户端。
        let imported = if token::needs_refresh(&imported, now) {
            let next = token::refresh(&imported, now)?;
            snapshot_update = import::snapshot_update(&files, &next, now);
            next
        } else {
            imported
        };
        if imported.expires_at > 0 && imported.expires_at <= now {
            return Err(Error::coded(
                "导入的 WorkBuddy 账号登录已过期，请到 Agent2API 重新登录并导出后再导入",
                "workbuddy_import_expired",
            ));
        }
        use base64::Engine as _;
        let engine = base64::engine::general_purpose::STANDARD;
        let built = import::desktop_info_bytes(&imported);
        writes.push((AUTH_FILE.to_string(), engine.encode(&built), 0o600));
    }
    if writes.is_empty() {
        return Err(Error::coded("快照里缺少 WorkBuddy 登录文件", "bad_snapshot"));
    }
    let was_running = sdk::app_running(BUNDLE);
    if was_running && sdk::app_quit(BUNDLE)? {
        return Err(Error::coded(
            "WorkBuddy 没有响应退出请求，请手动退出客户端后重试",
            "client_busy",
        ));
    }
    // 去掉「已退出登录」标记，否则客户端会忽略刚写入的会话。
    sdk::fs_remove(LOGOUT_MARKER)?;
    for (path, data, mode) in &writes {
        sdk::host(
            "fs.write",
            json!({ "path": path, "encoding": "base64", "data": data, "mode": mode }),
        )?;
    }
    let shared = match params["uid"].as_str().map(str::trim).filter(|uid| !uid.is_empty()) {
        Some(uid) => match workbuddy_sessions::apply_shared(DATA_DIR, uid) {
            Ok(value) => value,
            Err(error) => {
                sdk::log("warn", &format!("切换时更新共享会话归属失败: {}", error.message));
                false
            }
        },
        None => false,
    };
    let launched = sdk::app_launch(BUNDLE).unwrap_or(false);
    Ok(json!({
        "applied": true,
        "wasRunning": was_running,
        "launched": launched,
        "appliedAt": sdk::now(),
        "snapshotUpdate": snapshot_update,
        "sessionShared": shared,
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
        "login.methods" => Ok(login::methods()),
        "login.start" => login::start(&params),
        "login.poll" => login::poll(&params),
        "login.cancel" => login::cancel(&params),
        "account.import" => import::account_import(&params),
        "quota.query" => quota::query(&params),
        "checkin.claim" => checkin::claim(&params),
        "models.list" => models::list(&params),
        "models.refresh" => models::refresh(&params),
        "sessions.summary" => workbuddy_sessions::summary(
            DATA_DIR,
            params["uid"].as_str().unwrap_or(""),
        ),
        "sessions.list" => workbuddy_sessions::list(
            DATA_DIR,
            params["uid"].as_str().unwrap_or(""),
        ),
        "sessions.migrate" => {
            let ids: Vec<String> = params["sessionIds"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let session_ids = params["sessionIds"].is_array().then_some(ids.as_slice());
            workbuddy_sessions::migrate(
                DATA_DIR,
                BUNDLE,
                "WorkBuddy ",
                params["fromUid"].as_str().unwrap_or(""),
                params["toUid"].as_str().unwrap_or(""),
                params["relaunch"].as_bool().unwrap_or(true),
                session_ids,
            )
        }
        "sessions.sharing.status" => workbuddy_sessions::sharing_status(DATA_DIR),
        "sessions.sharing.set" => workbuddy_sessions::set_sharing(
            DATA_DIR,
            BUNDLE,
            "WorkBuddy ",
            params["enabled"].as_bool().unwrap_or(false),
            params["uid"].as_str().unwrap_or(""),
        ),
        other => Err(Error::coded(
            format!("WorkBuddy 插件不支持此操作: {other}"),
            "unsupported",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    fn b64(value: &Value) -> String {
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(value).unwrap())
    }

    fn web_session_file() -> Value {
        json!({
            "path": WEB_SESSION_FILE,
            "encoding": "base64",
            "data": b64(&json!({ "version": 1, "cookies": [{ "name": "session", "value": "abc123" }] })),
            "mode": 384,
        })
    }

    fn import_file(uid: &str) -> Value {
        json!({
            "path": import::IMPORT_FILE,
            "encoding": "base64",
            "data": b64(&json!({
                "version": 1,
                "source": "agent2api",
                "accessToken": "header.payload.signature",
                "refreshToken": "header.payload.refresh",
                "expiresAt": 1_900_000_000_000i64,
                "refreshExpiresAt": 1_950_000_000_000i64,
                "account": { "uid": uid, "nickname": "Test" }
            })),
            "mode": 384,
        })
    }

    #[test]
    fn capture_preserves_import_credentials_for_same_account() {
        let existing = vec![json!({
            "uid": "uid-1",
            "files": [import_file("uid-1"), web_session_file()],
        })];
        let kept = preserved_quota_files(&existing, "uid-1", false);
        let paths: Vec<&str> = kept.iter().filter_map(|f| f["path"].as_str()).collect();
        assert_eq!(paths, vec![import::IMPORT_FILE, WEB_SESSION_FILE]);

        // 本次捕获到了新的网页会话时，不再保留旧网页会话，但导入令牌仍保留。
        let kept = preserved_quota_files(&existing, "uid-1", true);
        let paths: Vec<&str> = kept.iter().filter_map(|f| f["path"].as_str()).collect();
        assert_eq!(paths, vec![import::IMPORT_FILE]);

        // 其他账号的凭据不会串过来。
        assert!(preserved_quota_files(&existing, "uid-2", false).is_empty());
    }
}
