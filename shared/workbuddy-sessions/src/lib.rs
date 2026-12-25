//! WorkBuddy / WorkBuddy 国际版 共用的本机会话与项目迁移、共享能力。
//!
//! 客户端把会话与项目（工作空间）的归属记录在 `<数据目录>/workbuddy.db`：
//! - `sessions.user_id`：会话属于哪个账号；消息内容、工具结果、回滚记录都在
//!   `<数据目录>/projects/` 下按会话 id 存放，不区分账号，所以只改归属即可继续；
//! - `spaces.user_id`：项目（工作空间）属于哪个账号；`space_folders` 按 `space_id`
//!   关联，不需要改动；会话通过 `space_id` 跟着项目走；
//! - `session_model_switch_events.user_id`：会话内模型切换记录，同步改归属；
//! - `<数据目录>/<uid>/sidebar-list-snapshot.json`：侧栏首屏缓存，迁移/共享后删掉，
//!   客户端下次启动会按数据库重新生成。
//!
//! 云端会话（`transport = 'cloud'`）由服务器管理，不在本地迁移/共享范围内。
//!
//! 会话共享（`set_sharing` / `apply_shared`）：客户端只显示 `user_id = 当前账号` 的会话，
//! 所以共享的做法是「所有本机活跃会话/项目始终归属当前登录账号」——开启时把全部本机会话
//! 归到当前账号并记下原始归属；之后每次切换账号，插件的 `apply` 调用 `apply_shared`
//! 把全部本机会话改归新登录的账号，于是任何账号都能看到并继续全部本机会话。关闭共享时
//! 按开启时记下的原始归属把会话/项目尽量还给各账号（共享期间新建的会话留在当前账号）。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;
use std::collections::{HashMap, HashSet};

fn valid_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 64
        && uid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn db_path(data_dir: &str) -> String {
    format!("{data_dir}/workbuddy.db")
}

fn snapshot_path(data_dir: &str, uid: &str) -> String {
    format!("{data_dir}/{uid}/sidebar-list-snapshot.json")
}

fn marker_path(data_dir: &str) -> String {
    format!("{data_dir}/switchdock-shared-sessions.json")
}

fn sqlite_error(error: Error) -> Error {
    Error::coded(error.message, "sqlite_failed").with_hint("读取会话数据库失败。", None)
}

fn query_rows(db: &str, sql: &str) -> Result<Vec<Value>> {
    sdk::sqlite_query(db, sql).map_err(sqlite_error)
}

fn try_count(db: &str, sql: &str) -> Result<i64> {
    let rows = query_rows(db, sql)?;
    Ok(rows
        .first()
        .and_then(|row| row["n"].as_i64())
        .unwrap_or(0))
}

fn count(db: &str, sql: &str) -> i64 {
    try_count(db, sql).unwrap_or(0)
}

fn table_exists(db: &str, table: &str) -> bool {
    let sql = format!(
        "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = '{table}'"
    );
    count(db, &sql) > 0
}

const ACTIVE: &str = "(deleted_at IS NULL OR deleted_at = -1)";
const LOCAL_ONLY: &str = "COALESCE(transport, 'local') != 'cloud'";

fn session_filter_p(prefix: &str, uid: &str) -> String {
    format!(
        "{prefix}user_id = '{uid}' AND ({prefix}deleted_at IS NULL OR {prefix}deleted_at = -1) \
         AND COALESCE({prefix}transport, 'local') != 'cloud'"
    )
}

fn session_filter(uid: &str) -> String {
    session_filter_p("", uid)
}

fn cloud_session_filter(uid: &str) -> String {
    format!("user_id = '{uid}' AND {ACTIVE} AND transport = 'cloud'")
}

fn project_filter(uid: &str) -> String {
    format!("user_id = '{uid}' AND {ACTIVE} AND {LOCAL_ONLY}")
}

fn cloud_project_filter(uid: &str) -> String {
    format!("user_id = '{uid}' AND {ACTIVE} AND transport = 'cloud'")
}

fn all_local_session_filter() -> String {
    format!("{ACTIVE} AND {LOCAL_ONLY}")
}

fn id_filter(ids: &[String]) -> String {
    let list = ids
        .iter()
        .map(|id| format!("'{id}'"))
        .collect::<Vec<_>>()
        .join(",");
    format!("id IN ({list})")
}

fn project_count(db: &str, table: &str, filter: &str) -> i64 {
    if !table_exists(db, table) {
        return 0;
    }
    count(db, &format!("SELECT COUNT(*) AS n FROM {table} WHERE {filter}"))
}

// ─── 汇总与列表 ──────────────────────────────────────────────────────

