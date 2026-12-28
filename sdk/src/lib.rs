//! SwitchDock 插件 SDK —— ABI 沿用 Agent2API 的 Wasm 插件调用约定：
//!
//! * 插件导入 `agent2api.call(ptr, len)` / `agent2api.read(ptr, capacity)` 两个宿主函数；
//! * 插件导出 `a2a_alloc` / `a2a_dispatch` / `a2a_message_limit` / `a2a_abi_version`；
//! * 所有调用都以 `{"method": "...", "params": {...}}` 的 JSON 帧进出。
//!
//! 因此 Agent2API 那套「JSON 帧 + 线性内存 + 每次调用重建实例」的插件范式可以直接
//! 移植过来，只是宿主能力从 HTTP / 账号池换成了文件、应用控制与时钟。

use serde::{Deserialize, Serialize};
pub use serde_json::{json, Value};

pub const ABI_VERSION: i32 = 1;
pub const MAX_MESSAGE: usize = 128 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Error {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// 面向用户的可选补充说明（例如下一步怎么操作）。基座只负责原样展示，不解释具体供应商。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// 可选的通用补救动作：`"recapture"` 表示建议用户重新捕获当前账号，`"open_client"` 表示建议用户打开客户端完成验证。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remedy: Option<String>,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None, hint: None, remedy: None }
    }
    pub fn coded(message: impl Into<String>, code: impl Into<String>) -> Self {
        Self { message: message.into(), code: Some(code.into()), hint: None, remedy: None }
    }
    pub fn unsupported() -> Self {
        Self::coded("插件不支持此操作", "unsupported")
    }
    /// 带上给用户的操作提示；`remedy` 可填 `"recapture"` 让基座在合适位置显示「重新捕获当前账号」。
    pub fn with_hint(mut self, hint: impl Into<String>, remedy: Option<&str>) -> Self {
        self.hint = Some(hint.into());
        self.remedy = remedy.map(str::to_string);
        self
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(target_arch = "wasm32")]
mod sys {
    #[link(wasm_import_module = "agent2api")]
    extern "C" {
        #[link_name = "call"]
        pub fn host_call(pointer: i32, length: i32) -> i32;
        #[link_name = "read"]
        pub fn host_read(pointer: i32, capacity: i32) -> i32;
    }
}

/// 向宿主发起一次能力调用（fs / app / clock …）。
pub fn host(method: &str, params: Value) -> Result<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (method, params);
        Err(Error::coded("插件只能由 Wasm 宿主调用", "host_only"))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let bytes = serde_json::to_vec(&json!({ "method": method, "params": params }))
            .map_err(|_| Error::new("插件请求无法编码"))?;
        if bytes.len() > MAX_MESSAGE {
            return Err(Error::new("插件请求过大"));
        }
        let length = unsafe { sys::host_call(bytes.as_ptr() as i32, bytes.len() as i32) };
        if length <= 0 || length as usize > MAX_MESSAGE {
            return Err(Error::coded("主程序返回长度无效", "host_bridge"));
        }
        let mut buffer = vec![0u8; length as usize];
        if unsafe { sys::host_read(buffer.as_mut_ptr() as i32, length) } != length {
            return Err(Error::coded("主程序返回内容不完整", "host_bridge"));
        }
        let reply: Value = serde_json::from_slice(&buffer)
            .map_err(|_| Error::coded("主程序返回内容无效", "host_bridge"))?;
        if let Some(error) = reply.get("error") {
            let error: Error = serde_json::from_value(error.clone())
                .unwrap_or_else(|_| Error::new("主程序调用失败"));
            return Err(error);
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }
}

// ───────────────────────────── 导出符号 ─────────────────────────────

#[no_mangle]
pub extern "C" fn a2a_abi_version() -> i32 {
    ABI_VERSION
}

#[no_mangle]
pub extern "C" fn a2a_message_limit() -> i32 {
    MAX_MESSAGE as i32
}

