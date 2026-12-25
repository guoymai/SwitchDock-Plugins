//! OpenCode 账号切换插件（命令行工具 / 桌面端共用的本机凭据）。
//!
//! OpenCode 的凭据分两代存储：
//! * V1（`opencode` 1.x）：`~/.local/share/opencode/auth.json`，按 provider 保存
//!   `{ type: "oauth" | "api" | "wellknown", ... }`；
//! * V2（OpenCode 2.x，以及新版 1.x 已建好的表）：`~/.local/share/opencode/opencode.db`
//!   里的 `credential`（按集成保存多个账号并带 active 标记）、`account` /
//!   `account_state` / `control_account`（OpenCode 控制台账号）。
//!
//! 切换坞把「一个 OpenCode 账号」视为一份完整凭据档案（auth.json + V2 凭据表 + 控制台账号），
//! 快照保存为一个虚拟文件 `switchdock-opencode.json`，切换时把它分别写回 auth.json 与 SQLite。
//! OpenCode 是命令行工具，没有可退出的 GUI 进程；正在运行的会话在重新启动后才会读取新凭据。

use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use sha2::{Digest, Sha256};
use switchdock_plugin_sdk as sdk;

sdk::export_provider!(handle);

const ID: &str = "opencode";
const DATA_DIR: &str = "~/.local/share/opencode";
const AUTH_FILE: &str = "~/.local/share/opencode/auth.json";
const DB_FILE: &str = "~/.local/share/opencode/opencode.db";
const SNAPSHOT_FILE: &str = "~/.local/share/opencode/switchdock-opencode.json";
const CLI_BIN: &str = "~/.opencode/bin/opencode";

const FORMAT: &str = "switchdock-opencode";
const SNAPSHOT_VERSION: i64 = 1;

const TABLE_CREDENTIAL: &str = "credential";
const TABLE_ACCOUNT: &str = "account";
const TABLE_ACCOUNT_STATE: &str = "account_state";
const TABLE_CONTROL_ACCOUNT: &str = "control_account";

const CREDENTIAL_COLS: [&str; 9] = [
    "id", "integration_id", "label", "value", "connector_id", "method_id", "active",
    "time_created", "time_updated",
];
const ACCOUNT_COLS: [&str; 8] = [
    "id", "email", "url", "access_token", "refresh_token", "token_expiry",
    "time_created", "time_updated",
];
const ACCOUNT_STATE_COLS: [&str; 3] = ["id", "active_account_id", "active_org_id"];
const CONTROL_ACCOUNT_COLS: [&str; 8] = [
    "email", "url", "access_token", "refresh_token", "token_expiry", "active",
    "time_created", "time_updated",
];

#[derive(Clone, Default)]
struct V2Rows {
    credential: Vec<Value>,
    account: Vec<Value>,
    account_state: Vec<Value>,
    control_account: Vec<Value>,
}

impl V2Rows {
    fn has_credentials(&self) -> bool {
        !self.credential.is_empty() || !self.account.is_empty() || !self.control_account.is_empty()
    }

    fn has_any_row(&self) -> bool {
        self.has_credentials() || !self.account_state.is_empty()
    }

    fn to_json(&self) -> Value {
        json!({
            "credential": self.credential,
            "account": self.account,
            "account_state": self.account_state,
            "control_account": self.control_account,
        })
    }

    fn from_json(value: &Value) -> Self {
        let rows = |key: &str| -> Vec<Value> {
            value[key]
                .as_array()
                .map(|items| items.iter().filter(|v| v.is_object()).cloned().collect())
                .unwrap_or_default()
        };
        Self {
            credential: rows("credential"),
            account: rows("account"),
            account_state: rows("account_state"),
            control_account: rows("control_account"),
        }
    }
}

