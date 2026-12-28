# Loomy 账号切换（loomy/）

- 插件 id：`switchdock-plugin-loomy`
- 版本：`0.8.0`（与 `Cargo.toml` 保持一致，由 `scripts/build.py` 校验）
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
- `sessionSharing`（`sessions.sharing.status` / `sessions.sharing.set`：Loomy 本机会话库不区分账号，所有账号天然共享同一份本机会话与项目，状态为原生常开、不可切换，仅提供说明文案）

## 权限声明（`wasm.json`）

- 文件：`~/.loomy/Partitions/loomy-auth`
- 文件：`~/.loomy/Local Storage/leveldb`
- 文件：`~/Library/Application Support/SwitchDock/tmp`
- 文件：`~/.loomy/data`、`~/.loomy/artifacts`（只作为多开首次种子数据的来源读取）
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

**项目会话快照共享**：首次为某个多开账号准备目录时，会从主 Loomy 的 `~/.loomy/data/loomy.sqlite`（含 `-wal`）和 `~/.loomy/artifacts` 用 APFS 克隆克隆一份快照（apfs `clonefile`，几乎不占额外空间，失败回退普通复制），因此多开窗口一打开就能看到主 Loomy 的项目与会话。之后该账号自己的多开目录会保留自己的数据：关闭再打开同一个多开账号，看到的是它上次关闭前的内容（多开期间的新会话/修改会保留），不会被主 Loomy 覆盖；主 Loomy 后来新建的会话也不会自动合并进去。项目目录本身是真实共享文件夹，两个窗口看到的文件改动即时一致。若 `/tmp` 下的多开目录被系统清理，下次多开会重新从主 Loomy 当前内容生成快照。

接口与 ABI 说明见基座仓库 `SwitchDock/docs/PLUGIN_DEV.md`。