/// 统计某个账号在本机可迁移的会话/项目数量（供迁移弹窗预览）。
pub fn summary(data_dir: &str, uid: &str) -> Result<Value> {
    let uid = uid.trim();
    if !valid_uid(uid) {
        return Err(Error::coded("账号 UID 不合法", "bad_params"));
    }
    let db = db_path(data_dir);
    if !sdk::fs_exists(&db) {
        return Ok(json!({
            "uid": uid,
            "available": false,
            "sessions": 0,
            "projects": 0,
            "cloudSessions": 0,
            "cloudProjects": 0,
        }));
    }
    let sessions = count(&db, &format!("SELECT COUNT(*) AS n FROM sessions WHERE {}", session_filter(uid)));
    let projects = project_count(&db, "spaces", &project_filter(uid));
    let cloud_sessions = count(&db, &format!("SELECT COUNT(*) AS n FROM sessions WHERE {}", cloud_session_filter(uid)));
    let cloud_projects = project_count(&db, "spaces", &cloud_project_filter(uid));
    Ok(json!({
        "uid": uid,
        "available": true,
        "sessions": sessions,
        "projects": projects,
        "cloudSessions": cloud_sessions,
        "cloudProjects": cloud_projects,
    }))
}

/// 列出某个账号在本机的活跃本地会话（供迁移弹窗勾选多个会话）。
pub fn list(data_dir: &str, uid: &str) -> Result<Value> {
    let uid = uid.trim();
    if !valid_uid(uid) {
        return Err(Error::coded("账号 UID 不合法", "bad_params"));
    }
    let db = db_path(data_dir);
    if !sdk::fs_exists(&db) {
        return Ok(json!({ "uid": uid, "available": false, "sessions": [] }));
    }
    let has_spaces = table_exists(&db, "spaces");
    let filter = session_filter_p("s.", uid);
    let sql = if has_spaces {
        format!(
            "SELECT s.id AS id, \
                    COALESCE(NULLIF(s.custom_title, ''), s.title, '') AS title, \
                    s.created_at AS createdAt, s.updated_at AS updatedAt, \
                    COALESCE(s.last_activity_at, s.updated_at) AS lastActivityAt, \
                    COALESCE(s.space_id, '') AS spaceId, COALESCE(sp.name, '') AS spaceName \
             FROM sessions s LEFT JOIN spaces sp ON sp.id = s.space_id \
             WHERE {filter} \
             ORDER BY COALESCE(s.last_activity_at, s.updated_at) DESC, s.created_at DESC LIMIT 500"
        )
    } else {
        format!(
            "SELECT s.id AS id, \
                    COALESCE(NULLIF(s.custom_title, ''), s.title, '') AS title, \
                    s.created_at AS createdAt, s.updated_at AS updatedAt, \
                    COALESCE(s.last_activity_at, s.updated_at) AS lastActivityAt, \
                    COALESCE(s.space_id, '') AS spaceId, '' AS spaceName \
             FROM sessions s WHERE {filter} \
             ORDER BY COALESCE(s.last_activity_at, s.updated_at) DESC, s.created_at DESC LIMIT 500"
        )
    };
    let rows = query_rows(&db, &sql)?;
    let sessions: Vec<Value> = rows
        .into_iter()
        .filter_map(|row| {
            let id = row["id"].as_str()?.trim().to_string();
            if id.is_empty() {
                return None;
            }
            let raw_title = row["title"].as_str().unwrap_or("").trim();
            let title = if raw_title.is_empty() { "未命名会话" } else { raw_title };
            Some(json!({
                "id": id,
                "title": title,
                "createdAt": row["createdAt"].as_i64().unwrap_or(0),
                "updatedAt": row["updatedAt"].as_i64().unwrap_or(0),
                "lastActivityAt": row["lastActivityAt"].as_i64().unwrap_or(0),
                "spaceId": row["spaceId"].as_str().unwrap_or(""),
                "spaceName": row["spaceName"].as_str().unwrap_or(""),
            }))
        })
        .collect();
    Ok(json!({ "uid": uid, "available": true, "sessions": sessions }))
}

// ─── 备份 / 回滚 ─────────────────────────────────────────────────────

fn restore_database(db: &str, raw: &[u8]) -> Result<()> {
    // 先把可能残留的 WAL 删掉，避免回写主库后被旧 WAL 覆盖。
    let _ = sdk::fs_remove(&format!("{db}-wal"));
    let _ = sdk::fs_remove(&format!("{db}-shm"));
    sdk::fs_write_bytes(db, raw, Some(0o600))
}

