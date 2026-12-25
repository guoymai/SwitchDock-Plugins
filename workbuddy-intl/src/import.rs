//! 外部账号导入（Agent2API 导出的 WorkBuddy 国际版账号 JSON → 可切换的快照）。
//!
//! Agent2API 导出的国际版账号带明文 `accessToken` / `refreshToken`（国际站
//! `www.workbuddy.ai` 的 Bearer 令牌）。WorkBuddy AI 桌面端把令牌包成
//! `$wbEncrypted` 信封，但字段解码器同时兼容明文字符串：启动时读到明文令牌
//! 会照常登录，并在下一次刷新后自己重新加密写回。所以这里把导出的令牌 +
//! 最新账号资料拼成一份等价的 `workbuddy-desktop-ai.info` 存进虚拟快照。

use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

/// 快照里的虚拟路径：存的是导入的账号资料与明文令牌，切换时转换成
/// `workbuddy-desktop-ai.info` 写回，不直接落到这个路径。
pub const IMPORT_FILE: &str = "~/.workbuddy-ai/auth/switchdock-import-ai.json";
/// 旧版共享目录下的虚拟导入文件路径（兼容迁移前已保存的快照）。
pub const LEGACY_IMPORT_FILE: &str =
    "~/Library/Application Support/CodeBuddyExtension/Data/Public/auth/switchdock-import-ai.json";
pub const IMPORT_FORMAT: &str = "agent2api-account";
const ORIGIN: &str = "https://www.workbuddy.ai";
const ACCOUNTS_API: &str = "https://www.workbuddy.ai/v2/plugin/accounts";
const USER_AGENT: &str = "workbuddy-ai/5.8.4 WorkBuddy/5.8.4 CLI/2.161.0";
const DOMAIN: &str = "www.workbuddy.ai";

#[derive(Clone)]
pub struct ImportedAccount {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub refresh_expires_at: i64,
    pub account: Value,
}

pub enum VerifyError {
    Expired,
    Other,
}

fn is_encrypted_wrapper(value: &Value) -> bool {
    value.is_object() && value.get("$wbEncrypted").is_some()
}

fn path_get<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = root;
    for key in path {
        cur = cur.get(*key)?;
    }
    Some(cur)
}

/// 依次从若干子路径（如 `pluginSecret` / `auth.pluginSecret` / 顶层）读取文本字段。
/// 遇到客户端的 `$wbEncrypted` 信封时返回哨兵字符串，由调用方给出明确报错。
fn text_in(root: &Value, paths: &[&[&str]], keys: &[&str]) -> String {
    for path in paths {
        let Some(group) = path_get(root, path) else { continue };
        if path.is_empty() {
            continue;
        }
        for key in keys {
            if let Some(value) = group.get(*key) {
                if is_encrypted_wrapper(value) {
                    return String::from("\u{1}encrypted");
                }
                if let Some(text) = value.as_str() {
                    let text = text.trim();
                    if !text.is_empty() {
                        return text.to_string();
                    }
                }
            }
        }
    }
    if paths.iter().any(|path| path.is_empty()) {
        for key in keys {
            if let Some(value) = root.get(*key) {
                if is_encrypted_wrapper(value) {
                    return String::from("\u{1}encrypted");
                }
                if let Some(text) = value.as_str() {
                    let text = text.trim();
                    if !text.is_empty() {
                        return text.to_string();
                    }
                }
            }
        }
    }
    String::new()
}

fn int_in(root: &Value, paths: &[&[&str]], keys: &[&str]) -> Option<i64> {
    for path in paths {
        let Some(group) = path_get(root, path) else { continue };
        if path.is_empty() {
            continue;
        }
        for key in keys {
            if let Some(value) = group.get(*key).and_then(Value::as_i64) {
                if value > 0 {
                    return Some(value);
                }
            }
        }
    }
    if paths.iter().any(|path| path.is_empty()) {
        for key in keys {
            if let Some(value) = root.get(*key).and_then(Value::as_i64) {
                if value > 0 {
                    return Some(value);
                }
            }
        }
    }
    None
}

fn b64url_decode(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .ok()
}

pub(crate) fn jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let raw = b64url_decode(payload)?;
    serde_json::from_slice(&raw).ok()
}