fn meta() -> Value {
    json!({
        "id": ID,
        "label": "OpenCode",
        "order": 35,
        "client": { "bundleId": "", "appName": "OpenCode" },
        "capabilities": {
            "capture": true,
            "apply": true,
            "relaunch": false,
            "login": true,
            "imports": ["opencode-auth"],
        },
        "hint": "先在终端运行 opencode auth login（或在 TUI 里 /connect）登录模型提供方，再回到这里捕获当前账号。OpenCode 是命令行工具，切换会替换本机凭据，已打开的会话需要重新启动后生效；也支持「添加账号」里粘贴 auth.json 或切换坞导出的 opencode 快照 JSON。",
        "storage": [AUTH_FILE, DB_FILE, SNAPSHOT_FILE],
    })
}

// ─────────────────────────── 快照读取 / 规整 ───────────────────────────

fn is_auth_entry(value: &Value) -> bool {
    matches!(
        value["type"].as_str(),
        Some("oauth") | Some("api") | Some("wellknown")
    )
}

/// 只保留 OpenCode 认得的 provider 凭据条目（与官方 Auth.all 的过滤规则一致）。
fn filtered_auth(value: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(obj) = value.as_object() {
        for (key, entry) in obj {
            if is_auth_entry(entry) {
                out.insert(key.clone(), entry.clone());
            }
        }
    }
    Value::Object(out)
}

fn auth_entries_object(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;
    if obj.is_empty() {
        return None;
    }
    let filtered = filtered_auth(value);
    if filtered.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
        Some(filtered)
    } else {
        None
    }
}

fn read_auth_file() -> Result<Option<Value>> {
    match sdk::fs_read_text(AUTH_FILE)? {
        None => Ok(None),
        Some(text) if text.trim().is_empty() => Ok(Some(json!({}))),
        Some(text) => {
            let value: Value = serde_json::from_str(&text).map_err(|_| {
                Error::coded(
                    "OpenCode 的 auth.json 不是有效的 JSON，请先检查或重新登录",
                    "opencode_auth_invalid",
                )
            })?;
            if !value.is_object() {
                return Err(Error::coded(
                    "OpenCode 的 auth.json 不是 JSON 对象",
                    "opencode_auth_invalid",
                ));
            }
            Ok(Some(value))
        }
    }
}

fn db_exists() -> bool {
    sdk::fs_exists(DB_FILE)
}

fn existing_tables() -> Result<Vec<String>> {
    if !db_exists() {
        return Ok(Vec::new());
    }
    let rows = sdk::sqlite_query(
        DB_FILE,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('credential', 'account', 'account_state', 'control_account')",
    )?;
    Ok(rows
        .iter()
        .filter_map(|row| row["name"].as_str().map(str::to_string))
        .collect())
}

fn query_rows(table: &str, columns: &[&str], order_by: &str) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT {} FROM {} ORDER BY {}",
        columns.join(", "),
        table,
        order_by
    );
    sdk::sqlite_query(DB_FILE, &sql)
}

fn read_v2_rows() -> Result<V2Rows> {
    if !db_exists() {
        return Ok(V2Rows::default());
    }
    let tables = existing_tables()?;
    let has = |name: &str| tables.iter().any(|t| t == name);
    let mut rows = V2Rows::default();
    if has(TABLE_CREDENTIAL) {
        rows.credential = query_rows(TABLE_CREDENTIAL, &CREDENTIAL_COLS, "time_created, id")?;
    }
    if has(TABLE_ACCOUNT) {
        rows.account = query_rows(TABLE_ACCOUNT, &ACCOUNT_COLS, "id")?;
    }
    if has(TABLE_ACCOUNT_STATE) {
        rows.account_state = query_rows(TABLE_ACCOUNT_STATE, &ACCOUNT_STATE_COLS, "id")?;
    }
    if has(TABLE_CONTROL_ACCOUNT) {
        rows.control_account =
            query_rows(TABLE_CONTROL_ACCOUNT, &CONTROL_ACCOUNT_COLS, "email, url")?;
    }
    Ok(rows)
}

fn has_credentials(auth: &Value, v2: &V2Rows) -> bool {
    auth.as_object().map(|o| !o.is_empty()).unwrap_or(false) || v2.has_credentials()
}

