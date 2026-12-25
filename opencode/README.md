# OpenCode 账号切换（`switchdock-plugin-opencode`）

保存与切换 [OpenCode](https://opencode.ai) 命令行工具的本机登录凭据。一个切换坞账号 = 一份完整的 OpenCode 凭据档案（V1 `auth.json` + V2 SQLite 凭据表 + 控制台账号）。

## 能力

- `provider.probe`：读取本机 OpenCode 当前登录的凭据档案，返回账号摘要。
- `provider.capture`：把当前凭据档案打包为单个虚拟快照文件 `~/.local/share/opencode/switchdock-opencode.json`（只存在于切换坞保险库中，不会写到磁盘）。
- `provider.validate` / `provider.apply`：切换账号时把快照写回 `auth.json` 并同步 OpenCode 数据库中的凭据表；写数据库失败时会尽量回滚 `auth.json`。
- `login.methods`：添加账号支持「导入本机登录态」（捕获当前账号）与「导入登录态 JSON」（粘贴 OpenCode `auth.json` 或切换坞的 opencode 快照 JSON）。
- `account.import`：识别 OpenCode `auth.json`、`{ "auth": {...}, "v2": {...} }` 与 `switchdock-opencode` 快照 JSON。

未接入额度 / 签到 / 会话迁移 / 模型列表：OpenCode 本身是多提供方聚合工具，凭据来自各家模型提供方，切换坞不假设统一的额度或会话接口。

## 凭据来源

| 版本 | 文件 / 表 | 说明 |
| --- | --- | --- |
| V1 | `~/.local/share/opencode/auth.json` | `{ "<provider>": { "type": "oauth" \| "api" \| "wellknown", ... } }` |
| V2 | `~/.local/share/opencode/opencode.db`：`credential` | 每条记录一个已保存的提供方账号，`active` 标记当前启用项 |
| V2 | `opencode.db`：`account` / `account_state` / `control_account` | OpenCode 控制台账号与当前选中的账号 |

- 账号 `uid` 由稳定字段（控制台邮箱、OAuth 的 `accountId` / `refresh` token、API key、V2 凭据行 ID 与启用状态）做 SHA-256 得到；不会因为 `access` token 过期时间变化而改变。
- 如果某个 OAuth 提供方没有 `accountId` 且刷新令牌发生轮换，重新捕获可能被识别为新账号，需要手动删除旧条目（OpenCode 的 `auth.json` 本身没有稳定的用户 ID 字段）。
- OpenCode 是命令行工具，没有可退出的 GUI 进程（`client.bundleId` 为空）：切换只替换本机凭据文件 / 数据库，**正在运行的 `opencode` 会话需要重新启动后才会使用新账号**。
- 导入纯 `auth.json` 创建的账号不包含 V2 数据库行；切换过去会清空当前 V2 凭据表与控制台账号（与「这份档案没有 V2 / 控制台登录」一致）。

## 权限清单（`wasm.json`）

| 权限 | 范围 | 用途 |
| --- | --- | --- |
| `fs.roots` | `~/.local/share/opencode`、`~/.opencode` | 读写 `auth.json`、探测 OpenCode 是否安装 |
| `sqlite` / `sqlite_write` | `fs.roots` 内的 SQLite 文件 | 读取 V2 凭据表；切换时同步 `credential` / `account` / `account_state` / `control_account` |
| `clock` | — | 记录捕获 / 切换时间 |

不访问网络、不读钥匙串、不控制任何桌面应用。

## 构建

在插件仓库根目录执行：

```bash
python3 scripts/build.py --only opencode
python3 scripts/build.py --check
```