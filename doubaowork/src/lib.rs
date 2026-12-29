//! 豆包工作（Doubao / `com.bot.pc.doubao`）SwitchDock 账号切换插件。
//!
//! * 捕获：**不退出**正在运行的豆包工作，只读 `Default/Cookies`（Chromium v10 解密）
//!   和 `Default/Local Storage/leveldb`，再用豆包官方账号接口核对当前身份；
//! * 切换：退出（仅当不在豆包工作内部发起时）→ 用本机钥匙串密钥重新加密写入 Cookies，
//!   还原 Local Storage → 重新启动客户端；
//! * 防自杀：切换前通过基座的通用 `process.ancestors` 检查当前宿主是否运行在
//!   豆包工作进程树里；如果是（例如用户在豆包工作内让智能体调用切换），直接拒绝且
//!   不改动任何文件，避免退出客户端时把正在执行的会话一起杀掉；
//! * 导入：支持 Agent2API 导出的 `doubaowork` 账号 JSON（Cookie 数组 / Cookie 头）。

mod checkin;
mod cookies;
mod handoff;
mod import;
mod login;
mod quota;

use cookies::{Cookie, COOKIES_FILE};
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

pub const ID: &str = "doubaowork";
pub const LABEL: &str = "豆包工作";
pub const BUNDLE: &str = "com.bot.pc.doubao";
pub const IMPORT_FORMAT: &str = "agent2api-account";

pub const ROOT: &str = "~/Library/Application Support/Doubao";
pub const LOCAL_STORAGE_DIR: &str =
    "~/Library/Application Support/Doubao/Default/Local Storage/leveldb";
const SESSION_STORAGE_DIR: &str = "~/Library/Application Support/Doubao/Default/Session Storage";
/// 虚拟文件：保存解密后的 Cookie 快照 + 账号标识（不直接写到这个路径）。
const SESSION_FILE: &str = "~/.switchdock/doubaowork/session.json";

const IDENTITY_URL: &str = "https://www.doubao.com/passport/account/info/v2/?account_sdk_source=web&sdk_version=2.2.5&aid=582478&real_aid=582478&device_platform=web&samantha_web=1&use-olympus-account=1";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36";

const MAX_LOCAL_FILE_BYTES: usize = 24 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Profile {
    pub user: String,
    pub enterprise: String,
    pub name: String,
    pub email: String,
    pub avatar: String,
}

pub enum IdentityLookup {
    Found(Profile),
    Unauthorized,
    Unavailable(String),
}

fn meta() -> Value {
    json!({
        "id": ID,
        "label": LABEL,
        "order": 40,
        "client": { "bundleId": BUNDLE, "appName": LABEL },
        "capabilities": {
            "capture": true,
            "apply": true,
            "relaunch": true,
            "login": true,
            "quota": true,
            "checkin": true,
            "sessionHandoff": true,
            "imports": [IMPORT_FORMAT],
        },
        "quota": { "unit": "额度", "label": "可用额度" },
        "hint": "在豆包工作里登录要保存的账号，回到这里点「添加账号」粘贴 Cookie / 登录态 JSON，或选择「导入本机登录态」捕获当前账号（捕获只读取登录态，不会退出客户端）。切换账号时会退出并重新启动豆包工作；若从豆包工作内部的智能体会话发起切换，为防止中断正在执行的任务会拒绝退出。也支持导入 Agent2API 导出的账号 JSON、额度查询与每日签到（今日已签会自动跳过，需要人机验证时请在官方客户端完成）。支持「项目交接」：把本机项目工作目录、会话记忆与关键上下文整理成交接文件，并把提示词复制到剪贴板，切号后由目标账号的豆包阅读恢复。",
        "storage": [COOKIES_FILE, LOCAL_STORAGE_DIR, SESSION_FILE, import::IMPORT_FILE],
    })
}