fn clean_token(raw: &str, label: &str) -> Result<String> {
    let text = raw.trim();
    if text.is_empty()
        || text.len() > 32_768
        || !text.is_ascii()
        || text.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(Error::coded(
            format!("WorkBuddy 国际版导出里缺少有效的{label}"),
            "workbuddy_import_invalid",
        ));
    }
    Ok(text.to_string())
}

fn clean_optional_token(raw: &str, label: &str) -> Result<String> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    clean_token(text, label)
}

/// 导入导出里可能没有完整账号资料；用导出字段 + JWT claims 拼一份客户端能识别的资料。
fn fallback_profile(
    item: &Value,
    uid: &str,
    fallback_name: &str,
    claims: &Value,
) -> Value {
    let paths: &[&[&str]] = &[
        &["pluginSecret"],
        &["auth", "pluginSecret"],
        &["pluginSecret", "auth"],
        &["pluginSecret", "pluginPublic"],
        &["pluginPublic"],
        &["account"],
        &["data"],
    ];
    let nickname = {
        let value = fallback_name.trim();
        if !value.is_empty() {
            value.to_string()
        } else {
            let from_export = text_in(item, paths, &["nickname", "name"]);
            if !from_export.is_empty() && !from_export.starts_with('\u{1}') {
                from_export
            } else {
                claims["nickname"]
                    .as_str()
                    .or_else(|| claims["name"].as_str())
                    .or_else(|| claims["preferred_username"].as_str())
                    .or_else(|| claims["email"].as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string()
            }
        }
    };
    let email = {
        let value = text_in(item, paths, &["email"]);
        if value.starts_with('\u{1}') { String::new() } else { value }
    };
    let uin = {
        let value = text_in(item, paths, &["uin"]);
        if value.starts_with('\u{1}') { String::new() } else { value }
    };
    let account_type = {
        let value = text_in(item, paths, &["type"]);
        if value.is_empty() || value.starts_with('\u{1}') {
            "personal".to_string()
        } else {
            value
        }
    };
    let enterprise_id = {
        let value = text_in(item, paths, &["enterpriseId"]);
        if value.starts_with('\u{1}') { String::new() } else { value }
    };
    let enterprise_name = {
        let value = text_in(item, paths, &["enterpriseName"]);
        if value.starts_with('\u{1}') { String::new() } else { value }
    };
    let department = {
        let value = text_in(item, paths, &["departmentFullName"]);
        if value.starts_with('\u{1}') { String::new() } else { value }
    };
    let oneid = {
        let value = text_in(item, paths, &["oneidAccountId"]);
        if value.starts_with('\u{1}') { String::new() } else { value }
    };
    let idp = {
        let value = text_in(item, paths, &["idp"]);
        if value.starts_with('\u{1}') { String::new() } else { value }
    };
    json!({
        "uid": uid,
        "nickname": nickname,
        "avatarUrl": "",
        "uin": uin,
        "email": email,
        "type": account_type,
        "enterpriseId": enterprise_id,
        "enterpriseName": enterprise_name,
        "departmentFullName": department,
        "oneidAccountId": oneid,
        "idp": idp,
        "lastLogin": true,
        "isCreator": false,
        "isAdmin": false,
        "pluginEnabled": true,
        "deployStatus": { "statusCode": 0, "statusMsg": "", "detailMsg": "" },
        "accountType": "",
        "sso": { "domain": "", "domainModifiedTimes": 0 },
        "areaInfoComplete": true,
        "uniqueUserId": "",
        "isCurrentOneIdEnterprise": false,
        "isCurrentOneIdPersonal": false,
        "isFirstLogin": false,
        "logOutEnable": false,
        "wecomStatus": "non_wecom",
    })
}

fn accounts_headers(token: &str, uid: &str, enterprise_id: &str) -> Value {
    let mut headers = json!({
        "Accept": "application/json, text/plain, */*",
        "Authorization": format!("Bearer {token}"),
        "X-Domain": DOMAIN,
        "X-Requested-With": "XMLHttpRequest",
        "X-Product": "SaaS",
        "User-Agent": USER_AGENT,
        "Accept-Language": "en",
        "Origin": ORIGIN,
        "Referer": format!("{ORIGIN}/profile/growth-center"),
    });
    if !uid.is_empty() {
        headers["X-User-Id"] = json!(uid);
    }
    if !enterprise_id.is_empty() {
        headers["X-Enterprise-Id"] = json!(enterprise_id);
        headers["X-Tenant-Id"] = json!(enterprise_id);
    }
    headers
}

fn rows_from_accounts_reply(value: &Value) -> Vec<Value> {
    for candidate in [
        value.get("accounts"),
        value.pointer("/data/accounts"),
        value.pointer("/data/data/accounts"),
        value.pointer("/Response/Data/accounts"),
    ] {
        if let Some(rows) = candidate.and_then(Value::as_array) {
            return rows.clone();
        }
    }
    Vec::new()
}

/// 用访问令牌调用国际站 `/v2/plugin/accounts` 拉取该令牌可见的账号资料列表。
pub fn fetch_accounts(
    token: &str,
    uid: &str,
    enterprise_id: &str,
) -> std::result::Result<Vec<Value>, VerifyError> {
    let (status, body) = sdk::http_request_ex(
        "GET",
        ACCOUNTS_API,
        accounts_headers(token, uid, enterprise_id),
        None,
        Some(15_000),
    )
    .map_err(|_| VerifyError::Other)?;
    if status == 401 || status == 403 {
        return Err(VerifyError::Expired);
    }
    if !(200..300).contains(&status) {
        return Err(VerifyError::Other);
    }
    let value: Value = serde_json::from_str(&body).map_err(|_| VerifyError::Other)?;
    Ok(rows_from_accounts_reply(&value))
}

/// 从账号列表里唯一选回原账号（同 uid、同企业、同账号类型），避免把别的身份资料写进快照。
pub fn select_profile(
    rows: &[Value],
    uid: &str,
    enterprise_id: &str,
    account_type: &str,
) -> Option<Value> {
    let mut matching: Vec<Value> = rows
        .iter()
        .filter(|row| row["uid"].as_str().map(str::trim) == Some(uid))
        .cloned()
        .collect();
    if matching.is_empty() {
        return None;
    }
    if !enterprise_id.is_empty() {
        // 明确指定了企业身份时，只能用同一企业的那条记录，不能退回个人号或别的企业。
        matching.retain(|row| {
            row["enterpriseId"].as_str().map(str::trim) == Some(enterprise_id)
        });
        if matching.is_empty() {
            return None;
        }
    } else if matching.len() > 1 {
        // 个人号优先：企业账号必须显式给出 enterpriseId，不能悄悄混用。
        let personal: Vec<Value> = matching
            .iter()
            .filter(|row| row["enterpriseId"].as_str().unwrap_or("").trim().is_empty())
            .cloned()
            .collect();
        if !personal.is_empty() {
            matching = personal;
        }
    }
    if !account_type.is_empty() && matching.len() > 1 {
        let typed: Vec<Value> = matching
            .iter()
            .filter(|row| {
                row["type"]
                    .as_str()
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case(account_type))
            })
            .cloned()
            .collect();
        if !typed.is_empty() {
            matching = typed;
        }
    }
    if matching.len() == 1 {
        let mut profile = matching.remove(0);
        if profile["uid"].as_str().unwrap_or("").trim().is_empty() {
            profile["uid"] = json!(uid);
        }
        Some(profile)
    } else {
        None
    }
}