#[no_mangle]
pub extern "C" fn a2a_alloc(length: i32) -> i32 {
    if length < 0 || length as usize > MAX_MESSAGE {
        return 0;
    }
    let buffer = vec![0_u8; length as usize].into_boxed_slice();
    Box::into_raw(buffer) as *mut u8 as i32
}

/// 与 Agent2API 相同的帧处理：宿主写入 `{method, params}`，插件返回
/// `{"result": ...}` 或 `{"error": {...}}`，返回值高 32 位是长度、低 32 位是指针。
pub unsafe fn dispatch(
    pointer: i32,
    length: i32,
    handler: fn(&str, Value) -> Result<Value>,
) -> i64 {
    let result = if pointer <= 0 || length < 0 || length as usize > MAX_MESSAGE {
        Err(Error::new("插件输入长度无效"))
    } else {
        let buffer = Box::from_raw(std::ptr::slice_from_raw_parts_mut(
            pointer as *mut u8,
            length as usize,
        ));
        let input = serde_json::from_slice::<Value>(&buffer)
            .map_err(|_| Error::new("插件输入不是有效 JSON"));
        drop(buffer);
        input.and_then(|mut input| {
            let object = input.as_object_mut();
            let method = object
                .as_ref()
                .and_then(|o| o.get("method"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let params = object
                .and_then(|o| o.remove("params"))
                .unwrap_or(Value::Null);
            handler(&method, params)
        })
    };
    let reply = match result {
        Ok(result) => json!({ "result": result }),
        Err(error) => json!({ "error": error }),
    };
    let mut bytes = serde_json::to_vec(&reply).unwrap_or_default();
    if bytes.len() > MAX_MESSAGE {
        bytes = b"{\"error\":{\"message\":\"Plugin response exceeds limit\"}}".to_vec();
    }
    let length = bytes.len() as u64;
    let pointer = Box::into_raw(bytes.into_boxed_slice()) as *mut u8 as u32;
    ((length << 32) | pointer as u64) as i64
}

#[macro_export]
macro_rules! export_provider {
    ($handler:path) => {
        #[no_mangle]
        pub extern "C" fn a2a_dispatch(pointer: i32, length: i32) -> i64 {
            unsafe { $crate::dispatch(pointer, length, $handler) }
        }
    };
}

// ───────────────────────────── 便捷封装 ─────────────────────────────

pub fn now() -> i64 {
    host("clock.now", Value::Null)
        .ok()
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
}

pub fn log(level: &str, message: impl Into<String>) {
    let _ = host("log", json!({ "level": level, "message": message.into() }));
}

pub fn home() -> String {
    host("host.info", json!({}))
        .ok()
        .and_then(|v| v["home"].as_str().map(str::to_string))
        .unwrap_or_default()
}

pub fn expand(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        format!("{}/{}", home(), rest)
    } else if path == "~" {
        home()
    } else {
        path.to_string()
    }
}

/// 把绝对路径折叠回 `~/...`，便于快照里保存与机器无关的路径。
pub fn collapse(path: &str) -> String {
    let home = home();
    if !home.is_empty() {
        if let Some(rest) = path.strip_prefix(&home) {
            if rest.starts_with('/') {
                return format!("~{}", rest);
            }
        }
    }
    path.to_string()
}

pub fn fs_exists(path: &str) -> bool {
    host("fs.exists", json!({ "path": path }))
        .ok()
        .and_then(|v| v["exists"].as_bool())
        .unwrap_or(false)
}

pub fn fs_stat(path: &str) -> Result<Option<Value>> {
    match host("fs.stat", json!({ "path": path })) {
        Ok(v) if v["exists"].as_bool() == Some(false) => Ok(None),
        Ok(v) => Ok(Some(v)),
        Err(e) if e.code.as_deref() == Some("fs_not_found") => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn fs_read_text(path: &str) -> Result<Option<String>> {
    match host("fs.read", json!({ "path": path, "encoding": "utf8" })) {
        Ok(v) => Ok(Some(v["data"].as_str().unwrap_or("").to_string())),
        Err(e) if e.code.as_deref() == Some("fs_not_found") => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn fs_read_bytes(path: &str) -> Result<Option<Vec<u8>>> {
    use base64::Engine as _;
    match host("fs.read", json!({ "path": path, "encoding": "base64" })) {
        Ok(v) => {
            let raw = v["data"].as_str().unwrap_or("");
            base64::engine::general_purpose::STANDARD
                .decode(raw)
                .map(Some)
                .map_err(|_| Error::coded("宿主返回的 base64 无效", "host_bridge"))
        }
        Err(e) if e.code.as_deref() == Some("fs_not_found") => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn fs_write_bytes(path: &str, bytes: &[u8], mode: Option<u32>) -> Result<()> {
    use base64::Engine as _;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    let mut params = json!({ "path": path, "encoding": "base64", "data": data });
    if let Some(mode) = mode {
        params["mode"] = json!(mode);
    }
    host("fs.write", params).map(|_| ())
}

pub fn fs_remove(path: &str) -> Result<bool> {
    match host("fs.remove", json!({ "path": path })) {
        Ok(v) => Ok(v["removed"].as_bool().unwrap_or(false)),
        Err(e) if e.code.as_deref() == Some("fs_not_found") => Ok(false),
        Err(e) => Err(e),
    }
}

/// 递归复制文件或目录（目标父目录不存在会自动创建）。
/// `clone` 为 true 时 macOS 上优先用 APFS 写时复制克隆（`clonefile`），不支持则自动退化为普通复制。
pub fn fs_copy(from: &str, to: &str, clone: bool) -> Result<bool> {
    let v = host("fs.copy", json!({ "from": from, "to": to, "clone": clone }))?;
    Ok(v["cloned"].as_bool().unwrap_or(false))
}

pub fn fs_list(path: &str) -> Result<Vec<Value>> {
    match host("fs.list", json!({ "path": path })) {
        Ok(v) => Ok(v["entries"].as_array().cloned().unwrap_or_default()),
        Err(e) if e.code.as_deref() == Some("fs_not_found") => Ok(vec![]),
        Err(e) => Err(e),
    }
}

/// 读取当前宿主进程（switchdock-host）的祖先链（仅声明 `process: true` 的插件可用）。
/// 每项含 `pid / ppid / executable / bundlePath / bundleId`；不包含宿主自身。
pub fn process_ancestors() -> Result<Vec<Value>> {
    let value = host("process.ancestors", json!({}))?;
    Ok(value["ancestors"].as_array().cloned().unwrap_or_default())
}

pub fn app_installed(bundle: &str) -> bool {
    host("app.installed", json!({ "bundleId": bundle }))
        .ok()
        .and_then(|v| v["installed"].as_bool())
        .unwrap_or(false)
}

pub fn app_running(bundle: &str) -> bool {
    host("app.running", json!({ "bundleId": bundle }))
        .ok()
        .and_then(|v| v["running"].as_bool())
        .unwrap_or(false)
}

/// 请求客户端退出并等待其结束；返回等待结束后客户端是否仍在运行。
pub fn app_quit(bundle: &str) -> Result<bool> {
    let v = host("app.quit", json!({ "bundleId": bundle }))?;
    Ok(v["running"].as_bool().unwrap_or(true))
}

pub fn app_launch(bundle: &str) -> Result<bool> {
    let v = host("app.launch", json!({ "bundleId": bundle }))?;
    Ok(v["launched"].as_bool().unwrap_or(false))
}

/// 带启动参数拉起客户端（等价于 `open -b <bundle> --args ...`）。
pub fn app_launch_with_args(bundle: &str, args: &[String]) -> Result<bool> {
    app_launch_with_options(bundle, args, &[], false)
}

/// 带启动参数 / 环境变量 / 多开标记拉起客户端（宿主用 `open -n --env K=V -b <bundle> --args ...`）。
/// `env` 里的环境变量会注入到新启动的客户端进程。
pub fn app_launch_with_options(
    bundle: &str,
    args: &[String],
    env: &[(String, String)],
    new_instance: bool,
) -> Result<bool> {
    let env_obj: serde_json::Map<String, Value> = env
        .iter()
        .map(|(key, value)| (key.clone(), json!(value)))
        .collect();
    let v = host(
        "app.launch",
        json!({
            "bundleId": bundle,
            "args": args,
            "env": Value::Object(env_obj),
            "newInstance": new_instance,
        }),
    )?;
    Ok(v["launched"].as_bool().unwrap_or(false))
}
// ─────────────────────── SQLite / 钥匙串 / HTTP ───────────────────────

/// 对 `fs.roots` 内的 SQLite 数据库执行一条只读 SELECT，返回行对象数组（列名 → 值）。
pub fn sqlite_query(path: &str, sql: &str) -> Result<Vec<Value>> {
    let value = host("sqlite.query", json!({ "path": path, "sql": sql }))?;
    Ok(value["rows"].as_array().cloned().unwrap_or_default())
}

/// 对 `fs.roots` 内的 SQLite 数据库执行一条写语句（INSERT / UPDATE / DELETE / REPLACE），
/// 需在 wasm.json 里声明 `"sqlite_write": true`。
pub fn sqlite_exec(path: &str, sql: &str) -> Result<()> {
    host("sqlite.exec", json!({ "path": path, "sql": sql }))?;
    Ok(())
}

/// 读取钥匙串里 generic password 的明文（需在 wasm.json 的 `keychain.services` 里声明）。
pub fn keychain_password(service: &str) -> Result<String> {
    let value = host("keychain.generic_password", json!({ "service": service }))?;
    Ok(value["password"].as_str().unwrap_or("").to_string())
}

/// 发起一个 https 请求（主机需在 wasm.json 的 `net.hosts` 里声明），返回 `(状态码, 响应体)`。
pub fn http_request(method: &str, url: &str, headers: Value) -> Result<(i64, String)> {
    http_request_ex(method, url, headers, None, None)
}

/// 带请求体与超时的 http.request：返回 `(status, body)`。
pub fn http_request_ex(
    method: &str,
    url: &str,
    headers: Value,
    body: Option<&str>,
    timeout_ms: Option<u64>,
) -> Result<(i64, String)> {
    let mut params = json!({ "method": method, "url": url, "headers": headers });
    if let Some(body) = body {
        params["body"] = json!(body);
    }
    if let Some(ms) = timeout_ms {
        params["timeoutMs"] = json!(ms);
    }
    let value = host("http.request", params)?;
    Ok((
        value["status"].as_i64().unwrap_or(0),
        value["body"].as_str().unwrap_or("").to_string(),
    ))
}

/// 同 `http_request_ex`，但额外返回响应头（小写键 → 值数组，例如 `set-cookie`）。
pub fn http_request_full(
    method: &str,
    url: &str,
    headers: Value,
    body: Option<&str>,
    timeout_ms: Option<u64>,
) -> Result<(i64, String, Value)> {
    let mut params = json!({ "method": method, "url": url, "headers": headers, "responseHeaders": true });
    if let Some(body) = body {
        params["body"] = json!(body);
    }
    if let Some(ms) = timeout_ms {
        params["timeoutMs"] = json!(ms);
    }
    let value = host("http.request", params)?;
    Ok((
        value["status"].as_i64().unwrap_or(0),
        value["body"].as_str().unwrap_or("").to_string(),
        value.get("headers").cloned().unwrap_or_else(|| json!({})),
    ))
}
