#!/usr/bin/env python3
# THROWAWAY spike (2026-12-27): the same live CPU history drawn four ways, to pick netmon's graph look by eye.
#   1 braille (what netmon draws today)      2 solid eighth-blocks (plain text)
#   3 kitty image, placed at the cursor       4 kitty image through Unicode placeholders (the tmux-safe way)
# Run:  python3 graphtest.py [--host 100.108.8.60] [--rows 4] [--cell 10x20]        q / Ctrl-C quits.
# Inside tmux it turns allow-passthrough on for ITS OWN PANE only and puts it back on exit.
import argparse, base64, fcntl, json, os, select, socket, struct, subprocess, sys, termios, threading, time, tty, zlib
from collections import deque

TEAL = (0x66, 0xFF, 0xE8)
ROWDIA = [0x0305, 0x030D, 0x030E, 0x0310, 0x0312, 0x033D, 0x033E, 0x033F, 0x0346, 0x034A, 0x034B, 0x034C]
PH = chr(0x10EEEE)
IN_TMUX = bool(os.environ.get("TMUX"))
out = sys.stdout


def w(s):
    out.write(s)


def gfx(payload_ctl, data=b""):
    """One kitty graphics command, chunked; wrapped for tmux passthrough when needed."""
    b64 = base64.standard_b64encode(data).decode()
    chunks = [b64[i:i + 4096] for i in range(0, len(b64), 4096)] or [""]
    for n, c in enumerate(chunks):
        more = 1 if n < len(chunks) - 1 else 0
        ctl = (payload_ctl + f",m={more}") if n == 0 else f"m={more}"
        seq = f"\x1b_G{ctl};{c}\x1b\\"
        if IN_TMUX:
            seq = "\x1bPtmux;" + seq.replace("\x1b", "\x1b\x1b") + "\x1b\\"
        w(seq)


def winsize():
    r, c, xp, yp = struct.unpack("HHHH", fcntl.ioctl(1, termios.TIOCGWINSZ, b"\0" * 8))
    return r, c, xp, yp


def reader(host, port, ring, state):
    while not state["stop"]:
        try:
            s = socket.create_connection((host, port), timeout=5)
            f = s.makefile("r")
            for line in f:
                if state["stop"]:
                    break
                try:
                    d = json.loads(line)
                    ring.append(float(d["cpu"]["tot"]))
                    state["live"] = not d.get("bl", False)
                    state["temp"] = d["cpu"].get("temp")
                except (ValueError, KeyError, TypeError):
                    pass
        except OSError as e:
            state["err"] = str(e)
            time.sleep(2)


def braille(vals, cols, rows):
    """netmon's strip: 2 samples per cell, filled from the bottom, 4 dots per row."""
    vals = ([0.0] * (cols * 2) + list(vals))[-cols * 2:]
    dots = rows * 4
    L = [0x40, 0x04, 0x02, 0x01]  # left column, bottom dot first
    R = [0x80, 0x20, 0x10, 0x08]
    lines = []
    for r in range(rows):
        base = (rows - 1 - r) * 4
        s = ""
        for c in range(cols):
            bits = 0
            for v, tab in ((vals[2 * c], L), (vals[2 * c + 1], R)):
                h = round(v / 100 * dots)
                if v > 0 and h == 0:
                    h = 1
                for k in range(4):
                    if h > base + k:
                        bits |= tab[k]
            s += chr(0x2800 + bits) if bits else " "
        lines.append(s)
    return lines


def blocks(vals, cols, rows):
    """Solid eighth-blocks: 1 sample (max of 2) per cell, 8 levels per row, brightness by height."""
    vals = ([0.0] * (cols * 2) + list(vals))[-cols * 2:]
    lines = []
    for r in range(rows):
        base = (rows - 1 - r) * 8
        k = 0.45 + 0.55 * (rows - r) / rows
        s = f"\x1b[38;2;{int(TEAL[0]*k)};{int(TEAL[1]*k)};{int(TEAL[2]*k)}m"
        for c in range(cols):
            v = max(vals[2 * c], vals[2 * c + 1])
            h = round(v / 100 * rows * 8)
            if v > 0 and h == 0:
                h = 1
            n = max(0, min(8, h - base))
            s += " " if n == 0 else chr(0x2580 + n)
        lines.append(s + "\x1b[0m")
    return lines