fn short(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn clean_text(raw: &Value, limit: usize) -> String {
    let text = match raw {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    };
    if text.bytes().any(|b| b.is_ascii_control()) {
        return String::new();
    }
    short(&text, limit)
}

fn pick_text(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        let text = clean_text(&value[*key], 256);
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

fn profile_from_data(data: &Value) -> Option<Profile> {
    let user = pick_text(data, &["user_id_str", "user_id", "uid"]);
    if user.is_empty() {
        return None;
    }
    let enterprise = {
        let text = pick_text(data, &["passport_enterprise_user_type", "enterprise_type"]);
        if text.is_empty() { "0".to_string() } else { text }
    };
    let name = pick_text(data, &["name", "nickname"]);
    let email = pick_text(data, &["email"]);
    let avatar_raw = pick_text(data, &["avatar_url", "avatar"]);
    let avatar = if avatar_raw.starts_with("https://") || avatar_raw.starts_with("http://") {
        avatar_raw
    } else {
        String::new()
    };
    Some(Profile { user, enterprise, name, email, avatar })
}

fn identity_json(profile: &Profile) -> Value {
    let uid = format!("doubaowork-{}-{}", profile.user, profile.enterprise);
    let suggested = if profile.name.is_empty() {
        let tail: String = profile
            .user
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("豆包工作 · {tail}")
    } else {
        profile.name.clone()
    };
    let mut detail = vec![format!("UID {}", profile.user)];
    if !profile.email.is_empty() {
        detail.push(profile.email.clone());
    }
    if profile.enterprise != "0" && !profile.enterprise.is_empty() {
        detail.push("企业账号".to_string());
    }
    json!({
        "uid": uid,
        "suggestedName": suggested,
        "detail": detail.join(" · "),
        "avatarUrl": if profile.avatar.is_empty() { Value::Null } else { json!(profile.avatar) },
        "phone": Value::Null,
    })
}

fn fallback_identity(cookies: &[Cookie]) -> Value {
    use sha2::{Digest, Sha256};
    let token = cookies
        .iter()
        .find(|c| c.name == "sessionid" && !c.value.is_empty())
        .or_else(|| cookies.iter().find(|c| c.name == "sessionid_ss" && !c.value.is_empty()))
        .map(|c| c.value.as_str())
        .unwrap_or("doubaowork");
    let digest = Sha256::digest(token.as_bytes());
    let hex: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    json!({
        "uid": format!("doubaowork-session-{hex}"),
        "suggestedName": format!("豆包工作 · {hex}"),
        "detail": "已登录 · 暂时无法联网确认账号信息",
        "avatarUrl": Value::Null,
        "phone": Value::Null,
    })
}

/// 用 Cookie 调用豆包账号身份接口，核对当前登录的账号。
pub fn identity_lookup(cookies: &[Cookie]) -> IdentityLookup {
    let header = cookies::cookie_header(cookies);
    if header.is_empty() {
        return IdentityLookup::Unauthorized;
    }
    let headers = json!({
        "Cookie": header,
        "Origin": "https://www.doubao.com",
        "Referer": "https://www.doubao.com/chat/",
        "User-Agent": USER_AGENT,
        "Agw-Js-Conv": "str",
        "Accept": "application/json, text/plain, */*",
    });
    let (status, body) = match sdk::http_request_ex("GET", IDENTITY_URL, headers, None, Some(10_000)) {
        Ok(value) => value,
        Err(error) => return IdentityLookup::Unavailable(error.message),
    };
    if status == 401 || status == 403 {
        return IdentityLookup::Unauthorized;
    }
    if !(200..300).contains(&status) {
        return IdentityLookup::Unavailable(format!("HTTP {status}"));
    }
    let value: Value = match serde_json::from_str(&body) {
        Ok(value) => value,
        Err(_) => return IdentityLookup::Unavailable("账号身份接口返回的不是有效 JSON".to_string()),
    };
    if value
        .get("message")
        .is_some_and(|message| !message.is_null() && message != "success")
    {
        return IdentityLookup::Unauthorized;
    }
    for field in ["code", "error_code"] {
        if let Some(raw) = value.get(field).filter(|value| !value.is_null()) {
            let code = raw
                .as_i64()
                .or_else(|| raw.as_str().and_then(|s| s.parse::<i64>().ok()));
            if code.is_some_and(|code| code != 0) {
                return IdentityLookup::Unavailable(format!("账号身份接口返回错误码 {field}"));
            }
        }
    }
    if value.get("success") == Some(&Value::Bool(false))
        || value
            .get("error")
            .is_some_and(|error| !error.is_null() && error != &Value::Bool(false))
    {
        return IdentityLookup::Unavailable("账号身份接口返回失败".to_string());
    }
    match profile_from_data(&value["data"]) {
        Some(profile) => IdentityLookup::Found(profile),
        None => IdentityLookup::Unavailable("账号身份接口未返回有效账号信息".to_string()),
    }
}

// ─────────────────────────── 进程安全防护 ───────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostLocation {
    Outside,
    Inside,
    Unknown,
}

/// 当前 switchdock-host 进程是否运行在豆包工作的进程树里（例如从豆包工作里的
/// 智能体会话启动）。基座只提供通用祖先链，这里由插件判断自身客户端。
fn host_location() -> HostLocation {
    match sdk::process_ancestors() {
        Ok(ancestors) => {
            for process in ancestors {
                if process["bundleId"].as_str() == Some(BUNDLE) {
                    return HostLocation::Inside;
                }
                if process["bundlePath"]
                    .as_str()
                    .is_some_and(|path| path == "/Applications/Doubao.app" || path.ends_with("/Doubao.app"))
                {
                    return HostLocation::Inside;
                }
                if process["executable"].as_str().is_some_and(|executable| {
                    executable.contains("/Doubao.app/") || executable.ends_with("/Doubao.app")
                }) {
                    return HostLocation::Inside;
                }
            }
            HostLocation::Outside
        }
        Err(_) => HostLocation::Unknown,
    }
}

// ─────────────────────────── 快照文件工具 ───────────────────────────

fn push_file(files: &mut Vec<Value>, path: &str, bytes: &[u8]) {
    files.push(json!({
        "path": path,
        "encoding": "base64",
        "data": cookies::base64_encode(bytes),
        "mode": 384,
    }));
}

fn allowed_local_storage_name(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(LOCAL_STORAGE_DIR)?.strip_prefix('/')?;
    if rest.is_empty()
        || rest == "."
        || rest == ".."
        || rest == "LOCK"
        || rest.contains('/')
        || rest.contains('\\')
    {
        return None;
    }
    Some(rest)
}

fn allowed_path(path: &str) -> bool {
    path == SESSION_FILE || path == import::IMPORT_FILE || allowed_local_storage_name(path).is_some()
}

fn capture_local_storage() -> Result<Vec<Value>> {
    let mut files = Vec::new();
    if !sdk::fs_exists(LOCAL_STORAGE_DIR) {
        return Ok(files);
    }
    let mut entries = sdk::fs_list(LOCAL_STORAGE_DIR)?;
    entries.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    for entry in entries {
        let name = entry["name"].as_str().unwrap_or("");
        if name.is_empty() || name == "LOCK" || entry["isDir"].as_bool() == Some(true) {
            continue;
        }
        let path = format!("{LOCAL_STORAGE_DIR}/{name}");
        let Some(bytes) = sdk::fs_read_bytes(&path)? else { continue };
        // LevelDB 的 LOG / LOG.old 经常是 0 字节，跳过即可（空文件对恢复没有意义）。
        if bytes.is_empty() {
            continue;
        }
        if bytes.len() > MAX_LOCAL_FILE_BYTES {
            return Err(Error::coded(
                format!("豆包工作的 Local Storage 文件 {name} 过大，无法保存快照"),
                "snapshot_too_large",
            ));
        }
        push_file(&mut files, &path, &bytes);
    }
    Ok(files)
}

pub(crate) struct SessionPayload {
    pub(crate) cookies: Vec<Cookie>,
    pub(crate) imported: bool,
    pub(crate) uid: String,
}

fn parse_cookie_array(value: &Value) -> Result<Vec<Cookie>> {
    let rows = value
        .as_array()
        .ok_or_else(|| Error::coded("登录会话快照里缺少 Cookie 列表", "bad_snapshot"))?;
    let mut cookies = Vec::new();
    for row in rows {
        cookies.push(cookies::cookie_from_json(row).map_err(|error| {
            Error::coded(format!("登录会话快照里的 Cookie 无效：{}", error.message), "bad_snapshot")
        })?);
    }
    if cookies.is_empty() || !cookies::has_session(&cookies) {
        return Err(Error::coded(
            "登录会话快照里没有豆包工作的登录会话（sessionid）",
            "bad_snapshot",
        ));
    }
    Ok(cookies)
}

fn parse_session_bytes(bytes: &[u8], expected_import: bool) -> Result<SessionPayload> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| Error::coded("登录会话快照不是有效 JSON", "bad_snapshot"))?;
    let cookies = parse_cookie_array(&value["cookies"])?;
    let source = value["source"].as_str().unwrap_or("");
    let uid = value["uid"].as_str().unwrap_or("").to_string();
    Ok(SessionPayload {
        cookies,
        imported: expected_import || source == "agent2api",
        uid,
    })
}

