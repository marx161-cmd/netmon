# netmon -- network-wide system monitor (design notes + as built)

Started 2026-11-22 ~02:20 with the user. Status: v1 BUILT + LIVE 2026-11-22 ~02:50; v2 BUILT + LIVE 2026-11-23 ~12:25 (see "As built (v2)" at the end).

## Why
btop's fixed box layout scales badly to small screens (user). bottom (ratatui, MIT; `~/.local/bin/btm` 0.14.1 +
`~/.config/bottom/bottom.toml`) has a free row/column layout and is built on ratatui (overlays, popups, mouse regions =
"shelves" are easy). Goal: one gorgeous monitor for the whole tailnet, patched from bottom, with everything we taught
btop (custom btop 1:1.4.8-3.homelab on comrade + Dell; Pixel btop 1.4.8-1 backend).

## Shape (agreed)
1. COLLECTOR per machine (small Rust daemon): comrade (systemd user), Dell/comintern (systemd user), Pixel (LEFT OUT of v1, see Open). Serves compact metrics over Tailscale ~1 Hz.
   Must include: CPU/RAM/net/disks/temps/processes + AMD GPU incl. VCN (gpu_metrics), Intel GPU + per-engine VID/VE
   (i915 PMU, cap_perfmon), Pixel GPU/TPU/zram, PER-PROCESS GPU use (drm fdinfo) -- btop never had that.
   Logic may be lifted from btop (Apache-2.0, keep attribution) and our btop patches (`~/builds/btop-homelab`).
2. VIEWER = patched bottom: connects to all collectors; per machine a compact block that EXPANDS / slides out a
   SHELF on click (engines, processes, history); a machine that drops out greys out ("last seen") and reconnects.
   Look: teal #66FFE8 / laser red #FF0062 on black, braille graphs, default (see-through) background.
3. HOME = THE DELL (user 11-22): it already runs Pi-hole, the dashboard web hub and SearXNG -> the viewer lives in an
   always-on tmux session `netmon` on comintern (service-kept); attach from anywhere:
   `ssh genosse@comintern -t tmux attach -t netmon`. Viewer also runnable locally anywhere.
   The btop wall (comrade i3 workspace 6, ~/bin/btop-wall) becomes this viewer later.

## Open (to settle before building)
- Screens + layouts: phone portrait (Termux / Plenum), the wall, others? What is at-a-glance vs behind a click?
- PIXEL LEFT OUT of v1 (user 11-22: a daemon on the phone drains battery). The Pixel keeps its own custom `sudo btop`.
  Possible later: an on-demand Pixel block -- no daemon; the viewer pulls one snapshot over ssh only while its block is open.
- Later: Pixel collector as one channel of the planned comrade<->Pixel link hub (memory project_comrade_pixel_link_hub).
- Maybe a web view in the Dell's dashboard hub (same collector data).
- Mock-ups (2-3 ASCII / artifact) before code.

