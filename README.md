# netmon

One system monitor for a whole Tailscale network.

- `collector/` — small Rust daemon per machine: CPU, memory, network, disks, temperatures, processes, AMD GPU
  incl. the video engines (gpu_metrics), Intel GPU per engine (i915 PMU) and **per-process GPU use** (DRM fdinfo).
  Serves NDJSON over TCP (~1 Hz) and keeps a 10-minute backlog it sends on connect.
- `proto/` — the shared wire format.
- `viewer/` — a patched [bottom](https://github.com/ClementTsang/bottom) 0.14.1: one block per machine, memory as
  fill bars, big history graphs, zoom; a machine that drops out greys out and reconnects.
  Graphs are real images in terminals that speak the kitty graphics protocol (Ghostty, kitty, my Termux build),
  braille everywhere else.
- `DESIGN.md` — the design notes and what was built.

Credits: the viewer is [bottom](https://github.com/ClementTsang/bottom) by Clement Tsang (MIT, licence kept in
`viewer/LICENSE`). Collector logic follows [btop](https://github.com/aristocratos/btop)'s Linux collectors
(aristocratos, Apache-2.0) and my btop patches.

Licence: GPL-3.0-or-later for the new code (see `LICENSE`); `viewer/` keeps bottom's MIT notice.
Built for my own tailnet; proof of concept, not maintained.
