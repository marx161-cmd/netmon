# netmon revival: pixel graphs, folding machines, process actions, Pixel panel

2026-12-27. Reopens netmon after it was parked on 2026-12-14. Read `DESIGN.md` first for what exists (v2).
"Owner" = the person who uses it. Lines marked **(my call)** were decided by Claude, not by the owner, and can
be overturned.

## Why

The owner left btop for netmon to get proper graphs, parked netmon when it turned out to be braille-only, and
found nothing better since. btop is still easier to glance at. Goal: make netmon the one monitor the owner keeps
open, for comrade, the Dell and the Pixel.

What changed since the parking: a test on 2026-12-27 (`spike/graphtest.py`, panel 4) showed a pixel graph drawn
through the kitty graphics protocol with Unicode placeholders. The owner: "looks really good", and it works both
in Ghostty on comrade and in the owner's own Termux build on the Pixel, through tmux.

## Goals

1. History graphs drawn as real pixels.
2. Each machine's panel can be folded away to one line.
3. Select a process and act on it (detail, kill), as in btop.
4. The Pixel as a third machine, without a daemon living on the phone.

## Non-goals

- The layout and how it reorders on a narrow screen: the owner says it is fine. Do not redesign it.
- Sixel and the iTerm2 image protocol.
- Supporting Konsole for the pixel graphs. The owner will give netmon its own terminal window.
- Faster sampling. The data stays at 1 sample/s; smoothness comes from drawing lines between samples.
- The Dell's own viewer service: leave it running as it is.

## Anti-goals (a failure even if it works)

- A terminal without kitty graphics shows garbage or nothing. It must fall back to today's braille.
- Anything that runs on the Pixel while its panel is folded.
- A way for another device on the tailnet to kill processes without the owner's ssh keys.
- Noticeably more traffic or CPU than today's viewer for the main view.

## Constraints

- Viewer is the patched bottom 0.14.1 in `viewer/` (ratatui 0.30, crossterm); netmon's own code is
  `viewer/src/netmon/`. Collector is plain std + libc. Build on comrade with `cargo +1.98.1`.
