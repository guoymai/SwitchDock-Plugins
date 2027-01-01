# SwitchDock Plugins（切换坞插件仓库）

切换坞（[SwitchDock](../SwitchDock)）的客户端插件仓库：**一个客户端 = 一个顶层文件夹**，每个文件夹自带清单、WASM 源码、图标和产物 zip；仓库根目录的 `index.json` 列出全部插件与版本，基座据此扫描、安装、检测更新和升级。

> 基座（SwiftUI 应用 + `switchdock-host`）只提供通用本地桥与统一界面；所有客户端专属逻辑（登录态路径 / 加解密 / 切换 / 额度 / 签到 / 模型目录 / 会话迁移等）都在本仓库各客户端文件夹里。

## 目录结构

```
SwitchDock-Plugins/
├── Cargo.toml                  # Rust workspace（sdk + shared + 全部客户端）
├── index.json                  # 仓库索引（由 scripts/build.py 生成，不要手改）
├── scripts/build.py            # 编译 wasm → 打包 dist/*.zip → 生成 index.json
├── sdk/                        # switchdock-plugin-sdk（插件 SDK，供所有客户端共用）
├── shared/
│   └── workbuddy-sessions/     # WorkBuddy 国内版 / 国际版共用的会话迁移库
├── workbuddy/                  # WorkBuddy（国内版）
├── workbuddy-intl/             # WorkBuddy 国际版
├── loomy/                      # Loomy
├── dumate/                     # DuMate（百度搭子）
├── doubaowork/                 # 豆包工作
├── raccoon/                    # 商汤小浣熊
└── build/bundled/<客户端>/     # 构建中间产物（基座构建时拷进 App 的内置插件快照）
```

每个客户端文件夹统一包含：

```
<客户端>/
├── pack.json        # 插件清单：id / name / version / protocol / providers / entry / icons / license
├── wasm.json        # 权限声明：fs / apps / sqlite / keychain / net / clock / process
├── Cargo.toml       # Rust crate（cdylib，依赖 ../sdk）
├── src/             # 插件源码
├── icons/icon.png   # 插件图标（256×256）
├── README.md        # 该插件的能力、权限与构建说明
└── dist/            # 构建产物：<插件id>-<版本>.zip（只保留当前版本）
```

## 已收录的客户端插件

| 文件夹 | provider | 插件 id | 版本 | 能力 |
| --- | --- | --- | --- | --- |
| `workbuddy/` | `workbuddy` | `switchdock-plugin-workbuddy` | 0.6.1 | 切换 / 添加账号（网页登录、导入）/ 额度 / 签到 / 会话迁移 / 会话共享 / 模型列表 |
| `workbuddy-intl/` | `workbuddy-intl` | `switchdock-plugin-workbuddy-intl` | 0.5.1 | 同上（WorkBuddy 国际站） |
| `loomy/` | `loomy` | `switchdock-plugin-loomy` | 0.5.3 | 切换 / 额度 / 签到 / 导入 Agent2API 账号 |
| `dumate/` | `dumate` | `switchdock-plugin-dumate` | 0.2.1 | 切换 / 额度 / 签到 / 模型列表 / 导入 Agent2API 账号 |
| `doubaowork/` | `doubaowork` | `switchdock-plugin-doubaowork` | 0.6.1 | 切换 / 添加账号（导入、本机捕获）/ 签到 / 额度查询 / 跨客户端项目交接 / 导入 Agent2API 账号（带自保护，拒绝退出宿主自己） |
| `raccoon/` | `raccoon` | `switchdock-plugin-raccoon` | 0.2.2 | 切换 / 添加账号（网页登录、导入）/ 额度 / 签到 / 模型列表 |

各插件的能力、权限与构建细节见对应文件夹里的 `README.md`。

## 构建

依赖：Rust（带 `wasm32-unknown-unknown` target）。

```bash
python3 scripts/build.py                  # 编译全部 wasm + 打包 + 更新 index.json
python3 scripts/build.py --only raccoon   # 只重建某个客户端（索引仍包含全部插件）
python3 scripts/build.py --skip-build     # 不重新编译，只重新打包 + 索引
python3 scripts/build.py --check          # 只校验清单（pack.json / wasm.json / Cargo.toml / zip）
```

`build.py` 会校验：`pack.json` 必填字段与 id/版本格式、`Cargo.toml` 版本与 `pack.json` 一致、`wasm.json` ABI=1、图标存在；随后清理旧 zip、打包 `dist/<插件id>-<版本>.zip`，并生成仓库索引 `index.json`。

基座构建（`SwitchDock/scripts/build.sh`）默认会调用本仓库的 `scripts/build.py`，把 `build/bundled/` 作为内置插件快照和 `dist/*.zip` 一起塞进 `SwitchDock.app`；也支持环境变量 `SWITCHDOCK_PLUGINS_DIR` 指向别处的插件仓库。

## 仓库索引 `index.json`

