# AGENTS.md — 插件仓库编码规范（面向 AI Agent 与维护者）

本仓库是切换坞（SwitchDock）的**插件仓库**（`SwitchDock-Plugins`）。基座仓库在 `../SwitchDock`。
开始任何改动前先读本文件；涉及插件方法 / ABI / 权限语义时再读基座的 `docs/PLUGIN_DEV.md`。

## 1. 仓库边界与目录规则

- **一个客户端 = 一个顶层文件夹**（`workbuddy/`、`raccoon/`、`dumate/` …）。文件夹名就是 provider id，不要在一个客户端文件夹里塞另一个客户端的逻辑。
- 跨客户端共用的库放 `shared/`（目前只有 `shared/workbuddy-sessions/`，仅 WorkBuddy 国内版 / 国际版共用）；通用插件 SDK 在 `sdk/`。
- **客户端专属逻辑必须留在客户端文件夹里**：登录态路径、加解密、Cookie 注入、登录握手、额度解析、签到、模型目录、报错文案都在插件内；不要要求基座加供应商分支。需要新本地能力时，先改基座的通用原语，再在 `wasm.json` 里显式声明。
- 每个客户端文件夹必须齐全：`pack.json`、`wasm.json`、`Cargo.toml`、`src/`、`icons/icon.png`（256×256 PNG）、`README.md`、`dist/`（由构建脚本生成）。
- 不要把 `target/`、临时文件、用户快照、日志、真实账号数据提交进仓库。
- `index.json`、`build/`、`dist/` 都由 `scripts/build.py` 生成；**不要手改 `index.json`**，改完清单/版本后重跑构建脚本。

## 2. 清单约定（`pack.json` / `wasm.json` / `Cargo.toml`）

- `pack.json`
  - `id`：`switchdock-plugin-<文件夹>`（小写字母、数字、连字符）；
  - `version`：`x.y.z`，**必须与同文件夹 `Cargo.toml` 的 `package.version` 完全一致**（`build.py --check` 会校验）；
  - `protocol`：目前固定 `1`，只有基座与插件同时升级协议时才能改；
  - `providers`：非空，每项有 `id`、`label`、`order`（决定侧边栏排序）、`default_enabled`；
  - `entry`：`{"wasm32-unknown-unknown": "<name>.wasm"}`，与 `PROVIDERS` 里的 `wasm` 文件名一致；
  - `description` 用中文写清「保存/切换什么客户端、支持哪些能力」，它会显示在基座的插件管理与插件仓库列表里。
- `wasm.json`（最小权限原则）
  - 只声明插件真正需要的 `fs.roots`、`apps.control`、`net.hosts`、`sqlite` / `sqlite_write`、`keychain.services`、`clock`、`process`；
  - 新增权限必须在对应文件夹的 `README.md` 权限清单里同步，并在代码注释里说明用途；
  - 不要为了省事写 `~/` 或过宽的路径前缀；`net.hosts` 只列官方必需域名，禁止把用户凭据发往未声明主机。
- `Cargo.toml`
  - `package.name = "switchdock-plugin-<文件夹>"`，`crate-type = ["cdylib"]`；
  - 依赖 SDK 用 `path = "../sdk"`；共用库用 `path = "../shared/..."`；不要引入 git / 网络依赖；
  - 依赖保持精简（`serde_json`、`base64` 和必要的加密 crate），新增依赖要说明理由。

## 3. 新增 / 修改客户端插件的流程

1. 先读基座 `../SwitchDock/docs/PLUGIN_DEV.md` 的「插件对外提供的方法」与对应能力约定（`provider.capture/apply/validate/relaunch`、`quota.query`、`checkin.claim`、`login.*`、`models.list/refresh`、`sessions.*`、`account.import`）。
2. 只改目标客户端文件夹（必要时改 `shared/` 或 `sdk/`，改 SDK 必须保持 ABI 向后兼容并验证其它插件仍能编译）。
3. 改动行为就提升版本：修 bug / 文案 → patch，新增能力 → minor；**同步改 `pack.json` 和 `Cargo.toml`**。
4. 更新该文件夹的 `README.md`（能力清单、权限清单、注意事项）。
5. 构建与验证（见第 5 节），确认 `dist/<id>-<version>.zip` 和 `index.json` 已更新。
6. 最后用中文向用户说明：改了哪个客户端、版本号、验证做了什么、未验证/限制是什么。

