# netmon -- network-wide system monitor (design notes + as built)

Started 2026-11-22 ~02:20 with the user. Status: v1 BUILT + LIVE 2026-11-22 ~02:50; v2 BUILT + LIVE 2026-11-23 ~12:25; parked 2026-12-14; reopened 2026-12-27:
v3 (pixel graphs) BUILT, not deployed yet (see "As built (v3)" at the end). Plan for the rest (folding machines,
process actions, Pixel panel): `docs/superpowers/specs/2026-12-27-netmon-revival-design.md`.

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

## As built (v3, 2026-12-27): pixel graphs

Why: the owner left btop for netmon to get real graphs; braille was the reason netmon was parked. A test
(`spike/graphtest.py`, panel 4) showed kitty-protocol images through Unicode placeholders working in Ghostty and in
the owner's Termux build, also through tmux. Spec and plan: `docs/superpowers/`.

Every history graph is an image when the terminal can do it: the CPU strip, per-core strips, GPU load strips and all
popup graphs. Fill bars (RAM, VRAM, zram, swap) stay text. Heights and layout are unchanged.

Code: `viewer/src/netmon/gfx/`.
- `raster.rs`: samples to RGBA. Filled = area with a vertical alpha gradient and a bright top edge; lines for the
  per-core CPU popup. Later series are blended over earlier ones (no more "one colour per cell").
- `kitty.rs`: the escape sequences. Images are uploaded with `a=T,U=1` (virtual placement) and shown by placeholder
  cells (U+10EEEE + row and column diacritics) that ratatui prints like text; the image id is the cell's 256-colour
  foreground, so ids are 1..=255 (tmux passes those unchanged).
- `tiles.rs`: a strip is cut into tiles of 8 cells (16 samples). Cells are numbered by absolute sample number
  (`History::total()`), so a finished tile never changes: it is uploaded once and scrolls by re-pointing cells. Only
  the newest tile is resent each second.
- `mod.rs` (`Gfx`): the cache. Per frame: uploads for new or changed tiles, deletes for what was not drawn. A change
  of cell size (resize, font) drops everything. No free id: that graph draws as braille.
- `detect.rs`: `--graphics auto|kitty|text` (and `NETMON_GRAPHICS`). `auto` asks the terminal (kitty query + device
  attributes, 300 ms); inside tmux it cannot ask, so there it is text unless told `kitty`. No pixel size from the
  terminal: text.
- Popup graphs are one image each, rendered anew every second while open.

Inside tmux the viewer turns `allow-passthrough on` for its own pane and restores the old value on exit, also on
TERM / HUP. On exit it deletes its images, each id by number (`d=A` skips virtual placements). `auto` never picks
images in Konsole or WezTerm: they answer the probe but do not draw placeholder cells. Mouse movement does not
redraw (an open popup would be re-rendered and re-sent for every movement event).

Traffic (test `steady_state_traffic_*`, 140x30, two machines, full history, white-noise data = worst case, 10x20 px
cells): everything as images 29.6 KiB/s; per-core strips as braille 6.3 KiB/s. (Braille v2 measured 18.6 KiB/s for
the CPU popup on 12-14.) Bigger cells cost more (Ghostty here: 16x32). So `--cores auto|image|text`: over ssh
(`SSH_CONNECTION` set) the per-core strips stay braille unless `--cores image`.