pub fn account_import(params: &Value) -> Result<Value> {
    let item = &params["account"];
    if !item.is_object() {
        return Err(Error::coded(
            "这不是一个 WorkBuddy 国际版账号导出对象",
            "workbuddy_import_invalid",
        ));
    }
    let format = item["format"].as_str().unwrap_or("").trim();
    if !format.is_empty() && format != IMPORT_FORMAT {
        return Err(Error::unsupported());
    }
    let provider = item["provider"].as_str().unwrap_or("").trim();
    let platform = item["platform"].as_str().unwrap_or("").trim();
    let owner = if !provider.is_empty() { provider } else { platform };
    let owner_lower = owner.to_ascii_lowercase();
    if owner_lower == "workbuddy"
        || matches!(owner_lower.as_str(), "workbuddy-cn" | "workbuddy-china")
    {
        return Err(Error::coded(
            "这是 WorkBuddy 国内版账号，请改用「WorkBuddy」客户端导入",
            "workbuddy_import_invalid",
        ));
    }
    if !owner.is_empty()
        && !matches!(
            owner_lower.as_str(),
            "workbuddy-intl" | "workbuddy-ai" | "workbuddy-international" | "workbuddyai"
        )
    {
        return Err(Error::unsupported());
    }
    let paths: &[&[&str]] = &[
        &["pluginSecret"],
        &["auth"],
        &["auth", "pluginSecret"],
        &["pluginSecret", "auth"],
        &["secret"],
        &[],
    ];
    let edition = text_in(item, paths, &["edition", "region", "realm"]);
    if !edition.is_empty() {
        let lower = edition.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "cn" | "china" | "mainland" | "workbuddy" | "zh" | "zh-cn"
        ) {
            return Err(Error::coded(
                "这是 WorkBuddy 国内版账号，请改用「WorkBuddy」客户端导入",
                "workbuddy_import_invalid",
            ));
        }
        if !matches!(
            lower.as_str(),
            "intl" | "international" | "global" | "ai" | "workbuddy-ai" | "workbuddyai" | "en"
        ) {
            return Err(Error::coded(
                "该凭据不是 WorkBuddy 国际版，请使用对应地区的客户端插件",
                "workbuddy_import_invalid",
            ));
        }
    }

    let token_raw = text_in(
        item,
        paths,
        &["accessToken", "token", "access_token"],
    );
    if token_raw.starts_with('\u{1}') {
        return Err(Error::coded(
            "这是 WorkBuddy AI 客户端本地加密后的登录文件，不能直接导入",
            "workbuddy_import_invalid",
        )
        .with_hint(
            "请改用「捕获当前账号」保存本机已登录的账号，或导入 Agent2API 导出的明文账号 JSON。",
            None,
        ));
    }
    let token = clean_token(&token_raw, "accessToken")?;
    let refresh_raw = text_in(
        item,
        paths,
        &["refreshToken", "refresh_token"],
    );
    if refresh_raw.starts_with('\u{1}') {
        return Err(Error::coded(
            "这是 WorkBuddy AI 客户端本地加密后的登录文件，不能直接导入",
            "workbuddy_import_invalid",
        ));
    }
    let refresh = clean_optional_token(&refresh_raw, "refreshToken")?;

    let claims = jwt_claims(&token).unwrap_or(Value::Null);
    let now = sdk::now();
    let mut expires_at = int_in(item, paths, &["expiresAt", "expires_at"])
        .or_else(|| claims["exp"].as_i64().map(|sec| sec.saturating_mul(1000)))
        .unwrap_or(0);
    if expires_at <= 0 {
        expires_at = now + 28 * 24 * 3600 * 1000;
    }
    if expires_at <= now {
        return Err(Error::coded(
            "导出的 WorkBuddy 国际版会话已过期",
            "workbuddy_import_expired",
        )
        .with_hint(
            "请改用「添加账号」网页登录，或到 Agent2API 里重新登录这个国际版账号并重新导出后再导入。",
            None,
        ));
    }
    let refresh_expires_at = int_in(item, paths, &["refreshExpiresAt", "refresh_expires_at"])
        .or_else(|| {
            jwt_claims(&refresh)
                .and_then(|c| c["exp"].as_i64())
                .map(|sec| sec.saturating_mul(1000))
        })
        .unwrap_or_else(|| now + 30 * 24 * 3600 * 1000);

    let mut uid = text_in(
        item,
        &[
            &["pluginSecret"],
            &["auth", "pluginSecret"],
            &["pluginSecret", "auth"],
            &["pluginPublic", "account"],
            &["pluginPublic"],
            &["account"],
            &[],
        ],
        &["uid"],
    );
    if uid.starts_with('\u{1}') {
        uid.clear();
    }
    let claimed = claims["sub"]
        .as_str()
        .or_else(|| claims["userId"].as_str())
        .or_else(|| claims["uid"].as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if uid.is_empty() {
        uid = claimed.clone();
    }
    if uid.is_empty() {
        return Err(Error::coded(
            "WorkBuddy 国际版导出里缺少账号 uid",
            "workbuddy_import_invalid",
        ));
    }
    if !claimed.is_empty() && claimed != uid {
        return Err(Error::coded(
            "导出里的令牌身份和账号 uid 不一致，已拒绝导入",
            "workbuddy_import_invalid",
        ));
    }
    let fallback_name = {
        let value = text_in(
            item,
            &[
                &["pluginPublic"],
                &["pluginSecret", "pluginPublic"],
                &["pluginSecret"],
                &["account"],
                &[],
            ],
            &["name", "nickname"],
        );
        if value.starts_with('\u{1}') { String::new() } else { value }
    };
    let enterprise_id = {
        let value = text_in(
            item,
            &[
                &["pluginSecret"],
                &["auth", "pluginSecret"],
                &["pluginSecret", "auth"],
                &["pluginPublic", "account"],
                &["account"],
                &[],
            ],
            &["enterpriseId"],
        );
        if value.starts_with('\u{1}') { String::new() } else { value }
    };
    let account_type = {
        let value = text_in(
            item,
            &[
                &["pluginSecret"],
                &["auth", "pluginSecret"],
                &["pluginSecret", "auth"],
                &["pluginPublic", "account"],
                &["account"],
                &[],
            ],
            &["type"],
        );
        if value.starts_with('\u{1}') { String::new() } else { value }
    };

    // 用令牌向国际站核实会话并拉取最新账号资料；非鉴权类失败（离线等）时退回导出里的基础资料。
    let profile = match fetch_accounts(&token, &uid, &enterprise_id) {
        Ok(rows) => {
            select_profile(&rows, &uid, &enterprise_id, &account_type)
                .unwrap_or_else(|| fallback_profile(item, &uid, &fallback_name, &claims))
        }
        Err(VerifyError::Expired) => {
            return Err(Error::coded(
                "这个 WorkBuddy 国际版导出会话已失效",
                "workbuddy_import_expired",
            )
            .with_hint(
                "请改用「添加账号」网页登录，或到 Agent2API 里重新登录这个国际版账号并重新导出后再导入。",
                None,
            ));
        }
        Err(VerifyError::Other) => fallback_profile(item, &uid, &fallback_name, &claims),
    };

    let pseudo = json!({
        "auth": { "expiresAt": expires_at },
        "account": profile,
    });
    let mut identity = crate::identity(&pseudo);
    let detail = identity["detail"].as_str().unwrap_or("").to_string();
    identity["detail"] = json!(if detail.is_empty() {
        "导入自 Agent2API 导出".to_string()
    } else {
        format!("{detail} · 导入自 Agent2API 导出")
    });
    let suggested = identity["suggestedName"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("WorkBuddy 国际版 · {}", uid.chars().take(8).collect::<String>()));
    identity["suggestedName"] = json!(suggested);
    identity["uid"] = json!(uid);

    let meta = json!({
        "version": 1,
        "source": "agent2api",
        "provider": "workbuddy-intl",
        "edition": "intl",
        "accessToken": token,
        "refreshToken": refresh,
        "expiresAt": expires_at,
        "refreshExpiresAt": refresh_expires_at,
        "account": pseudo["account"],
        "name": suggested,
        "importedAt": now,
    });
    let engine = base64::engine::general_purpose::STANDARD;
    let encoded = engine.encode(serde_json::to_vec(&meta).unwrap_or_default());
    Ok(json!({
        "account": identity,
        "files": [{
            "path": IMPORT_FILE,
            "encoding": "base64",
            "data": encoded,
            "mode": 0o600,
        }],
    }))
}

