#!/bin/sh
# 在这台 Mac 上装、升级或卸下 muliao 客户端（launchd 服务，登录后自动运行）。
#   deploy/client/macos.sh install      构建、装上并启动；已经装过就是升级
#   deploy/client/macos.sh uninstall    停掉服务，配置和执行记录不动
# 第一次装之前写好 ~/.muliao-client/config.toml（权限 600）：
#   server = "wss://muliao.example.com"
#   token = "…"                          # muliao-server client add 给的
#   state_dir = "/Users/me/.muliao-client/state"
# 升级会结束正在跑的命令（服务端会知道它们被打断了），挑没活的时候做。
set -eu
cd "$(dirname "$0")/../.."
label=com.muliao.client
home=$HOME/.muliao-client
plist=$HOME/Library/LaunchAgents/$label.plist
domain=gui/$(id -u)
stop() {
  launchctl bootout "$domain/$label" 2>/dev/null || return 0
  # bootout 不等进程真的退出
  while launchctl print "$domain/$label" >/dev/null 2>&1; do sleep 0.2; done
}
case ${1:?usage: macos.sh install | uninstall} in
  install)
    [ -f "$home/config.toml" ] || { echo "$home/config.toml not found, see the top of this script" >&2; exit 1; }
    cargo build --release --locked -p muliao-client
    mkdir -p "$home/bin"
    install -m 755 target/release/muliao-client "$home/bin/muliao-client.new"
    cat > "$plist.new" <<EOF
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
  <key>StandardErrorPath</key><string>$home/client.log</string>
</dict>
</plist>
EOF
    plutil -lint "$plist.new" >/dev/null
    stop
    mv "$home/bin/muliao-client.new" "$home/bin/muliao-client"
    mv "$plist.new" "$plist"
    launchctl bootstrap "$domain" "$plist"
    echo "running; log: $home/client.log"
    ;;
  uninstall)
    stop
    rm -f "$plist"
    echo "stopped; $home is left as it is"
    ;;
  *) echo "usage: macos.sh install | uninstall" >&2; exit 2 ;;
esac
