#!/usr/bin/env python3
"""构建 SwitchDock 插件仓库：编译 WASM 插件、打包插件包、生成仓库索引。

目录约定（每个客户端一个文件夹）：
  <插件仓库>/
    Cargo.toml                      # Rust workspace（sdk + shared + 各客户端）
    sdk/                            # 插件 SDK（switchdock-plugin-sdk）
    shared/workbuddy-sessions/      # 跨插件共享库
    <文件夹>/                       # 一个客户端插件，例如 workbuddy/、raccoon/
      pack.json  wasm.json  Cargo.toml  icons/icon.png  src/  dist/
      README.md
    index.json                      # 由本脚本生成的仓库索引：基座靠它扫描 / 检测更新 / 升级
    build/bundled/<文件夹>/         # 组装好的插件目录（基座构建时拷贝进 App 内置插件快照）

用法：
  python3 scripts/build.py                 # 编译 + 打包 + 更新 index.json
  python3 scripts/build.py --skip-build    # 不重新编译 wasm，只重新打包 + index
  python3 scripts/build.py --only raccoon  # 只构建指定客户端（索引仍包含全部插件）
  python3 scripts/build.py --check         # 只做清单校验（不编译、不打包）
"""
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = "wasm32-unknown-unknown"
WASM_TARGET = "wasm32-unknown-unknown"
REPO_NAME = "SwitchDock Plugins"
SCHEMA_VERSION = 1

# 文件夹 -> crate / wasm 文件名
PROVIDERS = {
    "workbuddy": {"crate": "switchdock-plugin-workbuddy", "wasm": "workbuddy.wasm"},
    "workbuddy-intl": {"crate": "switchdock-plugin-workbuddy-intl", "wasm": "workbuddy-intl.wasm"},
    "loomy": {"crate": "switchdock-plugin-loomy", "wasm": "loomy.wasm"},
    "dumate": {"crate": "switchdock-plugin-dumate", "wasm": "dumate.wasm"},
    "doubaowork": {"crate": "switchdock-plugin-doubaowork", "wasm": "doubaowork.wasm"},
    "raccoon": {"crate": "switchdock-plugin-raccoon", "wasm": "raccoon.wasm"},
    "opencode": {"crate": "switchdock-plugin-opencode", "wasm": "opencode.wasm"},
}


def run(cmd, cwd=None):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True, cwd=cwd or ROOT)


def fail(message):
    print(f"错误：{message}", file=sys.stderr)
    sys.exit(1)


def read_json(path):
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    except FileNotFoundError:
        fail(f"缺少文件 {os.path.relpath(path, ROOT)}")
    except json.JSONDecodeError as exc:
        fail(f"{os.path.relpath(path, ROOT)} 不是合法 JSON：{exc}")


def cargo_version(cargo_toml):
    text = open(cargo_toml, encoding="utf-8").read()
    match = re.search(r'^\s*version\s*=\s*"([^"]+)"', text, re.M)
    return match.group(1) if match else ""


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def validate_provider(folder, spec):
    """校验一个客户端文件夹的 pack.json / wasm.json / Cargo.toml / 图标。返回 (pack, manifest)。"""
    base = os.path.join(ROOT, folder)
    if not os.path.isdir(base):
        fail(f"找不到客户端文件夹 {folder}/")
    pack = read_json(os.path.join(base, "pack.json"))
    manifest = read_json(os.path.join(base, "wasm.json"))

    for key in ("id", "name", "version", "protocol", "providers", "entry", "icons"):
        if key not in pack:
            fail(f"{folder}/pack.json 缺少字段 {key}")
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]*", str(pack["id"])):
        fail(f"{folder}/pack.json 的 id 不合法：{pack['id']}")
    if not re.fullmatch(r"\d+\.\d+\.\d+", str(pack["version"])):
        fail(f"{folder}/pack.json 的 version 需要是 x.y.z：{pack['version']}")
    if pack["protocol"] != 1:
        fail(f"{folder}/pack.json 的 protocol 目前只支持 1")
    if not isinstance(pack["providers"], list) or not pack["providers"]:
        fail(f"{folder}/pack.json 的 providers 不能为空")
    for provider in pack["providers"]:
        if not provider.get("id") or not provider.get("label"):
            fail(f"{folder}/pack.json 的 providers 里有缺少 id/label 的项")
    entry = pack["entry"]
    if not isinstance(entry, dict) or WASM_TARGET not in entry:
        fail(f"{folder}/pack.json 的 entry 需要包含 {WASM_TARGET}")
    if entry[WASM_TARGET] != spec["wasm"]:
        fail(f"{folder}/pack.json 的 entry[{WASM_TARGET}] 应为 {spec['wasm']}")

    expected_name = spec["crate"]
    cargo_name = re.search(r'^\s*name\s*=\s*"([^"]+)"', open(os.path.join(base, "Cargo.toml"), encoding="utf-8").read(), re.M)
    if not cargo_name or cargo_name.group(1) != expected_name:
        fail(f"{folder}/Cargo.toml 的 package.name 应为 {expected_name}")
    version = cargo_version(os.path.join(base, "Cargo.toml"))
    if version != pack["version"]:
        fail(f"{folder}/Cargo.toml 版本（{version}）与 pack.json 版本（{pack['version']}）不一致，请同步")

    if manifest.get("abi") != 1:
        fail(f"{folder}/wasm.json 的 abi 目前只支持 1")
    icon = os.path.join(base, "icons", "icon.png")
    if not os.path.isfile(icon):
        fail(f"{folder}/icons/icon.png 不存在")
    return pack, manifest