/// 从 `checkin.claim` 等方法的 `files` 参数里取出登录会话（Cookie 快照）。
pub(crate) fn session_from_files(files: Option<&Vec<Value>>) -> Result<SessionPayload> {
    let Some(files) = files else {
        return Err(Error::coded("缺少豆包工作登录会话文件", "bad_snapshot"));
    };
    for file in files {
        let path = file["path"].as_str().unwrap_or("");
        if path != SESSION_FILE && path != import::IMPORT_FILE {
            continue;
        }
        let data = file["data"].as_str().unwrap_or("");
        if data.is_empty() {
            return Err(Error::coded("豆包工作登录会话文件内容为空", "bad_snapshot"));
        }
        let bytes = cookies::base64_decode(data)?;
        return parse_session_bytes(&bytes, path == import::IMPORT_FILE);
    }
    Err(Error::coded("快照里缺少豆包工作的登录会话文件（Cookies）", "bad_snapshot"))
}

// ─────────────────────────── provider.* ───────────────────────────

fn probe() -> Result<Value> {
    let installed = sdk::app_installed(BUNDLE);
    let running = sdk::app_running(BUNDLE);

    let (state, current) = match cookies::read_live_cookies() {
        Ok(cookies) if cookies::has_session(&cookies) => match identity_lookup(&cookies) {
            IdentityLookup::Found(profile) => ("signed_in", Some(identity_json(&profile))),
            IdentityLookup::Unauthorized => ("signed_out", None),
            IdentityLookup::Unavailable(_) => ("signed_in", Some(fallback_identity(&cookies))),
        },
        Ok(_) => ("signed_out", None),
        Err(error) if error.code.as_deref() == Some("keychain_unavailable") => (
            "signed_in",
            Some(json!({
                "uid": "doubaowork-session",
                "suggestedName": "豆包工作已登录账号",
                "detail": "已登录 · 无法读取钥匙串，暂不能确认账号信息",
                "avatarUrl": Value::Null,
            })),
        ),
        Err(error) if error.code.as_deref() == Some("signed_out") => ("signed_out", None),
        Err(_) => ("corrupt", None),
    };

    Ok(json!({
        "installed": installed,
        "running": running,
        "signedIn": state == "signed_in",
        "authState": state,
        "current": current,
        "client": { "bundleId": BUNDLE, "appName": LABEL },
        "checkedAt": sdk::now(),
    }))
}

