//! Loomy 本机会话共享状态。
//!
//! Loomy 桌面端把全部本机会话/项目保存在单个 `~/.loomy/data/loomy.sqlite` 里，
//! `conversations` / `projects` 都没有账号归属字段；切换账号只更换登录态 Cookie 与
//! Local Storage，不会切换会话库。因此所有已保存账号天然共享同一份本机会话，
//! 无法按账号拆分，也不需要手动开启或关闭共享。这里只向基座报告「原生常开」状态与
//! 当前本机会话/项目数量，并附带说明文案；关闭请求会被明确拒绝。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;

const DB: &str = "~/.loomy/data/loomy.sqlite";
const NOTE: &str = "Loomy 客户端的本机会话库不区分账号，切换账号只更换登录态，所有已保存账号天然共享同一份本机会话与项目，无需手动开启或关闭。";

fn count(sql: &str) -> i64 {
    if !sdk::fs_exists(DB) {
        return 0;
    }
    sdk::sqlite_query(DB, sql)
        .ok()
        .and_then(|rows| rows.first().cloned())
        .and_then(|row| row["n"].as_i64().or_else(|| row["n"].as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(0)
}

/// `sessions.sharing.status`：Loomy 本机会话天然由全部账号共享，固定为开启且不可切换。
pub fn sharing_status() -> Value {
    let sessions = count("SELECT COUNT(*) AS n FROM conversations WHERE deleted_at IS NULL");
    let projects = count("SELECT COUNT(*) AS n FROM projects WHERE deleted_at IS NULL");
    json!({
        "supported": true,
        "enabled": true,
        "locked": true,
        "note": NOTE,
        "sessions": sessions,
        "projects": projects,
        "updatedAt": 0,
    })
}

/// `sessions.sharing.set`：开启是幂等的（本来就是开启状态）；关闭会被拒绝并说明原因。
pub fn sharing_set(params: &Value) -> Result<Value> {
    let enabled = params["enabled"].as_bool().unwrap_or(false);
    if !enabled {
        return Err(Error::coded(NOTE, "session_sharing_always_on"));
    }
    let mut value = sharing_status();
    value["appWasRunning"] = json!(false);
    value["relaunched"] = json!(false);
    Ok(value)
}
