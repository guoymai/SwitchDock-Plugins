//! 豆包工作「添加账号」入口：提供账号导入方式。
//!
//! 豆包工作桌面端只靠 Chromium Cookies 判断登录态，不依赖网页 OAuth 回调；
//! 这里声明两种通用的添加方式，交给基座统一弹窗渲染：
//! 1. `import`：粘贴豆包工作 Cookie（`sessionid=…` / `Cookie:` 头）或 Agent2API 导出的
//!    豆包工作账号 JSON，交给 `account.import` 解析并离线校验；
//! 2. `desktop`：导入本机豆包工作客户端当前登录的账号（复用基座「捕获当前账号」流程）。

use sdk::{json, Value};
use switchdock_plugin_sdk as sdk;

pub fn methods() -> Value {
    json!({
        "methods": [
            {
                "index": 0,
                "type": "import",
                "title": "粘贴 Cookie / 登录态 JSON",
                "subtitle": "粘贴豆包工作 Cookie（如 sessionid=…; …），或 Agent2API 导出的豆包工作账号 JSON",
                "action": "导入账号",
                "placeholder": "粘贴 Cookie 头（sessionid=…; …）、Cookie JSON 或 Agent2API 导出的豆包工作账号 JSON",
            },
            {
                "index": 1,
                "type": "desktop",
                "title": "导入本机登录态",
                "subtitle": "读取本机豆包工作客户端当前登录的账号",
                "action": "捕获当前账号",
            },
        ],
    })
}
