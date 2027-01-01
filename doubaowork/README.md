# 豆包工作账号切换（doubaowork/）

- 插件 id：`switchdock-plugin-doubaowork`
- 版本：`0.6.1`（与 `Cargo.toml` 保持一致，由 `scripts/build.py` 校验）
- 协议：`1`
- 声明客户端：豆包工作（`com.bot.pc.doubao`）
- 对应 provider：`doubaowork`（排序 `40`）
- 许可证：`MIT`

## 能力

- `capture`
- `apply`
- `relaunch`
- `quota`（`quota.query`：豆包工作额度查询。对齐 Agent2API 口径，调用控制面 `/alice/commerce/sale/subscription/quota/summary/`（404/405 回退 `overview`），按 5 小时 / 近 7 天 / 每月窗口与奖励额度汇总；区分个人/企业订阅；按账号快照里的 Cookies 查询，支持批量刷新同一客户端全部已保存账号；快照登录态过期且本机客户端当前登录的正是该账号时，只读读取客户端已续期的 Cookie 重试并通过 `snapshotUpdate` 把新会话写回快照；其它账号仍只用自己的快照；登录失效、人机验证、响应不可识别分别返回明确错误）
- `checkin`（`checkin.claim`：豆包工作每日签到。读取活动配置与每日任务状态，今日已签自动返回 `done`；未签时调用 `/alice/ug/campaign/landing/checkin`，提交前把待确认记录落到 `~/Library/Application Support/SwitchDock/tmp/doubaowork-checkin-<账号>.json`，提交后回查官方状态确认；遇到待确认时后续点击只查询不重复提交；命中人机验证/429 时返回 `verification_required`，基座提示到官方客户端完成验证）
- `login`（`login.methods`：添加账号弹窗支持「粘贴 Cookie / 登录态 JSON」与「导入本机登录态」；导入内容交给 `account.import`）
- `account.import（agent2api-account）`（支持 Agent2API 导出的账号 JSON，也支持直接粘贴 `sessionid=…` 的 Cookie 头 / Cookie JSON）
- `sessionHandoff`（`sessions.handoff.list` / `sessions.handoff.export`：列出本机 `~/Doubao/chats/<日期>/<项目>` 工作目录，并用最近关联会话的首条用户需求生成项目显示名；列表返回 `summary`（最近需求全文摘要）、`docFiles`、`memoryCount`、`requirementCount`、`replyCount`、`estimatedSizeKB`、`warning` 等展示元数据，供切换坞「项目交接」模块展示项目卡片与交接包汇总。导出时只读收集项目说明文件、`~/Library/Application Support/Doubao/Default/.doubao/agent_mode/workspace/.sessions/<会话>` 的 `MEMORY.md`、`board.md`、历次需求和最终回复，返回剪贴板提示词并写入 `~/Library/Application Support/SwitchDock/handoff/`；支持跨客户端参数 `fromClient` / `toClient` / `module`（`cross-client` 时文件名为 `cross-client-<日期>-<时间>.md`）/ `includeMemory` / `keepPaths`，交接文件与提示词包含来源客户端/账号与目标客户端/账号。不修改客户端数据库，不复制项目文件）

## 权限声明（`wasm.json`）

- 文件：`~/Library/Application Support/Doubao`
- 文件：`~/Doubao`（只读扫描项目工作目录、说明文件与目录结构）
- 文件：`~/Library/Application Support/SwitchDock/handoff`（写入项目交接文件）
- 文件：`~/Library/Application Support/SwitchDock/tmp`（签到待确认记录）
- 应用控制：`com.bot.pc.doubao`
- 联网：`www.doubao.com`
- SQLite 读写
- 钥匙串：`Doubao Browser Safe Storage`
- 钥匙串：`Doubao MAS Browser Safe Storage`
- 时钟
- 进程祖先检测

## 文件

- `pack.json`：插件清单（id / 名称 / 版本 / provider / 图标）
- `wasm.json`：权限声明（最小权限，新增能力必须同步声明并用文档说明）
- `Cargo.toml` + `src/`：Rust 源码（WASM 插件，依赖 `../sdk`）
- `icons/icon.png`：插件图标（256×256）
- `dist/<插件id>-<版本>.zip`：构建脚本生成的插件包（基座「插件管理 → 插件仓库」按 `index.json` 安装/升级）

## 构建与测试

```bash
python3 scripts/build.py --only doubaowork     # 编译 wasm + 打包 + 更新 index.json
python3 scripts/build.py --only doubaowork --check  # 只校验清单
bash ../SwitchDock/scripts/smoke_host.py <provider-id> probe   # 用新构建的插件做宿主冒烟
```

接口与 ABI 说明见基座仓库 `SwitchDock/docs/PLUGIN_DEV.md`。
