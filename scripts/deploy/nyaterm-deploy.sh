#!/usr/bin/env bash
# 组装 /opt/nyaterm：GUI、MCP、sidecar（含 bootrom 载荷）、Android 原生包与资源清单。
# 先在临时目录组装并校验，通过后才合并进安装目录；不清除安装目录里用户自己补的文件。
set -euo pipefail

NYA=${NYATERM_SRC:-$(cd "$(dirname "$0")/../.." && pwd)}
DST=${NYATERM_DST:-/opt/nyaterm}
TARGET=${NYATERM_TARGET:-x86_64-unknown-linux-gnu}
REL=$NYA/target/release
VENDOR=$NYA/vendor/cooker

fail() { echo "$*" >&2; exit 1; }

# 以调用者身份操作其 systemd 用户实例：sudo 环境里 systemctl --user 找不到会话总线，必须显式给运行时目录。
CALLER=${SUDO_USER:-}
CALLER_UID=
if [ -n "$CALLER" ] && [ "$CALLER" != root ]; then
  CALLER_UID=$(id -u "$CALLER" 2>/dev/null) || CALLER_UID=
fi
userctl() {
  [ -n "$CALLER_UID" ] || return 1
  runuser -u "$CALLER" -- env XDG_RUNTIME_DIR="/run/user/$CALLER_UID" \
    DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$CALLER_UID/bus" systemctl --user "$@"
}

# 停掉正在运行的实例：常驻的 cooker-agent.service，以及桌面启动产生的 app-nyaterm@*.service。
stop_running() {
  userctl stop cooker-agent.service >/dev/null 2>&1 || true
  local unit
  for unit in $(userctl list-units --all --plain --no-legend 'app-nyaterm@*.service' 2>/dev/null | awk '{print $1}' || true); do
    userctl stop "$unit" >/dev/null 2>&1 || true
  done
}

[ -x "$REL/nyaterm" ] || fail "缺少 $REL/nyaterm：先在 $NYA 执行 cargo build --release"
[ -x "$REL/nyaterm-mcp" ] || fail "缺少 $REL/nyaterm-mcp：先在 $NYA 执行 cargo build --release"
[ -x "$VENDOR/linux/cooker-agent" ] || fail "缺少随仓库自带的 $VENDOR/linux/cooker-agent"
[ -d "$VENDOR/android/linux/adb" ] || fail "缺少随仓库自带的 adb 原生包"
[ -f "$VENDOR/components/android-glibc-2.35.zip" ] || fail "缺少随仓库自带的 Android 组件包"
if [ "${NYATERM_SKIP_BOOTROM:-0}" != "1" ]; then
  [ -d "$VENDOR/linux/bootrom" ] || fail "缺少随仓库自带的 bootrom 载荷"
fi

