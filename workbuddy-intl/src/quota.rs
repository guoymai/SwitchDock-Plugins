//! 模型额度（积分）查询（WorkBuddy 国际版）。
//!
//! 国际站 `www.workbuddy.ai` 的计费接口用 Bearer 令牌认证（与 Agent2API 的
//! workbuddy-intl 插件一致）：汇总 + 付费包 + 免费包（POST `/billing/meter/*`）。
//!
//! - **从 Agent2API 导入的账号**：快照里有明文 `accessToken` / `refreshToken`，
//!   直接用 Bearer 令牌 + UID 认证；访问令牌临期或失效时自动续期并返回
//!   `snapshotUpdate` 交给基座写回 vault。
//! - **捕获的账号**：WorkBuddy AI 客户端通常用本机密钥把令牌加密成 `$wbEncrypted`
//!   信封，插件无法解密；这时改用快照里保存的 `workbuddy.ai` 网页会话 Cookie
//!   （`session` / `session_2`）。若两者都没有，就给出可执行的提示（打开「积分 /
//!   成长中心」页面后重新捕获，或导入带明文令牌的 Agent2API 账号）。

use base64::Engine as _;
use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

const ORIGIN: &str = "https://www.workbuddy.ai";
const DOMAIN: &str = "www.workbuddy.ai";
const ENTERPRISE_PATH: &str = "/v2/billing/meter/get-enterprise-user-usage";
const BEARER_UA: &str = "workbuddy-ai/5.8.4 WorkBuddy/5.8.4 CLI/2.161.0";
const SUMMARY_PATH: &str = "/billing/meter/get-user-resource-summary";
const PAID_PATH: &str = "/billing/meter/get-user-resource-paid-packages";
const FREE_PATH: &str = "/billing/meter/get-user-resource-free-packages";
const WEB_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Safari/537.36";

/// 积分包商品码（与 Agent2API workbuddy-billing / commodity 表一致）。
mod codes {
    pub const FREE: &str = "TCACA_code_001_PqouKr6QWV";
    pub const PRO_MON: &str = "TCACA_code_002_AkiJS3ZHF5";
    pub const PRO_YEAR: &str = "TCACA_code_003_FAnt7lcmRT";
    pub const PRO_MON_PLUS: &str = "TCACA_code_005_maRGyrHhw1";
    pub const GIFT: &str = "TCACA_code_006_DbXS0lrypC";
    pub const ACTIVITY: &str = "TCACA_code_007_nzdH5h4Nl0";
    pub const FREE_MON: &str = "TCACA_code_008_cfWoLwvjU4";
    pub const EXTRA: &str = "TCACA_code_009_0XmEQc2xOf";
    pub const YOUTH: &str = "TCACA_code_023_4xbGhMrE6q";
    pub const ADVANCED: &str = "TCACA_code_026_BaESVICNoi";
    pub const FLAGSHIP: &str = "TCACA_code_027_0FCGVA6vSa";
    pub const BONUS28: &str = "TCACA_code_028_NtpWi0jzXs";
    pub const BONUS29: &str = "TCACA_code_029_6wCGEWquYy";
    pub const BONUS30: &str = "TCACA_code_030_BjSt89qTvr";
    pub const FREE_MON_INTL: &str = "TCACA_code_035_ArVxJcGDsm";
    pub const EXTRA_INTL: &str = "TCACA_code_036_lupO5WgNdG";
    pub const BONUS_INTL: &str = "TCACA_code_037_WxOD3MpI2o";
    pub const EXTRA38: &str = "TCACA_code_038_OhvqZtiPKr";
    pub const PRO_TRIAL_MON: &str = "TCACA_code_039_KRcQj7wUat";
    pub const PRO_TRIAL_YEAR: &str = "TCACA_code_040_mi9rCYg46x";
}

