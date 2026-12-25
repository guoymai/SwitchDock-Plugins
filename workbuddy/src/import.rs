//! 外部账号导入（Agent2API 导出的 WorkBuddy 账号 JSON → 可切换的快照）。
//!
//! Agent2API 导出的 WorkBuddy 账号里带的是明文 `accessToken` / `refreshToken`
//! （账号体系的 Bearer 令牌）。WorkBuddy 桌面端通常会把这几个字段用本机密钥
//! 包成 `$wbEncrypted` 信封，但它的字段解码器同时兼容**明文字符串**：启动时
//! 读到明文令牌会照常登录，并在下一次刷新后自己重新加密写回。所以这里把导出
//! 的令牌 + 账号资料（用令牌调 `/v2/plugin/account` 取到的最新资料）拼成一份
//! 等价的 `workbuddy-desktop.info` 存进虚拟快照，切换时写回即可真正登录。

use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

/// 快照里的虚拟路径：存的是导入的账号资料与明文令牌，切换时转换成
/// `~/.workbuddy/auth/workbuddy-desktop.info` 写回，不直接落到这个路径。
pub const IMPORT_FILE: &str = "~/.workbuddy/auth/switchdock-import.json";
pub const IMPORT_FORMAT: &str = "agent2api-account";
const ACCOUNT_API: &str = "https://www.workbuddy.cn/v2/plugin/account";
const USER_AGENT: &str = "WorkBuddy/5.13.2";

#[derive(Clone)]
pub struct ImportedAccount {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub refresh_expires_at: i64,
    pub account: Value,
}

fn is_encrypted_wrapper(value: &Value) -> bool {
    value.is_object() && value.get("$wbEncrypted").is_some()
}