fn build_snapshot(auth: Value, v2: V2Rows) -> Value {
    let auth = filtered_auth(&auth);
    json!({
        "format": FORMAT,
        "version": SNAPSHOT_VERSION,
        "capturedAt": sdk::now(),
        "auth": auth,
        "v2": v2.to_json(),
    })
}

fn normalize_snapshot(value: &Value) -> Result<Value> {
    if value["format"].as_str() != Some(FORMAT) {
        return Err(Error::coded(
            "不是切换坞的 OpenCode 账号快照（缺少 format 标记）",
            "bad_snapshot",
        ));
    }
    let version = value["version"].as_i64().unwrap_or(0);
    if version <= 0 || version > SNAPSHOT_VERSION {
        return Err(Error::coded(
            format!("不支持的 OpenCode 快照版本：{version}"),
            "bad_snapshot",
        ));
    }
    let auth = filtered_auth(&value["auth"]);
    let v2 = V2Rows::from_json(&value["v2"]);
    if !has_credentials(&auth, &v2) {
        return Err(Error::coded(
            "OpenCode 快照里没有任何可用的登录凭据",
            "bad_snapshot",
        ));
    }
    Ok(json!({
        "format": FORMAT,
        "version": SNAPSHOT_VERSION,
        "capturedAt": value["capturedAt"].as_i64().unwrap_or(0),
        "auth": auth,
        "v2": v2.to_json(),
    }))
}

fn snapshot_from_files(files: &[Value]) -> Result<Value> {
    if files.is_empty() {
        return Err(Error::coded("快照里没有 OpenCode 凭据文件", "bad_snapshot"));
    }
    let mut found: Option<Value> = None;
    for file in files {
        let path = file["path"].as_str().unwrap_or("");
        if path != SNAPSHOT_FILE {
            return Err(Error::coded(
                format!("快照包含不支持的路径：{path}"),
                "bad_snapshot",
            ));
        }
        if found.is_some() {
            return Err(Error::coded("快照里包含重复的 OpenCode 凭据文件", "bad_snapshot"));
        }
        let data = file["data"].as_str().unwrap_or("");
        if data.is_empty() {
            return Err(Error::coded("OpenCode 快照文件内容为空", "bad_snapshot"));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| Error::coded("OpenCode 快照不是有效的 base64 数据", "bad_snapshot"))?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Error::coded("OpenCode 快照不是有效的 JSON", "bad_snapshot"))?;
        found = Some(normalize_snapshot(&value)?);
    }
    found.ok_or_else(|| Error::coded("快照里缺少 OpenCode 凭据文件", "bad_snapshot"))
}

fn files_from_snapshot(snapshot: &Value) -> Result<Vec<Value>> {
    let mut bytes = serde_json::to_vec_pretty(snapshot)
        .map_err(|_| Error::coded("OpenCode 快照序列化失败", "bad_snapshot"))?;
    bytes.push(b'\n');
    Ok(vec![json!({
        "path": SNAPSHOT_FILE,
        "encoding": "base64",
        "data": base64::engine::general_purpose::STANDARD.encode(&bytes),
        "mode": 384,
    })])
}

// ─────────────────────────── 账号身份 ───────────────────────────

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn auth_type_label(kind: &str) -> &'static str {
    match kind {
        "oauth" => "OAuth",
        "api" => "API Key",
        "wellknown" => "Well-known",
        _ => "凭据",
    }
}

