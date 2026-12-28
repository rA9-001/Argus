# How Argus works

## Speed

`argus.exe --trace` writes a breakdown of the real hotkey-to-visible path into `%TEMP%` as
`argus-trace.txt`. On a 3840×1080 two-monitor desktop:

| Step | Time |
| --- | --- |
| Capture the whole desktop | 30 ms |
| Find window snap targets | 0.1 ms |
| Create the overlay window | 1 ms |
| Show it | 5 ms |
| First paint | 9 ms |
| **Press to visible** | **~46 ms** |

The capture dominates, and it is almost entirely GPU-to-RAM readback: about 170 Mpx/s,
against roughly 1 Gpx/s for the same blit between two memory bitmaps. Neither a
device-dependent destination nor per-monitor device contexts moved it — both were measured,
and both came out slightly slower. Getting past that number means leaving GDI for the
Desktop Duplication API.

The first paint used to cost 26 ms, because the base layer was assembled in three passes over
the frame: copy the capture into the back buffer, then read-modify-write the whole thing with
`AlphaBlend` to dim it. It is now a single pass that reads the capture and writes the dimmed
result straight into the back buffer, with the blend reduced to three table lookups per pixel.
Composing directly into the window DC was tried too, and was both slower and far less
consistent — every operation then goes through the compositor's surface.

Encode and clipboard costs land after you press Enter, so they never sit between you and the
selection.

## Design

- **One frozen frame.** The desktop is captured into a top-down 32bpp DIB up front. Everything
  after that paints from that copy, so no application below ever has to redraw and the image
  can't change under you mid-selection.
- **Damage-tracked repaints.** Moving the mouse invalidates the magnifier, two 1px crosshair
  strips, and the XOR of the old and new selection rectangles — not the screen. That is what
  keeps dragging smooth at 4K.
- **Text is drawn with GDI, not GDI+.** GDI+ lays glyphs out in float space with grayscale
  coverage, which reads soft next to native Windows UI. Chrome goes through GDI with ClearType
  so stems are hinted onto the pixel grid; image content — the text tool and the step numbers —
  uses grayscale instead, because subpixel colour fringes are wrong in a file that gets scaled
  or viewed on another display.
- **Vector annotations.** Shapes are stored as geometry and re-rendered each frame with GDI+
  anti-aliasing. Undo is a pop; export is lossless.
- **Export re-renders from the pristine capture**, so dimming, handles, the toolbar and the
  magnifier can never leak into the saved image.
- **Per-monitor-v2 DPI aware.** Coordinates are physical pixels throughout, so a selection can
  span monitors and still be pixel-exact.
- GDI does the compositing (plain blits, which are fast); GDI+ is used only for the
  anti-aliased chrome and annotations, over the small area they cover.

## Windows 11 takes PrintScreen for itself

On Windows 11 the PrintScreen key opens the built-in Snipping Tool, and it does so inside the
input stack — *before* any registered hotkey is consulted. This is on by default, and
`RegisterHotKey` still reports success, so an app cannot tell it lost the key by asking. Argus
detects the setting directly and offers to take the key over: **tray icon → Give the PrintScreen
key to Argus**.

That flips the same user setting as *Settings → Accessibility → Keyboard → Use the Print screen
key to open screen capture* (`HKCU\Control Panel\Keyboard\PrintScreenKeyForSnippingEnabled`).
Windows only re-decides who owns the key when a **newly started** process claims it, so Argus
restarts itself to apply the change — re-registering in place is not enough. Handing the key
back is not symmetric: Windows arms its handler at sign-in, so it reclaims PrintScreen only
after you next sign in.

## Administrator windows

Windows does not deliver input to a process of lower integrity than the foreground window. While
a program running as administrator is in front, an ordinary Argus receives nothing: registered
hotkeys, low-level hooks, raw input and `GetAsyncKeyState` were all measured, and all stay
silent. The key seems dead in that program and comes back after a click on the taskbar.

**Tray icon → Work in administrator windows** turns on a helper, after one UAC prompt:

- `argus.exe` is copied to `C:\Program Files\Argus`, and a scheduled task named *Argus key
  helper* is created that runs the copy with `--keys` and administrator rights. The task has no
  trigger; Argus starts it, without a prompt, whenever Argus itself starts.
- The helper owns the hotkeys and passes each press to the normal instance. It has no other
  function, and refuses keys that are part of ordinary typing. Capturing, saving and everything
  else stays in the normal, unelevated process.
- When Argus exits, the helper follows within five seconds. If the helper dies, Argus takes the
  hotkeys back.

The copy lives in Program Files because anything able to overwrite an exe that starts elevated
gains administrator rights, and Argus itself may sit in any folder. Updating Argus does not
require updating the copy. Choosing the menu item again removes the task and the copy.

The item is hidden where it cannot help: on a standard account, with UAC off, or when Argus
already runs as administrator.

## Settings

`%APPDATA%\Argus\argus.ini`, created and commented on first run. Tray icon → **Edit settings…**
opens it; restart Argus after editing. It covers the four hotkeys, the save folder, whether
`Ctrl+S` skips the file dialog, the magnifier, the dim strength, the accent colour, and whether
Argus starts with Windows.

## Command line

| | |
| --- | --- |
| `argus.exe` | Start in the tray |
| `argus.exe --region` / `--window` / `--full` / `--repeat` | Capture now |
| `argus.exe --quit` | Close the running instance |
| `argus.exe --bench` | Time the capture pipeline |
| `argus.exe --trace` | Log the whole hotkey-to-visible path to `%TEMP%` |

A second launch hands its request to the instance already running, so you can bind
`argus.exe --region` to any key your keyboard software or the Start menu can reach.

## Layout

```
src\app.h        shared types, settings, and the public surface of each module
src\main.cpp     tray icon, global hotkeys, single-instance, entry point
src\capture.cpp  screen capture, window/pane snap-target discovery
src\overlay.cpp  overlay window, input, damage tracking, commands
src\paint.cpp    dimming, annotations, toolbar, magnifier, export rendering
src\output.cpp   PNG encoding (WIC), clipboard, save dialog
src\util.cpp     paths, INI settings, hotkey parsing
src\keys.cpp     elevated helper that keeps the hotkeys alive over administrator windows
res\             icon, manifest, version resource
```

Warnings are errors (`/W4 /WX`). The CRT is linked statically so the output has no
redistributable dependency. `res\make_icon.ps1` regenerates `res\app.ico`; the generated icon
is committed, so a normal build does not need PowerShell.

## Deliberately not included

Cloud upload and short links, scrolling capture, video or GIF recording, OCR, plugins,
auto-update, telemetry. Each of those is what turns a screenshot tool into a background service.

## Known limitations

- Exclusive-fullscreen games and DRM-protected windows can capture as black. That is a GDI
  limitation; capturing them would require the Desktop Duplication API and a Direct3D device.
- The UAC prompt and the lock screen are on a separate desktop that no hotkey reaches. A game can
  also ask Windows to suspend hotkeys while it has the focus (`RIDEV_NOHOTKEYS`).
- The text tool takes direct keystrokes and does not support IME composition, so it is not
  usable for Chinese, Japanese or Korean input.
- On a mixed-DPI multi-monitor setup, toolbar and badge *sizing* follows the monitor under the
  cursor while their *placement* follows the selection, so a toolbar for a selection on another
  monitor can be slightly off-size.