## Layout (user, 2026-11-22 ~02:30)
- TWO MODES per element. COMPACT = thin fill strips (like btop's compact memory bars): one strip per CPU, per GPU,
  per iGPU. Grouped per MACHINE, COLOUR-CODED per machine. The detail rides IN/BEHIND the strip text: MHz, temp, power,
  VCN / VID / VE load. CLICK a strip -> it pops open into the full graph (btop-style history graph / detailed view).
- MEMORY: ONE glanceable field per machine with everything together: RAM, compressed RAM (zram/zswap), swap, VRAM per
  GPU (incl. the iGPU's carve-out). Liked: bottom showing all memories; make it more glanceable.
- NETWORK + DISKS: super simple (rarely used) -- a line per machine.
- PROCESSES = where the effort goes: easily glanceable, and whatever is OFF POKES OUT (ideas: CPU / RAM hogs, fast
  memory growth, GPU / VCN users from fdinfo, D-state / zombies, a process suddenly heavy, OOM risk). (Superseded 02:40: NOT merged -- see Corrections.)

## Corrections (user, 2026-11-22 ~02:40, looking at the btop wall)
- The STRIPS are btop's thin HISTORY strips (as in btop's mem box under Used / Available / Cached / Free / Swap, and the
  per-core sparklines): a low braille graph that FILLS UPWARD with the value and SCROLLS OVER TIME -- not a static
  left-to-right fill bar. Same style for CPU, each GPU, the iGPU, and every memory kind.
- MEMORY keeps real strips (not a text line): RAM used, compressed RAM / zram, swap, VRAM per GPU (+ the iGPU carve-out),
  each its own thin history strip with its value, grouped in one field per machine.
- PROCESSES NOT MERGED: a BIG process panel for comrade and a SMALL one for the Dell (each in its machine colour);
  "off" processes still poke out inside their own list.

## As built (v1, 2026-11-22)

Repo layout (Cargo workspace, build on comrade with `cargo +1.98.1`; bottom needs Rust >= 1.95):
- `proto/` -- `netmon-proto`: the wire format (`Snapshot` etc.). One JSON object per line, ~1 Hz, pushed to
  every TCP client. Sizes KiB, rates B/s, clocks MHz, temps C, power W.
- `collector/` -- `netmon-collector` (std + libc + serde_json, no async). Modules: `cpu` (/proc/stat, cpufreq,
  k10temp/coretemp), `mem` (meminfo, /proc/swaps without zram, zram mm_stat, zswap from meminfo), `gpu_amd`
  (sysfs + hwmon; VCN/JPEG from gpu_metrics = Rust port of `amdgpu_media.hpp`, offsets via offsetof() on the
  vendored kernel header, unit-tested; fallback vcn_busy_percent; iGPU = gpu_metrics format 2.x/3.x),
  `gpu_intel` + `perf` (perf_event_open on the i915 PMU: rcs=3D, vcs=VID, vecs=VE, bcs=BLT, busiest instance;
  RAPL energy-gpu / energy-pkg -> watts), `procs` (/proc/<pid>/stat, DRM fdinfo per process: drm-pdev,
  drm-client-id dedup, drm-engine-* ns deltas incl. capacity, drm-memory/resident-*), `netdisk`.
  "Off" flags are computed collector-side (it has the history): CPU_HOG >= 90 % of a core, MEM_HOG >= 15 % RAM,
  GROWING >= 30 MiB/min over ~2 min and near-monotone, GPU (3D >= 1 %), MEDIA (VCN/VID/VE >= 0.5 %),
  DSTATE >= 3 samples, ZOMBIE >= 5 samples, SPIKE (>= 50 % and > 4x its own 30-sample average + 10).
  Sent per snapshot: flagged + GPU clients + top 30 CPU + top 20 RSS, max 80.
  Cost control: process table every 2 samples (`--proc-every`), fd walk for DRM fds only for new pids every 5 s
  and for all every 30 s. `NETMON_PROFILE=1` prints per-section thread CPU time.
- `viewer/` -- bottom 0.14.1 (MIT, Clement Tsang) vendored unmodified in the first commit, then patched:
  `src/netmon/` (client threads, model/history, draw), `src/bin/netmon.rs`, `pub mod netmon` in `lib.rs`,
  Cargo.toml (netmon bin, netmon-proto dep, serde_json non-optional, profiles moved to the workspace root).
  The expanded graphs use bottom's own `TimeGraph` (vendored ratatui chart, braille). The compact strips are
  netmon's own: braille, filled from the bottom, 2 samples per cell, newest at the right edge, 1 or 2 rows high.
  Build: `cargo build --release -p bottom --bin netmon --no-default-features` (no nvidia/battery/zfs).
- `deploy/` -- `deploy.sh` (build + install both machines + setcap + units), `units/`, `bin/netmon-session`,
  `bin/netmon-loop`, `tmux-netmon.conf`.

Running (units + ports: `docs-consolidated/40-services.md` "netmon"): collectors on `100.108.8.60:9851` and
`100.109.55.11:9851`; viewer in tmux session `netmon` on the Dell (`ssh -t genosse@comintern.taile6163a.ts.net
tmux attach -t netmon`); `~/.local/bin/netmon` runs locally on comrade too.

Layout: >= 100 columns (or a short terminal >= 72 wide): machines side by side, comrade 3/5 of the width with the
BIG process panel, the Dell 2/5 with the small one; narrower: groups stacked, then comrade's panel (2/3 of the
rest) and the Dell's. Per group: CPU, dGPU, iGPU strips (2 rows high when the screen is tall: values + MHz,
temp, W on row 1; load / GPU name + VCN/VID/VE on row 2), a "memory" field (RAM, zram, zswap if any, swap, VRAM
per GPU, Intel iGPU = client memory in shared RAM), one net/disk line. Value columns share one width per group so
the graphs line up. Offline (> 3.5 s without data): the group greys out, title "last seen HH:MM:SS (Ns ago) ·
reconnecting" + the socket error; the client thread reconnects every 2 s.