/// 从快照里读出导入的账号资料（虚拟文件 `switchdock-import-ai.json`）。
fn is_import_file(file: &Value) -> bool {
    file["path"]
        .as_str()
        .is_some_and(|path| path == IMPORT_FILE || path == LEGACY_IMPORT_FILE)
}

/// 把网页登录得到的凭据和账号资料组装成 SwitchDock 快照（与 `account.import` 同一种格式）。
pub fn bundle_snapshot(
    access: &str,
    refresh: &str,
    expires_at: i64,
    refresh_expires_at: i64,
    profile: Value,
    source: &str,
    label: &str,
    now: i64,
) -> Result<Value> {
    let clean = |raw: &str, name: &str| -> Result<String> {
        let text = raw.trim();
        if text.is_empty() || text.len() > 32_768 || !text.is_ascii()
            || text.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(Error::coded(format!("WorkBuddy 国际版凭据缺少有效的{name}"), "workbuddy_import_invalid"));
        }
        Ok(text.to_string())
    };
    let access = clean(access, "accessToken")?;
    let refresh = if refresh.trim().is_empty() { String::new() } else { clean(refresh, "refreshToken")? };
    if !profile.is_object() || profile["uid"].as_str().unwrap_or("").trim().is_empty() {
        return Err(Error::coded("WorkBuddy 国际版账号资料缺少 uid", "workbuddy_import_invalid"));
    }
    let uid = profile["uid"].as_str().unwrap_or("").trim().to_string();
    let expires_at = if expires_at > 0 { expires_at } else { now + 28 * 24 * 3600 * 1000 };
    let refresh_expires_at = if refresh_expires_at > 0 {
        refresh_expires_at
    } else if !refresh.is_empty() {
        now + 30 * 24 * 3600 * 1000
    } else {
        0
    };
    let pseudo = json!({
        "auth": { "expiresAt": expires_at, "refreshExpiresAt": refresh_expires_at },
        "account": profile,
    });
    let mut identity = crate::identity(&pseudo);
    let detail = identity["detail"].as_str().unwrap_or("").to_string();
    if !label.is_empty() {
        identity["detail"] = json!(if detail.is_empty() { label.to_string() } else { format!("{detail} · {label}") });
    }
    let suggested = identity["suggestedName"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("WorkBuddy 国际版 · {}", uid.chars().take(8).collect::<String>()));
    identity["suggestedName"] = json!(suggested);
    identity["uid"] = json!(uid);
    identity["expiresAt"] = json!(expires_at);
    identity["refreshExpiresAt"] = json!(refresh_expires_at);
    let meta = json!({
        "version": 1,
        "source": source,
        "provider": "workbuddy-intl",
        "edition": "intl",
        "accessToken": access,
        "refreshToken": refresh,
        "expiresAt": expires_at,
        "refreshExpiresAt": refresh_expires_at,
        "account": pseudo["account"],
        "name": suggested,
        "importedAt": now,
    });
    let engine = base64::engine::general_purpose::STANDARD;
    let encoded = engine.encode(serde_json::to_vec(&meta).unwrap_or_default());
    Ok(json!({
        "account": identity,
        "files": [{
            "path": IMPORT_FILE,
            "encoding": "base64",
            "data": encoded,
            "mode": 0o600,
        }],
    }))
}

