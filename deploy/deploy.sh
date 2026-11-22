#!/bin/bash
# DESC: build netmon on comrade and install collector (+ viewer) on comrade and the Dell (comintern)
# TAGS: netmon deploy
# ARGS: [--no-build]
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
printf 'NETMON_BIND=100.108.8.60:9851\nNETMON_ARGS=--mount /\n' > "$HOME/.config/netmon/collector.env"
install -m 644 deploy/units/netmon-collector.service "$HOME/.config/systemd/user/netmon-collector.service"
systemctl --user daemon-reload
systemctl --user enable netmon-collector.service >/dev/null
systemctl --user restart netmon-collector.service

# --- Dell / comintern ---
scp -q target/release/netmon-collector "$dell:.local/bin/netmon-collector.new"
scp -q target/release/netmon "$dell:.local/bin/netmon.new"
scp -q deploy/bin/netmon-session deploy/bin/netmon-loop "$dell:.local/bin/"
ssh "$dell" 'mkdir -p ~/.config/netmon ~/.config/systemd/user'
scp -q deploy/tmux-netmon.conf "$dell:.config/netmon/tmux.conf"
scp -q deploy/units/netmon-collector.service deploy/units/netmon-viewer.service "$dell:.config/systemd/user/"
ssh "$dell" bash -s <<'REMOTE'
set -euo pipefail
cd ~/.local/bin
chmod 755 netmon-collector.new netmon.new netmon-session netmon-loop
mv -f netmon-collector.new netmon-collector
mv -f netmon.new netmon
sudo -n setcap cap_perfmon=ep ~/.local/bin/netmon-collector
getcap ~/.local/bin/netmon-collector
printf 'NETMON_BIND=100.109.55.11:9851\nNETMON_ARGS=--mount /\n' > ~/.config/netmon/collector.env
command -v tmux >/dev/null || sudo -n nice dnf install -y -q tmux
systemctl --user daemon-reload
systemctl --user enable netmon-collector.service netmon-viewer.service >/dev/null
systemctl --user restart netmon-collector.service
# the viewer binary changed: restart the pane's loop by killing the session; the unit recreates it
tmux kill-session -t netmon 2>/dev/null || true
systemctl --user restart netmon-viewer.service
REMOTE
echo "deployed. attach: ssh -t $dell tmux attach -t netmon"
