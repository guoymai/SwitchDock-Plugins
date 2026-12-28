//! Loomy 多开：在一个隔离的临时用户数据目录里再启动一个 Loomy 窗口，
//! 并用指定账号快照写入该目录的登录态，不影响主目录 `~/.loomy` 的当前账号。
//!
//! Loomy 打包版把 userData 路径写死为 `~/.loomy`，常规 `--user-data-dir` 会被
//! `requestSingleInstanceLock()` 拦截；其官方验收钩子 `--package-validation` +
//! `LOOMY_VALIDATION_USER_DATA` 可以指定临时用户数据目录，但要求目录直接位于
//! Node `os.tmpdir()` 下且名字以 `loomy-package-qa-` 开头。因此这里把新实例的
//! `TMPDIR` 设为 `/tmp`，数据目录固定为 `/tmp/loomy-package-qa-sd-<账号指纹>`。
//! 临时目录可能被系统清理，重新点击「多开」会按快照重建登录态。

use super::*;

const INSTANCE_ROOT: &str = "/tmp";
const INSTANCE_PREFIX: &str = "loomy-package-qa-sd-";
const INSTANCE_COOKIES: &str = "Partitions/loomy-auth/Cookies";
const INSTANCE_LEVELDB_DIRS: [&str; 2] = [
    "Partitions/loomy-auth/Local Storage/leveldb",
    "Local Storage/leveldb",
];
const MAIN_DATA_DIR: &str = "~/.loomy/data";
const MAIN_ARTIFACTS_DIR: &str = "~/.loomy/artifacts";

/// 首次为某个多开账号准备目录时，从主 Loomy 的本地会话库克隆一份快照（项目、会话、消息与产物）。
/// 已存在该多开账号自己的 `data/loomy.sqlite` 时直接保留，不覆盖它上次关闭前的内容。
/// 文件优先用 APFS 写时复制克隆（几乎不占额外空间），失败自动退化为普通复制。
fn seed_session_data(dir: &str) -> Result<bool> {
    let profile_db = format!("{dir}/data/loomy.sqlite");
    if sdk::fs_exists(&profile_db) {
        return Ok(false);
    }
    let mut seeded = false;
    let main_db = format!("{MAIN_DATA_DIR}/loomy.sqlite");
    if sdk::fs_exists(&main_db) {
        sdk::fs_copy(&main_db, &profile_db, true).map_err(|e| {
            Error::coded(
                format!("复制 Loomy 会话库快照失败：{}", e.message),
                "instance_seed_failed",
            )
        })?;
        // 主 Loomy 运行时最近的会话可能在 WAL 里；一并克隆，-shm 让 SQLite 自己重建。
        let main_wal = format!("{main_db}-wal");
        if sdk::fs_exists(&main_wal) {
            let _ = sdk::fs_copy(&main_wal, &format!("{profile_db}-wal"), true);
        }
        seeded = true;
    }
    if sdk::fs_exists(MAIN_ARTIFACTS_DIR) {
        let profile_artifacts = format!("{dir}/artifacts");
        sdk::fs_copy(MAIN_ARTIFACTS_DIR, &profile_artifacts, true).map_err(|e| {
            Error::coded(
                format!("复制 Loomy 产物快照失败：{}", e.message),
                "instance_seed_failed",
            )
        })?;
        seeded = true;
    }
    Ok(seeded)
}