## 4. 代码风格与安全红线

- Rust 2021；**插件必须无状态**（宿主每次 invoke 重建 wasm 实例）：需要跨调用记忆的内容走账号快照（`snapshotUpdate` 写回 vault）或插件自己的声明文件，不要靠静态变量。
- 不可信输入（HTTP 响应、JSON、客户端文件）一律用 `Result` / `Option` 处理，不要 `unwrap()` / `expect()` / `panic!` 崩掉 wasm；错误用 `Error::coded(中文原因, code)`，可附 `with_hint`（给用户的下一步说明）与 `remedy`（如 `recapture`）。
- 错误信息面向用户、用中文写清「发生了什么 + 下一步怎么做」，不要泄露令牌、Cookie、密码原文。
- 注释用中文，解释「为什么」和客户端协议里的坑（字段名、接口路径、状态码），不要写无意义注释。
- 只读能力（`provider.probe`、`quota.query`、`checkin.claim` 的查询步骤、`models.list/refresh`）**不得**退出、切换、重启或改写客户端文件；`models.list/refresh` 这类给后续反代用的能力尤其不能作用于客户端。
- 涉及切换 / 退出的逻辑：先 `app_quit` 并检查返回值（`true` = 没退掉，返回 `client_busy`）；客户端未运行时不要无谓启动它；`apply` 先完整校验快照再写文件。
- **禁止**在插件里代用户完成验证码 / 安全验证（滑块、拼图、OAuth 登录确认等必须由用户本人操作；插件只负责把验证入口暴露给基座/用户）。
- **禁止**在插件里直接执行 shell / `kill` / 读写未在 `wasm.json` 声明的路径或域名；不要绕过宿主能力边界。
- 豆包工作插件（`doubaowork/`）必须保留「宿主自己就是豆包工作进程后代时拒绝退出」的保护逻辑，避免切换把正在执行任务的助手自己杀掉。
- 任何会真实退出/重启客户端或改动用户登录态的操作，在自动验证前先确认不会打断用户正在使用的客户端；不确定就先问用户。
- 不要把真实用户快照、令牌、Cookie 写进测试、日志或提交物。

## 5. 构建与验证（增量优先）

- 改了哪个客户端就只构建哪个：
  ```bash
  python3 scripts/build.py --only <folder>       # 编译 wasm + 打包 dist/*.zip + 更新 index.json
  python3 scripts/build.py --check               # 清单校验（提交前必须通过）
  python3 ../SwitchDock/scripts/smoke_host.py <provider> probe            # 宿主 describe/probe 冒烟
  ```
- 验证新方法/改动的能力：用 `smoke_host.py` 的 `Host` 直接 `invoke(pluginDir, "<method>", params)`（`pluginDir` 默认指向上游已安装插件或 `build/bundled/<provider>`，可用 `SWITCHDOCK_PLUGIN_REPO` 指定仓库）。
- 不要主动跑基座的全量 `--selftest`（它会真实退出并重启多个客户端，只有用户明确要求时才跑）；优先只测本次改动的部分。
- 基座侧可用的只读校验：`dist/SwitchDock.app/Contents/MacOS/SwitchDock --repo-check <插件仓库>`（在基座仓库里执行，核对索引 / zip / SHA-256 / 版本状态）。
- 验证完把临时文件（`/tmp` 下的测试目录、测试数据）清理掉；不要留下多个 SwitchDock 实例。

## 6. 提交前检查清单

- [ ] 目标客户端文件夹自洽（清单 / 源码 / 图标 / README / dist）
- [ ] `pack.json` 版本 == `Cargo.toml` 版本，且相对上一版有递增
- [ ] `wasm.json` 权限最小化，新增权限已写入该文件夹 `README.md`
- [ ] `python3 scripts/build.py --check` 通过；`index.json` 已由脚本更新
- [ ] 至少做过该插件的 `probe` 或改动方法的冒烟验证，没有留下临时文件或多实例
- [ ] 变更说明面向用户用中文写清楚（改了什么、版本、验证结果、限制）