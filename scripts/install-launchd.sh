#!/usr/bin/env bash
# Install or remove the macOS LaunchAgents for the daemon and the menu-bar board.
#   install-launchd.sh [SWITCHBOARD_BINARY]   default: switchboard on PATH
#   install-launchd.sh --uninstall
set -euo pipefail
repo=$(CDPATH= cd "$(dirname "$0")/.." && pwd)
agents=$HOME/Library/LaunchAgents
uid=$(id -u)
# Without a GUI login (only ssh), run the daemon in the user's Background session.
domain=gui/$uid
session=Aqua
if ! launchctl print "gui/$uid" >/dev/null 2>&1; then
  domain=user/$uid
  session=Background
fi

# bootout returns before launchd finishes removing the job; bootstrapping
# again too early fails with "Input/output error".
unload() {
  local d
  for d in "gui/$uid" "user/$uid"; do
    launchctl bootout "$d/$1" 2>/dev/null || true
    for _ in $(seq 50); do
      launchctl print "$d/$1" >/dev/null 2>&1 || break
      sleep 0.1
    done
  done
}

if [ "${1:-}" = --uninstall ]; then
  for label in com.switchboard.daemon com.switchboard.ui com.switchboard.keys; do
    unload "$label"
    rm -f "$agents/$label.plist"
  done
  echo "removed com.switchboard.daemon, com.switchboard.ui and com.switchboard.keys"
  exit 0
fi

bin=${1:-$(command -v switchboard || true)}
[ -x "$bin" ] || { echo "no switchboard binary; run scripts/install or pass its path" >&2; exit 1; }
mkdir -p "$agents"
# launchd runs a small launcher that holds the privacy grants (see the comment in
# switchboard-launch.c). A grant pins the launcher's exact build, so it is replaced only
# when its source changes: any other build of the same source, such as a release's after
# a local one, would void the grant while System Settings still shows it on.
support="$HOME/Library/Application Support/switchboard"
app=$support/Switchboard.app
launcher=$app/Contents/MacOS/switchboard-launch
shipped=$repo/scripts/Switchboard.app
source=$repo/scripts/switchboard-launch.c
info=$repo/scripts/switchboard-launch.plist
lsregister=${SWITCHBOARD_LSREGISTER:-/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister}
mkdir -p "$support"
if [ ! -x "$launcher" ] || ! cmp -s "$source" "$support/switchboard-launch.c" || ! cmp -s "$info" "$app/Contents/Info.plist"; then
  staged=$support/.Switchboard.app.new
  rm -rf "$staged"
  if [ -d "$shipped" ]; then
    cp -R "$shipped" "$staged"
  else
    "$repo/scripts/build-launcher" "$staged"
  fi
  rm -rf "$app"
  mv "$staged" "$app"
  cp "$source" "$support/switchboard-launch.c"
  echo "installed $app"
  # tccutil finds the bundle through Launch Services. A grant for the replaced build no
  # longer applies but stays listed as on, and stops macOS asking for the new one.
  "$lsregister" -f "$app" || true
  for service in Accessibility AppleEvents; do
    tccutil reset "$service" com.switchboard.launch >/dev/null 2>&1 || true
  done
fi
# The bare launcher that releases up to 0.2.1 installed.
rm -f "$support/switchboard-launch"
# Without the grant, the daemon asks for it at start, which also adds Switchboard to the
# list in System Settings. It asks once per build unless this marker is gone.
rm -f "${SWITCHBOARD_STATE_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/switchboard}/ax-prompted"
# com.switchboard.keys is replaced by com.switchboard.ui, which registers the hotkeys itself.
unload com.switchboard.keys
rm -f "$agents/com.switchboard.keys.plist"
pairs=(switchboard:com.switchboard.daemon switchboard-ui:com.switchboard.ui)
if [ "$session" = Background ]; then
  pairs=(switchboard:com.switchboard.daemon)
  echo "no GUI login for uid $uid: the daemon runs in user/$uid; the menu-bar board needs a GUI login"
fi
for pair in "${pairs[@]}"; do
  example=${pair%%:*} label=${pair#*:}
  sed -e "s#/Users/YOU/Projects/switchboard/target/release/switchboard#$bin#" \
    -e "s#/Users/YOU/Library/Application Support/switchboard/Switchboard.app/Contents/MacOS/switchboard-launch#$launcher#" -e "s#/Users/YOU#$HOME#" \
    -e "s#<string>Aqua</string>#<string>$session</string>#" \
    "$repo/examples/$example.plist" >| "$agents/$label.plist"
  plutil -lint -s "$agents/$label.plist"
  unload "$label"
  launchctl bootstrap "$domain" "$agents/$label.plist"
  echo "loaded $label from $agents/$label.plist"
done
echo "logs: ~/Library/Logs/switchboard.log and ~/Library/Logs/switchboard-ui.log"