/// 捕获当前豆包工作登录态。注意：**绝不退出客户端**（本插件可能正运行在豆包工作内部，
/// 且热读取 SQLite / leveldb 不需要退出应用）。
fn capture(_params: &Value) -> Result<Value> {
    if !sdk::app_installed(BUNDLE) {
        return Err(Error::coded("没有找到豆包工作客户端", "client_missing"));
    }
    let cookies = cookies::read_live_cookies().map_err(|error| {
        if error.code.as_deref() == Some("signed_out") {
            Error::coded("豆包工作还没有登录，请先在客户端登录", "signed_out")
        } else {
            error
        }
    })?;
    if !cookies::has_session(&cookies) {
        return Err(Error::coded(
            "豆包工作还没有登录，请先在客户端登录",
            "signed_out",
        ));
    }
    let account = match identity_lookup(&cookies) {
        IdentityLookup::Found(profile) => identity_json(&profile),
        IdentityLookup::Unauthorized => {
            return Err(Error::coded(
                "豆包工作的登录已过期，请先在客户端重新登录后再捕获",
                "signed_out",
            )
            .with_hint("在豆包工作客户端里重新登录要保存的账号，再回来点「捕获当前账号」。", None));
        }
        IdentityLookup::Unavailable(_) => fallback_identity(&cookies),
    };
    let mut files = Vec::new();
    let payload = json!({
        "version": 1,
        "source": "desktop",
        "uid": account["uid"],
        "name": account["suggestedName"],
        "cookies": cookies.iter().map(cookies::cookie_to_json).collect::<Vec<_>>(),
        "capturedAt": sdk::now(),
    });
    let bytes = serde_json::to_vec(&payload).map_err(|_| Error::new("会话快照序列化失败"))?;
    push_file(&mut files, SESSION_FILE, &bytes);
    files.extend(capture_local_storage()?);
    Ok(json!({
        "account": account,
        "files": files,
        "capturedAt": sdk::now(),
        "relaunched": false,
        "hotCaptured": true,
    }))
}

