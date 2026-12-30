#!/usr/bin/env bash
# 只替换 cooker-agent（sidecar）并让它重启；nyaterm GUI 不动。
# 适用条件：控制协议版本（CONTROL_VERSION / discovery VERSION）没变。
set -euo pipefail

src=/opt/Workspaces/develop/zrt-vera/build/host-target/release/cooker-agent
dst="/opt/nyaterm/cooker-agent/cooker-agent"

install -m 755 "$src" "$dst.new"
mv -f "$dst.new" "$dst"
pkill -f "$dst" || true
echo "sidecar 已替换；nyaterm 会重新拉起它（面板状态刷新一次即可看到新行为）"