pub fn parse_snapshot(files: &[Value]) -> Option<ImportedAccount> {
    let file = files.iter().find(|f| is_import_file(f))?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(file["data"].as_str()?)
        .ok()?;
    let meta: Value = serde_json::from_slice(&raw).ok()?;
    let access = meta["accessToken"].as_str()?.trim();
    let refresh = meta["refreshToken"].as_str().unwrap_or("").trim();
    if access.is_empty()
        || access.len() > 32_768
        || refresh.len() > 32_768
        || !access.is_ascii()
        || !refresh.is_ascii()
    {
        return None;
    }
    let account = meta["account"].clone();
    if !account.is_object() || account["uid"].as_str().unwrap_or("").trim().is_empty() {
        return None;
    }
    Some(ImportedAccount {
        access_token: access.to_string(),
        refresh_token: refresh.to_string(),
        expires_at: meta["expiresAt"].as_i64().unwrap_or(0),
        refresh_expires_at: meta["refreshExpiresAt"].as_i64().unwrap_or(0),
        account,
    })
}

pub fn snapshot_is_valid(files: &[Value]) -> bool {
    match files.iter().find(|f| is_import_file(f)) {
        Some(_) => parse_snapshot(files).is_some(),
        None => true,
    }
}

/// 把导入的账号资料转换成 WorkBuddy AI 能直接读取的 `workbuddy-desktop-ai.info`
/// （令牌字段用明文字符串，客户端兼容并在下次刷新后自行重新加密写回）。
pub fn desktop_info_bytes(imported: &ImportedAccount) -> Vec<u8> {
    let now = sdk::now();
    let expires_in = if imported.expires_at > now {
        (imported.expires_at - now) / 1000
    } else {
        28 * 24 * 3600
    };
    let refresh_expires_in = if imported.refresh_expires_at > now {
        (imported.refresh_expires_at - now) / 1000
    } else {
        30 * 24 * 3600
    };
    let account = imported.account.clone();
    let info = json!({
        "auth": {
            "accessToken": imported.access_token,
            "expiresIn": expires_in,
            "refreshExpiresIn": refresh_expires_in,
            "refreshToken": imported.refresh_token,
            "tokenType": "Bearer",
            "sessionState": account["uid"].as_str().unwrap_or(""),
            "scope": "openid profile offline_access",
            "domain": DOMAIN,
            "lastRefreshTime": now,
            "expiresAt": imported.expires_at,
            "refreshExpiresAt": imported.refresh_expires_at,
        },
        "account": account,
        "accounts": [imported.account],
        "allAccounts": [imported.account],
    });
    serde_json::to_vec(&info).unwrap_or_default()
}