- The owner watches netmon on comrade, from Ghostty on the desktop and from Termux over ssh. There is no
  shared viewer on comrade today (no `netmon` tmux session, no viewer unit). **(my call)** Each terminal runs
  its own viewer process, so the phone's size never forces the narrow layout on the desktop and each gets its
  own cell size. tmux stays optional and must keep working (comrade's tmux has `allow-passthrough off`
  globally; images need it on for netmon's pane).
- The Dell keeps its old viewer binary **(my call)**: `deploy/deploy.sh` must stop reinstalling the viewer
  there. The Dell's collector is redeployed only if the wire format changes.
- Collector port 9851 has no auth and is bound to the Tailscale IP only. It stays read-only.
- Nothing is built on the Pixel; the collector for it is cross-compiled on comrade (NDK is installed).
- Pixel is reached as `ssh -p 8022 system@100.69.13.12`.

## Approaches considered for the look

- **A. Solid text blocks.** Works in every terminal, but still steps a cell at a time. Kept as nothing more than
  an idea; braille is already there as the fallback.
- **B. Pixels only in the click-open graphs.** Fewer images, least to break.
- **C. Pixels for every history graph.** Chosen. The owner picked the pixel look from a 4-row
  strip and it has to appear in the main view to change how netmon looks at a glance. CONFIRMED by the owner
  2026-12-27 after viewing the test at 2 rows and 1 row ("even at one, it's still readable"): the strips keep
  today's heights (1 or 2 rows, per-core 1) and become images.

Sixel and the iTerm2 protocol were dropped: both resend the whole picture on every change. Kitty uploads an image
once and updates or places it by id, and its placeholder mode ties the image to text cells, which is what makes
it survive tmux.

## Design

### 1. Pixel graphs

- Every history graph becomes an image: the CPU total strip, per-core mini strips, GPU load strips, and all
  popup graphs. Memory, VRAM, zram and swap stay text fill bars (they are not histories).
- Drawing style as in the spike: filled area in the machine's colour, gradient darker toward the bottom, a
  bright line along the top edge, soft edges, transparent background. Popups keep their v2 rules: per-core CPU
  graph is lines, one hue per core, total on top; everything else filled; temperature in its own graph.
- Mechanism: kitty graphics, `U=1` virtual placements, placeholder cells (U+10EEEE with row and column
  diacritics, image id in the foreground colour) written into ratatui's buffer where the braille went; the
  image data goes to the terminal outside ratatui's draw. Inside tmux, wrap in the tmux passthrough sequence
  and set `allow-passthrough on` for netmon's own pane at start (restore at exit), as the spike does.
- Traffic: do not resend whole graphs each second. The 2026-12-14 test cut each graph into 8-cell-wide images
  and resent only the newest one, and measured 13 KiB/s against 18.6 KiB/s for braille at 140x30. Target: the
  main view at 140x30 stays under 30 KiB/s. That test's code is gone and it used a plainer style, so treat
  the figure as a target to measure, not a promise. If look and target conflict **(my call)**: the look wins
  on the desktop, where the traffic is local; over ssh the per-core strips drop to braille first.
- Cell size in pixels from the terminal (window size ioctl; the spike got 16x32 inside tmux). If it reports
  none, fall back to text.
- `--graphics auto|kitty|text`. `auto` uses images when the terminal is known to support placeholders, else
  today's braille. How to detect is the builder's choice; a wrong guess must be fixable with the flag.
- Small glance fixes while in there **(my call)**: temperatures already turn amber at 85 °C; add red from
  95 °C. Zombie processes fold into one line ("4 zombies") instead of taking the top rows.

### 2. Folding machines

- Click a machine's title bar, or press a key on the focused machine, to fold it to one line: name, CPU %,
  RAM %, hottest temperature, and the count of flagged processes. Its process panel folds with it. Click again
  to open.
- The other machines take the freed space, by the existing layout rules.
- Fold state is remembered across restarts in a small state file under `~/.config/netmon/` **(my call)**.
  The Pixel is the exception: it starts folded every time, whatever the file says.
- A folded Dell or comrade stays connected (the collector stream is cheap) so its line stays live.

### 3. Process actions

- In a process panel: up/down or a click selects a row. The selection follows the process (by pid) when the
  list reorders. Enter opens detail: full command line, user, state, threads, memory, GPU use, flags.
- `k` asks for a signal (TERM first, KILL, then the rest) and confirms before sending.
- Sort by clicking a column or by key; `/` filters by name.
- Reach **(my call)**: selection, filter and kill work on the processes the collector sends (at most 80 per
  machine: flagged, GPU users, top CPU, top memory), not on every process. The wire format does not grow. The
  full command line in the detail view is fetched when the detail opens (local `/proc`, or ssh).
- How the signal is sent: on the machine the viewer runs on, directly. On the others, over ssh with the
  owner's existing keys (`ssh <host> kill -SIG <pid>`). The collectors do not learn to take commands.
  Each machine's ssh target is part of its `--machine` setting, with the three known ones compiled in
  (`genosse@comintern.taile6163a.ts.net`, `system@100.69.13.12` port 8022) **(my call)**.
- No sudo **(my call)**: a process the ssh user may not signal shows the refusal in the dialog.

### 4. Pixel panel

- A third machine, folded by default. While folded nothing runs on the phone and the line says so.
- Opening it starts the collector on the phone over ssh and reads its samples from that ssh session's output;
  folding it ends the session and with it the collector. No port is opened on the phone **(my call)**; this
  needs a "write samples to stdout" mode in the collector.
- First version shows what the collector can read there without extra work: CPU, RAM and zram, temperatures,
  network, processes, battery **(my call)**. Pixel GPU and NPU load come from the Pixel btop's sources (see
  below).
- No 10-minute backlog for the Pixel: its history starts when the panel opens.
- The collector on the phone lives exactly as long as that ssh session: closing the viewer, folding the panel
  or losing the connection ends it. No timeout beyond that **(my call)**: an open panel in an open window is
  the owner's visible choice.
- Access on the phone (owner, 2026-12-27): look at the Pixel's own btop in Termux first. It already has the
  access for the Pixel's GPU and NPU worked out; do what it does (including how it gets its privileges) rather
  than working it out again. Whether that means root is to be read from there, not asked again.

### 5. Its own window

- A launcher that opens Ghostty with no title bar or other chrome, running the viewer directly
  **(my call)**. The i3 border for that window is the owner's i3 config; say what line to add, do not edit it
  unasked.

## Order

1 → 2 → 3 → 4, each usable on its own. 5 goes with 1. After the last one: correct `docs-consolidated`
(`40-services.md`, `10-hosts-network.md` call the Dell netmon's home; the owner watches it on comrade) and bring
`DESIGN.md` up to date.

## Left to the builder

- How images are cut, cached and invalidated on resize, fold, popup open/close and zoom.
- Detecting kitty support, including through tmux.
- Key choices for fold, sort and filter that do not collide with the existing keys (Tab, arrows, Enter, Space,
  `+`/`-`, Esc, `q`).
- The state file's format.
- Cross-compiling the collector for the Pixel and where its binary lives there.

## Checking it

- Headless, as before: tmux at 200x60, 120x50 and 80x60, clicks sent as SGR mouse sequences, pane captured.
  With `--graphics text` the graphs must match today's braille.
- Images cannot be checked headless. After part 1 the owner looks at it in Ghostty and in Termux.
- Kill: tested against a throwaway `sleep` on each machine, never a real process.