fn nested_text(root: &Value, groups: &[&str], keys: &[&str]) -> String {
    for group in groups {
        for key in keys {
            if let Some(value) = root[*group].get(*key) {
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
    String::new()
}

fn nested_i64(root: &Value, groups: &[&str], keys: &[&str]) -> Option<i64> {
    for group in groups {
        for key in keys {
            if let Some(value) = root[*group].get(*key).and_then(Value::as_i64) {
                if value > 0 {
                    return Some(value);
                }
            }
        }
    }
    for key in keys {
        if let Some(value) = root.get(*key).and_then(Value::as_i64) {
            if value > 0 {
                return Some(value);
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
    if text.is_empty() || text.len() > 32_768 || !text.is_ascii() || text.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return Err(Error::coded(
            format!("WorkBuddy 导出里缺少有效的{label}"),
            "workbuddy_import_invalid",
        ));
    }
    Ok(text.to_string())
}

fn fallback_profile(uid: &str, fallback_name: &str, claims: &Value) -> Value {
    let login_method = claims["login_method"].as_str().unwrap_or("").trim();
    let nickname = if !fallback_name.is_empty() {
        fallback_name.to_string()
    } else {
        claims["nickname"].as_str().unwrap_or("").trim().to_string()
    };
    json!({
        "uid": uid,
        "nickname": nickname,
        "avatarUrl": "",
        "uin": "",
        "type": "personal",
        "lastLogin": true,
        "isCreator": false,
        "isAdmin": false,
        "pluginEnabled": true,
        "deployStatus": { "statusCode": 0, "statusMsg": "", "detailMsg": "" },
        "accountType": "",
        "sso": { "domain": "", "domainModifiedTimes": 0 },
        "idp": "",
        "areaInfoComplete": false,
        "oneidAccountId": "",
        "uniqueUserId": format!("personal_{uid}"),
        "isCurrentOneIdEnterprise": false,
        "isCurrentOneIdPersonal": false,
        "isFirstLogin": false,
        "loginMethod": login_method,
        "wecomStatus": "non_wecom",
        "phoneNumber": "",
        "logOutEnable": false,
    })
}

pub fn account_import(params: &Value) -> Result<Value> {
    let item = &params["account"];
    if !item.is_object() {
        return Err(Error::coded(
            "这不是一个 WorkBuddy 账号导出对象",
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
    if !owner.is_empty() && !owner.eq_ignore_ascii_case("workbuddy") {
        return Err(Error::unsupported());
    }
    let edition = nested_text(item, &["pluginSecret"], &["edition", "region", "realm"]);
    if !edition.is_empty()
        && !matches!(
            edition.to_ascii_lowercase().as_str(),
            "cn" | "china" | "mainland" | "workbuddy" | "zh"
        )
    {
        return Err(Error::coded(
            "目前只支持 WorkBuddy 国内版账号",
            "workbuddy_import_invalid",
        ));
    }
    let token_raw = nested_text(
        item,
        &["auth", "pluginSecret"],
        &["accessToken", "token", "access_token"],
    );
    if token_raw.starts_with('\u{1}') {
        return Err(Error::coded(
            "这是 WorkBuddy 客户端本地加密后的登录文件，不能直接导入",
            "workbuddy_import_invalid",
        )
        .with_hint(
            "请改用「捕获当前账号」保存本机已登录的账号，或导入 Agent2API 导出的明文账号 JSON。",
            None,
        ));
    }
    let token = clean_token(&token_raw, "accessToken")?;
    let refresh_raw = nested_text(
        item,
        &["auth", "pluginSecret"],
        &["refreshToken", "refresh_token"],
    );
    if refresh_raw.starts_with('\u{1}') {
        return Err(Error::coded(
            "这是 WorkBuddy 客户端本地加密后的登录文件，不能直接导入",
            "workbuddy_import_invalid",
        ));
    }
    let refresh = clean_token(&refresh_raw, "refreshToken")?;

    let claims = jwt_claims(&token).unwrap_or(Value::Null);
    let now = sdk::now();
    let mut expires_at = nested_i64(
        item,
        &["auth", "pluginSecret"],
        &["expiresAt", "expires_at"],
    )
    .or_else(|| claims["exp"].as_i64().map(|sec| sec.saturating_mul(1000)))
    .unwrap_or(0);
    if expires_at <= 0 {
        expires_at = now + 28 * 24 * 3600 * 1000;
    }
    if expires_at <= now {
        return Err(Error::coded(
            "导出的 WorkBuddy 会话已过期",
            "workbuddy_import_expired",
        )
        .with_hint(
            "请改用「添加账号」网页登录，或到 Agent2API 里重新登录这个 WorkBuddy 账号并重新导出后再导入。",
            None,
        ));
    }
    let refresh_expires_at = nested_i64(
        item,
        &["auth", "pluginSecret"],
        &["refreshExpiresAt", "refresh_expires_at"],
    )
    .or_else(|| jwt_claims(&refresh).and_then(|c| c["exp"].as_i64()).map(|sec| sec.saturating_mul(1000)))
    .unwrap_or_else(|| now + 30 * 24 * 3600 * 1000);

    let mut uid = nested_text(item, &["pluginSecret", "pluginPublic", "account"], &["uid"]);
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
            "WorkBuddy 导出里缺少账号 uid",
            "workbuddy_import_invalid",
        ));
    }
    if !claimed.is_empty() && claimed != uid {
        return Err(Error::coded(
            "导出里的令牌身份和账号 uid 不一致，已拒绝导入",
            "workbuddy_import_invalid",
        ));
    }
    let fallback_name = nested_text(
        item,
        &["pluginPublic", "pluginSecret"],
        &["name", "nickname"],
    );

    // 用令牌向官网核实会话并拉取最新账号资料；非鉴权类失败（离线等）时退回导出里的基础资料。
    let profile = match verify_profile(&token) {
        Ok(value) => {
            let profile_uid = value["uid"].as_str().unwrap_or("").trim();
            if !profile_uid.is_empty() && profile_uid != uid {
                return Err(Error::coded(
                    "令牌对应的账号和导出里的 uid 不一致，已拒绝导入",
                    "workbuddy_import_invalid",
                ));
            }
            value
        }
        Err(VerifyError::Expired) => {
            return Err(Error::coded(
                "这个 WorkBuddy 导出会话已失效",
                "workbuddy_import_expired",
            )
            .with_hint(
                "请改用「添加账号」网页登录，或到 Agent2API 里重新登录这个 WorkBuddy 账号并重新导出后再导入。",
                None,
            ));
        }
        Err(VerifyError::Other) => fallback_profile(&uid, &fallback_name, &claims),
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
        .unwrap_or_else(|| format!("WorkBuddy · {}", uid.chars().take(8).collect::<String>()));
    identity["suggestedName"] = json!(suggested);
    identity["uid"] = json!(uid);

    let meta = json!({
        "version": 1,
        "source": "agent2api",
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

enum VerifyError {
    Expired,
    Other,
}

fn verify_profile(token: &str) -> std::result::Result<Value, VerifyError> {
    let headers = json!({
        "Accept": "application/json",
        "Authorization": format!("Bearer {token}"),
        "User-Agent": USER_AGENT,
    });
    let (status, body) = sdk::http_request_ex("GET", ACCOUNT_API, headers, None, Some(15000))
        .map_err(|_| VerifyError::Other)?;
    if status == 401 || status == 403 {
        return Err(VerifyError::Expired);
    }
    if !(200..300).contains(&status) {
        return Err(VerifyError::Other);
    }
    let value: Value = serde_json::from_str(&body).map_err(|_| VerifyError::Other)?;
    let data = &value["data"];
    if value["code"].as_i64() == Some(0) && data.is_object() && !data["uid"].as_str().unwrap_or("").is_empty() {
        Ok(data.clone())
    } else {
        Err(VerifyError::Other)
    }
}

/// 从快照里读出导入的账号资料（虚拟文件 `switchdock-import.json`）。
/// 把网页登录 / 令牌交换得到的凭据和账号资料组装成 SwitchDock 快照（与 `account.import` 同一种格式）。
/// `source` 只用于记录来源（`web_login` / `agent2api`），`label` 追加到账号详情末尾。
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
    let access = clean_token(access, "accessToken")?;
    let refresh = if refresh.trim().is_empty() {
        String::new()
    } else {
        clean_token(refresh, "refreshToken")?
    };
    if !profile.is_object() {
        return Err(Error::coded("账号资料无效", "workbuddy_import_invalid"));
    }
    let uid = profile["uid"].as_str().unwrap_or("").trim().to_string();
    if uid.is_empty() {
        return Err(Error::coded("账号资料缺少 uid", "workbuddy_import_invalid"));
    }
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
        identity["detail"] = json!(if detail.is_empty() {
            label.to_string()
        } else {
            format!("{detail} · {label}")
        });
    }
    let suggested = identity["suggestedName"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("WorkBuddy · {}", uid.chars().take(8).collect::<String>()));
    identity["suggestedName"] = json!(suggested);
    identity["uid"] = json!(uid);
    identity["expiresAt"] = json!(expires_at);
    identity["refreshExpiresAt"] = json!(refresh_expires_at);

    let meta = json!({
        "version": 1,
        "source": source,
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
    let file = files
        .iter()
        .find(|f| f["path"].as_str() == Some(IMPORT_FILE))?;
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
    match files.iter().find(|f| f["path"].as_str() == Some(IMPORT_FILE)) {
        Some(_) => parse_snapshot(files).is_some(),
        None => true,
    }
}

/// 把导入的账号资料转换成 WorkBuddy 桌面端能直接读取的 `workbuddy-desktop.info`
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
            "domain": "www.workbuddy.cn",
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
/// 续期后生成新的虚拟快照文件：保留原快照里的其余字段（format / name 等），
/// 只更新令牌与有效期。返回 `snapshotUpdate` 结构，由基座写回 vault。
pub fn snapshot_update(files: &[Value], updated: &ImportedAccount, now: i64) -> Value {
    let existing = files
        .iter()
        .find(|f| f["path"].as_str() == Some(IMPORT_FILE));
    let mode = existing.and_then(|f| f["mode"].as_u64()).unwrap_or(384);
    let mut meta: Value = existing
        .and_then(|f| {
            base64::engine::general_purpose::STANDARD
                .decode(f["data"].as_str()?)
                .ok()
        })
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "format": IMPORT_FORMAT, "provider": "workbuddy" }));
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