Click wiring: crossterm mouse capture; every frame records the rect of each strip / memory field / net line /
process panel (`Ui::hits`); a left-button press opens that target as a popup (CPU: graph + per-core strips;
GPU: graph of use + engines + memory, clocks/temps/power, DRM clients on that GPU; memory: all pools; net/disk;
process panel: full-screen process list), any click or Esc closes. Keyboard: Tab / Shift-Tab / arrows move a
focus, Enter / Space toggles, q quits (the loop restarts it). tmux needs `mouse on` for the session (set).
Verified headless by sending the SGR mouse sequence `ESC[<0;col;rowM` into the pane.

Process markers: `!` CPU hog, `M` memory hog, `▲` growing (orange), `↑` spike (amber), `●` GPU (machine colour),
`◆` media engine (violet), `D` / `Z` reversed pink. Abnormal ones (D, Z, growing, spike, mem hog) are pinned to the
top; the rest sort by max(CPU, GPU 3D, 2x media).

Known rough edges (v1):
- GPU use per process is visible only for processes of the collector's own user (fd / fdinfo of other users,
  e.g. root's Xorg on comrade, need CAP_SYS_PTRACE). GPU device totals are always complete.
- comrade has no cap_perfmon -> no CPU package watts there (the Dell shows them).
- History is the viewer's own (10 min ring, starts empty on viewer restart). [fixed in v2: collector backlog]
- No config file yet; machines / colours via `--machine`, defaults compiled in.
- Pixel: not in v1 (see Open).

## v2 LAYOUT (user, 2026-11-23 ~12:10) -- SETTLED, build this
User: "it's a bit hard to find what's what" -> ONE BLOCK PER DEVICE inside each machine group, in this order:
1. CPU: the total history strip (value, GHz, temp, load) + PER-CORE mini history strips IN THE MAIN VIEW (a grid,
   e.g. 4 per row on comrade's 12 threads, 3 per row on the Dell's 6; each "cN <strip> NN"), not only in the popup.
2. dGPU block, titled with the GPU name ("╌ dGPU · RX 9060 XT ╌╌╌"): row "load" (history strip + %, MHz, temp, W,
   VCN) and row "VRAM" directly under it.
3. iGPU block the same way ("╌ iGPU · Radeon 760M ╌"; the Dell: "UHD 630" with VID / VE / BLT, its "VRAM" row = client
   memory in shared RAM).
4. memory block: RAM, zram, zswap (if any), swap.
5. the net / disk line.
MEMORY-TYPE ROWS (RAM, VRAM of every GPU, zram, zswap, swap) are NOT history strips any more: they are HORIZONTAL FILL
BARS, left to right, empty = 0 %, full = 100 % (RAM used / total; VRAM used / total; zram used / its disksize; swap
used / total), with the same value text after the bar. Load / CPU rows stay history strips.

BIG GRAPHS (popups), bottom style:
- CPU: one coloured LINE per core + a LEGEND with each core's live value; the total drawn bold; temperature in its
  OWN small graph underneath (never on the % scale).
- GPU: load + each engine (VCN / JPEG; Intel VID / VE / BLT) as lines; VRAM as its own graph below.
- Everything except the per-core CPU graph: FILLED (btop style, area under the line), the per-core graph: lines.
- Zoom with + / - over the whole history window (10 min).
- HISTORY SURVIVES VIEWER RESTARTS: each collector keeps the last 10 min of its own snapshots in memory and sends
  them as a backlog right after a client connects (then the live stream); the viewer fills its rings from it.

