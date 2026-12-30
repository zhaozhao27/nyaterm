#!/usr/bin/env bash
# 组装 /opt/nyaterm：GUI、MCP、sidecar（含 bootrom 载荷）、Android 原生包与资源清单。
# 先以普通用户执行 --build，再执行安装。安装目录里的自定义文件会随新目录保留。
set -euo pipefail

NYA=${NYATERM_SRC:-$(cd "$(dirname "$0")/../.." && pwd)}
DST=${NYATERM_DST:-/opt/nyaterm}
TARGET=${NYATERM_TARGET:-x86_64-unknown-linux-gnu}
REL=$NYA/target/cooker-deploy
BUILD_TARGET=${NYATERM_BUILD_TARGET_DIR:-$NYA/target}
VENDOR=$NYA/vendor/cooker
COOKER_SRC=${COOKER_SRC:-$NYA/../zrt-vera}

fail() { echo "$*" >&2; exit 1; }

if [ "${1:-}" = "--build" ]; then
  [ "$#" = 1 ] || fail "用法：$0 --build"
  [ "$EUID" != 0 ] || fail "请用普通用户执行 --build"
  mkdir -p "$NYA/target"
  scratch=$(mktemp -d "$NYA/target/cooker-build.XXXXXX")
  trap 'rm -rf -- "$scratch"' EXIT
  if [ -n "${NYATERM_COOKER_AGENT:-}" ]; then
    install -m 755 "$NYATERM_COOKER_AGENT" "$scratch/cooker-agent"
  else
    agent_target=$NYA/target/cooker-agent-build
    (
      cd "$COOKER_SRC"
      cargo build --release -j "${NYATERM_BUILD_JOBS:-4}" \
        --manifest-path src/agent/Cargo.toml --target "$TARGET" --target-dir "$agent_target"
    )
    install -m 755 "$agent_target/$TARGET/release/cooker-agent" "$scratch/cooker-agent"
  fi
  (
    cd "$NYA"
    cargo build --release --locked -j "${NYATERM_BUILD_JOBS:-4}" \
      --target-dir "$BUILD_TARGET" -p nyaterm-app -p nyaterm-mcp \
      --bin nyaterm --bin nyaterm-mcp --message-format=json-render-diagnostics > "$scratch/cargo.json"
  )
  python3 - "$scratch" <<'INNER'
import json, pathlib, shutil, sys

stage = pathlib.Path(sys.argv[1])
expected = {"nyaterm", "nyaterm-mcp"}
outputs = {}
for line in (stage / "cargo.json").read_text().splitlines():
    event = json.loads(line)
    if event["reason"] == "compiler-artifact" and event.get("executable"):
        name = event["target"]["name"]
        if name in expected:
            outputs[name] = event["executable"]
if outputs.keys() != expected:
    raise SystemExit("Cargo did not report both deployment binaries")
for name, binary in outputs.items():
    shutil.copy2(binary, stage / name)
INNER
  mkdir -p "$REL"
  (
    flock -x 9
    rm -f -- "$REL/SHA256SUMS"
    for name in nyaterm nyaterm-mcp; do mv -f -- "$scratch/$name" "$REL/$name"; done
    mkdir -p "$REL/cooker-agent"
    mv -f -- "$scratch/cooker-agent" "$REL/cooker-agent/cooker-agent"
    (cd "$REL" && sha256sum nyaterm nyaterm-mcp cooker-agent/cooker-agent) > "$scratch/SHA256SUMS"
    mv -f -- "$scratch/SHA256SUMS" "$REL/SHA256SUMS"
  ) 9<"$REL"
  exit 0
fi
[ "$#" = 0 ] || fail "用法：$0 [--build]"
[ -s "$REL/SHA256SUMS" ] || fail "请先以普通用户执行 $0 --build"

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

[ -d "$VENDOR/android/linux/adb" ] || fail "缺少随仓库自带的 adb 原生包"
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

[ -w "$(dirname "$DST")" ] || fail "目标父目录不可写：用 sudo 运行本脚本"
[ ! -L "$DST" ] || fail "安装目录不能是符号链接"
[ ! -e "$DST" ] || [ -d "$DST" ] || fail "安装路径不是目录：$DST"
STAGE=$(mktemp -d "$(dirname "$DST")/.nyaterm-stage.XXXXXX")
stopped=0
AGENT_SERVICE_RUNNING=0
cleanup() {
  local result=$?
  if [ "$stopped" = 1 ] && [ "$AGENT_SERVICE_RUNNING" = 1 ]; then
    userctl start cooker-agent.service >/dev/null 2>&1 \
      || echo "cooker-agent.service 启动失败" >&2
  fi
  rm -rf -- "$STAGE"
  return "$result"
}
trap cleanup EXIT
exec 8<"$(dirname "$DST")"
flock -x 8
if [ -d "$DST" ]; then
  cp -a --reflink=auto -- "$DST/." "$STAGE/"
fi
rm -rf -- "$STAGE/cooker-agent" "$STAGE/adb" "$STAGE/android-libs"
(
  flock -s 9
  for name in nyaterm nyaterm-mcp; do
    rm -f -- "$STAGE/$name"
    install -m 755 "$REL/$name" "$STAGE/$name"
  done
  install -D -m 755 "$REL/cooker-agent/cooker-agent" "$STAGE/cooker-agent/cooker-agent"
  cd "$STAGE"
  sha256sum nyaterm nyaterm-mcp cooker-agent/cooker-agent | cmp - "$REL/SHA256SUMS"
) 9<"$REL"
rm -f -- "$STAGE/android-resources.json" "$STAGE/nyaterm-android-helper"
if [ -L "$STAGE/native-components" ]; then
  fail "native-components 不能是符号链接"
fi
rm -f -- "$STAGE/native-components/android.zip"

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

if userctl is-active --quiet cooker-agent.service >/dev/null 2>&1; then
  AGENT_SERVICE_RUNNING=1
fi
stopped=1
stop_running
if busy=$(running_from_dst); then
  fail "请先退出从 $DST 运行的程序：$busy"
fi

chmod 755 "$STAGE"
if [ -d "$DST" ]; then
  python3 - "$STAGE" "$DST" <<'INNER'
import ctypes, os, sys

# Both directories are on the same filesystem. Until the exchange succeeds,
# the live path keeps pointing at the previous installation.
libc = ctypes.CDLL(None, use_errno=True)
rename = libc.renameat2
rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
rename.restype = ctypes.c_int
if rename(-100, os.fsencode(sys.argv[1]), -100, os.fsencode(sys.argv[2]), 2):
    error = ctypes.get_errno()
    raise OSError(error, os.strerror(error), sys.argv[2])
INNER
else
  mv -T -- "$STAGE" "$DST"
fi

echo "已部署到 $DST（Android 资源清单 $(python3 -c "import json,sys;print(len(json.load(open(sys.argv[1]))['files']))" "$DST/android-resources.json") 个文件）"