const PAID_CODES: &[&str] = &[
    codes::PRO_MON,
    codes::PRO_MON_PLUS,
    codes::PRO_YEAR,
    codes::YOUTH,
    codes::ADVANCED,
    codes::FLAGSHIP,
    codes::EXTRA,
    codes::EXTRA_INTL,
    codes::EXTRA38,
];
const FREE_CODES: &[&str] = &[
    codes::FREE,
    codes::FREE_MON,
    codes::FREE_MON_INTL,
    codes::GIFT,
    codes::PRO_TRIAL_MON,
    codes::PRO_TRIAL_YEAR,
    codes::ACTIVITY,
    codes::BONUS28,
    codes::BONUS29,
    codes::BONUS30,
    codes::BONUS_INTL,
];

fn label_of(code: &str) -> Option<&'static str> {
    use codes::*;
    Some(match code {
        FREE => "免费版每日额度",
        PRO_MON => "专业版包月",
        PRO_YEAR => "专业版包年",
        PRO_MON_PLUS => "专业版包月（升级包）",
        GIFT => "专业版体验",
        ACTIVITY => "成长计划",
        FREE_MON => "专业版日额度",
        EXTRA => "积分加油包",
        YOUTH => "青春版",
        ADVANCED => "进阶版",
        FLAGSHIP => "旗舰版",
        BONUS28 => "赠送积分（28）",
        BONUS29 => "赠送积分（29）",
        BONUS30 => "赠送积分（30）",
        FREE_MON_INTL => "国际版月额度",
        EXTRA_INTL => "国际版加油包",
        BONUS_INTL => "国际版赠送积分",
        EXTRA38 => "积分加油包（38）",
        PRO_TRIAL_MON => "专业版试用（月）",
        PRO_TRIAL_YEAR => "专业版试用（年）",
        _ => return None,
    })
}

fn is_daily(code: &str) -> bool {
    code == codes::FREE
}

fn plan_priority(code: Option<&str>) -> i32 {
    use codes::*;
    let Some(code) = code else { return 7 };
    if [
        PRO_MON,
        PRO_MON_PLUS,
        PRO_YEAR,
        YOUTH,
        ADVANCED,
        FLAGSHIP,
        PRO_TRIAL_MON,
        PRO_TRIAL_YEAR,
        FREE_MON,
    ]
    .contains(&code)
    {
        return 1;
    }
    if code == BONUS28 {
        return 2;
    }
    if code == EXTRA || code == EXTRA38 {
        return 3;
    }
    if [ACTIVITY, BONUS29, BONUS30, GIFT].contains(&code) {
        return 4;
    }
    if code == FREE {
        return 6;
    }
    7
}

fn is_plan_base(code: Option<&str>) -> bool {
    use codes::*;
    let Some(code) = code else { return false };
    [
        FLAGSHIP,
        ADVANCED,
        YOUTH,
        PRO_MON,
        PRO_YEAR,
        PRO_MON_PLUS,
        PRO_TRIAL_MON,
        PRO_TRIAL_YEAR,
        GIFT,
        FREE,
        FREE_MON,
        FREE_MON_INTL,
    ]
    .contains(&code)
}

fn is_bonus(code: Option<&str>) -> bool {
    use codes::*;
    let Some(code) = code else { return false };
    [ACTIVITY, BONUS28, BONUS29, BONUS30].contains(&code)
}

// ─── 数值 / 时间工具 ────────────────────────────────────────────────

fn number(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
}

