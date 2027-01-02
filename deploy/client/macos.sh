#!/bin/sh
# 在这台 Mac 上装、升级或卸下 muliao 客户端（launchd 服务，登录后自动运行）。
#   deploy/client/macos.sh install      构建、装上并启动；已经装过就是升级
#   deploy/client/macos.sh install --with-server   协议版本变了时：先用 deploy/server/deploy.sh 换服务端（要它的环境变量），再换客户端；
#                                                  客户端连不上就两边都退回
#   deploy/client/macos.sh uninstall    停掉服务，配置和执行记录不动
# 第一次装之前写好 ~/.muliao-client/config.toml（权限 600）：
#   server = "wss://muliao.example.com"
#   token = "…"                          # muliao-server client add 给的
#   state_dir = "/Users/me/.muliao-client/state"
# 升级会结束正在跑的命令（服务端会知道它们被打断了），挑没活的时候做。
# agent 的命令就是客户端跑的，停客户端会连它一起结束，所以 install 编译完就把换程序的事交给一个脱离客户端的进程，
# 自己马上返回；那个进程停旧的、换新的、再启动，CONNECT_WITHIN 秒（默认 120）内没连上服务端就换回旧的。
# 结果写在 ~/.muliao-client/upgrade.log，最后一行是 upgraded、rolled back 或 failed。
set -eu
self=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")
cd "$(dirname "$0")/../.."
label=com.muliao.client
home=$HOME/.muliao-client
plist=$HOME/Library/LaunchAgents/$label.plist
domain=gui/$(id -u)
log=$home/client.log
stop() {
  launchctl bootout "$domain/$label" 2>/dev/null || return 0
  # bootout 不等进程真的退出
  while launchctl print "$domain/$label" >/dev/null 2>&1; do sleep 0.2; done
}
# 从 client.log 第 $1 字节起，$2 秒内有没有连上
connected() {
  i=0
  while [ "$i" -lt "$2" ]; do
    tail -c "+$(($1 + 1))" "$log" 2>/dev/null | grep -q ' connected$' && return 0
    sleep 1
    i=$((i + 1))
  done
  return 1
}
say() { echo "$(date '+%F %T') $*"; }
case ${1:?usage: macos.sh install | uninstall} in
  install)
    [ -f "$home/config.toml" ] || { echo "$home/config.toml not found, see the top of this script" >&2; exit 1; }
    case ${2:-} in
      --with-server) : "${SSH:?}" "${HOST:?}" "${NAMESPACE:?}" ;;
      '') ;;
      *) echo "usage: macos.sh install [--with-server]" >&2; exit 2 ;;
    esac
    cargo build --release --locked -p muliao-client
    mkdir -p "$home/bin"
    install -m 755 target/release/muliao-client "$home/bin/muliao-client.new"
    cat > "$home/$label.plist.new" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- 由 muliao 的 deploy/client/macos.sh 生成 -->
<plist version="1.0">
<dict>
  <key>Label</key><string>$label</string>
  <key>ProgramArguments</key>
  <array><string>$home/bin/muliao-client</string><string>$home/config.toml</string></array>
  <key>WorkingDirectory</key><string>$HOME</string>
  <key>EnvironmentVariables</key>
  <dict>
    <!-- agent 的命令从这里找程序 -->
    <key>PATH</key>
    <string>$HOME/.local/bin:$HOME/.cargo/bin:$HOME/.foundry/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    <key>LANG</key><string>en_US.UTF-8</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <!-- 停的时候等它结束在跑的命令、记下结局 -->
  <key>ExitTimeOut</key><integer>30</integer>
  <key>StandardErrorPath</key><string>$log</string>
</dict>
</plist>
EOF
    plutil -lint "$home/$label.plist.new" >/dev/null
    # 新的会话和进程组：客户端停的时候只结束它自己那些命令的进程组
    /usr/bin/python3 - "$home/upgrade.log" "$self" swap "${2:-}" <<'PY'
import subprocess, sys
log = open(sys.argv[1], "a")
subprocess.Popen(sys.argv[2:], start_new_session=True, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
PY
    echo "built; the swap goes on by itself, see $home/upgrade.log"
    ;;
  swap)
    # install 交给的后半段，不直接用
    previous=
    if [ "${2:-}" = --with-server ]; then
      say "deploying the server first"
      out=$(mktemp)
      if ! WITH_CLIENT=1 deploy/server/deploy.sh > "$out"; then
        cat "$out"
        rm -f "$home/bin/muliao-client.new" "$home/$label.plist.new"
        say "failed: the server was not upgraded, the client was left as it was"
        exit 1
      fi
      cat "$out"
      # 换之前的镜像和备份，客户端连不上时用来退回服务端
      previous=$(sed -n 's/^previous: //p' "$out")
    fi
    say "swapping in the new client"
    from=$(wc -c < "$log" 2>/dev/null || echo 0)
    stop
    [ ! -f "$home/bin/muliao-client" ] || mv "$home/bin/muliao-client" "$home/bin/muliao-client.old"
    [ ! -f "$plist" ] || mv "$plist" "$home/$label.plist.old"
    mv "$home/bin/muliao-client.new" "$home/bin/muliao-client"
    mv "$home/$label.plist.new" "$plist"
    launchctl bootstrap "$domain" "$plist" || say "bootstrap failed"
    if connected "$from" "${CONNECT_WITHIN:-120}"; then
      say "upgraded"
      exit 0
    fi
    if [ ! -f "$home/bin/muliao-client.old" ]; then
      say "failed: not connected, and there is no old client to go back to"
      exit 1
    fi
    say "not connected within ${CONNECT_WITHIN:-120}s, going back to the old client"
    from=$(wc -c < "$log")
    stop
    mv "$home/bin/muliao-client" "$home/bin/muliao-client.failed"
    mv "$home/bin/muliao-client.old" "$home/bin/muliao-client"
    [ ! -f "$home/$label.plist.old" ] || mv "$home/$label.plist.old" "$plist"
    launchctl bootstrap "$domain" "$plist" || say "bootstrap failed"
    # 旧客户端说的是旧协议，服务端也得退回去
    if [ -n "$previous" ]; then
      # shellcheck disable=SC2086 # 镜像和备份两个词
      deploy/server/deploy.sh back $previous || say "the server could not be rolled back"
    fi
    if connected "$from" "${CONNECT_WITHIN:-120}"; then say "rolled back"; else say "failed: the old client did not connect either"; fi
    exit 1
    ;;
  uninstall)
    stop
    rm -f "$plist"
    echo "stopped; $home is left as it is"
    ;;
  *) echo "usage: macos.sh install | uninstall" >&2; exit 2 ;;
esac
