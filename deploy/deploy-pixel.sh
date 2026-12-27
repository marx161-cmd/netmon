#!/bin/bash
# DESC: cross-build the netmon collector for the Pixel (aarch64 Android) on comrade and copy it to Termux ~/.local/bin
# TAGS: netmon deploy pixel android
# ARGS: [--no-build]
# Nothing is started on the phone: the viewer runs the collector there over ssh, as root (like the phone's
# btop), only while the Pixel's panel is open. Way back: rm ~/.local/bin/netmon-collector on the phone.
set -euo pipefail
repo="$HOME/builds/crossplatform/netmon"
phone="system@100.69.13.12"
ndk="$(ls -d "$HOME"/Android/Sdk/ndk/*/ | sort -V | tail -1)toolchains/llvm/prebuilt/linux-x86_64/bin"
cd "$repo"
if [ "${1:-}" != "--no-build" ]; then
    CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ndk/aarch64-linux-android30-clang" \
        nice -n 15 cargo +1.98.1 build --release -p netmon-collector --target aarch64-linux-android
fi
ssh -p 8022 "$phone" 'mkdir -p ~/.local/bin'
scp -q -P 8022 target/aarch64-linux-android/release/netmon-collector "$phone:.local/bin/netmon-collector.new"
ssh -p 8022 "$phone" 'cd ~/.local/bin && chmod 755 netmon-collector.new && mv -f netmon-collector.new netmon-collector && sudo -n ./netmon-collector --once | head -c 120; echo'
# the phone's own `netmon` command: opens the shared session on comrade
ssh -p 8022 "$phone" 'mkdir -p ~/bin'
scp -q -P 8022 deploy/bin/netmon-phone "$phone:bin/netmon.new"
ssh -p 8022 "$phone" 'cd ~/bin && chmod 755 netmon.new && mv -f netmon.new netmon'
echo "deployed. open the pixel panel in netmon (key 3 or click its line)"
