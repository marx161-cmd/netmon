# netmon -- network-wide system monitor (design notes, NOT built)

Started 2026-11-22 ~02:20 with the user. Status: DESIGN. Build once the open points below are settled.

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
