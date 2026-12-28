# Argus

> *Argus Panoptes* (Ἄργος Πανόπτης) — the hundred-eyed watchman of Greek myth, who never
> closed more than half his eyes at once.

A screenshot tool for Windows. One 141 KB executable, no installer, no runtime, no background
CPU. Press a key, drag a box, hit Enter.

[![release](https://img.shields.io/github/v/release/rA9-001/Argus?sort=semver)](https://github.com/rA9-001/Argus/releases/latest)
[![licence](https://img.shields.io/github/license/rA9-001/Argus)](LICENSE)

## Install

[Download `argus.exe`](https://github.com/rA9-001/Argus/releases/latest), put it wherever you
want it to live, and run it. It sits in the tray and starts with Windows from the first run —
turn that off from the tray icon → **Run at startup**.

Nothing else to install: it links only against DLLs that ship with Windows. SmartScreen warns
about the download because the binary is not code-signed — *More info → Run anyway*, or build
it yourself.

## Hotkeys

| Key | Action |
| --- | --- |
| `PrintScreen` | Select a region |
| `Ctrl+PrintScreen` | Grab the active window |
| `Shift+PrintScreen` | Grab the monitor under the cursor |
| `Ctrl+Shift+PrintScreen` | Repeat the last region |

On Windows 11 the PrintScreen key opens the Snipping Tool by default. Argus detects that and
offers to take the key over from the tray menu.

If the keys do nothing while certain programs are in front, those programs run as administrator
and Windows hides the keyboard from Argus. Tray icon → **Work in administrator windows** fixes
that, after one UAC prompt ([how](docs/internals.md#administrator-windows)).

## While capturing

The screen freezes, dims, and a magnifier follows the cursor showing the exact pixel and its
hex colour.

| | |
| --- | --- |
| Drag / click | Select a region, or grab the window under the cursor |
| Arrows | Nudge 1px — `Shift` 10px, `Ctrl` resize |
| `V P L A R E H T N B` | Select, Pen, Line, Arrow, Rect, Ellipse, Highlight, Text, Number, Blur |
| `1`–`6`, wheel | Colour, thickness |
| `Ctrl+Z` / `Ctrl+Y` | Undo / redo |
| `Enter` / `Ctrl+S` | Copy to clipboard / save as… |
| `Esc` | Back out one step, then cancel |

Annotations stay vectors until you export, so undo is exact and the saved image is never
re-compressed. Copies land on the clipboard as PNG, `CF_DIBV5` and `CF_DIB`.

## Building

Needs [Rust](https://rustup.rs) with its default toolchain for Windows (MSVC).

```
cargo build --release      ->  target\release\argus.exe
cargo test
```

A debug build (`cargo run`) uses other names and settings, so it runs next to an installed Argus
without getting in its way.

## Docs

[How it works](docs/internals.md) — speed, memory, rendering, settings, command line, limitations.

## License

MIT. See [LICENSE](LICENSE).