fn integer(value: Option<&Value>) -> Option<i64> {
    let n = number(value)?;
    if n >= i64::MAX as f64 {
        return None;
    }
    Some(n.floor() as i64)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn parse_naive(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let y = num(0..4)?;
    let mo = num(5..7)?;
    let d = num(8..10)?;
    let h = num(11..13)?;
    let mi = num(14..16)?;
    let s = num(17..19)?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let days = days_from_civil(y, mo, d);
    Some((days * 86_400 + h * 3_600 + mi * 60 + s - 8 * 3_600) * 1000)
}

/// 把接口里的时间字段（`YYYY-MM-DD HH:MM:SS`（北京时间）或秒/毫秒时间戳）转成毫秒。
fn billing_time(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(text) = value.as_str() {
        if let Some(ms) = parse_naive(text.trim()) {
            return Some(ms);
        }
    }
    let n = integer(Some(value))?;
    if n <= 0 {
        return None;
    }
    Some(if n < 100_000_000_000 { n * 1000 } else { n })
}

fn today_string(now_ms: i64) -> String {
    let days = (now_ms + 8 * 3_600_000).div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

// ─── 请求层 ─────────────────────────────────────────────────────────

pub(crate) fn auth_expired(message: &str) -> Error {
    Error::coded(message, "quota_auth_expired").with_hint(
        "在 WorkBuddy AI 客户端里打开「积分 / 成长中心」页面（看到积分数字即可）→ 回到切换坞点「重新捕获当前账号」。",
        Some("recapture"),
    )
}

fn session_missing() -> Error {
    Error::coded(
        "这份账号快照里还没有 WorkBuddy 国际版网页会话 Cookie",
        "quota_session_missing",
    )
    .with_hint(
        "先在 WorkBuddy AI 客户端里登录并打开一次「积分 / 成长中心」页面，再回到切换坞重新捕获当前账号。",
        Some("recapture"),
    )
}

fn token_encrypted() -> Error {
    Error::coded(
        "WorkBuddy AI 客户端把登录令牌加密保存了，这份快照里也没有网页会话 Cookie",
        "quota_session_missing",
    )
    .with_hint(
        "先在 WorkBuddy AI 客户端打开「积分 / 成长中心」页面（看到积分数字即可）再重新捕获；或者从 Agent2API 导出这个国际版账号后导入切换坞（带明文令牌，可直接查额度）。",
        Some("recapture"),
    )
}

fn decode_b64(data: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(data).ok()
}

/// 从快照文件里拼出 Cookie 头（`session=…; session_2=…`）。
pub(crate) fn cookie_header(files: &[Value], now: i64) -> Result<String> {
    let Some(file) = files
        .iter()
        .find(|f| {
            f["path"]
                .as_str()
                .is_some_and(|path| crate::canonical_path(path) == crate::WEB_SESSION_FILE)
        })
    else {
        return Err(session_missing());
    };
    let raw = decode_b64(file["data"].as_str().unwrap_or("")).ok_or_else(session_missing)?;
    let session: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let cookies = session["cookies"].as_array().cloned().unwrap_or_default();
    let mut parts = Vec::new();
    let mut saw_expired = false;
    for cookie in &cookies {
        let name = cookie["name"].as_str().unwrap_or("");
        let value = cookie["value"].as_str().unwrap_or("");
        if name.is_empty() || value.is_empty() {
            continue;
        }
        if let Some(expires) = cookie["expiresAt"].as_i64() {
            if expires > 0 && expires < now + 60_000 {
                saw_expired = true;
                continue;
            }
        }
        parts.push(format!("{name}={value}"));
    }
    if parts.is_empty() {
        if saw_expired {
            return Err(auth_expired("WorkBuddy 网页会话已过期"));
        }
        return Err(session_missing());
    }
    Ok(parts.join("; "))
}

/// 查询额度用的认证方式：捕获的账号用网页会话 Cookie；从 Agent2API 导入的账号
/// 没有网页会话，改用导出里带的 Bearer 令牌 + UID（和 Agent2API 的 workbuddy 插件一致）。
pub(crate) enum Auth {
    Bearer {
        token: String,
        uid: String,
        enterprise_id: String,
        department: String,
        account_type: String,
    },
    Cookie(String),
}

pub(crate) fn bearer_expired() -> Error {
    Error::coded("WorkBuddy 国际版导出令牌已失效", "quota_auth_expired").with_hint(
        "请到 Agent2API 里重新登录这个国际版账号并重新导出，再在切换坞里重新导入；若只是临时失败，也可以稍后重试。",
        None,
    )
}

fn payload(value: &Value) -> &Value {
    value
        .pointer("/Response/Data")
        .or_else(|| value.pointer("/Response"))
        .or_else(|| value.get("data"))
        .unwrap_or(value)
}

fn post(path: &str, auth: &Auth, body: &Value) -> Result<Value> {
    let headers = match auth {
        Auth::Cookie(cookie) => json!({
            "Content-Type": "application/json",
            "Accept": "application/json, text/plain, */*",
            "Accept-Language": "en-US,en;q=0.9",
            "Language": "en-US",
            "X-Client-Platform": "web",
            "X-Domain": DOMAIN,
            "User-Agent": WEB_UA,
            "Origin": ORIGIN,
            "Referer": format!("{ORIGIN}/profile/growth-center"),
            "Cookie": cookie,
        }),
        Auth::Bearer { token, uid, enterprise_id, department, .. } => {
            let mut headers = json!({
                "Content-Type": "application/json",
                "Accept": "application/json, text/plain, */*",
                "Accept-Language": "en",
                "Authorization": format!("Bearer {token}"),
                "X-User-Id": uid,
                "X-Domain": DOMAIN,
                "X-Requested-With": "XMLHttpRequest",
                "X-Product": "SaaS",
                "User-Agent": BEARER_UA,
                "Origin": ORIGIN,
                "Referer": format!("{ORIGIN}/profile/growth-center"),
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
    let (status, text) = sdk::http_request_ex(
        "POST",
        &format!("{ORIGIN}{path}"),
        headers,
        Some(&body.to_string()),
        Some(20_000),
    )
    .map_err(|error| {
        Error::coded(
            format!("查询 WorkBuddy 国际版额度失败：{}", error.message),
            "quota_network",
        )
    })?;
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status == 401 || status == 403 || parsed.get("error").and_then(Value::as_str) == Some("invalid_token") {
        return Err(match auth {
            Auth::Bearer { .. } => bearer_expired(),
            Auth::Cookie(_) => auth_expired("WorkBuddy 国际版网页会话已失效"),
        });
    }
    if !(200..300).contains(&status) {
        return Err(Error::coded(
            format!("WorkBuddy 国际版额度接口返回 HTTP {status}"),
            "quota_http",
        ));
    }
    if parsed.get("error").and_then(Value::as_str).is_some() {
        return Err(Error::coded(
            "WorkBuddy 国际版额度接口返回错误",
            "quota_bad_response",
        ));
    }
    Ok(parsed)
}

// ─── 数据解析 ───────────────────────────────────────────────────────

fn capacity(resource: &Value) -> (Option<f64>, Option<f64>) {
    let detail = if resource["CapacityType"] == 4 {
        resource["SlicePeriodUsageDetails"]
            .as_array()
            .and_then(|items| items.first())
    } else {
        None
    };
    let (total, left) = if let Some(detail) = detail {
        (
            number(detail.get("SlicePeriodCapacitySizePrecise")),
            number(detail.get("SlicePeriodCapacityRemainPrecise")),
        )
    } else {
        (
            number(resource.get("CycleCapacitySizePrecise")),
            number(resource.get("CycleCapacityRemainPrecise")),
        )
    };
    (
        total,
        left.map(|left| total.map(|total| left.min(total)).unwrap_or(left)),
    )
}

fn resource_of(item: &Value) -> Value {
    let code = item.get("PackageCode").and_then(Value::as_str).unwrap_or("");
    let daily = is_daily(code);
    let (total, left) = capacity(item);
    let name = item
        .get("PackageName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .or_else(|| label_of(code))
        .unwrap_or(code);
    let mut pack = serde_json::Map::new();
    pack.insert("name".into(), json!(name));
    pack.insert("packageCode".into(), json!(code));
    pack.insert("isDaily".into(), json!(daily));
    // Swift 端 QuotaPack.id 是 String?，ResourceId 在真实响应里可能是数字，统一转成字符串。
    if let Some(id) = item.get("ResourceId").filter(|id| !id.is_null()) {
        let text = match id {
            Value::String(text) => text.trim().to_string(),
            other => other.to_string(),
        };
        if !text.is_empty() && text != "\"\"" {
            pack.insert("id".into(), json!(text));
        }
    }
    for (key, value) in [
        ("total", total),
        ("left", left),
        (
            "used",
            total
                .zip(left)
                .map(|(total, left)| (total - left).max(0.0)),
        ),
    ] {
        if let Some(value) = value {
            pack.insert(key.into(), json!(value));
        }
    }
    let start = billing_time(item.get("DeductionStartTime"))
        .or_else(|| billing_time(item.get("CycleStartTime")));
    let expire = if daily {
        billing_time(item.get("CycleEndTime"))
    } else {
        billing_time(item.get("DeductionEndTime"))
            .or_else(|| billing_time(item.get("ExpiredTime")))
            .or_else(|| billing_time(item.get("PackageEndTime")))
            .or_else(|| billing_time(item.get("CycleEndTime")))
    };
    let refresh = if daily {
        None
    } else {
        billing_time(item.get("CycleEndTime")).map(|t| t.saturating_add(1000))
    };
    for (key, value) in [
        ("startAt", start),
        ("createAt", billing_time(item.get("CreateTime"))),
        ("expireAt", expire),
        ("refreshAt", refresh),
    ] {
        if let Some(value) = value {
            pack.insert(key.into(), json!(value));
        }
    }
    pack.insert(
        "autoRenew".into(),
        json!(number(item.get("AutoRenewFlag")) == Some(1.0)),
    );
    if let Some(reason) = item
        .get("AccountAttributes")
        .and_then(Value::as_array)
        .and_then(|attributes| {
            attributes.iter().find(|attribute| {
                attribute.get("Key").and_then(Value::as_str) == Some("grantReason")
            })
        })
        .and_then(|attribute| attribute.get("Value"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
    {
        pack.insert("grantReason".into(), json!(reason));
    }
    Value::Object(pack)
}

fn summary(auth: &Auth) -> Option<(f64, f64)> {
    let result = post(SUMMARY_PATH, auth, &json!({})).ok()?;
    let body = payload(&result);
    let rows = body.get("Packages").and_then(Value::as_array)?;
    let mut total = 0.0;
    let mut left = 0.0;
    for row in rows {
        let size = number(row.get("CycleTotalCapacity"))?;
        let remain = number(row.get("CycleRemainCapacity"))?;
        total += size;
        left += remain.min(size);
    }
    Some((total, left))
}

fn pages(auth: &Auth, path: &str, package_codes: &[&str], extra: &Value, now: i64) -> Result<Vec<Value>> {
    let mut accounts: Vec<Value> = Vec::new();
    for page in 1..=10 {
        let mut body = json!({
            "PageNumber": page,
            "PageSize": 200,
            "PackageCodes": package_codes,
            "Status": [0, 3],
        });
        if let (Some(target), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                target.insert(key.clone(), value.clone());
            }
        }
        let result = post(path, auth, &body)?;
        let data = payload(&result);
        let rows = match data.get("Accounts").and_then(Value::as_array) {
            Some(rows) => rows.clone(),
            None => {
                let detail = data
                    .get("msg")
                    .or_else(|| data.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("积分包数据缺少 Accounts");
                return Err(Error::coded(
                    format!("WorkBuddy 额度接口返回异常：{detail}"),
                    "quota_bad_response",
                ));
            }
        };
        if rows.len() > 200 {
            return Err(Error::coded("积分包超过页长，余额未知", "quota_bad_response"));
        }
        let total = match data.get("TotalCount") {
            None | Some(Value::Null) => None,
            value => match number(value) {
                Some(n) if n.fract() == 0.0 && n <= 2000.0 => Some(n as usize),
                _ => return Err(Error::coded("积分包总数无效，余额未知", "quota_bad_response")),
            },
        };
        accounts.extend(rows.iter().cloned());
        if total.is_some_and(|total| accounts.len() > total) {
            return Err(Error::coded("积分包页数与总数不一致，余额未知", "quota_bad_response"));
        }
        if total == Some(accounts.len()) || rows.len() < 200 {
            if let Some(total) = total {
                if accounts.len() < total {
                    return Err(Error::coded("积分包分页未完成，余额未知", "quota_bad_response"));
                }
            }
            return Ok(accounts);
        }
    }
    let _ = now;
    Err(Error::coded("积分包超过 10 页护栏，余额未知", "quota_bad_response"))
}

/// 主入口：`params.files` 为快照文件数组（`{path, data(base64)}`）。
///
/// 导入账号用明文令牌 + UID 认证；访问令牌过期或临期时先用 refreshToken
/// 自动续期，续期结果放在返回的 `snapshotUpdate` 里交给基座写回 vault。
/// 捕获的账号若客户端保留了明文令牌也走 Bearer，否则用网页会话 Cookie。
pub fn query(params: &Value) -> Result<Value> {
    let files = params["files"].as_array().cloned().unwrap_or_default();
    let now = sdk::now();
    let mut imported_state = crate::import::parse_snapshot(&files);
    let mut refreshed = false;

    let (auth_mode, who) = if let Some(mut current) = imported_state.clone() {
        // 导入自 Agent2API 的账号：用快照里的明文令牌 + UID 认证。
        if crate::token::needs_refresh(&current, now) {
            current = crate::token::refresh(&current, now)?;
            refreshed = true;
            imported_state = Some(current.clone());
        }
        let pseudo = json!({
            "auth": { "expiresAt": current.expires_at },
            "account": current.account,
        });
        let who = crate::identity(&pseudo);
        let uid = who["uid"].as_str().unwrap_or("").to_string();
        if uid.is_empty() {
            return Err(Error::coded("快照里没有 WorkBuddy 国际版账号 UID", "bad_snapshot"));
        }
        let mode = bearer_mode(&current.access_token, &current.account, uid);
        (mode, who)
    } else {
        let Some(auth_file) = files
            .iter()
            .find(|f| {
                f["path"]
                    .as_str()
                    .is_some_and(|path| crate::canonical_path(path) == crate::AUTH_FILE)
            })
        else {
            return Err(Error::coded("这份账号快照里没有 WorkBuddy 国际版登录文件", "bad_snapshot"));
        };
        let auth_raw = decode_b64(auth_file["data"].as_str().unwrap_or(""))
            .ok_or_else(|| Error::coded("快照里的登录文件不是有效 base64", "bad_snapshot"))?;
        let auth_text = String::from_utf8(auth_raw)
            .map_err(|_| Error::coded("WorkBuddy 国际版登录文件不是有效 UTF-8", "auth_corrupt"))?;
        let auth = crate::parse_auth(&auth_text)?;
        let who = crate::identity(&auth);
        if who["uid"].as_str().unwrap_or("").is_empty() {
            return Err(Error::coded("快照里没有 WorkBuddy 国际版账号 UID", "bad_snapshot"));
        }
        let token_raw = &auth["auth"]["accessToken"];
        let plain_token = token_raw
            .as_str()
            .map(str::trim)
            .filter(|token| !token.is_empty());
        if let Some(token) = plain_token {
            let uid = who["uid"].as_str().unwrap_or("").to_string();
            let mode = bearer_mode(token, &auth["account"], uid);
            (mode, who)
        } else {
            // 客户端加密的令牌无法读取：退回快照里的网页会话 Cookie。
            match cookie_header(&files, now) {
                Ok(cookie) => (Auth::Cookie(cookie), who),
                Err(error) if error.code.as_deref() == Some("quota_session_missing") => {
                    if token_raw.is_object() {
                        return Err(token_encrypted());
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        }
    };

    let mut result = match fetch_quota(&auth_mode, &who, now) {
        Ok(value) => value,
        // 访问令牌被提前作废：用 refreshToken 续期一次再重试。
        Err(error) if error.code.as_deref() == Some("quota_auth_expired") && !refreshed => {
            let Some(current) = imported_state.clone() else {
                return Err(error);
            };
            let next = crate::token::refresh(&current, now)?;
            let who = crate::identity(&json!({
                "auth": { "expiresAt": next.expires_at },
                "account": next.account,
            }));
            let uid = who["uid"].as_str().unwrap_or("").to_string();
            let mode = bearer_mode(&next.access_token, &next.account, uid);
            imported_state = Some(next);
            refreshed = true;
            fetch_quota(&mode, &who, now)?
        }
        Err(error) => return Err(error),
    };
    if refreshed {
        if let Some(current) = imported_state.as_ref() {
            result["snapshotUpdate"] = crate::import::snapshot_update(&files, current, now);
        }
    }
    Ok(result)
}

pub(crate) fn bearer_mode(token: &str, account: &Value, uid: String) -> Auth {
    Auth::Bearer {
        token: token.to_string(),
        uid,
        enterprise_id: account["enterpriseId"].as_str().unwrap_or("").trim().to_string(),
        department: account["departmentFullName"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string(),
        account_type: account["type"].as_str().unwrap_or("").trim().to_string(),
    }
}

fn fetch_enterprise(auth_mode: &Auth, who: &Value, now: i64) -> Result<Value> {
    let result = post(ENTERPRISE_PATH, auth_mode, &json!({}))?;
    let body = payload(&result);
    let usage = body.get("data").unwrap_or(body);
    let limit = number(usage.get("limitNum").or_else(|| usage.get("limit_num")));
    let credit = number(usage.get("credit").or_else(|| usage.get("used_num")));
    let unlimited = limit == Some(-1.0);
    let total = limit.filter(|value| *value >= 0.0);
    let left = total
        .zip(credit)
        .map(|(limit, credit)| (limit - credit).max(0.0));
    let account_type = match auth_mode {
        Auth::Bearer { account_type, .. } => account_type.as_str(),
        Auth::Cookie(_) => "",
    };
    let edition = match account_type {
        "ultimate" => "ultimate",
        "exclusive" => "exclusive",
        _ => "enterprise",
    };
    Ok(json!({
        "supported": true,
        "fetchedAt": now,
        "kind": "enterprise",
        "unlimited": unlimited,
        "editionType": edition,
        "isPro": true,
        "isTrial": false,
        "planName": "企业版",
        "planLabel": "WorkBuddy 国际版企业账号",
        "status": "企业",
        "expireAt": Value::Null,
        "refreshAt": billing_time(usage.get("cycleResetTime")),
        "autoRenew": false,
        "total": if unlimited { Value::Null } else { json!(total) },
        "left": if unlimited { Value::Null } else { json!(left) },
        "used": credit,
        "planLeft": Value::Null,
        "bonusLeft": Value::Null,
        "packs": [],
        "uid": who["uid"],
    }))
}

/// 用给定认证方式实际拉取积分汇总 + 付费包 + 免费包并标准化。
fn fetch_quota(auth_mode: &Auth, who: &Value, now: i64) -> Result<Value> {
    if let Auth::Bearer { enterprise_id, .. } = auth_mode {
        if !enterprise_id.is_empty() {
            return fetch_enterprise(auth_mode, who, now);
        }
    }
    // 汇总接口失败不致命（交给积分包累加），但 401 / 网络错误要直接报出来。
    let mut total: Option<f64> = None;
    let mut left: Option<f64> = None;
    match post(SUMMARY_PATH, &auth_mode, &json!({})) {
        Ok(result) => {
            let body = payload(&result);
            if let Some(rows) = body.get("Packages").and_then(Value::as_array) {
                let mut sum_total = 0.0;
                let mut sum_left = 0.0;
                let mut ok = true;
                for row in rows {
                    match (
                        number(row.get("CycleTotalCapacity")),
                        number(row.get("CycleRemainCapacity")),
                    ) {
                        (Some(size), Some(remain)) => {
                            sum_total += size;
                            sum_left += remain.min(size);
                        }
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    total = Some(sum_total);
                    left = Some(sum_left);
                }
            }
        }
        Err(error) if error.code.as_deref() == Some("quota_auth_expired") => return Err(error),
        Err(_) => {}
    }

    let day = today_string(now);
    let paid = pages(
        &auth_mode,
        PAID_PATH,
        PAID_CODES,
        &json!({ "NeedRenewInfo": true }),
        now,
    )?;
    let free = pages(
        &auth_mode,
        FREE_PATH,
        FREE_CODES,
        &json!({
            "SlicePeriodStartTime": format!("{day} 00:00:00"),
            "SlicePeriodEndTime": format!("{day} 23:59:59"),
        }),
        now,
    )?;

    // 按 ResourceId 去重
    let mut seen = std::collections::HashSet::new();
    let mut resources: Vec<Value> = Vec::new();
    for row in paid.into_iter().chain(free) {
        let id = row.get("ResourceId").filter(|v| !v.is_null()).map(Value::to_string);
        if let Some(id) = &id {
            if id != "\"\"" && !seen.insert(id.clone()) {
                continue;
            }
        }
        resources.push(row);
    }

    let mut packs: Vec<Value> = resources.iter().map(resource_of).collect();
    packs.sort_by(|a, b| {
        plan_priority(a.get("packageCode").and_then(Value::as_str))
            .cmp(&plan_priority(b.get("packageCode").and_then(Value::as_str)))
            .then_with(|| {
                a.get("expireAt")
                    .and_then(Value::as_i64)
                    .unwrap_or(i64::MAX)
                    .cmp(&b.get("expireAt").and_then(Value::as_i64).unwrap_or(i64::MAX))
            })
    });

    let aggregate = |field: &str| -> Option<f64> {
        packs.iter().try_fold(0.0, |sum, item| {
            number(item.get(field)).map(|value| sum + value)
        })
    };
    total = total.or_else(|| aggregate("total"));
    left = left.or_else(|| aggregate("left"));
    let used = total.zip(left).map(|(total, left)| (total - left).max(0.0));

    let find = |wanted: &[&str]| -> Option<Value> {
        packs.iter().find(|item| {
            item.get("packageCode")
                .and_then(Value::as_str)
                .is_some_and(|code| wanted.contains(&code))
        }).cloned()
    };
    let flagship = find(&[codes::FLAGSHIP]);
    let advanced = find(&[codes::ADVANCED]);
    let pro = find(&[codes::PRO_YEAR, codes::PRO_MON, codes::PRO_MON_PLUS]);
    let youth = find(&[codes::YOUTH]);
    let trial = find(&[codes::PRO_TRIAL_MON, codes::PRO_TRIAL_YEAR]);
    let active = flagship
        .clone()
        .or(advanced.clone())
        .or(pro.clone())
        .or(youth.clone())
        .or(trial.clone())
        .or_else(|| packs.first().cloned());
    let edition = if flagship.is_some() {
        "flagship"
    } else if advanced.is_some() {
        "advanced"
    } else if youth.is_some() && pro.is_none() {
        "youth"
    } else if pro.is_some() {
        "pro"
    } else if trial.is_some() {
        "pro_trial"
    } else {
        "free"
    };
    let plan_name = match edition {
        "free" => "Free".to_string(),
        "pro_trial" => "Trial".to_string(),
        _ => active
            .as_ref()
            .and_then(|item| item.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    };
    let status_label = match edition {
        "free" => "免费",
        "pro_trial" => "试用",
        _ => "付费",
    };
    let sum_left = |filter: fn(Option<&str>) -> bool| -> Option<i64> {
        packs
            .iter()
            .filter(|item| filter(item.get("packageCode").and_then(Value::as_str)))
            .try_fold(0.0, |sum, item| number(item.get("left")).map(|left| sum + left))
            .map(|sum| sum.floor() as i64)
    };

    Ok(json!({
        "supported": true,
        "fetchedAt": now,
        "kind": "personal",
        "unlimited": false,
        "editionType": edition,
        "isPro": pro.is_some(),
        "isTrial": trial.is_some() && pro.is_none() && advanced.is_none() && flagship.is_none() && youth.is_none(),
        "planName": plan_name,
        "planLabel": active.as_ref().and_then(|item| item.get("name")).cloned().unwrap_or(Value::Null),
        "status": status_label,
        "expireAt": active.as_ref().and_then(|item| item.get("expireAt")).cloned().unwrap_or(Value::Null),
        "refreshAt": active.as_ref().and_then(|item| item.get("refreshAt")).cloned().unwrap_or(Value::Null),
        "autoRenew": active.as_ref().and_then(|item| item.get("autoRenew")).and_then(Value::as_bool).unwrap_or(false),
        "total": total,
        "left": left,
        "used": used,
        "planLeft": sum_left(is_plan_base),
        "bonusLeft": sum_left(is_bonus),
        "packs": packs,
        "uid": who["uid"],
    }))
}

/// 兼容入口：测试里也用它确认汇总函数能单独跑通。
#[allow(dead_code)]
pub fn summary_only(cookie: &str) -> Option<(f64, f64)> {
    summary(&Auth::Cookie(cookie.to_string()))
}