fn validate(snapshot: &Value) -> Result<Value> {
    let files = snapshot["files"].as_array().cloned().unwrap_or_default();
    let mut problems = Vec::new();
    let mut has_session = false;
    let mut has_import = false;
    let mut local_files = 0usize;
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        let data = file["data"].as_str().unwrap_or("");
        if data.is_empty() {
            // Local Storage 里的空 LOG 文件无害，忽略；会话文件为空才是问题。
            if allowed_local_storage_name(path).is_none() {
                problems.push(format!("快照文件内容为空：{path}"));
            }
            continue;
        }
        if path == SESSION_FILE || path == import::IMPORT_FILE {
            if (path == SESSION_FILE && has_session) || (path == import::IMPORT_FILE && has_import) {
                problems.push("快照里包含重复的登录会话文件".to_string());
                continue;
            }
            match cookies::base64_decode(data)
                .and_then(|bytes| parse_session_bytes(&bytes, path == import::IMPORT_FILE))
            {
                Ok(payload) => {
                    if payload.imported && path == SESSION_FILE {
                        problems.push("登录会话快照来源与路径不匹配".to_string());
                    } else if path == import::IMPORT_FILE {
                        has_import = true;
                    } else {
                        has_session = true;
                    }
                }
                Err(error) => problems.push(format!("{}：{}", short(path, 48), error.message)),
            }
        } else if let Some(name) = allowed_local_storage_name(path) {
            if name.is_empty() {
                problems.push(format!("Local Storage 文件名无效：{path}"));
            } else {
                match cookies::base64_decode(data) {
                    Ok(bytes) if !bytes.is_empty() => local_files += 1,
                    Ok(_) => problems.push(format!("Local Storage 文件为空：{name}")),
                    Err(_) => problems.push(format!("Local Storage 文件不是有效 base64：{name}")),
                }
            }
        } else {
            problems.push(format!("包含不支持的快照路径：{path}"));
        }
    }
    if !has_session && !has_import {
        problems.push("缺少豆包工作的登录会话文件（Cookies）".to_string());
    }
    if has_session && has_import {
        problems.push("快照同时包含本机捕获会话与导入会话，无法确定使用哪一个".to_string());
    }
    let _ = local_files;
    Ok(json!({ "valid": problems.is_empty(), "problems": problems }))
}

