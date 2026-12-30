#!/usr/bin/env bash
# 关闭当前 nyaterm（含旧 sidecar），换用户目录里的新版本重新启动。
set -euo pipefail
pkill -x nyaterm || true
sleep 1
pkill -f '/opt/nyaterm/cooker-agent/cooker-agent' || true
rm -f "$HOME/.local/share/cooker-agent/control.json"
setsid "/opt/nyaterm/nyaterm" >/dev/null 2>&1 </dev/null &
