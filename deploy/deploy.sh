#!/bin/bash
# DESC: build netmon on comrade; install collector + viewer + netmon-window on comrade, the collector on the Dell (comintern)
# TAGS: netmon deploy
# ARGS: [--no-build]
# The Dell keeps the viewer it has (v2, braille): it is not replaced or restarted here (decision 2026-12-27).
# Re-applies cap_perfmon on the Dell collector after every copy (setcap is lost when the file is replaced).
set -euo pipefail
repo="$HOME/builds/crossplatform/netmon"
dell="genosse@comintern.taile6163a.ts.net"
cd "$repo"

if [ "${1:-}" != "--no-build" ]; then
    nice -n 15 cargo +1.98.1 build --release -p netmon-collector
    nice -n 15 cargo +1.98.1 build --release -p bottom --bin netmon --no-default-features
fi

# --- comrade (local) ---
mkdir -p "$HOME/.local/bin" "$HOME/.config/netmon" "$HOME/.config/systemd/user"
install -m 755 target/release/netmon-collector "$HOME/.local/bin/netmon-collector.new"
mv -f "$HOME/.local/bin/netmon-collector.new" "$HOME/.local/bin/netmon-collector"
install -m 755 target/release/netmon "$HOME/.local/bin/netmon.new"
mv -f "$HOME/.local/bin/netmon.new" "$HOME/.local/bin/netmon"
mkdir -p "$HOME/bin"
install -m 755 deploy/bin/netmon-window "$HOME/bin/netmon-window"
printf 'NETMON_BIND=100.108.8.60:9851\nNETMON_ARGS=--mount /\n' > "$HOME/.config/netmon/collector.env"
install -m 644 deploy/units/netmon-collector.service "$HOME/.config/systemd/user/netmon-collector.service"
systemctl --user daemon-reload
systemctl --user enable netmon-collector.service >/dev/null
systemctl --user restart netmon-collector.service
# the Pixel's shared feed: every viewer reads the phone through it (one collector on the phone for all)
install -m 644 deploy/units/netmon-pixel-relay.service "$HOME/.config/systemd/user/netmon-pixel-relay.service"
install -m 644 deploy/units/netmon-window.service "$HOME/.config/systemd/user/netmon-window.service"
systemctl --user daemon-reload
systemctl --user enable netmon-pixel-relay.service >/dev/null
systemctl --user restart netmon-pixel-relay.service

# --- Dell / comintern ---
scp -q target/release/netmon-collector "$dell:.local/bin/netmon-collector.new"
ssh "$dell" 'mkdir -p ~/.config/netmon ~/.config/systemd/user'
scp -q deploy/units/netmon-collector.service "$dell:.config/systemd/user/"
ssh "$dell" bash -s <<'REMOTE'
set -euo pipefail
cd ~/.local/bin
chmod 755 netmon-collector.new
mv -f netmon-collector.new netmon-collector
sudo -n setcap cap_perfmon=ep ~/.local/bin/netmon-collector
getcap ~/.local/bin/netmon-collector
printf 'NETMON_BIND=100.109.55.11:9851\nNETMON_ARGS=--mount /\n' > ~/.config/netmon/collector.env
systemctl --user daemon-reload
systemctl --user enable netmon-collector.service >/dev/null
systemctl --user restart netmon-collector.service
REMOTE
echo "deployed. netmon-window (the Ghostty window on workspace 2) or netmon in any terminal: each its own viewer"
