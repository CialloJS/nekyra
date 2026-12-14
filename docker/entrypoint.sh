#!/bin/sh
# 容器入口：起虚拟屏 → 首次运行按内置模板生成配置并改好容器相关的几项 → 启动 nekyra
set -e

CONFIG="${NEKYRA_CONFIG:-/data/config.toml}"
BIN="${NEKYRA_BIN:-/app/nekyra}"
mkdir -p "$(dirname "$CONFIG")"
mkdir -p "${XDG_RUNTIME_DIR:-/tmp/runtime}"
chmod 700 "${XDG_RUNTIME_DIR:-/tmp/runtime}" 2>/dev/null || true

# 一、没有显示器就起一个虚拟屏：QQNT 是 Electron，没 DISPLAY 起不来
if [ -z "${DISPLAY:-}" ]; then
  Xvfb :99 -screen 0 1280x800x24 -nolisten tcp >/dev/null 2>&1 &
  export DISPLAY=:99
  sleep 1
  echo "已启动虚拟屏 $DISPLAY"
fi

# 二、会话总线：QQ 的通知/托盘走 dbus，没有的话会刷一堆警告
if command -v dbus-launch >/dev/null 2>&1 && [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
  eval "$(dbus-launch --sh-syntax)" || true
fi

# 三、首次运行：让程序按内置模板落一份 config.toml，再把容器相关的几项改好
if [ ! -f "$CONFIG" ]; then
  echo "没有 $CONFIG，按内置模板生成"
  # 这时还没有客户端路径，程序生成完配置就会报错退出；拿到文件就够
  "$BIN" "$CONFIG" >/dev/null 2>&1 || true

  # 客户端路径：官方 deb 装在 /opt/QQ
  QQ_EXE="${NEKYRA_QQ_EXE:-}"
  if [ -z "$QQ_EXE" ]; then
    for p in /opt/QQ/qq /opt/qq/qq; do
      if [ -x "$p" ]; then
        QQ_EXE="$p"
        break
      fi
    done
  fi
  QQ_EXE="${QQ_EXE:-/opt/QQ/qq}"

  # 容器里没有 user namespace / 小 /dev/shm / 显卡：Electron 要这几个参数才起得来
  sed -i \
    -e "s|^exe = \"\"|exe = \"$QQ_EXE\"|" \
    -e 's|^host = "127.0.0.1"|host = "0.0.0.0"|' \
    -e 's|^args = \[\]|args = ["--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu"]|' \
    "$CONFIG"
  echo "已生成 $CONFIG（监听 0.0.0.0，客户端 $QQ_EXE）"
fi

exec "$BIN" "$CONFIG"