```json
{
  "schema": 1,
  "name": "SwitchDock Plugins",
  "generatedAt": "2026-12-25T19:38:01Z",
  "plugins": [
    {
      "id": "switchdock-plugin-raccoon",
      "name": "小浣熊账号切换",
      "version": "0.2.2",
      "description": "…",
      "protocol": 1,
      "license": "MIT",
      "folder": "raccoon",
      "icon": "raccoon/icons/icon.png",
      "providers": [{ "id": "raccoon", "label": "小浣熊", "order": 25, "default_enabled": true }],
      "zip": "raccoon/dist/switchdock-plugin-raccoon-0.2.2.zip",
      "sha256": "669a150abcce…",
      "size": 180919,
      "permissions": { "fsRoots": ["…"], "appControl": ["…"], "hosts": ["xiaohuanxiong.com"], "clock": true }
    }
  ]
}
```

- `zip` 是相对仓库根目录的路径；基座只接受落在仓库目录内部的 zip。
- `icon` 是仓库内图标相对路径（`<folder>/icons/icon.png`），基座用它给未安装插件也显示仓库图标：本地仓库直接读取文件，GitHub 仓库按需通过 Contents API 拉取并缓存；旧索引缺少该字段时基座按 `folder/icons/icon.png` 兜底。
- `sha256` 由 `build.py` 计算，基座安装前会校验，不匹配就拒绝安装。
- `protocol` 是插件与基座之间的协议版本，目前只支持 `1`；不一致的条目在基座里显示「不兼容」并且不会安装。
- 基座即使找不到 `index.json`，也会退化扫描一级子文件夹（`pack.json` + `dist/<id>-<version>.zip`）来识别插件。

## 基座如何消费本仓库

基座（SwitchDock 1.1+）在「插件管理」里新增了「插件仓库」区块（1.2+ 起同时支持 GitHub 仓库）：

- **本机目录**：直接读取 `<仓库>/index.json` 与 `dist/*.zip`。
- **GitHub 仓库**：在「GitHub 地址…」填 `https://github.com/guoymai/SwitchDock-Plugins`（也可以用 `owner/repo`、`git@github.com:owner/repo.git`、`owner/repo@branch`）；基座通过 GitHub Contents API 读取 `index.json` 和 zip，私有仓库使用本机 `gh auth token`（`gh auth login` 的登录态）或 `GITHUB_TOKEN` / `GH_TOKEN` 环境变量。**因此本仓库的 `index.json` 与各 `<folder>/dist/*.zip` 要随代码一起提交**（`dist/*.zip` 已在版本库中，`target/`、`build/` 忽略）。

1. **扫描 / 自动发现**：仓库位置按 手动填写并保存的位置（本地目录或 GitHub 地址） → 环境变量 `SWITCHDOCK_PLUGIN_REPO` → 基座仓库同级目录 `SwitchDock-Plugins` → `~/SwitchDock-Plugins` → `~/Documents/SwitchDock-Plugins` 的顺序探测；也可以在插件管理里点「选择目录…」或「GitHub 地址…」手动指定（持久化到 UserDefaults）。
2. **自动安装**：启动时和手动选择仓库后，基座会扫描仓库并自动安装本机还没有的插件（不动已装插件）。
3. **检测更新**：插件管理里点「检测更新」（或菜单 ⌘⇧U「检测插件更新…」）重新读取 `index.json`，逐项对比本机已装版本：`未安装` / `已是最新` / `可更新 v旧 → v新` / `本机版本更新` / `不兼容`；有可更新时侧边栏「插件管理」显示「N 可更新」。
4. **升级**：单个插件点「更新」，或点「全部更新 (N)」批量升级；升级会校验 SHA-256、复用通用 zip 导入流程（解压 → 宿主 `describe` → 校验 id → 替换安装目录 → 重新加载插件），**账号快照和启用 / 停用状态保持不变**，不会降级本地更新的版本。

## 新增一个客户端插件

1. 在仓库根目录新建客户端文件夹 `<provider>/`，放入 `pack.json`、`wasm.json`、`Cargo.toml`、`src/`、`icons/icon.png`、`README.md`。
2. 在本文件 `scripts/build.py` 的 `PROVIDERS` 里加一项：`"<provider>": {"crate": "switchdock-plugin-<provider>", "wasm": "<provider>.wasm"}`，并把新 crate 加到根 `Cargo.toml` 的 `members`。
3. 运行 `python3 scripts/build.py --only <provider>` 生成 `dist/<插件id>-<版本>.zip` 并更新 `index.json`。
4. 用基座的冒烟脚本验证：`python3 ../SwitchDock/scripts/smoke_host.py <provider> probe`；接口与 ABI 细节见基座 `docs/PLUGIN_DEV.md`。

> 也可以不放进本仓库：直接把 `<插件id>-<版本>.zip` 发给用户在基座「插件管理 → 导入插件包」安装。放进仓库的好处是基座能自动发现、检测更新并一键升级。

## 开发规范

面向人和 AI Agent 的编码规范、权限红线、版本与验证要求见 [`AGENTS.md`](AGENTS.md) 与 [`docs/PLUGIN_DEV.md`](../SwitchDock/docs/PLUGIN_DEV.md)（接口 / 方法 / 错误码 / 通用能力约定）。

## 许可

各插件遵循各自 `pack.json` 里的 `license`（默认 MIT）。