fn remove_all_sidebar_snapshots(data_dir: &str) {
    let Ok(entries) = sdk::fs_list(data_dir) else { return };
    for entry in entries {
        let Some(name) = entry["name"].as_str() else { continue };
        if name.is_empty()
            || name.starts_with('.')
            || name.contains('/')
            || entry["isDir"].as_bool() != Some(true)
        {
            continue;
        }
        let snap = snapshot_path(data_dir, name);
        if sdk::fs_exists(&snap) {
            let _ = sdk::fs_remove(&snap);
        }
    }
}

fn backup_migration(data_dir: &str, raw: &[u8], from_uid: &str, to_uid: &str, now: i64) -> Result<String> {
    let backup_dir = format!(
        "{data_dir}/backups/switchdock-session-migrations/{}-to-{}-{now}",
        &from_uid[..from_uid.len().min(8)],
        &to_uid[..to_uid.len().min(8)]
    );
    let backup_path = format!("{backup_dir}/workbuddy.db");
    sdk::fs_write_bytes(&backup_path, raw, Some(0o600))
        .map_err(|e| e.with_hint("没有写入迁移备份，已取消迁移。", None))?;
    for uid in [from_uid, to_uid] {
        let snap = snapshot_path(data_dir, uid);
        if let Some(bytes) = sdk::fs_read_bytes(&snap).unwrap_or(None) {
            let name = format!("{uid}-sidebar-list-snapshot.json");
            let _ = sdk::fs_write_bytes(&format!("{backup_dir}/{name}"), &bytes, Some(0o600));
        }
    }
    Ok(backup_path)
}

fn backup_sharing(data_dir: &str, raw: &[u8], now: i64) -> Result<String> {
    let backup_path = format!("{data_dir}/backups/switchdock-session-sharing/{now}/workbuddy.db");
    sdk::fs_write_bytes(&backup_path, raw, Some(0o600))
        .map_err(|e| e.with_hint("没有写入会话共享备份，已取消操作。", None))?;
    Ok(backup_path)
}

fn quit_if_running(bundle: &str, app_label: &str) -> Result<bool> {
    let was_running = sdk::app_running(bundle);
    if was_running && sdk::app_quit(bundle)? {
        return Err(Error::coded(
            format!("{app_label}没有响应退出请求，请手动退出客户端后重试。"),
            "client_busy",
        ));
    }
    Ok(was_running)
}