fn identity_for(snapshot: &Value) -> Value {
    let auth = filtered_auth(&snapshot["auth"]);
    let v2 = V2Rows::from_json(&snapshot["v2"]);

    // 控制台账号：优先 account_state 指向的当前账号，没有时退回 account 表里的第一项。
    let active_account_id = v2
        .account_state
        .first()
        .and_then(|row| row["active_account_id"].as_str())
        .unwrap_or("");
    let mut console_email = String::new();
    if !active_account_id.is_empty() {
        for row in &v2.account {
            if row["id"].as_str() == Some(active_account_id) {
                console_email = row["email"].as_str().unwrap_or("").to_string();
                break;
            }
        }
    }
    if console_email.is_empty() {
        console_email = v2
            .account
            .first()
            .and_then(|row| row["email"].as_str())
            .unwrap_or("")
            .to_string();
    }

    let mut auth_providers: Vec<(String, String)> = Vec::new();
    if let Some(obj) = auth.as_object() {
        let mut keys: Vec<&String> = obj.keys().collect();
        keys.sort();
        for key in keys {
            let kind = obj[key]["type"].as_str().unwrap_or("");
            auth_providers.push((key.clone(), auth_type_label(kind).to_string()));
        }
    }

    // V2 credential 行：active=1 的视为当前启用的账号，优先展示。
    let mut active_credentials: Vec<String> = Vec::new();
    let mut all_credentials: Vec<String> = Vec::new();
    for row in &v2.credential {
        let integration = row["integration_id"].as_str().unwrap_or("").trim();
        let label = row["label"].as_str().unwrap_or("").trim();
        let is_active = row["active"].as_i64().unwrap_or(0) != 0;
        let display = if label.is_empty() {
            integration.to_string()
        } else {
            format!("{integration}（{label}）")
        };
        if display.trim().is_empty() {
            continue;
        }
        if !all_credentials.contains(&display) {
            all_credentials.push(display.clone());
        }
        if is_active && !active_credentials.contains(&display) {
            active_credentials.push(display);
        }
    }

    // 给用户看的中文说明与名称。
    let mut detail_parts: Vec<String> = Vec::new();
    if !auth_providers.is_empty() {
        let text = auth_providers
            .iter()
            .map(|(provider, kind)| format!("{provider}（{kind}）"))
            .collect::<Vec<_>>()
            .join("、");
        detail_parts.push(format!("提供方：{text}"));
    }
    if !all_credentials.is_empty() {
        detail_parts.push(format!("V2 凭据：{}", all_credentials.join("、")));
    }
    if !console_email.is_empty() {
        detail_parts.push(format!("控制台：{console_email}"));
    }
    let detail = if detail_parts.is_empty() {
        "OpenCode 凭据".to_string()
    } else {
        truncate(&detail_parts.join("；"), 160)
    };

    let name_source = if !active_credentials.is_empty() {
        active_credentials.clone()
    } else if !all_credentials.is_empty() {
        all_credentials.clone()
    } else {
        auth_providers.iter().map(|(p, _)| p.clone()).collect()
    };
    let suggested_name = if !console_email.is_empty() {
        console_email.clone()
    } else if !name_source.is_empty() {
        format!("OpenCode · {}", truncate(&name_source.join(" / "), 48))
    } else {
        "OpenCode 账号".to_string()
    };

    // uid 只取「稳定身份」字段，不包含会轮换的 access token / 过期时间：
    // 控制台邮箱 + OAuth 的 accountId / refresh token + API key + V2 凭据行 ID 与启用状态。
    let mut material = String::new();
    material.push_str("console:");
    material.push_str(&console_email.to_lowercase());
    material.push('\n');
    if let Some(obj) = auth.as_object() {
        let mut keys: Vec<&String> = obj.keys().collect();
        keys.sort();
        for key in keys {
            let entry = &obj[key];
            let kind = entry["type"].as_str().unwrap_or("");
            let stable = match kind {
                "oauth" => entry["accountId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| entry["refresh"].as_str().filter(|s| !s.is_empty()))
                    .or_else(|| entry["access"].as_str().filter(|s| !s.is_empty()))
                    .or_else(|| entry["enterpriseUrl"].as_str())
                    .unwrap_or(""),
                "api" => entry["key"].as_str().unwrap_or(""),
                "wellknown" => entry["key"].as_str().unwrap_or(""),
                _ => "",
            };
            material.push_str(&format!("auth:{key}:{kind}:{stable}\n"));
        }
    }
    let mut cred_rows: Vec<&Value> = v2.credential.iter().collect();
    cred_rows.sort_by_key(|row| row["id"].as_str().unwrap_or("").to_string());
    for row in cred_rows {
        material.push_str(&format!(
            "cred:{}:{}:{}:{}\n",
            row["id"].as_str().unwrap_or(""),
            row["integration_id"].as_str().unwrap_or(""),
            row["label"].as_str().unwrap_or(""),
            row["active"].as_i64().unwrap_or(0),
        ));
    }
    let mut account_rows: Vec<&Value> = v2.account.iter().collect();
    account_rows.sort_by_key(|row| row["id"].as_str().unwrap_or("").to_string());
    for row in account_rows {
        material.push_str(&format!(
            "acct:{}:{}\n",
            row["id"].as_str().unwrap_or(""),
            row["email"].as_str().unwrap_or("").to_lowercase(),
        ));
    }
    let mut control_rows: Vec<&Value> = v2.control_account.iter().collect();
    control_rows.sort_by_key(|row| {
        format!(
            "{}|{}",
            row["email"].as_str().unwrap_or(""),
            row["url"].as_str().unwrap_or("")
        )
    });
    for row in control_rows {
        material.push_str(&format!(
            "control:{}:{}\n",
            row["email"].as_str().unwrap_or("").to_lowercase(),
            row["url"].as_str().unwrap_or(""),
        ));
    }
    let digest = Sha256::digest(material.as_bytes());
    let hex = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let uid = hex.chars().take(16).collect::<String>();
    let now = sdk::now();
    json!({
        "uid": uid,
        "suggestedName": suggested_name,
        "detail": detail,
        "updatedAt": now,
    })
}

// ─────────────────────────── 本机状态 / 捕获 / 切换 ───────────────────────────

fn probe() -> Result<Value> {
    let installed = sdk::fs_exists(CLI_BIN) || sdk::fs_exists(DATA_DIR);
    let v2 = read_v2_rows().unwrap_or_default();
    let mut auth = json!({});
    let mut auth_corrupt = false;
    match read_auth_file() {
        Ok(Some(value)) => auth = filtered_auth(&value),
        Ok(None) => {}
        Err(error) if error.code.as_deref() == Some("opencode_auth_invalid") => auth_corrupt = true,
        Err(_) => auth_corrupt = true,
    }
    let (state, current) = if has_credentials(&auth, &v2) {
        let snapshot = build_snapshot(auth, v2);
        ("signed_in", Some(identity_for(&snapshot)))
    } else if auth_corrupt {
        ("corrupt", None)
    } else {
        ("signed_out", None)
    };
    let now = sdk::now();
    Ok(json!({
        "installed": installed,
        "running": false,
        "signedIn": state == "signed_in",
        "authState": state,
        "current": current,
        "client": { "bundleId": "", "appName": "OpenCode" },
        "checkedAt": now,
    }))
}

fn capture() -> Result<Value> {
    if !sdk::fs_exists(CLI_BIN) && !sdk::fs_exists(DATA_DIR) {
        return Err(Error::coded(
            "没有找到本机 OpenCode（缺少 ~/.opencode 与 ~/.local/share/opencode）",
            "client_missing",
        ));
    }
    let auth = match read_auth_file()? {
        Some(value) => filtered_auth(&value),
        None => json!({}),
    };
    let v2 = read_v2_rows()?;
    if !has_credentials(&auth, &v2) {
        return Err(Error::coded(
            "OpenCode 还没有登录任何模型提供方",
            "signed_out",
        )
        .with_hint(
            "请先在终端运行 opencode auth login（或在 TUI 里 /connect）完成登录，再捕获当前账号。",
            None,
        ));
    }
    let snapshot = build_snapshot(auth, v2);
    let now = sdk::now();
    Ok(json!({
        "account": identity_for(&snapshot),
        "files": files_from_snapshot(&snapshot)?,
        "capturedAt": now,
        "relaunched": false,
    }))
}

fn validate(snapshot: &Value) -> Result<Value> {
    let files = snapshot["files"].as_array().cloned().unwrap_or_default();
    let problems: Vec<String> = match snapshot_from_files(&files) {
        Ok(_) => Vec::new(),
        Err(error) => vec![error.message],
    };
    Ok(json!({ "valid": problems.is_empty(), "problems": problems }))
}

fn sql_literal(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_string(),
        Value::Bool(b) => {
            if *b { "1".to_string() } else { "0".to_string() }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            // 宿主拒绝 SQL 里出现多个分号（防多语句），把字符串里的分号改写成 char(59) 拼接，
            // 既保留原值又不会触发宿主的单语句检查。
            let escaped = s
                .replace('\'', "''")
                .replace(';', "' || char(59) || '");
            format!("'{escaped}'")
        }
        other => {
            let text = other.to_string().replace('\'', "''");
            format!("'{text}'")
        }
    }
}

