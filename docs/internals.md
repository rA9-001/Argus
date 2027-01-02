# How Argus works

## Speed

`argus.exe --trace` writes a breakdown of the real hotkey-to-visible path into `%TEMP%` as
`argus-trace.txt`. On a 3840×1080 two-monitor desktop, median of 63 captures:

| Step | Argus 2 | Argus 1 (C++) |
| --- | --- | --- |
| Capture the whole desktop, find windows | 37.5 ms | 37.5 ms |
| Create the overlay window | 1.4 ms | 1.4 ms |
| Show it and bring it to the front | 6.2 ms | 6.1 ms |
| First paint | 7.4 ms | 10.8 ms |
| **Press to visible** | **52 ms** | **57 ms** |

The capture dominates, and it is almost entirely waiting for the graphics card to hand over the
screen. Several threads, one blit per monitor, a device-dependent destination and touching the
memory beforehand were all measured, and none was faster. Getting past that number means leaving
GDI for the Desktop Duplication API.

What comes after is where the rewrite gains. `argus.exe --bench` times it without touching the
screen or the clipboard:

| Step | Time |
| --- | --- |
| Draw a mouse move | 0.4 ms |
| Encode 1920×1080 as PNG, a screenshot of a text editor | 5 ms (WIC: 27 ms) |
| Encode 1920×1080 as PNG, a photo | 20 ms (WIC: 105 ms) |

The PNG files are also about 12% smaller than those from WIC.

## Processor time

A gaming mouse reports a thousand moves per second, and no display shows that many frames. After
each frame that follows a move, Argus sleeps until the display is ready for the next one, and
Windows combines the moves in between. Only the pen gets all of them. How much of one core that
takes while the mouse is moving, on a 144 Hz display:

| | 2.0 | 2.1 |
| --- | --- | --- |
| Looking around | 75% | 14% |
| Dragging a selection | 72% | 19% |
| Drawing a rectangle | 187% | 16% |
| Drawing an ellipse | 151% | 33% |
| Drawing with the pen | 20% | 12% |

Opening the overlay takes 20 ms of processor time instead of 49 ms. An overlay that is open while
nothing moves takes none, and neither does the tray.

## Memory

With the overlay open on the desktop above, Argus has 23 MB for itself. Nearly all of it is the
captured image; there is no second one to draw on (see *Strips* below). An image on the clipboard
is there once as PNG and once as a bitmap with 24 bits per pixel. Windows makes the other bitmap
formats out of that one when a program asks for them.

Windows leaves a copy of the whole screen mapped into every process that ever read it: 16 MB on
the desktop above, for as long as the process runs. When nothing was captured for 30 seconds,
Argus tells Windows that it needs none of its memory for now. The working set in the tray is then
below 1 MB. The next capture is about 5 ms slower, which is why it does not happen right away.

## Design

- **No standard library, no C runtime.** The program is `no_std` and calls Windows directly. The
  few functions the compiler itself needs, such as `memcpy`, come from `ntdll.dll`.
- **One frozen frame.** The desktop is captured into a top-down 32bpp DIB up front. Everything
  after that paints from that copy, so no application below ever has to redraw and the image
  can't change under you mid-selection.
- **Only what changed is repainted.** Before and after every event, the overlay describes what it
  shows. The difference between the two is a list of small rectangles: the crosshair, the
  magnifier, the edge of the selection. Only those are drawn again and copied to the screen, never
  the rectangle around all of them. A test plays thousands of random events and compares every
  frame with a complete repaint.
- **Strips.** A frame is put together in a strip of 128 rows, copied to the window, and the next
  strip is drawn over it. The strip fits into the cache of the processor, so one thread draws the
  first frame faster than all cores did with an image as large as the screen.
- **Shapes are distance functions.** Every line, box, ellipse and arrow is a function that tells
  how far a pixel is from its edge, which directly gives the smooth edge. That replaces GDI+.
- **Text is drawn with GDI**, so it looks like the rest of Windows. The toolbar uses ClearType;
  the text tool and the step numbers use grayscale, because subpixel colour fringes are wrong in a
  file that gets scaled or viewed on another display.
- **The PNG encoder uses up to eight threads.** The image is cut into strips that are filtered and
  compressed independently, each with the end of the strip above as its dictionary, and joined
  into one ordinary PNG stream. The file for the clipboard and the one on the disk is the same,
  and is made once.
- **Vector annotations.** Shapes are stored as geometry and rendered again for every frame. Undo
  is a pop; export is lossless.
- **Export re-renders from the pristine capture**, so dimming, handles, the toolbar and the
  magnifier can never leak into the saved image.
- **Per-monitor-v2 DPI aware.** Coordinates are physical pixels throughout, so a selection can
  span monitors and still be pixel-exact.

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
src\main.rs      entry point, command line, single instance
src\tray.rs      tray icon and menu, global hotkeys, starting with Windows
src\config.rs    settings, hotkey parsing, file names
src\capture.rs   screen capture, windows and panes to snap to
src\overlay.rs   overlay window, input, what has to be repainted, commands
src\paint.rs     dimming, annotations, toolbar, magnifier, export
src\raster.rs    shapes with smooth edges, blending
src\png.rs       PNG encoder
src\output.rs    clipboard, save dialog, files
src\keys.rs      elevated helper that keeps the hotkeys alive over administrator windows
src\threads.rs   spreads work over several cores
src\text.rs      UTF-16 strings and formatting
src\diagnose.rs  --trace and --bench
src\runtime.rs   allocator, panic handler and what else a runtime would bring
src\*tests.rs    tests
res\             icon and manifest
```

The only dependency of the program is `windows-sys`, the declarations of the Windows API.
`res\make_icon.ps1` draws `res\app.ico` from `res\argus.svg`; the generated icon is committed, so a normal build
does not need PowerShell. Pushing a version tag builds and publishes the release.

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