/// 清空目录里的文件（保留 LevelDB 的 LOCK）；目录不存在时视为成功。
fn clear_dir_files(dir: &str, required: bool) -> Result<()> {
    if !sdk::fs_exists(dir) {
        return Ok(());
    }
    let entries = match sdk::fs_list(dir) {
        Ok(entries) => entries,
        Err(error) => {
            if required {
                return Err(error);
            }
            return Ok(());
        }
    };
    for entry in entries {
        let name = entry["name"].as_str().unwrap_or("");
        if name.is_empty() || name == "LOCK" || entry["isDir"].as_bool() == Some(true) {
            continue;
        }
        let _ = sdk::fs_remove(&format!("{dir}/{name}"));
    }
    Ok(())
}

fn apply(params: &Value) -> Result<Value> {
    let files = params["snapshot"]["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        return Err(Error::coded("凭证快照为空，无法切换", "bad_snapshot"));
    }

    // 先把快照完整解码并校验（不触碰客户端文件）。
    let mut session: Option<SessionPayload> = None;
    let mut local_files: Vec<(String, Vec<u8>, u32)> = Vec::new();
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        let data = file["data"].as_str().unwrap_or("");
        if data.is_empty() {
            if allowed_local_storage_name(path).is_some() {
                continue;
            }
            return Err(Error::coded("快照里的文件内容为空", "bad_snapshot"));
        }
        if !allowed_path(path) {
            return Err(Error::coded(
                format!("快照包含不支持的路径: {path}"),
                "bad_snapshot",
            ));
        }
        if path == SESSION_FILE || path == import::IMPORT_FILE {
            if session.is_some() {
                return Err(Error::coded("快照里只能包含一个登录会话文件", "bad_snapshot"));
            }
            let bytes = cookies::base64_decode(data)?;
            session = Some(parse_session_bytes(&bytes, path == import::IMPORT_FILE)?);
        } else if let Some(name) = allowed_local_storage_name(path) {
            let bytes = cookies::base64_decode(data)?;
            if bytes.is_empty() {
                return Err(Error::coded("快照里的 Local Storage 文件为空", "bad_snapshot"));
            }
            if bytes.len() > MAX_LOCAL_FILE_BYTES {
                return Err(Error::coded(
                    format!("快照里的 Local Storage 文件 {name} 过大"),
                    "bad_snapshot",
                ));
            }
            let mode = file["mode"].as_u64().unwrap_or(0o600) as u32;
            local_files.push((name.to_string(), bytes, mode));
        }
    }
    let session = session.ok_or_else(|| {
        Error::coded("快照里缺少豆包工作的登录会话文件（Cookies）", "bad_snapshot")
    })?;
    let cookies = &session.cookies;
    if cookies.is_empty() || !cookies::has_session(cookies) {
        return Err(Error::coded("快照里没有可用的豆包工作登录 Cookie", "bad_snapshot"));
    }

    let was_running = sdk::app_running(BUNDLE);
    let location = if was_running { host_location() } else { HostLocation::Outside };
    let dry_run = params["dryRun"].as_bool().unwrap_or(false)
        || params["options"]["dryRun"].as_bool().unwrap_or(false);
    if dry_run {
        let would_refuse = was_running && location != HostLocation::Outside;
        return Ok(json!({
            "applied": false,
            "dryRun": true,
            "wasRunning": was_running,
            "insideClient": location == HostLocation::Inside,
            "locationKnown": location != HostLocation::Unknown,
            "wouldRefuse": would_refuse,
            "wouldQuit": was_running && location == HostLocation::Outside,
            "cookies": cookies.len(),
            "localStorageFiles": local_files.len(),
            "imported": session.imported,
            "uid": session.uid,
        }));
    }

    // 防自杀：如果 current host 运行在豆包工作进程树内，退出豆包工作 = 杀掉当前会话，
    // 必须在此直接拒绝，且不能写任何文件。
    if was_running {
        match location {
            HostLocation::Inside => {
                return Err(Error::coded(
                    "当前切换是在豆包工作内部发起的，直接退出豆包工作会中断正在执行的会话，已取消切换",
                    "would_kill_self",
                )
                .with_hint(
                    "请先手动退出豆包工作，或在独立的 SwitchDock 主窗口（不是豆包工作里的对话）里切换账号。",
                    None,
                ));
            }
            HostLocation::Unknown => {
                return Err(Error::coded(
                    "无法确认当前 SwitchDock 是否运行在豆包工作内部；为防止误退出正在执行的任务，已取消切换",
                    "self_kill_guard_unavailable",
                )
                .with_hint(
                    "请先手动退出豆包工作后再切换，或在确认不是从豆包工作启动的独立 SwitchDock 中操作。",
                    None,
                ));
            }
            HostLocation::Outside => {}
        }
        if sdk::app_quit(BUNDLE)? {
            return Err(Error::coded(
                "豆包工作没有响应退出请求，请手动退出客户端后重试",
                "client_busy",
            ));
        }
    }

    // 写入 Cookie 与 Local Storage；任何一步失败都尽量把客户端恢复启动，避免用户没窗口。
    let write_result = (|| -> Result<()> {
        cookies::write_cookies_to_db(cookies)?;
        // 还原 Local Storage（导入账号没有 Local Storage 快照 → 清空，让客户端从新 Cookie 重建）。
        clear_dir_files(LOCAL_STORAGE_DIR, true)?;
        for (name, bytes, mode) in &local_files {
            let path = format!("{LOCAL_STORAGE_DIR}/{name}");
            sdk::fs_write_bytes(&path, bytes, Some(*mode))?;
        }
        // 清掉 Session Storage，避免上一个账号的会话级缓存串号。
        let _ = clear_dir_files(SESSION_STORAGE_DIR, false);
        Ok(())
    })();
    if let Err(error) = write_result {
        if was_running {
            let _ = sdk::app_launch(BUNDLE);
        }
        return Err(error);
    }

    let launched = sdk::app_launch(BUNDLE).unwrap_or(false);
    Ok(json!({
        "applied": true,
        "wasRunning": was_running,
        "launched": launched,
        "appliedAt": sdk::now(),
        "cookies": cookies.len(),
        "localStorageFiles": local_files.len(),
        "imported": session.imported,
    }))
}