# nyaterm-mcp 常被 MCP 客户端长期占用，按重命名替换，不算占用。
running_from_dst() {
  local exe target found=1
  for exe in /proc/[0-9]*/exe; do
    target=$(readlink "$exe" 2>/dev/null) || continue
    target=${target% (deleted)}
    case "$target" in
      "$DST/nyaterm-mcp") continue ;;
      "$DST"/*) printf '  %s\n' "$target"; found=0 ;;
    esac
  done
  return $found
}

AGENT_SERVICE_RUNNING=0
if userctl is-active --quiet cooker-agent.service >/dev/null 2>&1; then
  AGENT_SERVICE_RUNNING=1
fi
stop_running
sleep 1
if pgrep -x nyaterm >/dev/null 2>&1 || pgrep -x cooker-agent >/dev/null 2>&1 \
  || running_from_dst >/tmp/nyaterm-busy.txt; then
  cat /tmp/nyaterm-busy.txt 2>/dev/null || true
  rm -f /tmp/nyaterm-busy.txt
  fail "有进程正从 $DST 运行（nyaterm / cooker-agent）：先结束它们再部署"
fi
rm -f /tmp/nyaterm-busy.txt

if [ ! -w "$DST" ] && [ ! -w "$(dirname "$DST")" ]; then
  fail "目标 $DST 不可写：用 sudo 运行本脚本（sudo $0）"
fi

install -d "$DST" 2>/dev/null || fail "创建 $DST 失败：用 sudo 运行本脚本"
STAGE=$(mktemp -d "${TMPDIR:-/tmp}/nyaterm-stage.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT

install -m 755 "$REL/nyaterm" "$STAGE/nyaterm"
install -m 755 "$REL/nyaterm-mcp" "$STAGE/nyaterm-mcp"
install -d "$STAGE/cooker-agent"
install -m 755 "$VENDOR/linux/cooker-agent" "$STAGE/cooker-agent/cooker-agent"

install -d "$STAGE/adb" "$STAGE/android-libs"
rsync -a "$VENDOR/android/linux/adb/" "$STAGE/adb/"

cp -f "$VENDOR/android/linux/android-libs/"lib*.so.[0-9]* "$STAGE/android-libs/"
cp -f "$VENDOR/android/linux/android-libs/LICENSE.txt" "$VENDOR/android/linux/android-libs/SOURCE.json" "$STAGE/android-libs/"

if [ "${NYATERM_SKIP_BOOTROM:-0}" != "1" ]; then
  rsync -a "$VENDOR/linux/bootrom/" "$STAGE/cooker-agent/bootrom/"
fi

RUNTIME=${NYATERM_COMPONENT_RUNTIME:-glibc-2.35}
COMPONENT_ZIP=$VENDOR/components/android-$RUNTIME.zip
if [ "${NYATERM_SKIP_COMPONENTS:-0}" = "1" ]; then
  :
elif [ -f "$COMPONENT_ZIP" ]; then
  install -d "$STAGE/native-components"
  cp -f "$COMPONENT_ZIP" "$STAGE/native-components/android.zip"
  python3 - "$COMPONENT_ZIP" "$STAGE/nyaterm-android-helper" <<'INNER'
import sys, zipfile
source, output = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(source) as archive:
    data = archive.read("nyaterm-android-helper")
with open(output, "wb") as stream:
    stream.write(data)
INNER
  chmod 755 "$STAGE/nyaterm-android-helper"
else
  fail "缺少 $COMPONENT_ZIP：投屏组件必须随包预置，或设 NYATERM_SKIP_COMPONENTS=1 跳过"
fi

python3 - "$STAGE" "$TARGET" "$NYA" <<'PY'
import importlib.util
import pathlib
import sys

destination, target, source_root = sys.argv[1], sys.argv[2], sys.argv[3]
script = pathlib.Path(source_root) / "scripts/release/prepare_android.py"
spec = importlib.util.spec_from_file_location("prepare_android", script)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
module.write_resource_manifest(pathlib.Path(destination), target)
PY

python3 - "$STAGE" <<'PY'
import hashlib
import json
import pathlib
import sys

root = pathlib.Path(sys.argv[1])
required = [
    "adb/adb",
    "adb/NOTICE.txt",
    "adb/SOURCE.json",
    "android-libs/LICENSE.txt",
    "android-libs/SOURCE.json",
]
required += [f"android-libs/lib{name}.so.{major}"
             for name, major in [("avcodec", 62), ("avformat", 62), ("avutil", 60), ("swscale", 9)]]
manifest = json.loads((root / "android-resources.json").read_text())
listed = manifest.get("files", {})
missing = [name for name in required if name not in listed]
if missing:
    raise SystemExit("资源清单缺文件: " + ", ".join(missing))
broken = [name for name, digest in listed.items()
          if not (root / name).is_file()
          or hashlib.sha256((root / name).read_bytes()).hexdigest() != digest]
if broken:
    raise SystemExit("资源清单校验失败: " + ", ".join(broken))
PY

if [ "${NYATERM_SKIP_BOOTROM:-0}" != "1" ]; then
  [ -f "$STAGE/cooker-agent/bootrom/prj009/layout.json" ] || fail "bootrom 载荷缺 prj009/layout.json"
fi

# MCP 常被客户端长期占用，先单独重命名替换，再合并其余文件。
install -m 755 "$STAGE/nyaterm-mcp" "$DST/nyaterm-mcp.new"
mv -f "$DST/nyaterm-mcp.new" "$DST/nyaterm-mcp"
rm -f "$STAGE/nyaterm-mcp"

cp -a -v "$STAGE/." "$DST/"
chmod 755 "$DST"

# 部署前在跑的 sidecar 服务装完要还原；没装服务的机器由 nyaterm 自己拉起。
if [ "$AGENT_SERVICE_RUNNING" = 1 ]; then
  userctl start cooker-agent.service >/dev/null 2>&1 \
    || echo "cooker-agent.service 启动失败：systemctl --user start cooker-agent.service 查看原因" >&2
fi

echo "已部署到 $DST（Android 资源清单 $(python3 -c "import json,sys;print(len(json.load(open(sys.argv[1]))['files']))" "$DST/android-resources.json") 个文件）"