/// 续期后生成新的虚拟快照文件：保留原快照里的其余字段（format / provider 等），
/// 只更新令牌、有效期与账号资料。返回 `snapshotUpdate`，由基座写回 vault。
pub fn snapshot_update(files: &[Value], updated: &ImportedAccount, now: i64) -> Value {
    let existing = files.iter().find(|f| is_import_file(f));
    let mode = existing.and_then(|f| f["mode"].as_u64()).unwrap_or(384);
    let mut meta: Value = existing
        .and_then(|f| {
            base64::engine::general_purpose::STANDARD
                .decode(f["data"].as_str()?)
                .ok()
        })
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| {
            json!({
                "format": IMPORT_FORMAT,
                "provider": "workbuddy-intl",
                "edition": "intl",
            })
        });
    meta["provider"] = json!("workbuddy-intl");
    meta["edition"] = json!("intl");
    meta["accessToken"] = json!(updated.access_token);
    meta["refreshToken"] = json!(updated.refresh_token);
    meta["expiresAt"] = json!(updated.expires_at);
    meta["refreshExpiresAt"] = json!(updated.refresh_expires_at);
    meta["account"] = updated.account.clone();
    meta["refreshedAt"] = json!(now);
    let bytes = serde_json::to_vec(&meta).unwrap_or_default();
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    json!({
        "files": [{ "path": IMPORT_FILE, "encoding": "base64", "data": data, "mode": mode }],
        "expiresAt": updated.expires_at,
        "refreshExpiresAt": updated.refresh_expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn imported() -> ImportedAccount {
        ImportedAccount {
            access_token: "plain-access-token".into(),
            refresh_token: "plain-refresh-token".into(),
            expires_at: 4_000_000_000_000,
            refresh_expires_at: 4_100_000_000_000,
            account: json!({
                "uid": "uid-1",
                "nickname": "Test",
                "email": "t@example.com",
                "type": "personal",
                "enterpriseId": "",
            }),
        }
    }

    #[test]
    fn desktop_info_uses_intl_domain_and_plaintext_tokens() {
        let bytes = desktop_info_bytes(&imported());
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["auth"]["accessToken"], "plain-access-token");
        assert_eq!(value["auth"]["refreshToken"], "plain-refresh-token");
        assert_eq!(value["auth"]["domain"], "www.workbuddy.ai");
        assert_eq!(value["account"]["uid"], "uid-1");
        assert_eq!(value["accounts"][0]["uid"], "uid-1");
    }

    #[test]
    fn snapshot_update_roundtrips_through_parse_snapshot() {
        let files = vec![json!({
            "path": IMPORT_FILE,
            "encoding": "base64",
            "data": base64::engine::general_purpose::STANDARD.encode(
                serde_json::to_vec(&json!({
                    "format": IMPORT_FORMAT,
                    "provider": "workbuddy-intl",
                    "accessToken": "old-access-token",
                    "refreshToken": "old-refresh-token",
                    "expiresAt": 1000,
                    "refreshExpiresAt": 2000,
                    "account": { "uid": "uid-1", "name": "Remark" },
                    "name": "Remark",
                })).unwrap()
            ),
            "mode": 384,
        })];
        let mut next = imported();
        next.access_token = "new-access-token".into();
        next.refresh_token = "new-refresh-token".into();
        let update = snapshot_update(&files, &next, 9_000);
        let new_files = update["files"].as_array().unwrap().clone();
        let parsed = parse_snapshot(&new_files).expect("updated snapshot should parse");
        assert_eq!(parsed.access_token, "new-access-token");
        assert_eq!(parsed.refresh_token, "new-refresh-token");
        assert!(snapshot_is_valid(&new_files));
        let raw = base64::engine::general_purpose::STANDARD
            .decode(new_files[0]["data"].as_str().unwrap())
            .unwrap();
        let meta: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(meta["provider"], "workbuddy-intl");
        assert_eq!(meta["name"], "Remark");
        assert_eq!(meta["refreshedAt"], 9_000);
    }

    #[test]
    fn select_profile_requires_unique_identity() {
        let rows = vec![
            json!({ "uid": "uid-1", "type": "personal", "enterpriseId": "", "email": "p@example.com" }),
            json!({ "uid": "uid-1", "type": "enterprise", "enterpriseId": "ent-1", "email": "e@example.com" }),
            json!({ "uid": "uid-2", "type": "personal", "enterpriseId": "" }),
        ];
        assert_eq!(
            select_profile(&rows, "uid-1", "", "personal").unwrap()["email"],
            "p@example.com"
        );
        assert_eq!(
            select_profile(&rows, "uid-1", "ent-1", "enterprise").unwrap()["email"],
            "e@example.com"
        );
        assert!(select_profile(&rows, "uid-1", "ent-2", "").is_none());
        assert!(select_profile(&rows, "uid-9", "", "").is_none());
    }

    #[test]
    fn import_rejects_wrong_region_and_encrypted_token() {
        let domestic = json!({
            "format": IMPORT_FORMAT,
            "provider": "workbuddy",
            "pluginSecret": { "uid": "u", "accessToken": "token-123", "refreshToken": "r" },
        });
        assert_eq!(
            account_import(&json!({ "account": domestic })).unwrap_err().code.as_deref(),
            Some("workbuddy_import_invalid")
        );
        let encrypted = json!({
            "format": IMPORT_FORMAT,
            "provider": "workbuddy-intl",
            "pluginSecret": { "uid": "u", "accessToken": { "$wbEncrypted": 1, "envelope": "x" } },
        });
        assert!(account_import(&json!({ "account": encrypted })).is_err());
        let other = json!({
            "format": IMPORT_FORMAT,
            "provider": "loomy",
            "pluginSecret": { "uid": "u", "accessToken": "token-123" },
        });
        assert!(account_import(&json!({ "account": other })).is_err());
    }
}

#[cfg(test)]
mod legacy_path_tests {
    use super::*;

    #[test]
    fn legacy_import_snapshot_path_is_accepted_and_normalized_on_update() {
        let meta = json!({
            "format": IMPORT_FORMAT,
            "provider": "workbuddy-intl",
            "accessToken": "old-access-token",
            "refreshToken": "old-refresh-token",
            "expiresAt": 1000,
            "refreshExpiresAt": 2000,
            "account": { "uid": "uid-1" },
        });
        let files = vec![json!({
            "path": LEGACY_IMPORT_FILE,
            "encoding": "base64",
            "data": base64::engine::general_purpose::STANDARD
                .encode(serde_json::to_vec(&meta).unwrap()),
            "mode": 384,
        })];
        assert!(snapshot_is_valid(&files));
        let parsed = parse_snapshot(&files).expect("legacy import snapshot should parse");
        assert_eq!(parsed.access_token, "old-access-token");
        let update = snapshot_update(&files, &parsed, 9000);
        assert_eq!(update["files"][0]["path"], IMPORT_FILE);
        assert_eq!(parse_snapshot(update["files"].as_array().unwrap()).unwrap().account["uid"], "uid-1");
    }
}