/// 诊断（不含 Cookie / 令牌明文）：用于冒烟验证读取、钥匙串与进程祖先检测。
fn debug_state() -> Value {
    let mut out = json!({});
    match sdk::process_ancestors() {
        Ok(ancestors) => {
            let summarized: Vec<Value> = ancestors
                .iter()
                .map(|p| {
                    json!({
                        "pid": p["pid"],
                        "executable": p["executable"],
                        "bundlePath": p["bundlePath"],
                        "bundleId": p["bundleId"],
                    })
                })
                .collect();
            out["ancestors"] = json!(summarized);
            out["location"] = match host_location() {
                HostLocation::Outside => json!("outside"),
                HostLocation::Inside => json!("inside"),
                HostLocation::Unknown => json!("unknown"),
            };
        }
        Err(error) => {
            out["process_error"] = json!(format!("{:?} {}", error.code, error.message));
            out["location"] = json!("unknown");
        }
    }
    out["cookies_file_exists"] = json!(sdk::fs_exists(COOKIES_FILE));
    out["local_storage_exists"] = json!(sdk::fs_exists(LOCAL_STORAGE_DIR));
    out["keychain_services"] = json!(cookies::keychain_passwords().len());
    match cookies::read_live_cookies() {
        Ok(cookies) => {
            out["cookies"] = json!(cookies.len());
            out["has_session"] = json!(cookies::has_session(&cookies));
            out["hosts"] = json!(cookies
                .iter()
                .map(|c| c.host.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>());
        }
        Err(error) => out["cookie_error"] = json!(format!("{:?} {}", error.code, error.message)),
    }
    match capture_local_storage() {
        Ok(files) => {
            out["local_storage_files"] = json!(files.len());
            out["local_storage_bytes"] = json!(files
                .iter()
                .filter_map(|f| f["data"].as_str().map(|s| s.len()))
                .sum::<usize>());
        }
        Err(error) => out["local_storage_error"] = json!(format!("{:?} {}", error.code, error.message)),
    }
    out
}

fn handle(method: &str, params: Value) -> Result<Value> {
    match method {
        "debug.state" => Ok(debug_state()),
        "init" | "provider.info" => Ok(meta()),
        "ping" => Ok(json!(true)),
        "provider.probe" => probe(),
        "provider.capture" => capture(&params),
        "provider.validate" => validate(&params["snapshot"]),
        "provider.apply" => apply(&params),
        "account.import" => import::account_import(&params),
        "login.methods" => Ok(login::methods()),
        "quota.query" => quota::query(&params),
        "checkin.claim" => checkin::claim(&params),
        "sessions.handoff.list" => handoff::list_projects(&params),
        "sessions.handoff.export" => handoff::export_handoff(&params),
        other => Err(Error::coded(
            format!("豆包工作插件不支持此操作: {other}"),
            "unsupported",
        )),
    }
}

sdk::export_provider!(handle);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_uid_and_detail() {
        let data = json!({
            "user_id_str": "123456789",
            "passport_enterprise_user_type": "2",
            "name": "测试账号",
            "email": "a@example.com",
            "avatar_url": "https://example.com/a.png",
        });
        let profile = profile_from_data(&data).unwrap();
        let identity = identity_json(&profile);
        assert_eq!(identity["uid"], "doubaowork-123456789-2");
        assert_eq!(identity["suggestedName"], "测试账号");
        assert!(identity["detail"].as_str().unwrap().contains("企业账号"));
    }

    #[test]
    fn parse_session_requires_session_cookie() {
        let payload = json!({
            "version": 1,
            "cookies": [
                { "host": ".doubao.com", "name": "uid_tt", "value": "x", "path": "/" }
            ],
        });
        let bytes = serde_json::to_vec(&payload).unwrap();
        let error = parse_session_bytes(&bytes, false).err().unwrap();
        assert_eq!(error.code.as_deref(), Some("bad_snapshot"));
    }

    #[test]
    fn parse_session_accepts_session_cookie() {
        let payload = json!({
            "version": 1,
            "cookies": [
                { "host": ".doubao.com", "name": "sessionid", "value": "abc123", "path": "/" }
            ],
        });
        let bytes = serde_json::to_vec(&payload).unwrap();
        let parsed = parse_session_bytes(&bytes, true).unwrap();
        assert!(parsed.imported);
        assert_eq!(parsed.cookies.len(), 1);
    }

    #[test]
    fn local_storage_path_rules() {
        assert_eq!(
            allowed_local_storage_name(&format!("{LOCAL_STORAGE_DIR}/000083.ldb")),
            Some("000083.ldb")
        );
        assert!(allowed_local_storage_name(&format!("{LOCAL_STORAGE_DIR}/LOCK")).is_none());
        assert!(allowed_local_storage_name(&format!("{LOCAL_STORAGE_DIR}/../x")).is_none());
        assert!(allowed_local_storage_name(&format!("{LOCAL_STORAGE_DIR}/a/b")).is_none());
    }
}
