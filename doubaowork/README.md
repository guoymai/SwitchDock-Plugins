# 豆包工作账号切换（doubaowork/）

- 插件 id：`switchdock-plugin-doubaowork`
- 版本：`0.1.0`（与 `Cargo.toml` 保持一致，由 `scripts/build.py` 校验）
- 协议：`1`
- 声明客户端：豆包工作（`com.bot.pc.doubao`）
- 对应 provider：`doubaowork`（排序 `40`）
- 许可证：`MIT`

## 能力

- `capture`
- `apply`
- `relaunch`
- `account.import（agent2api-account）`

## 权限声明（`wasm.json`）

- 文件：`~/Library/Application Support/Doubao`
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