## As built (v2, 2026-11-23)

Supersedes the v1 "Layout", "Click wiring" (targets) and strip notes above; process panels, markers, colours,
offline greying, narrow stacking and keyboard wiring are unchanged.

Wire format (`proto/`, PROTO_VERSION 2, backward-tolerant): `Snapshot` gained `bl: bool` (serde default, omitted
when false -> a live line is byte-for-byte v1). Collector (`collector/src/main.rs`): every published sample is also
serialised WITHOUT its process list into a ring of the last 600 lines (`BACKLOG_SECS` = 600 / interval) -- ~1.3 KB
each, ~0.8 MB total, RSS stays a few MB. A new client gets the whole ring in one write (oldest first, `"bl":true`),
then the current live line immediately, then the stream. A v1 viewer just sees older snapshots first (harmless).
Viewer (`client.rs`): backlog lines are held until the first live line, then sent as `Msg::Backlog(.., live_t)`;
`Machine::ingest_backlog` places each sample at `now - (live_t - t)` (collector-relative, so clock skew between
machines does not matter) and skips samples already held (`last_t`, collector time) -> a reconnect fills the gap,
nothing doubles. Collector restart = its history starts empty (in memory only, by design).

Main view per machine (`draw.rs` `draw_group`), one block per device:
1. `CPU` total strip (sh rows: % GHz temp W / load) + per-core grid of 1-row mini strips `cN <strip> NN`
   (`core_cols`: as few rows as fit with cells >= 22 wide, cores spread evenly -> comrade 4x3, Dell 3x2 at 200 cols).
2. per GPU (collector order: dGPUs first): divider `╌ dGPU · RX 9060 XT ╌`, `load` strip (% MHz temp W / engines),
   `VRAM` fill bar (AMD used/total + gtt; Intel UHD 630 = DRM client memory as a fraction of RAM, "shared RAM").
3. `╌ memory ╌`: RAM, zram, zswp (if any), swap as FILL BARS (left to right, eighth-cell resolution, machine colour
   brightening to the right, faint `─` track; value turns amber >= 90 %). zram fill = data stored / disksize
   (text unchanged: RAM used incl. overhead, stored→compressed, ratio). zswap fill = pool / RAM.
4. net / disk line. Value columns share one width per group so graphs/bars line up.
Click targets: the whole CPU block, each GPU block (divider .. VRAM), the memory block, the net line, process panels.

Popups: netmon's own braille graph (`tgraph`; bottom's TimeGraph no longer used by netmon): time on x over the zoom
window (`+`/`=` in, `-`/`_` out: 30 s, 1, 2, 5, 10 min; default 10 min; shown top right), y labels top/mid/0, faint
50 % guide, legend column on the right with live values (dropped when narrow). Per dot column the max sample;
zoomed in, a sample is held across columns. FILLED (area under the line, vertical brightness gradient; later
series win the cell colour) everywhere except the CPU per-core graph, which is LINES (one pastel hue per core,
total in the machine colour, bold, drawn on top). CPU popup: per-core + total lines, legend `cN NN% G.GG`,
temperature in its own filled graph below (scale max(100 °C, peak)). GPU popup: load + engines (VCN/JPEG; VID/VE/BLT)
filled; VRAM (+GTT) % in its own graph (Intel: client memory in KiB, auto scale); details + DRM clients below.
Memory popup: RAM/zram/zswap/swap filled + bars. Net/disk popup: four rates filled, shared auto scale.

Verified 2026-11-23 headless (tmux 200x60, 120x50, 80x60; SGR clicks on CPU / iGPU / memory; zoom keys) and the
backlog by `nc` against a test collector on 127.0.0.1 (367 bl lines, oldest first, procs empty, then live with procs).
Rough edges: per-core graph at full load is a dense band (inherent to 12 lines at ~100 %); in a filled multi-series
graph a cell shows one colour (the later series where both have dots).