def permissions_of(manifest):
    fs = manifest.get("fs") or {}
    apps = manifest.get("apps") or {}
    net = manifest.get("net") or {}
    keychain = manifest.get("keychain") or {}
    return {
        "fsRoots": list(fs.get("roots") or []),
        "appControl": list(apps.get("control") or []),
        "hosts": list(net.get("hosts") or []),
        "sqlite": bool(manifest.get("sqlite")),
        "sqliteWrite": bool(manifest.get("sqlite_write")),
        "keychain": list(keychain.get("services") or []),
        "clock": bool(manifest.get("clock")),
        "process": bool(manifest.get("process")),
    }


def build_wasm(folders):
    crates = [PROVIDERS[folder]["crate"] for folder in folders]
    cmd = ["cargo", "build", "--release", "--target", TARGET]
    for crate in crates:
        cmd += ["-p", crate]
    run(cmd)


def package_provider(folder, spec, pack, manifest):
    base = os.path.join(ROOT, folder)
    wasm_src = os.path.join(ROOT, "target", TARGET, "release", spec["crate"].replace("-", "_") + ".wasm")
    if not os.path.isfile(wasm_src):
        fail(f"编译产物不存在：{os.path.relpath(wasm_src, ROOT)}（先去掉 --skip-build 重新构建）")

    bundled = os.path.join(ROOT, "build", "bundled", folder)
    shutil.rmtree(bundled, ignore_errors=True)
    os.makedirs(os.path.join(bundled, "icons"), exist_ok=True)
    shutil.copy(wasm_src, os.path.join(bundled, spec["wasm"]))
    shutil.copy(os.path.join(base, "icons", "icon.png"), os.path.join(bundled, "icons", "icon.png"))
    with open(os.path.join(bundled, "pack.json"), "w", encoding="utf-8") as f:
        json.dump(pack, f, ensure_ascii=False, indent=2)
        f.write("\n")
    with open(os.path.join(bundled, "wasm.json"), "w", encoding="utf-8") as f:
        json.dump(manifest, f, ensure_ascii=False, indent=2)
        f.write("\n")

    dist = os.path.join(base, "dist")
    os.makedirs(dist, exist_ok=True)
    zip_name = f"{pack['id']}-{pack['version']}.zip"
    for old in os.listdir(dist):
        if old.endswith(".zip") and old != zip_name:
            os.remove(os.path.join(dist, old))
    zip_path = os.path.join(dist, zip_name)
    with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED) as zf:
        for walk_root, _dirs, files in os.walk(bundled):
            for name in sorted(files):
                full = os.path.join(walk_root, name)
                rel = os.path.relpath(full, bundled).replace(os.sep, "/")
                zf.write(full, rel)
    print(f"打包完成: {os.path.relpath(zip_path, ROOT)}（{os.path.getsize(zip_path)} 字节）")
    return zip_path


def write_index():
    """用各客户端文件夹里的 pack.json + dist/*.zip 生成仓库索引。"""
    entries = []
    for folder, spec in PROVIDERS.items():
        pack, manifest = validate_provider(folder, spec)
        zip_name = f"{pack['id']}-{pack['version']}.zip"
        zip_path = os.path.join(ROOT, folder, "dist", zip_name)
        if not os.path.isfile(zip_path):
            fail(f"缺少插件包 {folder}/dist/{zip_name}，先运行 python3 scripts/build.py")
        entries.append({
            "id": pack["id"],
            "name": pack["name"],
            "version": pack["version"],
            "description": pack.get("description", ""),
            "protocol": pack["protocol"],
            "license": pack.get("license", ""),
            "folder": folder,
            "icon": f"{folder}/icons/icon.png",
            "providers": pack["providers"],
            "zip": f"{folder}/dist/{zip_name}",
            "sha256": sha256_file(zip_path),
            "size": os.path.getsize(zip_path),
            "permissions": permissions_of(manifest),
        })
    entries.sort(key=lambda item: (item["providers"][0].get("order", 999), item["id"]))
    index = {
        "schema": SCHEMA_VERSION,
        "name": REPO_NAME,
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "plugins": entries,
    }
    out = os.path.join(ROOT, "index.json")
    with open(out, "w", encoding="utf-8") as f:
        json.dump(index, f, ensure_ascii=False, indent=2)
        f.write("\n")
    print(f"仓库索引: {os.path.relpath(out, ROOT)}（{len(entries)} 个插件）")
    return index


def main():
    args = sys.argv[1:]
    skip_build = "--skip-build" in args
    check_only = "--check" in args
    only = None
    if "--only" in args:
        idx = args.index("--only")
        if idx + 1 >= len(args):
            fail("--only 需要一个逗号分隔的文件夹名列表，例如 --only raccoon,workbuddy")
        only = [item.strip() for item in args[idx + 1].split(",") if item.strip()]
        unknown = [item for item in only if item not in PROVIDERS]
        if unknown:
            fail(f"未知客户端文件夹：{', '.join(unknown)}（可选：{', '.join(PROVIDERS)}）")

    # --check：只校验所有客户端文件夹的清单
    if check_only:
        for folder, spec in PROVIDERS.items():
            pack, _manifest = validate_provider(folder, spec)
            zip_name = f"{pack['id']}-{pack['version']}.zip"
            if not os.path.isfile(os.path.join(ROOT, folder, "dist", zip_name)):
                fail(f"{folder}/dist/{zip_name} 还不存在，先运行 python3 scripts/build.py")
        print("清单校验通过。")
        return

    folders = only or list(PROVIDERS)
    if not skip_build:
        build_wasm(folders)
    for folder in folders:
        spec = PROVIDERS[folder]
        pack, manifest = validate_provider(folder, spec)
        package_provider(folder, spec, pack, manifest)
    write_index()


if __name__ == "__main__":
    main()