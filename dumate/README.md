# DuMate 账号切换（dumate/）

- 插件 id：`switchdock-plugin-dumate`
- 版本：`0.3.0`（与 `Cargo.toml` 保持一致，由 `scripts/build.py` 校验）
- 协议：`1`
- 声明客户端：DuMate（`com.baidu.qianfan.desktop`）
- 对应 provider：`dumate`（排序 `30`）
- 许可证：`MIT`

## 能力

- `capture`
- `apply`
- `relaunch`
- `quota`
- `checkin`
- `models`
- `login.methods / login.start / login.poll / login.cancel`（添加账号：内嵌官方网页登录、粘贴 Cookie / 登录态 JSON、导入本机登录态）
- `account.import`（`agent2api-account` 导出 JSON、Cookie 头文本、Cookie JSON）

## 权限声明（`wasm.json`）

- 文件：`~/Library/Application Support/qianfan-desktop-app`
- 应用控制：`com.baidu.qianfan.desktop`
- 联网：`console.bce.baidu.com`
- 联网：`www.dumate.cn`
- 联网：`dumate.baidu.com`
- SQLite 读写
- 时钟

## 添加账号

- **网页登录（官方登录窗口）**：`login.start` 返回内嵌登录标记 `embedded: true` 与官方登录页 `https://login.bce.baidu.com/?from=oa_dumate&redirect=…`，基座在弹窗内用隔离的 WKWebView 打开；每 2 秒把 `baidu.com` / `dumate.cn` 域下 Cookie 传给 `login.poll`，插件调用 `/api/dumate/user/info` 核对身份后生成快照。需要基座 1.3.0+。
- **粘贴 Cookie / 登录态 JSON**：可粘贴 `BDUSS=…; STOKEN=…` 形式 Cookie 头，或 Agent2API 导出的 `agent2api-account` JSON。
- **导入本机登录态**：复用基座「捕获当前账号」。

登录流状态保存在 `~/Library/Application Support/qianfan-desktop-app/.switchdock-login-flow.json`（10 分钟过期，`login.cancel` 清理为已取消）。

## 文件

- `pack.json`：插件清单（id / 名称 / 版本 / provider / 图标）
- `wasm.json`：权限声明（最小权限，新增能力必须同步声明并用文档说明）
- `Cargo.toml` + `src/`：Rust 源码（WASM 插件，依赖 `../sdk`）
- `icons/icon.png`：插件图标（256×256）
- `dist/<插件id>-<版本>.zip`：构建脚本生成的插件包（基座「插件管理 → 插件仓库」按 `index.json` 安装/升级）

## 构建与测试

```bash
python3 scripts/build.py --only dumate     # 编译 wasm + 打包 + 更新 index.json
python3 scripts/build.py --only dumate --check  # 只校验清单
bash ../SwitchDock/scripts/smoke_host.py <provider-id> probe   # 用新构建的插件做宿主冒烟
```

接口与 ABI 说明见基座仓库 `SwitchDock/docs/PLUGIN_DEV.md`。