fn instance_suffix(uid: &str, name: &str) -> String {
    let seed = if !uid.trim().is_empty() {
        uid.trim().to_string()
    } else {
        format!("name:{}", name.trim())
    };
    let digest = Sha256::digest(seed.as_bytes());
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// 把快照里的原始路径（`~/.loomy/...`）映射到隔离实例目录。
fn relocated_path(dir: &str, original: &str) -> Result<String> {
    let rest = original
        .strip_prefix("~/.loomy/")
        .ok_or_else(|| Error::coded(format!("快照包含不支持的路径: {original}"), "bad_snapshot"))?;
    Ok(format!("{dir}/{rest}"))
}

fn clear_dir_files(dir: &str) {
    if let Ok(entries) = sdk::fs_list(dir) {
        for entry in entries {
            let name = entry["name"].as_str().unwrap_or("");
            if name.is_empty() || entry["isDir"].as_bool() == Some(true) || name == "LOCK" {
                continue;
            }
            let _ = sdk::fs_remove(&format!("{dir}/{name}"));
        }
    }
}

fn remove_cookie_sidecars(dir: &str) {
    for suffix in ["Cookies-journal", "Cookies-wal", "Cookies-shm"] {
        let _ = sdk::fs_remove(&format!("{dir}/Partitions/loomy-auth/{suffix}"));
    }
}

fn dir_has_entry(dir: &str, target: &str) -> bool {
    sdk::fs_list(dir)
        .map(|entries| entries.iter().any(|entry| entry["name"].as_str() == Some(target)))
        .unwrap_or(false)
}

fn launch_instance(dir: &str) -> Result<bool> {
    let args = vec!["--package-validation".to_string()];
    let env = vec![
        ("TMPDIR".to_string(), INSTANCE_ROOT.to_string()),
        ("LOOMY_VALIDATION_USER_DATA".to_string(), dir.to_string()),
    ];
    sdk::app_launch_with_options(BUNDLE, &args, &env, true)
}

pub fn open(params: &Value) -> Result<Value> {
    if !sdk::app_installed(BUNDLE) {
        return Err(Error::coded("没有找到 Loomy 客户端", "client_missing"));
    }
    let snapshot = &params["snapshot"];
    let files = snapshot["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        return Err(Error::coded("凭证快照为空，无法多开", "bad_snapshot"));
    }

    // 先完整校验快照，再动隔离目录。
    let mut writes: Vec<(String, Vec<u8>, u32)> = Vec::new();
    let mut has_cookie = false;
    for file in &files {
        let path = file["path"].as_str().unwrap_or("");
        let data = file["data"].as_str().unwrap_or("");
        if !allowed_path(path) {
            return Err(Error::coded(
                format!("快照包含不支持的路径: {path}"),
                "bad_snapshot",
            ));
        }
        if data.is_empty() {
            return Err(Error::coded("快照里的文件内容为空", "bad_snapshot"));
        }
        if path == IMPORT_FILE {
            continue;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| Error::coded("快照数据不是有效 base64", "bad_snapshot"))?;
        if path == COOKIES_FILE {
            if !bytes.starts_with(SQLITE_MAGIC) {
                return Err(Error::coded("快照里的 Cookies 不是有效的 SQLite 数据库", "bad_snapshot"));
            }
            has_cookie = true;
        }
        let mode = file["mode"].as_u64().unwrap_or(0o600) as u32;
        writes.push((path.to_string(), bytes, mode));
    }
    let imported = import_session(&files);
    if imported.is_none() && !has_cookie {
        return Err(Error::coded("快照里缺少 Loomy 的 Cookies 文件", "bad_snapshot"));
    }

    let uid = params["uid"].as_str().unwrap_or("");
    let name = params["name"].as_str().unwrap_or("");
    let suffix = instance_suffix(uid, name);
    let dir = format!("{INSTANCE_ROOT}/{INSTANCE_PREFIX}{suffix}");
    let profile_cookies = format!("{dir}/{INSTANCE_COOKIES}");

    // 这个账号的隔离实例还开着：不要改动正在使用的数据文件，直接唤起已有窗口。
    if sdk::fs_exists(&profile_cookies) && dir_has_entry(&dir, "SingletonLock") {
        let launched = launch_instance(&dir)?;
        return Ok(json!({
            "opened": launched,
            "launched": launched,
            "focused": true,
            "instance": { "id": suffix, "dir": dir },
            "appliedAt": sdk::now(),
        }));
    }

    remove_cookie_sidecars(&dir);
    for relative in INSTANCE_LEVELDB_DIRS {
        clear_dir_files(&format!("{dir}/{relative}"));
    }

    if let Some(imported) = &imported {
        // 导入账号是虚拟会话：隔离目录里需要一份 Cookies 库才能注入网站会话。
        if !sdk::fs_exists(&profile_cookies) {
            let base = sdk::fs_read_bytes(COOKIES_FILE)?.ok_or_else(|| {
                Error::coded(
                    "本机还没有 Loomy 的本地 Cookie 存储，请先在 Loomy 客户端登录一次，再回来多开",
                    "loomy_cookie_store_missing",
                )
            })?;
            if !base.starts_with(SQLITE_MAGIC) {
                return Err(Error::coded("本机 Loomy 的 Cookies 文件不是有效的 SQLite 数据库", "loomy_cookie_store_missing"));
            }
            sdk::fs_write_bytes(&profile_cookies, &base, Some(0o600))?;
        }
        let web_session = match exchange_web_session(&imported.token) {
            Ok(value) => value,
            Err(error) => {
                if !imported.web_session.is_empty() {
                    imported.web_session.clone()
                } else if matches!(error.code.as_deref(), Some("loomy_import_expired")) {
                    return Err(Error::coded(
                        "这个 Loomy 账号的登录已失效，请到 Agent2API 重新登录并导出后再导入",
                        "loomy_import_expired",
                    ));
                } else {
                    return Err(Error::coded(
                        format!("无法为导入的 Loomy 账号换取登录会话：{}", error.message),
                        "loomy_session_exchange_failed",
                    ));
                }
            }
        };
        inject_session_cookie_at(&profile_cookies, &web_session)?;
    } else {
        for (path, bytes, mode) in &writes {
            let target = relocated_path(&dir, path)?;
            sdk::fs_write_bytes(&target, bytes, Some(*mode))?;
        }
    }

    match session_token_at(&profile_cookies) {
        Ok(Some(_)) => {}
        _ => {
            return Err(Error::coded(
                "多开目录的登录态写入后无法读取，请重新捕获该账号后再试",
                "instance_prepare_failed",
            ));
        }
    }

    let seeded = seed_session_data(&dir)?;
    let launched = launch_instance(&dir)?;
    if !launched {
        return Err(Error::coded("Loomy 多开窗口没有成功启动", "instance_launch_failed"));
    }
    Ok(json!({
        "opened": true,
        "launched": true,
        "focused": false,
        "seeded": seeded,
        "instance": { "id": suffix, "dir": dir },
        "appliedAt": sdk::now(),
    }))
}
