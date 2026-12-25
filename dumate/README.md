# DuMate 账号切换（dumate/）

- 插件 id：`switchdock-plugin-dumate`
- 版本：`0.2.1`（与 `Cargo.toml` 保持一致，由 `scripts/build.py` 校验）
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
- `account.import（agent2api-account）`

## 权限声明（`wasm.json`）

- 文件：`~/Library/Application Support/qianfan-desktop-app`
- 应用控制：`com.baidu.qianfan.desktop`
- 联网：`console.bce.baidu.com`
- 联网：`www.dumate.cn`
- 联网：`dumate.baidu.com`
- SQLite 读写
- 时钟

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
