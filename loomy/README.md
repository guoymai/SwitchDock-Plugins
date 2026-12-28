# Loomy 账号切换（loomy/）

- 插件 id：`switchdock-plugin-loomy`
- 版本：`0.6.0`（与 `Cargo.toml` 保持一致，由 `scripts/build.py` 校验）
- 协议：`1`
- 声明客户端：Loomy（`com.loomy.desktop`）
- 对应 provider：`loomy`（排序 `20`）
- 许可证：`MIT`

## 能力

- `capture`
- `apply`
- `relaunch`
- `quota`
- `checkin`
- `account.import（agent2api-account）`
- `multiInstance`（`instance.open`：在隔离临时目录里再起一个 Loomy 窗口）

## 权限声明（`wasm.json`）

- 文件：`~/.loomy/Partitions/loomy-auth`
- 文件：`~/.loomy/Local Storage/leveldb`
- 文件：`~/Library/Application Support/SwitchDock/tmp`
- 文件：`/tmp/loomy-package-qa-sd-*`（Loomy 多开实例的隔离用户数据目录，使用后可在退出多开窗口后删除）
- 应用控制：`com.loomy.desktop`
- 联网：`loomy.xunfei.cn`
- SQLite 读写
- 钥匙串：`Loomy Safe Storage`
- 时钟

## 文件

- `pack.json`：插件清单（id / 名称 / 版本 / provider / 图标）
- `wasm.json`：权限声明（最小权限，新增能力必须同步声明并用文档说明）
- `Cargo.toml` + `src/`：Rust 源码（WASM 插件，依赖 `../sdk`）
- `icons/icon.png`：插件图标（256×256）
- `dist/<插件id>-<版本>.zip`：构建脚本生成的插件包（基座「插件管理 → 插件仓库」按 `index.json` 安装/升级）

## 构建与测试

```bash
python3 scripts/build.py --only loomy     # 编译 wasm + 打包 + 更新 index.json
python3 scripts/build.py --only loomy --check  # 只校验清单
bash ../SwitchDock/scripts/smoke_host.py <provider-id> probe   # 用新构建的插件做宿主冒烟
```

## 多开说明

Loomy 打包版把 userData 写死为 `~/.loomy`，常规 `--user-data-dir` 无法多开。插件使用客户端自带的 `--package-validation` 验收钩子与 `LOOMY_VALIDATION_USER_DATA` 环境变量，把新实例的 `TMPDIR` 设为 `/tmp`，数据目录放在 `/tmp/loomy-package-qa-sd-<账号指纹>`，并把该账号快照里的 Cookies / Local Storage 写进去（导入账号则注入网站会话 Cookie）后再启动；不会退出或改动主 Loomy 的登录态。同一账号隔离目录仍在使用时再次点击会唤起已有窗口。临时目录可能被系统清理，重新点击「多开」会按快照重建。

接口与 ABI 说明见基座仓库 `SwitchDock/docs/PLUGIN_DEV.md`。