def image(vals, cols, rows, cw, ch):
    """RGBA area graph: same samples (2 per cell), straight lines between them, soft edge, gradient fill."""
    W, H = cols * cw, rows * ch
    vals = ([0.0] * (cols * 2) + list(vals))[-cols * 2:]
    n = len(vals)
    heights = []
    for x in range(W):
        p = x / max(1, W - 1) * (n - 1)
        i = int(p)
        f = p - i
        v = vals[i] * (1 - f) + vals[min(i + 1, n - 1)] * f
        heights.append(v / 100 * (H - 2) + 1)
    cols_px = []
    for x in range(W):
        h = heights[x]
        col = bytearray(H * 4)
        for y in range(H):
            up = H - y  # distance from the bottom, 1..H
            cov = max(0.0, min(1.0, h - (up - 1)))  # soft top edge
            if cov <= 0:
                continue
            edge = max(0.0, 1 - abs(h - up + 0.5) / 1.6)  # bright line along the top
            a = cov * (0.30 + 0.45 * up / H) + edge * 0.6
            a = min(1.0, a)
            k = 0.75 + 0.25 * edge
            o = y * 4
            col[o] = int(TEAL[0] * k)
            col[o + 1] = int(TEAL[1] * k)
            col[o + 2] = int(TEAL[2] * k)
            col[o + 3] = int(255 * a)
        cols_px.append(col)
    buf = bytearray(W * H * 4)
    for x in range(W):
        c = cols_px[x]
        for y in range(H):
            o = (y * W + x) * 4
            buf[o:o + 4] = c[y * 4:y * 4 + 4]
    return W, H, zlib.compress(bytes(buf), 1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="100.108.8.60")
    ap.add_argument("--port", type=int, default=9851)
    ap.add_argument("--rows", type=int, default=4, help="graph height in text rows")
    ap.add_argument("--cell", default="", help="cell size in pixels, e.g. 10x20 (default: ask the terminal)")
    ap.add_argument("--once", action="store_true", help="draw one frame and exit (for headless checks)")
    a = ap.parse_args()

    ring = deque(maxlen=1200)
    state = {"stop": False, "live": False, "err": "", "temp": None}
    threading.Thread(target=reader, args=(a.host, a.port, ring, state), daemon=True).start()

    pane_prev = None
    if IN_TMUX:
        try:
            pane_prev = subprocess.run(["tmux", "show", "-pv", "allow-passthrough"], capture_output=True, text=True).stdout.strip()
            subprocess.run(["tmux", "set", "-p", "allow-passthrough", "on"], check=False)
        except OSError:
            pass

    tty_ok = sys.stdin.isatty()
    old = termios.tcgetattr(0) if tty_ok else None
    if tty_ok:
        tty.setcbreak(0)
    w("\x1b[?1049h\x1b[?25l\x1b[2J")
    sent = 0
    try:
        t0 = time.time()
        while not state["live"] and time.time() - t0 < 4:
            time.sleep(0.05)
        while True:
            rows_t, cols_t, xp, yp = winsize()
            if a.cell:
                cw, ch = (int(x) for x in a.cell.lower().split("x"))
                src = "given"
            elif xp and yp:
                cw, ch = max(4, xp // cols_t), max(8, yp // rows_t)
                src = "from terminal"
            else:
                cw, ch = 10, 20
                src = "GUESSED, pass --cell WxH"
            cols = max(20, min(cols_t - 2, 120))
            R = a.rows
            vals = list(ring)
            now = vals[-1] if vals else 0.0
            start = out.tell() if out.seekable() else 0
            y = 1
            w(f"\x1b[{y};1H\x1b[2K\x1b[1mnetmon graph test\x1b[0m  CPU {now:5.1f}%  {len(vals)} samples  "
              f"cell {cw}x{ch}px ({src})  tmux={'yes' if IN_TMUX else 'no'}  {state['err']}")
            y += 2

            def label(t):
                nonlocal y
                w(f"\x1b[{y};1H\x1b[2K\x1b[38;2;255;0;98m{t}\x1b[0m")
                y += 1

            label("1  braille (netmon today)")
            for ln in braille(vals, cols, R):
                w(f"\x1b[{y};1H\x1b[2K\x1b[38;2;102;255;232m{ln}\x1b[0m")
                y += 1
            y += 1
            label("2  solid blocks (plain text, works everywhere)")
            for ln in blocks(vals, cols, R):
                w(f"\x1b[{y};1H\x1b[2K{ln}")
                y += 1
            y += 1

            W, H, z = image(vals, cols, R, cw, ch)
            label("3  kitty image at the cursor (expected wrong or missing inside tmux)")
            for k in range(R):
                w(f"\x1b[{y + k};1H\x1b[2K")
            w(f"\x1b[{y};1H")
            gfx(f"a=T,f=32,o=z,s={W},v={H},c={cols},r={R},i=71,p=1,C=1,q=2", z)
            y += R + 1

            label("4  kitty image via placeholders (the tmux-safe way)")
            gfx(f"a=T,U=1,f=32,o=z,s={W},v={H},c={cols},r={R},i=72,q=2", z)
            for k in range(R):
                w(f"\x1b[{y + k};1H\x1b[38;5;72m" + PH + chr(ROWDIA[k]) + chr(ROWDIA[0]) + PH * (cols - 1) + "\x1b[39m")
            y += R + 1
            w(f"\x1b[{y};1H\x1b[2K\x1b[2mq quits · image payload {len(z)/1024:.1f} KiB/frame x2\x1b[0m")
            out.flush()
            sent += 1
            if a.once:
                time.sleep(0.5)
                break
            if tty_ok:
                r, _, _ = select.select([0], [], [], 1.0)
                if r and os.read(0, 1) in (b"q", b"Q", b"\x03"):
                    break
            else:
                time.sleep(1.0)
    except KeyboardInterrupt:
        pass
    finally:
        state["stop"] = True
        gfx("a=d,d=I,i=71,q=2")
        gfx("a=d,d=I,i=72,q=2")
        w("\x1b[?25h\x1b[?1049l")
        out.flush()
        if old:
            termios.tcsetattr(0, termios.TCSADRAIN, old)
        if IN_TMUX and pane_prev is not None:
            if pane_prev:
                subprocess.run(["tmux", "set", "-p", "allow-passthrough", pane_prev], check=False)
            else:
                subprocess.run(["tmux", "set", "-pu", "allow-passthrough"], check=False)


if __name__ == "__main__":
    main()