Also: temperatures turn red from 95 °C (amber from 85 as before); zombie processes are one row ("3 zombies: bwrap,
sh") instead of one row each.

Window: `~/bin/netmon-window` opens Ghostty without title bar running the viewer with `--graphics kitty`. To drop the
i3 border as well, the owner can add to the i3 config: `for_window [title="^netmon$"] border none`.

Deploy: `deploy/deploy.sh` no longer installs or restarts the viewer on the Dell (it keeps v2, unwatched); it still
updates the Dell's collector. The collector and the wire format did not change in v3.

Verified headless 2026-12-27 (tmux 200x60, 120x50): `--graphics text` = the v2 look, SGR click opens the popup;
`--graphics kitty` = placeholder cells where the graphs are, no braille, pane passthrough on while running and
restored after `q` and after `kill -TERM`. 66 unit tests (`cargo +1.98.1 test -p bottom --no-default-features --lib
netmon`). NOT verified here: how it looks. That needs the owner's eyes in Ghostty and Termux.

### Colours (owner, 2026-12-27, after seeing v3 in Ghostty: "declutter, colour code smarter")

- Every machine uses the SAME colour coding; machines are told apart by SATURATION: the Dell muted (0.45), comrade
  normal (0.8), 1.0 kept for the Pixel (`MachineCfg::sat`, `default_machines()`). The Dell is no longer laser red.
- History strips are coloured by LOAD, by height: teal up to 45 %, to amber at 72 %, to hot red from 95 %
  (`raster::heat`, `Paint::Heat`). A pegged core glows red, an idle machine stays calm. Braille fallback: each cell
  takes the load colour of its highest dot. Per-core numbers use the same scale. Popup graphs keep one flat colour
  per series (the series have to stay distinguishable).
- The machine colour (the scale's calm colour at the machine's saturation) is for the title and the frame only.
  Labels are one neutral grey on every machine (the Dell's dark-red labels were unreadable); main values are white;
  only abnormal values are coloured (amber / red).
- Fill bars (RAM, zram, swap, VRAM) are thin, flat-coloured, on a faint track, amber from 90 %: they no longer merge
  with each other or look like graphs. With pixel graphs on they are images (`raster::bar`), resent only when they
  change; the text fallback is the old block bar in one flat colour.
- Process rows under 1 % CPU with no GPU use and no flag are dimmed.
- Traffic with these colours (same test as above): everything as images 32.0 KiB/s, per-core strips as text
  6.9 KiB/s.
- Backdrop: every cell has a true-black background (`BLACK`, RGB 0,0,0) instead of the terminal default (owner 2026-12-27, OLED); `netmon-window` also sets Ghostty's own background to black for the window padding.

### Folding machines (spec part 2, built 2026-12-27)

- Every machine's title carries a marker: `▾ name` open, `▸ name` folded. Click the title (or Tab to it and
  Enter, or press the machine's number 1..9) to fold or open it. `Target::Fold`, `Ui::activate`.
- A folded machine is ONE line at the top of the screen: name, CPU %, RAM %, hottest sensor, and "N flagged"
  when processes are off (hogs, growing, spiking, stuck, zombies), or its offline text. Its graph block and
  its process panel are not drawn, its images are deleted, and the open machines share the whole rest. The
  first OPEN machine gets the big process panel.
- Fold state is remembered by machine name in `$XDG_CONFIG_HOME/netmon/state` (else `~/.config/netmon/state`),
  lines `folded <name>`, written on every change (`state.rs`). A machine named `pixel` always starts folded.
- The collector connection of a folded machine stays up (its history keeps filling, so opening it shows full
  graphs at once). The Pixel will differ: its collector runs only while its panel is open (part 4).

### Process actions (spec part 3, built 2026-12-27)

- Code: `viewer/src/netmon/procs.rs` (rows, selection, dialogs, jobs, keys, mouse); drawing in `draw.rs`
  (`proc_table_in`, `draw_modal`). Per-panel state `Ui::panels`, open dialog `Ui::modal`.
- A process panel takes the keys when it has the focus (click a row, or Tab to it) or is open as the big table:
  up/down/PgUp/PgDn/Home/End select · Enter or a second click: detail · `k`: signal · `/`: filter (name,
  command or pid) · `s`: next sort order · Esc: filter off, then selection off, then as before. `/` with nothing
  focused goes to the first open machine. Clicking a column head (pid, command, cpu, mem, gpu) sorts by it,
  again: back to the default order. Clicking the panel's frame still opens the big table.
- The selection is a pid: it follows the process when the list reorders; when the process is gone it stays on
  the same row. The list scrolls to keep it on screen.
- Signal dialog: TERM first, KILL, INT, HUP, QUIT, STOP, CONT, USR1, USR2. Enter picks, then ONLY `y` sends.
  Before sending, the pid must still carry the same name in the newest sample (pid reuse), else nothing is
  sent. pid 0 and 1 are refused. A refusal's text (e.g. "Operation not permitted") is shown in the dialog.
- How it is sent (`procs::where_for`): a machine whose collector address is an address of this host gets
  `kill(2)` directly; the others `ssh -o BatchMode=yes -o ConnectTimeout=5 [-p PORT] TARGET kill -s SIG PID`,
  on a thread. Targets compiled in for comrade, comintern and pixel; others as the 4th `--machine` field
  (`NAME=HOST:PORT=#RRGGBB=USER@HOST[:PORT]`). No sudo. The collectors still take no commands.
- Detail: user, state, threads, cpu, memory and growth, GPU, flags, and the full command line, read from
  `/proc/PID/cmdline` (locally or over ssh) when the detail opens.
- Reach: only the processes the collector sends (at most 80 per machine). Zombies are not selectable.
- Checked for real 2026-12-27, headless: a busy test process on comrade killed with TERM (direct), one on the
  Dell with KILL (over ssh), both gone afterwards.

## Pixel panel (spec part 4, built 2026-12-27)

The Pixel is the third default machine (`pixel`, load colours at full saturation). It has no collector
service and no open port:

- **On demand.** The panel starts folded on every start (`▸ pixel  not running · open it to start its
  collector`). Opening it (key `3`, or click the line) makes the viewer run
  `ssh -p 8022 system@100.69.13.12 'sudo -n ~/.local/bin/netmon-collector --stdout'` and read the samples from
  that command's output (`client::Demand`). Folding the panel, quitting the viewer or losing the link ends the
  ssh session; the collector then fails its next write (within a second) and exits. Checked live: collector
  present on the phone while open, gone after fold, back after reopening, gone after `q`.
- **No history backlog**: the graphs start when the panel opens, and start again after a fold
  (`Machine::reset`).
- **Root, like the phone's btop.** Read from the btop setup there (docs-consolidated/60-pixel-blazer.md,
  "btop with GPU / TPU / zram"): `sudo btop`. Without root /proc shows 51 of ~675 processes. The GPU / TPU /
  battery files themselves are readable without root (SELinux is permissive), the process list is not.
- **Sources** (`collector/src/pixel.rs`, same files and maths as btop's `pixel-gpu-tpu-zram.patch`):
  GPU load = growth of the summed `uid_time_in_state` (ms busy) over wall time, clock from devfreq
  `cur_freq`, temperature from thermal zone `GPU` (reads -274000 while power-gated: last real value kept);
  NPU load = growth of the summed `tpu_usage` (microseconds busy) over wall time, clock = the frequency
  column that grew most, `on` = share of time the TPU power domain was on (`power/runtime_active_time`);
  CPU temperature = thermal zone `BIG`; CPU name = `getprop ro.soc.model`; Tailscale traffic = `tun*`;
  disk = `/data`; users = Android names (root, system, shell, the last part of an app's package name);
  battery = `/sys/class/power_supply/battery` (charge, signed watts), shown in the title and on the folded
  line, amber at 15 % and below.
- **Wire format**: one optional field, `bat`, left out by machines without a battery, so the comrade and Dell
  collectors and their lines are unchanged. GPU `vendor` gains `"pixel"`, `kind` gains `"GPU"` / `"NPU"`.
- **Not shown** (btop has them): per-app GPU share, NPU inferences per second, zram algorithm and the
  hardware-compressor counters.
- **Process signals** on the phone go out as `system` over ssh, without sudo (as on the Dell): they reach
  Termux's own processes, not root's or other apps'.
- **Deploy**: `deploy/deploy-pixel.sh` cross-builds on comrade (`aarch64-linux-android`, NDK clang) and copies
  the binary to Termux `~/.local/bin/netmon-collector`. Way back: delete that file.

### Big graphs, one hour of history, growing window (built 2026-12-27, after the owner's look at v3)

- **History is one hour** (was 10 min): collector `BACKLOG_SECS` = 3600 (~1.3 KB a sample without the process
  list = ~5 MB per collector, sent once on connect), viewer `HIST` = 3600. More would be cheap if thinned
  (e.g. 24 h at one sample per 10 s is ~10 MB); not built.
- **The window grows by itself** (`auto_window`): 1 min while a machine has under 3 min of history, 5 min until
  8 min are in, then 10 min and it stays there. `+` / `-` choose a window by hand (30 s, 1, 2, 5, 10, 30, 60 min)
  and stop the following; `a` goes back to automatic. The top right of a big graph says which ("10m auto").
- **Big graphs** (`tgraph`, `raster::bands`): per series a clear line of the average (smoothed over 1 s in the
  one-minute window up to 5 s from 10 min on, nearer samples count more) over a faint band from the lowest to
  the highest sample, so the peaks stay visible. Only the first series has a soft area under it; the others
  are lines on top (VCN over GPU load, GTT over VRAM). Percent and temperature use the load colours by
  height, like the small graphs. Grid lines at 25 / 50 / 75 %. The legend is a line under the title, the
  graph takes the full width, and the popup takes the whole screen (nothing of the main view at the edges).
- **CPU**: total on top, then one row per core (`core_heat`, `raster::heat_rows`): time left to right, brighter
  and hotter = busier; text mode draws the same with block characters. Replaces the twelve overlaid lines.
  The three parts share the left column, so their time axes line up.
- 405 unit tests. `dump_big_graphs` (ignored test) writes the pictures for real samples to look at:
  `NETMON_DUMP=<dir with in.ndjson> cargo +1.98.1 test -p bottom --no-default-features --lib dump_big_graphs -- --ignored`.
- Checked 2026-12-27: pictures rendered from comrade's real samples and looked at; headless tmux run in text
  mode (CPU popup, zoom keys); `deploy.sh` run, both collectors restarted. Not checked: the owner's eyes in
  Ghostty / Termux.

### Pixel collector stays on at home (built 2026-12-27)

- Owner: at home it is cheap to keep the Pixel's collector running; away it stays on demand.
- Cost measured on the phone 2026-12-27: ~3.4 % of one core, 5 MB (root, ~675 processes read every second).
- `MachineCfg.home_check` = a local shell command, exit 0 = at home. For the Pixel: `"$HOME/bin/pixel-where" -q`
  (the homelab's check: Tailscale reaches the phone directly over the home LAN). `client::Presence` runs it
  at start and every 60 s (`HOME_CHECK_EVERY`); a check that fails or is missing counts as away.
- `feed_wanted(folded, home)` = open OR at home. At home the folded line shows live numbers and the history
  keeps filling, so opening the panel shows what was collected. Leaving home while folded stops the collector
  and forgets the history, within about a minute; coming home starts it again.
- Still only while a viewer runs: no service and no port on the phone.
- Texts: folded at home without data yet "at home · starting the collector there · it stays on while the
  machine is at home"; folded away "not running · open it to start its collector" as before.
- Checked live 2026-12-27 (phone at home, headless tmux): folded line filled with numbers ~6 s after start,
  open / fold kept the collector, `q` ended it. The away branch is covered by unit tests with a stand-in
  check only; not seen live.
- Found while measuring: a collector started on the phone with its output to /dev/null is not ended by
  stopping its starter (root process, no pipe to break). The viewer's feed is not affected: it ends when the
  ssh pipe closes.


## One shared viewer: `netmon` joins a tmux session (built 2026-12-27, owner's wish)

Problem: every `netmon` start was its own viewer, each with its own ssh feed and collector on the Pixel; forgotten
terminals added up (two were running when this was built).

- `~/.local/bin/netmon` is now the launcher `deploy/bin/netmon`; the viewer binary is `~/.local/bin/netmon-viewer`.
- The launcher runs `tmux -L netmon -f ~/.config/netmon/tmux.conf new-session -A -s netmon …`: netmon's own tmux
  server (the owner's other tmux sessions and `~/.tmux.conf` are not involved), session `netmon`. First start
  creates it with the viewer (`--graphics kitty` unless `--graphics` or `NETMON_GRAPHICS` is given); every
  further start, from any terminal or device, joins it. `netmon-window` goes the same way.
- Closing a terminal only leaves the session; the viewer keeps running. `q` ends the viewer and with it the
  session, for every terminal. Arguments count only for the start that creates the session.
- `netmon --own …` starts a viewer of its own outside the session. Without a terminal, with `--help`, or inside
  the session the launcher runs the viewer directly.
- Size: `window-size latest`, the screen has the size of the terminal used last; a second, differently sized
  terminal sees it cut off or padded until it is used.
- Images: a terminal that joins has none of the images. tmux hook `client-attached` sends USR1 to the pane if
  it is `netmon-viewer`; the viewer then forgets what it sent (`Gfx::forget`) and sends everything again.
  The hook checks the process name because a USR1 that reaches the starter before the viewer runs ends the
  session (seen: two starts at the same instant, 0 of 4 survived; 8 of 8 after the check). The launcher also
  starts the viewer with USR1 ignored, and the viewer sets its handler first thing.
- Checked 2026-12-27 in nested test tmux: two starts → one viewer, two clients, one phone feed; closing one
  terminal keeps it; `q` ends it for both; a late terminal gets the image transmissions. Not seen by the owner
  yet in Ghostty and Termux side by side.
- Way back: `install -m 755 ~/.local/bin/netmon-viewer ~/.local/bin/netmon`.
- The Dell is unchanged (its old `netmon-session`/`netmon-loop` on the default tmux server, old binary).
- Phone (2026-12-27): Termux `~/bin/netmon` (repo `deploy/bin/netmon-phone`, installed by `deploy-pixel.sh`) runs
  `ssh -t comrade@comrade ~/.local/bin/netmon`, so `netmon` on the phone opens the same session. Checked by
  running it on the phone through ssh: joined/created the session, `q` ended it. Not seen by the owner in Termux.
- Workspace (2026-12-27, owner): i3 workspace 2 always holds netmon. `~/.config/i3/config` moves the Ghostty window
  titled `netmon` to workspace 2 (no border) and starts `~/bin/netmon-window` at login; this replaced the btop wall
  autostart (config backup `config.bak-20261227-netmonws`). `netmon-window` opens one window only: if a Ghostty
  window titled `netmon` exists it just focuses it. Ghostty is used for nothing else.
- Seen 2026-12-27: a 14-hour-old Ghostty window stopped painting and following resizes after it joined the session
  (alive, still reading). Cause not found. A fresh window was fine. If it comes back, look there first.

## Independent viewers, one shared Pixel feed (built 2026-12-27 evening, replaces the shared tmux session)

The shared tmux session (section above) lasted an hour: phone and desktop fought over one screen (size, cell
shape), and the Ghostty window on comrade went transparent and stopped following resizes after a click in it
(seen three times; not reproduced with test windows, cause not found). Owner: make the viewers independent
and let them read the same collector; the Pixel can run its own viewer.

- `netmon` is the plain viewer again everywhere (`~/.local/bin/netmon`; the launcher, `netmon-viewer`, the tmux
  hook and the USR1 re-send are gone). Each start is its own viewer.
- One feed for the Pixel: `netmon-pixel-relay.service` on comrade runs
  `netmon-collector --relay --bind 100.108.8.60:9852 -- ssh … system@100.69.13.12 "sudo -n ~/.local/bin/netmon-collector --stdout"`
  (`collector/src/relay.rs`). It starts that command when the first viewer connects, passes the samples to
  every viewer, gives late viewers the history so far, ends the command 10 s after the last viewer left, and
  drops all viewers when the command ends (they reconnect, which starts it again). Any number of viewers,
  on any machine = one collector on the phone. Still no port and no service on the phone.
- Viewers read it with `netmon-collector --tap 100.108.8.60:9852` (the Pixel's on-demand command, marked
  `here:` = run on the viewer's own machine). Fold/at-home behaviour is unchanged: a viewer reads the feed
  while its Pixel panel is open or the phone is at home.
- Pixel: native viewer, Termux `~/.local/bin/netmon-viewer` (aarch64, built on comrade by
  `deploy/deploy-pixel.sh`), behind the command `~/.local/bin/netmon` (wrapper `deploy/bin/netmon-phone`,
  passes `--top-rows 2`: the first two rows stay empty under the phone's status bar; it must sit in
  `~/.local/bin` because that comes first in Termux's PATH, a wrapper in `~/bin` lost to the viewer). It reads comrade's and the Dell's collectors over the tailnet and its own samples
  from the feed on comrade. No `pixel-where` on the phone, so its Pixel panel reads only while open.
- i3 workspace 2 / `netmon-window` (one Ghostty window, started at login) stay as described above, now with
  its own viewer and `--graphics kitty`.
- Checked 2026-12-27: two readers of the feed = one collector on the phone, 0 after they left; comrade's
  Ghostty window draws with the Pixel line fed through the relay; the phone's own viewer shows all three
  machines and opens its Pixel panel through the feed. Not seen by the owner yet; whether the Ghostty freeze
  is gone without tmux is not known.
- Flicker (2026-12-27): with a big graph open Ghostty showed black frames while the graph's image was
  replaced (measured: 5 black frames in 5 s at 30 fps). Every frame, text and images, is now written inside
  one synchronized update (mode 2026); 20 s recorded afterwards, no black frame. Termux never showed it.
- `--top-rows N` leaves the first N rows empty (also under a big graph and dialogs).

## More telemetry: the sensors line and the sensors view (built 2026-12-27 night)

Owner 2026-12-27: "could we grab more like telemetry data"; the Pixel's GPU block was "super bare"; the Dell
is "the least interesting". So: Pixel and comrade; the Dell's collector was left as it is and shows no
sensors line (the wire format is unchanged for it: `sens` is optional).

- Wire: `Snapshot.sens: Vec<Sens { g, n, v, u }>`. Groups: `pw` power (W), `psi` stalled work (% of the
  last 10 s, from /proc/pressure), `t` temperature, `thr` throttling (% of the deepest step), `fan`, `misc`.
  History copies (`Snapshot::history_copy`) keep only pw, psi, t and fan, the groups that are graphed.
- Collector `collector/src/sens.rs`, read-only /sys and /proc. Power and pressure every sample, the rest
  every 5th sample.
  - Pixel: watts per consumer from the 32 supply-rail energy counters
    (`/sys/bus/iio/devices/iio:device*/energy_value`), rails of one consumer added up under a plain name.
    `VSYS_PWR_VBATT` is the whole phone (measured: it tracks battery current x voltage) and is sent first
    as "whole phone"; LDO rails are "regulators". Thermal zones and cooling devices under plain names,
    battery cycles / capacity left / voltage, display brightness.
  - The Pixel's GPU and NPU blocks now carry their rail's watts; the GPU also its memory (`Gpu:` of
    /proc/meminfo, shown as shared RAM).
  - comrade: every hwmon temperature and fan; for the AMD GPUs memory-controller load, PCIe link, voltages
    and the power limit. These are the files amd-smi reads; `amd-smi metric` itself aborts on this box
    (rocm_smi assertion, 2026-12-27), so it is not called. CPU package power (RAPL) is root-only, not read.
- Viewer: one sensors line at the foot of a machine's panel (power and its two biggest consumers, what is
  throttled, the hottest sensor, stalled work of 1 % and more, fans); click it for the sensors view: a
  power graph (stalled work where the machine measures no power), a temperature graph, and a table of every
  reading by group. Idle throttles are only counted. `Target::Sens`.
- Cost: about 3.8 kB more per live Pixel sample, 1.6 kB per comrade sample.

## The window keeps itself open (2026-12-27 night)

Owner: "so it automatically restores it and keeps it on that workspace". The netmon window is now the user
service `netmon-window.service` (`deploy/units/`, Restart=always, 2 s): i3 starts it at login
(`exec systemctl --user restart netmon-window.service`), the `for_window` rule puts it on workspace 2, and a
closed or crashed window is back within seconds (tested by ending the viewer). `~/bin/netmon-window` stays for
starting one by hand. Outside this repo: `~/bin/i3-reserve-workspaces` moves any other new window that opens on
workspace 1 or 2 to the next workspace of that screen.