fn insert_rows(table: &str, columns: &[&str], rows: &[Value]) -> Result<()> {
    for row in rows {
        let values = columns
            .iter()
            .map(|column| sql_literal(row.get(*column).unwrap_or(&Value::Null)))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "INSERT INTO {table} ({}) VALUES ({values})",
            columns.join(", ")
        );
        sdk::sqlite_exec(DB_FILE, &sql).map_err(|error| {
            Error::coded(
                format!("写入 OpenCode 数据库表 {table} 失败：{}", error.message),
                "opencode_write",
            )
        })?;
    }
    Ok(())
}

fn sync_v2(tables: &[String], v2: &V2Rows) -> Result<()> {
    let has = |name: &str| tables.iter().any(|t| t == name);
    // 先按外键安全顺序清空：account_state 引用 account，必须先删。
    for table in [
        TABLE_ACCOUNT_STATE,
        TABLE_CONTROL_ACCOUNT,
        TABLE_CREDENTIAL,
        TABLE_ACCOUNT,
    ] {
        if has(table) {
            sdk::sqlite_exec(DB_FILE, &format!("DELETE FROM {table}"))
                .map_err(|error| {
                    Error::coded(
                        format!("清空 OpenCode 数据库表 {table} 失败：{}", error.message),
                        "opencode_write",
                    )
                })?;
        }
    }
    if has(TABLE_ACCOUNT) {
        insert_rows(TABLE_ACCOUNT, &ACCOUNT_COLS, &v2.account)?;
    }
    if has(TABLE_ACCOUNT_STATE) {
        insert_rows(TABLE_ACCOUNT_STATE, &ACCOUNT_STATE_COLS, &v2.account_state)?;
    }
    if has(TABLE_CREDENTIAL) {
        insert_rows(TABLE_CREDENTIAL, &CREDENTIAL_COLS, &v2.credential)?;
    }
    if has(TABLE_CONTROL_ACCOUNT) {
        insert_rows(TABLE_CONTROL_ACCOUNT, &CONTROL_ACCOUNT_COLS, &v2.control_account)?;
    }
    Ok(())
}