// ─── 迁移 ────────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn migrate_after_quit(
    data_dir: &str,
    db: &str,
    from_uid: &str,
    to_uid: &str,
    raw: &[u8],
    now: i64,
    selected: Option<&[String]>,
) -> Result<Value> {
    let has_spaces = table_exists(db, "spaces");
    let total_sessions = try_count(db, &format!("SELECT COUNT(*) AS n FROM sessions WHERE {}", session_filter(from_uid)))?;
    let (sessions_before, move_projects) = match selected {
        Some(ids) => {
            let n = try_count(
                db,
                &format!(
                    "SELECT COUNT(*) AS n FROM sessions WHERE {} AND {}",
                    session_filter(from_uid),
                    id_filter(ids)
                ),
            )?;
            (n, total_sessions > 0 && n == total_sessions)
        }
        None => (total_sessions, true),
    };
    let projects_before = if move_projects && has_spaces {
        try_count(db, &format!("SELECT COUNT(*) AS n FROM spaces WHERE {}", project_filter(from_uid)))?
    } else {
        0
    };
    let cloud_sessions = try_count(db, &format!("SELECT COUNT(*) AS n FROM sessions WHERE {}", cloud_session_filter(from_uid)))?;
    let cloud_projects = if has_spaces {
        try_count(db, &format!("SELECT COUNT(*) AS n FROM spaces WHERE {}", cloud_project_filter(from_uid)))?
    } else {
        0
    };

    if sessions_before == 0 && projects_before == 0 {
        if selected.is_some() && (cloud_sessions > 0 || cloud_projects > 0) && total_sessions == 0 {
            return Err(Error::coded(
                "所选会话不可在本地迁移：源账号只有云端会话/项目，云端记录由服务器管理。",
                "sessions_cloud_only",
            ));
        }
        let message = if selected.is_some() {
            "所选会话不存在或不属于源账号，没有可迁移的内容。"
        } else if cloud_sessions > 0 || cloud_projects > 0 {
            "源账号只有云端会话/项目，云端记录由服务器管理，无法在本机迁移。"
        } else {
            "源账号在本机没有可迁移的会话或项目。"
        };
        let code = if selected.is_none() && (cloud_sessions > 0 || cloud_projects > 0) {
            "sessions_cloud_only"
        } else {
            "nothing_to_migrate"
        };
        return Err(Error::coded(message, code));
    }

    // 迁移前备份数据库与两个账号的侧栏缓存，出错时用 raw 回滚数据库。
    let backup_path = backup_migration(data_dir, raw, from_uid, to_uid, now)?;

    let work = || -> Result<Value> {
        // 1) 会话归属
        if sessions_before > 0 {
            let scope = match selected {
                Some(ids) => format!("{} AND {}", session_filter(from_uid), id_filter(ids)),
                None => session_filter(from_uid),
            };
            let sql = format!("UPDATE sessions SET user_id = '{to_uid}' WHERE {scope}");
            sdk::sqlite_exec(db, &sql)?;
        }
        // 2) 项目（工作空间）归属：迁移全部会话时一并迁移；只迁部分会话时项目保留在源账号
        if projects_before > 0 && has_spaces {
            let sql = format!(
                "UPDATE spaces SET user_id = '{to_uid}' WHERE {}",
                project_filter(from_uid)
            );
            sdk::sqlite_exec(db, &sql)?;
        }
        // 3) 会话内模型切换记录（只迁移刚移走的本地会话）
        if sessions_before > 0 && table_exists(db, "session_model_switch_events") {
            let sql = match selected {
                Some(ids) => format!(
                    "UPDATE session_model_switch_events SET user_id = '{to_uid}' \
                     WHERE user_id = '{from_uid}' AND session_id IN ({})",
                    ids.iter()
                        .map(|id| format!("'{id}'"))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                None => format!(
                    "UPDATE session_model_switch_events SET user_id = '{to_uid}' \
                     WHERE user_id = '{from_uid}' AND session_id IN \
                     (SELECT id FROM sessions WHERE user_id = '{to_uid}' AND {ACTIVE} AND {LOCAL_ONLY})"
                ),
            };
            sdk::sqlite_exec(db, &sql)?;
        }
        // 4) 删掉源/目标账号的侧栏首屏缓存，让客户端按迁移后的数据库重建
        for uid in [from_uid, to_uid] {
            let snap = snapshot_path(data_dir, uid);
            if sdk::fs_exists(&snap) {
                let _ = sdk::fs_remove(&snap);
            }
        }
        // 5) 复核：剩余应为 0，实际迁移数 = 迁移前 - 迁移后剩余
        let left_sessions = match selected {
            Some(ids) => try_count(
                db,
                &format!(
                    "SELECT COUNT(*) AS n FROM sessions WHERE {} AND {}",
                    session_filter(from_uid),
                    id_filter(ids)
                ),
            )?,
            None => try_count(db, &format!("SELECT COUNT(*) AS n FROM sessions WHERE {}", session_filter(from_uid)))?,
        };
        let left_projects = if move_projects && has_spaces {
            try_count(db, &format!("SELECT COUNT(*) AS n FROM spaces WHERE {}", project_filter(from_uid)))?
        } else {
            0
        };
        Ok(json!({
            "movedSessions": (sessions_before - left_sessions).max(0),
            "movedProjects": (projects_before - left_projects).max(0),
            "skippedCloudSessions": cloud_sessions,
            "skippedCloudProjects": cloud_projects,
            "backupPath": backup_path,
            "migratedAt": now,
        }))
    };

    match work() {
        Ok(mut value) => {
            value["fromUid"] = json!(from_uid);
            value["toUid"] = json!(to_uid);
            Ok(value)
        }
        Err(error) => {
            let _ = restore_database(db, raw);
            Err(error.with_hint(
                "迁移过程中出错，已恢复迁移前的会话数据库。",
                None,
            ))
        }
    }
}

/// 把源账号 `from_uid` 的本机会话与项目归属迁移到目标账号 `to_uid`。
/// `session_ids = Some([...])` 时只迁移所选会话（全选时一并迁移项目，部分选择时项目保留）；
/// `None` 时迁移源账号全部本机会话和项目（兼容旧行为）。
/// `relaunch = true` 时迁移完成后重新拉起客户端（目标账号已是当前登录账号的场景）；
/// `relaunch = false` 时保持客户端关闭，由基座接着调用切换账号流程拉起目标账号。
pub fn migrate(
    data_dir: &str,
    bundle: &str,
    app_label: &str,
    from_uid: &str,
    to_uid: &str,
    relaunch: bool,
    session_ids: Option<&[String]>,
) -> Result<Value> {
    let from_uid = from_uid.trim();
    let to_uid = to_uid.trim();
    if !valid_uid(from_uid) || !valid_uid(to_uid) {
        return Err(Error::coded("源账号或目标账号 UID 不合法", "bad_params"));
    }
    if from_uid == to_uid {
        return Err(Error::coded("源账号和目标账号不能是同一个账号", "bad_params"));
    }
    let selected: Option<Vec<String>> = match session_ids {
        None => None,
        Some(list) => {
            if list.is_empty() {
                return Err(Error::coded("请至少选择一个要迁移的会话", "bad_params"));
            }
            if list.len() > 2000 {
                return Err(Error::coded("一次最多迁移 2000 个会话", "bad_params"));
            }
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for id in list {
                let id = id.trim();
                if !valid_session_id(id) {
                    return Err(Error::coded("会话 ID 不合法", "bad_params"));
                }
                if seen.insert(id.to_string()) {
                    out.push(id.to_string());
                }
            }
            Some(out)
        }
    };
    let db = db_path(data_dir);
    if !sdk::fs_exists(&db) {
        return Err(Error::coded(
            "没有找到 WorkBuddy 客户端的本机会话数据库，请先登录一次客户端。",
            "sessions_missing",
        ));
    }
    let has_spaces = table_exists(&db, "spaces");
    let total_sessions = try_count(&db, &format!("SELECT COUNT(*) AS n FROM sessions WHERE {}", session_filter(from_uid)))?;
    let total_projects = if has_spaces {
        try_count(&db, &format!("SELECT COUNT(*) AS n FROM spaces WHERE {}", project_filter(from_uid)))?
    } else {
        0
    };
    let cloud_sessions = try_count(&db, &format!("SELECT COUNT(*) AS n FROM sessions WHERE {}", cloud_session_filter(from_uid)))?;
    let cloud_projects = if has_spaces {
        try_count(&db, &format!("SELECT COUNT(*) AS n FROM spaces WHERE {}", cloud_project_filter(from_uid)))?
    } else {
        0
    };
    let (ready_sessions, ready_projects) = match &selected {
        Some(ids) => {
            let n = try_count(
                &db,
                &format!(
                    "SELECT COUNT(*) AS n FROM sessions WHERE {} AND {}",
                    session_filter(from_uid),
                    id_filter(ids)
                ),
            )?;
            let move_projects = total_sessions > 0 && n == total_sessions;
            (n, if move_projects { total_projects } else { 0 })
        }
        None => (total_sessions, total_projects),
    };
    if ready_sessions == 0 && ready_projects == 0 {
        if selected.is_none() && (cloud_sessions > 0 || cloud_projects > 0) {
            return Err(Error::coded(
                format!(
                    "源账号只有云端会话/项目（{cloud_sessions} 个会话、{cloud_projects} 个项目），云端记录由服务器管理，无法在本机迁移。"
                ),
                "sessions_cloud_only",
            ));
        }
        let message = if selected.is_some() {
            "所选会话不存在或不属于源账号，没有可迁移的内容。"
        } else {
            "源账号在本机没有可迁移的会话或项目。"
        };
        return Err(Error::coded(message, "nothing_to_migrate"));
    }

    let was_running = quit_if_running(bundle, app_label)?;
    let raw = match sdk::fs_read_bytes(&db)? {
        Some(bytes) => bytes,
        None => {
            if was_running {
                let _ = sdk::app_launch(bundle);
            }
            return Err(Error::coded("无法读取 WorkBuddy 会话数据库", "sqlite_failed"));
        }
    };
    let now = sdk::now();
    match migrate_after_quit(data_dir, &db, from_uid, to_uid, &raw, now, selected.as_deref()) {
        Ok(mut value) => {
            value["appWasRunning"] = json!(was_running);
            let launched = if relaunch {
                sdk::app_launch(bundle).unwrap_or(false)
            } else {
                false
            };
            value["relaunched"] = json!(launched);
            Ok(value)
        }
        Err(error) => {
            // migrate_after_quit 已经回滚数据库；把客户端恢复到迁移前状态。
            if was_running {
                let _ = sdk::app_launch(bundle);
            }
            Err(error)
        }
    }
}

// ─── 会话共享 ────────────────────────────────────────────────────────

fn read_sharing_marker(data_dir: &str) -> Option<Value> {
    let bytes = sdk::fs_read_bytes(&marker_path(data_dir)).ok().flatten()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    (value["enabled"].as_bool() == Some(true)).then_some(value)
}

fn parse_owner_map(marker: &Value, key: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(object) = marker[key].as_object() {
        for (id, owner) in object {
            if let Some(owner) = owner.as_str() {
                if valid_session_id(id) && valid_uid(owner) {
                    map.insert(id.clone(), owner.to_string());
                }
            }
        }
    }
    map
}

fn write_sharing_marker(
    data_dir: &str,
    now: i64,
    session_owners: &HashMap<String, String>,
    space_owners: &HashMap<String, String>,
) -> Result<()> {
    let sessions: serde_json::Map<String, Value> = session_owners
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let spaces: serde_json::Map<String, Value> = space_owners
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let value = json!({
        "version": 1,
        "enabled": true,
        "updatedAt": now,
        "owners": Value::Object(sessions),
        "spaceOwners": Value::Object(spaces),
    });
    let bytes = serde_json::to_vec(&value).map_err(|_| Error::coded("无法保存会话共享状态", "fs_failed"))?;
    sdk::fs_write_bytes(&marker_path(data_dir), &bytes, Some(0o600))
        .map_err(|e| e.with_hint("无法写入会话共享状态文件。", None))
}

/// 返回当前插件是否处于会话共享状态及可共享的本机会话数量。
pub fn sharing_status(data_dir: &str) -> Result<Value> {
    let marker = read_sharing_marker(data_dir);
    let enabled = marker.is_some();
    let db = db_path(data_dir);
    let (sessions, projects) = if sdk::fs_exists(&db) {
        let filter = all_local_session_filter();
        let s = count(&db, &format!("SELECT COUNT(*) AS n FROM sessions WHERE {filter}"));
        let p = if table_exists(&db, "spaces") {
            count(&db, &format!("SELECT COUNT(*) AS n FROM spaces WHERE {filter}"))
        } else {
            0
        };
        (s, p)
    } else {
        (0, 0)
    };
    Ok(json!({
        "supported": true,
        "enabled": enabled,
        "sessions": sessions,
        "projects": projects,
        "updatedAt": marker.as_ref().and_then(|m| m["updatedAt"].as_i64()).unwrap_or(0),
    }))
}

fn collect_owner_map(
    db: &str,
    table: &str,
    filter: &str,
    existing: &mut HashMap<String, String>,
) -> Result<()> {
    if !table_exists(db, table) {
        return Ok(());
    }
    let rows = query_rows(
        db,
        &format!("SELECT id, user_id FROM {table} WHERE {filter}"),
    )?;
    for row in rows {
        let Some(id) = row["id"].as_str() else { continue };
        let Some(owner) = row["user_id"].as_str() else { continue };
        if valid_session_id(id) && valid_uid(owner) && !existing.contains_key(id) {
            existing.insert(id.to_string(), owner.to_string());
        }
    }
    Ok(())
}

fn chunked<T: Clone>(items: &[T], size: usize) -> Vec<Vec<T>> {
    items.chunks(size).map(|chunk| chunk.to_vec()).collect()
}

fn restore_rows(db: &str, table: &str, id_col: &str, owners: &HashMap<String, String>, active_filter: &str) -> Result<()> {
    let entries: Vec<(String, String)> = owners
        .iter()
        .filter(|(id, owner)| valid_session_id(id) && valid_uid(owner))
        .map(|(id, owner)| (id.clone(), owner.clone()))
        .collect();
    for batch in chunked(&entries, 150) {
        let cases = batch
            .iter()
            .map(|(id, owner)| format!("WHEN '{id}' THEN '{owner}'"))
            .collect::<Vec<_>>()
            .join(" ");
        let ids = batch
            .iter()
            .map(|(id, _)| format!("'{id}'"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "UPDATE {table} SET user_id = CASE {id_col} {cases} ELSE user_id END \
             WHERE {id_col} IN ({ids}) AND {active_filter}"
        );
        sdk::sqlite_exec(db, &sql)?;
    }
    Ok(())
}

/// 开启 / 关闭会话共享。开启时把全部本机会话与项目归到当前登录账号 `uid`，并记录原始归属；
/// 关闭时按开启时记录的归属把会话/项目还给各账号（共享期间新建、未记录归属的会话留在当前账号）。
/// 客户端正在运行时会先退出，完成后重新拉起。
pub fn set_sharing(data_dir: &str, bundle: &str, app_label: &str, enabled: bool, uid: &str) -> Result<Value> {
    let db = db_path(data_dir);
    if !sdk::fs_exists(&db) {
        return Err(Error::coded(
            "没有找到 WorkBuddy 客户端的本机会话数据库，请先登录一次客户端。",
            "sessions_missing",
        ));
    }
    if !enabled {
        let Some(marker) = read_sharing_marker(data_dir) else {
            return Ok(json!({
                "enabled": false,
                "restoredSessions": 0,
                "restoredProjects": 0,
                "appWasRunning": false,
                "relaunched": false,
                "updatedAt": sdk::now(),
            }));
        };
        let session_owners = parse_owner_map(&marker, "owners");
        let space_owners = parse_owner_map(&marker, "spaceOwners");
        let was_running = quit_if_running(bundle, app_label)?;
        let raw = match sdk::fs_read_bytes(&db)? {
            Some(bytes) => bytes,
            None => {
                if was_running {
                    let _ = sdk::app_launch(bundle);
                }
                return Err(Error::coded("无法读取 WorkBuddy 会话数据库", "sqlite_failed"));
            }
        };
        let now = sdk::now();
        let backup_path = backup_sharing(data_dir, &raw, now)?;
        let work = || -> Result<()> {
            if !space_owners.is_empty() {
                restore_rows(&db, "spaces", "id", &space_owners, &format!("{ACTIVE} AND {LOCAL_ONLY}"))?;
            }
            if !session_owners.is_empty() {
                restore_rows(&db, "sessions", "id", &session_owners, &format!("{ACTIVE} AND {LOCAL_ONLY}"))?;
                if table_exists(&db, "session_model_switch_events") {
                    let entries: Vec<(String, String)> = session_owners
                        .iter()
                        .filter(|(id, owner)| valid_session_id(id) && valid_uid(owner))
                        .map(|(id, owner)| (id.clone(), owner.clone()))
                        .collect();
                    for batch in chunked(&entries, 150) {
                        let cases = batch
                            .iter()
                            .map(|(id, owner)| format!("WHEN '{id}' THEN '{owner}'"))
                            .collect::<Vec<_>>()
                            .join(" ");
                        let ids = batch
                            .iter()
                            .map(|(id, _)| format!("'{id}'"))
                            .collect::<Vec<_>>()
                            .join(",");
                        let sql = format!(
                            "UPDATE session_model_switch_events SET user_id = CASE session_id {cases} ELSE user_id END \
                             WHERE session_id IN ({ids})"
                        );
                        sdk::sqlite_exec(&db, &sql)?;
                    }
                }
            }
            remove_all_sidebar_snapshots(data_dir);
            sdk::fs_remove(&marker_path(data_dir))?;
            Ok(())
        };
        return match work() {
            Ok(()) => {
                let launched = if was_running { sdk::app_launch(bundle).unwrap_or(false) } else { false };
                Ok(json!({
                    "enabled": false,
                    "restoredSessions": session_owners.len(),
                    "restoredProjects": space_owners.len(),
                    "backupPath": backup_path,
                    "appWasRunning": was_running,
                    "relaunched": launched,
                    "updatedAt": now,
                }))
            }
            Err(error) => {
                let _ = restore_database(&db, &raw);
                if was_running {
                    let _ = sdk::app_launch(bundle);
                }
                Err(error.with_hint("关闭会话共享时出错，已恢复操作前的会话数据库。", None))
            }
        };
    }

    let uid = uid.trim();
    if !valid_uid(uid) {
        return Err(Error::coded(
            "请先在客户端登录一个账号，再开启会话共享。",
            "signed_out",
        ));
    }
    let was_running = quit_if_running(bundle, app_label)?;
    let raw = match sdk::fs_read_bytes(&db)? {
        Some(bytes) => bytes,
        None => {
            if was_running {
                let _ = sdk::app_launch(bundle);
            }
            return Err(Error::coded("无法读取 WorkBuddy 会话数据库", "sqlite_failed"));
        }
    };
    let now = sdk::now();
    let has_spaces = table_exists(&db, "spaces");
    let mut session_owners = read_sharing_marker(data_dir)
        .map(|m| parse_owner_map(&m, "owners"))
        .unwrap_or_default();
    let mut space_owners = read_sharing_marker(data_dir)
        .map(|m| parse_owner_map(&m, "spaceOwners"))
        .unwrap_or_default();
    let prepare = (|| -> Result<()> {
        collect_owner_map(&db, "sessions", &all_local_session_filter(), &mut session_owners)?;
        if has_spaces {
            collect_owner_map(&db, "spaces", &all_local_session_filter(), &mut space_owners)?;
        }
        Ok(())
    })();
    if let Err(error) = prepare {
        if was_running {
            let _ = sdk::app_launch(bundle);
        }
        return Err(error);
    }
    let backup_path = match backup_sharing(data_dir, &raw, now) {
        Ok(path) => path,
        Err(error) => {
            if was_running {
                let _ = sdk::app_launch(bundle);
            }
            return Err(error);
        }
    };
    let work = || -> Result<(i64, i64)> {
        let active_local = all_local_session_filter();
        sdk::sqlite_exec(
            &db,
            &format!("UPDATE sessions SET user_id = '{uid}' WHERE {active_local}"),
        )?;
        if has_spaces {
            sdk::sqlite_exec(
                &db,
                &format!("UPDATE spaces SET user_id = '{uid}' WHERE {active_local}"),
            )?;
        }
        if table_exists(&db, "session_model_switch_events") {
            sdk::sqlite_exec(
                &db,
                &format!(
                    "UPDATE session_model_switch_events SET user_id = '{uid}' \
                     WHERE session_id IN (SELECT id FROM sessions WHERE user_id = '{uid}' AND {active_local})"
                ),
            )?;
        }
        remove_all_sidebar_snapshots(data_dir);
        write_sharing_marker(data_dir, now, &session_owners, &space_owners)?;
        let sessions = try_count(&db, &format!("SELECT COUNT(*) AS n FROM sessions WHERE {active_local}"))?;
        let projects = if has_spaces {
            try_count(&db, &format!("SELECT COUNT(*) AS n FROM spaces WHERE {active_local}"))?
        } else {
            0
        };
        Ok((sessions, projects))
    };
    match work() {
        Ok((sessions, projects)) => {
            let launched = if was_running { sdk::app_launch(bundle).unwrap_or(false) } else { false };
            Ok(json!({
                "enabled": true,
                "sessions": sessions,
                "projects": projects,
                "ownerCount": session_owners.len(),
                "backupPath": backup_path,
                "appWasRunning": was_running,
                "relaunched": launched,
                "updatedAt": now,
            }))
        }
        Err(error) => {
            let _ = restore_database(&db, &raw);
            let _ = sdk::fs_remove(&marker_path(data_dir));
            if was_running {
                let _ = sdk::app_launch(bundle);
            }
            Err(error.with_hint("开启会话共享时出错，已恢复操作前的会话数据库。", None))
        }
    }
}

/// 切换账号时由插件的 `apply` 调用：若已开启会话共享，把全部本机会话/项目改归新登录账号，
/// 并清掉各账号的侧栏缓存。返回是否处于共享模式。
pub fn apply_shared(data_dir: &str, target_uid: &str) -> Result<bool> {
    let target_uid = target_uid.trim();
    if !valid_uid(target_uid) {
        return Ok(false);
    }
    if read_sharing_marker(data_dir).is_none() {
        return Ok(false);
    }
    let db = db_path(data_dir);
    if !sdk::fs_exists(&db) {
        return Ok(false);
    }
    let active_local = all_local_session_filter();
    sdk::sqlite_exec(
        &db,
        &format!("UPDATE sessions SET user_id = '{target_uid}' WHERE {active_local}"),
    )?;
    if table_exists(&db, "spaces") {
        sdk::sqlite_exec(
            &db,
            &format!("UPDATE spaces SET user_id = '{target_uid}' WHERE {active_local}"),
        )?;
    }
    if table_exists(&db, "session_model_switch_events") {
        sdk::sqlite_exec(
            &db,
            &format!(
                "UPDATE session_model_switch_events SET user_id = '{target_uid}' \
                 WHERE session_id IN (SELECT id FROM sessions WHERE user_id = '{target_uid}' AND {active_local})"
            ),
        )?;
    }
    remove_all_sidebar_snapshots(data_dir);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_validation_blocks_sql_metacharacters() {
        assert!(valid_uid("5fba53b3-d8fb-4a79-a2f9-174109eba3d6"));
        assert!(valid_uid("uid_1"));
        assert!(!valid_uid(""));
        assert!(!valid_uid("a' OR '1'='1"));
        assert!(!valid_uid("a b"));
        assert!(!valid_uid(&"x".repeat(65)));
    }

    #[test]
    fn session_id_validation_blocks_sql_metacharacters() {
        assert!(valid_session_id("9d7e4c58-3b0d-47de-90d7-c36f2d3b1fda"));
        assert!(!valid_session_id(""));
        assert!(!valid_session_id("x' OR '1'='1"));
        assert!(!valid_session_id("a b"));
    }

    #[test]
    fn filters_only_touch_local_active_rows() {
        let filter = session_filter("u1");
        assert!(filter.contains("user_id = 'u1'"));
        assert!(filter.contains("deleted_at IS NULL OR deleted_at = -1"));
        assert!(filter.contains("!= 'cloud'"));
        let cloud = cloud_session_filter("u1");
        assert!(cloud.contains("transport = 'cloud'"));
        let ids = id_filter(&["a".to_string(), "b".to_string()]);
        assert_eq!(ids, "id IN ('a','b')");
    }
}