fn apply(params: &Value) -> Result<Value> {
    let files = params["snapshot"]["files"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let snapshot = snapshot_from_files(&files)?;
    let auth = filtered_auth(&snapshot["auth"]);
    let v2 = V2Rows::from_json(&snapshot["v2"]);
    let now = sdk::now();

    let db_present = db_exists();
    if v2.has_any_row() && !db_present {
        return Err(Error::coded(
            "快照里包含 OpenCode V2 数据库凭据，但本机没有 opencode.db，无法恢复",
            "bad_snapshot",
        ));
    }

    // 在写任何文件前先校验数据库表是否齐全，避免只切换了一半。
    let tables = if db_present {
        existing_tables()?
    } else {
        Vec::new()
    };
    if v2.has_any_row() {
        for table in [
            TABLE_ACCOUNT,
            TABLE_ACCOUNT_STATE,
            TABLE_CREDENTIAL,
            TABLE_CONTROL_ACCOUNT,
        ] {
            let needed = match table {
                TABLE_CREDENTIAL => !v2.credential.is_empty(),
                TABLE_ACCOUNT => !v2.account.is_empty(),
                TABLE_ACCOUNT_STATE => !v2.account_state.is_empty(),
                TABLE_CONTROL_ACCOUNT => !v2.control_account.is_empty(),
                _ => false,
            };
            if needed && !tables.iter().any(|t| t == table) {
                return Err(Error::coded(
                    format!("本机 OpenCode 数据库缺少 {table} 表，无法恢复快照"),
                    "bad_snapshot",
                ));
            }
        }
    }

    let mut auth_bytes = serde_json::to_vec_pretty(&auth)
        .map_err(|_| Error::coded("OpenCode auth.json 序列化失败", "opencode_write"))?;
    auth_bytes.push(b'\n');

    // 记住旧 auth.json，数据库写入失败时尽量回滚，避免留下不一致状态。
    let previous_auth = sdk::fs_read_bytes(AUTH_FILE).ok().flatten();
    sdk::fs_write_bytes(AUTH_FILE, &auth_bytes, Some(0o600)).map_err(|error| {
        Error::coded(
            format!("写入 OpenCode auth.json 失败：{}", error.message),
            "opencode_write",
        )
    })?;

    if db_present {
        if let Err(error) = sync_v2(&tables, &v2) {
            match previous_auth {
                Some(previous) => {
                    let _ = sdk::fs_write_bytes(AUTH_FILE, &previous, Some(0o600));
                }
                None => {
                    let _ = sdk::fs_remove(AUTH_FILE);
                }
            }
            return Err(error);
        }
    }

    Ok(json!({
        "applied": true,
        "wasRunning": false,
        "launched": false,
        "appliedAt": now,
    }))
}

// ─────────────────────────── 添加账号 / 导入 ───────────────────────────

fn login_methods() -> Value {
    json!({
        "methods": [
            {
                "index": 0,
                "type": "desktop",
                "title": "导入本机登录态",
                "subtitle": "读取本机 OpenCode 当前的凭据（auth.json 与 V2 数据库）",
                "action": "捕获当前账号",
            },
            {
                "index": 1,
                "type": "import",
                "title": "导入登录态 JSON",
                "subtitle": "粘贴 OpenCode 的 auth.json 或切换坞导出的 opencode 快照 JSON",
                "action": "导入账号",
                "placeholder": "粘贴 OpenCode auth.json（例如 {\"openai\":{\"type\":\"api\",\"key\":\"...\"}}）或 opencode 快照 JSON",
            },
        ],
    })
}

fn parse_incoming_account(raw: &Value) -> Result<Value> {
    let value = if let Some(text) = raw.as_str() {
        serde_json::from_str::<Value>(text.trim()).map_err(|_| {
            Error::coded("粘贴的内容不是有效的 JSON", "opencode_import_invalid")
        })?
    } else {
        raw.clone()
    };
    if !value.is_object() {
        return Err(Error::coded(
            "账号数据不是有效的 JSON 对象",
            "opencode_import_invalid",
        ));
    }
    if value.get("format").is_some() {
        return normalize_snapshot(&value);
    }
    if let Some(auth) = auth_entries_object(&value) {
        return Ok(build_snapshot(auth, V2Rows::default()));
    }
    if let Some(auth) = value.get("auth").and_then(auth_entries_object) {
        let v2 = V2Rows::from_json(&value["v2"]);
        if !has_credentials(&auth, &v2) {
            return Err(Error::coded(
                "导入的数据里没有可用的 OpenCode 凭据",
                "opencode_import_invalid",
            ));
        }
        return Ok(build_snapshot(auth, v2));
    }
    Err(Error::unsupported())
}

fn account_import(params: &Value) -> Result<Value> {
    let snapshot = parse_incoming_account(&params["account"])?;
    Ok(json!({
        "account": identity_for(&snapshot),
        "files": files_from_snapshot(&snapshot)?,
    }))
}

fn handle(method: &str, params: Value) -> Result<Value> {
    match method {
        "init" | "provider.info" => Ok(meta()),
        "ping" => Ok(json!(true)),
        "provider.probe" => probe(),
        "provider.capture" => capture(),
        "provider.validate" => validate(&params["snapshot"]),
        "provider.apply" => apply(&params),
        "login.methods" => Ok(login_methods()),
        "account.import" => account_import(&params),
        _ => Err(Error::unsupported()),
    }
}