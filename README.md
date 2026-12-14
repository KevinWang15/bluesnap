# BlueSnap

Capture a window, a region or a whole display on Windows, macOS or [Linux (preview)](#linux-preview). Annotate
a [screenshot](#screenshots), stitch a scrolling page, or [record a walkthrough](#screen-recording)
and share it as an MP4 or an animated GIF.

[Download BlueSnap](https://github.com/KevinWang15/bluesnap/releases/latest) ·
[Shortcuts and settings](#shortcuts-and-settings) · [Build from source](#building)

## Choose what to capture

Press **Ctrl+Alt+A** on Windows or X11, **Ctrl+Cmd+A** on macOS, or use
the BlueSnap window on Linux. Click a window,
drag a region, or press **F** to select the display under the pointer.
The same selection works for a screenshot or a recording.

| | |
|---|---|
| **Click a window** to capture its edges and corners<br>![BlueSnap highlighting each window under the pointer](docs/demo/pick-window.gif) | **Drag a region** and adjust it with the handles<br>![Moving and resizing a rectangular capture](docs/demo/select-region.gif) |
| **Press F, then Enter** to copy the entire display<br>![Switching from window selection to full screen and copying it](docs/demo/full-screen.gif) | **Press I** to copy the color under the loupe<br>![Inspecting individual pixels and copying a hex color](docs/demo/loupe.gif) |

Press **Enter** to copy the screenshot, use the toolbar to annotate it, or
press **R** to open the recording controls. **Esc** cancels the capture.

## Screen recording

Record at native resolution with a target of 60 fps. BlueSnap captures
full-quality H.264 video and adds stereo AAC when you enable sound. You
choose the file type when you save.

**First recording?** [Install FFmpeg](#install-ffmpeg) or follow the setup
instructions that appear when you click **Record**. Screenshots and the
Composition Editor work without it.

### Start and stop

1. Choose **Record Screen…** from the tray, menu bar or Linux launcher and select a window,
   region or display. From a screenshot, click the red camera or press **R**
   to keep your selection. Pressing **R** before selecting anything uses
   the whole display.
2. Pick the inputs you want on the floating toolbar. Click **Record** or
   press **Enter** or **R** to start. Double-clicking inside the selection
   won't start a recording. The default countdown gives you three seconds
   to get ready.
3. Pause and resume with the floating controls or the [pause shortcut](#shortcuts-and-settings).
   Click the red square or press the capture shortcut to stop. Restart and
   discard both ask for confirmation.

| | |
|---|---|
| **Show shortcuts** and choose where the labels appear<br>![Enabling shortcut labels and moving the sample Ctrl+C label to another corner](docs/demo/recording-setup.gif) | **Pause between steps**, then stop to review the clip<br>![Pausing while scrolling a page, resuming and opening the recording preview](docs/demo/recording-controls.gif) |

A window recording follows the window as it moves. Closing or resizing it
can end the recording early. Drag a region if you want a fixed frame.

### Inputs and privacy

**Video captures the live screen.** Screenshot annotations and redactions
do not cover it. Grant screen, camera, microphone and input monitoring
permissions as needed.

- **Mic** records your voice. **Computer audio** includes sound from all
  apps, even when recording a single window. Turn on either or both and
  click their audio buttons to mute them independently. Computer audio on
  Mac requires macOS 13 or newer. On older Macs the button is disabled.
- **Show shortcuts** previews a label in the bottom left. Open the arrow
  beside the switch to change the corner, size or style. Viewers see
  combinations such as Ctrl+C or Cmd+C and navigation keys. Ordinary typing
  stays hidden. You can turn labels on or off during a recording.
- **Camera** adds a circle or square overlay from your default camera.
  Choose a shape to see a live preview in the selected area. Adjust its
  corner and size before you record. If you keep the camera enabled, the
  preview starts when you next open the recording controls for a selection.
  Choose **Off** or leave recording mode to stop the preview. Shortcut
  labels move clear of the camera when you choose the same corner for both.
- **Pointer** lets you hide or enlarge the cursor, smooth its movement,
  highlight clicks or zoom in when you click.
- **Live controls** sets where the pause and stop buttons appear during
  recording. The hint shows which side has enough room.

Mic, computer audio, camera and shortcut labels start off the first time
you record. BlueSnap remembers all recording toolbar choices as you change
them, even if you cancel or quit. Muting an input or changing shortcut
labels during a recording also sets the default for your next recording.
Check the highlighted buttons before you start. Audio capture starts only
when you record.

To silence notifications before recording, choose **Edit Settings…** from
the BlueSnap tray menu. Under **Recording**, click **Open system settings…**
and turn on **Do Not Disturb** in Windows Notifications or macOS Focus.

### Preview, trim and save

The preview appears in the corner when you stop. **Play** opens the
current clip in your system player. **Save…** opens the system save dialog
where you choose the name, folder and file type. Keep **MP4** for video
with sound or choose **Animated GIF** for a silent loop. Canceling the
dialog keeps the preview open.

Click the scissors to open **Trim & Edit**.

![Trimming a clip, moving a square crop over a chart and selecting Balanced quality](docs/demo/trim-and-edit.gif)

- **Trim** the beginning and end with the blue handles. Drag inside the
  filmstrip to inspect a frame. Select **Start** or **End** and use the
  left and right arrow keys to move one frame at a time.
- **Crop** to **16:9**, **1:1** or **9:16**. Drag the blue frame over what
  you want to keep. The shaded area stays out of the entire export.
  **Original** clears the crop and keeps your trim.
- **Volume** adjusts or mutes a clip with sound.
- **Quality** defaults to **Full**. For a smaller file, try **Balanced**
  or **Compact**, lower **Max height** or reduce the frame rate. The editor
  only offers heights smaller than the cropped video. MP4 keeps the
  original frame rate by default. GIF defaults to 15 fps.

Use **Play** or press **Space** to preview your edit in the system player.
Click **Copy** or press **Ctrl/Cmd+C** to copy the edited MP4, including
your trim, crop and volume changes. The first preview or copy may take
a moment to render.
**Back** keeps your changes in the corner preview. Reopen the scissors to
continue editing, or use **Reset** to return to the original.

**Save…** exports your edits. Saving an unchanged MP4 skips re-encoding.
Changing only the volume preserves the video stream.

### Where unsaved recordings go

Before you save, playback uses a temporary MP4 in your save folder. Copying
keeps the file you copied there so it stays available after BlueSnap closes.
Starting another capture with an unsaved preview keeps the original MP4.
Use the trash button to discard an unsaved recording.

After a crash or power loss, unsaved files may be removed on the next launch.
At startup and every five minutes, BlueSnap checks for abandoned files.
It skips active recordings and retries files still open in a player.

### Install FFmpeg

BlueSnap needs FFmpeg only for recording and video processing. If you
click **Record** without it, the toolbar shows setup instructions for your
computer. **Copy command** closes the capture and puts the command on your
clipboard. You decide when to run it. **Open setup guide** closes the
capture and opens this section in your browser.

**Windows**

Open PowerShell, paste the following [WinGet command](https://learn.microsoft.com/en-us/windows/package-manager/winget/install) and press Enter.

```powershell
winget install -e --id Gyan.FFmpeg.Essentials
```

If you don’t use WinGet, download the **release essentials ZIP** from
[Gyan’s Windows builds](https://www.gyan.dev/ffmpeg/builds/), extract it
and place `bin/ffmpeg.exe` next to `BlueSnap-windows-x64.exe`.

**macOS**

Open Terminal and run the [Homebrew command](https://formulae.brew.sh/formula/ffmpeg)
below. If you don’t have Homebrew, follow the [Homebrew installation
instructions](https://brew.sh/) first.

```sh
brew install ffmpeg
```

**Linux**

Install your distribution's FFmpeg package. See [Linux setup](#linux-preview)
for optional audio tools and Wayland screen sharing.

**After installation**, choose **Record Screen…** again. If the toolbar is
still open, **Check again** looks for FFmpeg without starting a recording.
BlueSnap checks beside its executable, in the standard WinGet or Homebrew
locations and on `PATH`. If you changed `PATH`, quit and reopen BlueSnap.

For a custom [FFmpeg build](https://ffmpeg.org/download.html), include
libx264, AAC and the GIF palette filters. Set `BLUESNAP_FFMPEG` to the full
path of the executable and restart BlueSnap. This setting takes priority
over automatic detection. If the file moves, update or remove the setting.

### Recording on macOS

BlueSnap uses ScreenCaptureKit for display and region recordings on macOS
12.3 and later, and for shadow-free window recordings on macOS 14 and
later. Earlier versions use Quartz. The camera overlay uses AVFoundation
directly. Allow **BlueSnap** to access the camera and microphone when
you choose those inputs.

Before recording, BlueSnap tests hardware H.264 encoding through FFmpeg's
`h264_videotoolbox` with one black frame at the selected size. If the
test fails, BlueSnap uses libx264. The test saves no file. Trim & Edit
and GIF export use the same settings as on Windows and Linux.

## Screenshots

After selecting an area, use the floating toolbar to mark it up, extract
text or capture a scrolling page. **Add to editor** opens the Composition
Editor, where you can combine images and keep annotations editable.

| | |
|---|---|
| **Draw shapes and arrows** with straight, elbow or curved lines<br>![Drawing shapes and arrows](docs/demo/shapes.gif) | **Add text** in seven styles<br>![Switching text styles](docs/demo/text-styles.gif) |
| **Highlight** a line with a chisel tip<br>![Highlighting a message](docs/demo/highlighter.gif) | **Number steps** with counters<br>![Adding numbered markers](docs/demo/counter.gif) |
| **Spotlight** details by dimming the rest<br>![Marking several focus areas](docs/demo/spotlight.gif) | **Redact** with mosaic, blur or solid gray<br>![Covering private details](docs/demo/redact.gif) |
| **Auto redact** with optional [AI](#ai-features)<br>![Reviewing automatic redactions](docs/demo/auto-redact.gif) | **To text** copies text from the selection<br>![Extracting text from an image](docs/demo/to-text.gif) |
| **Scroll** to capture a long page<br>![Stitching a page while scrolling](docs/demo/scrolling.gif) | **Combine screenshots** and reorder layers<br>![Arranging images in the Composition Editor](docs/demo/composition-editor.gif) |
| **Frame screenshots** with wallpaper, padding and shadows<br>![Choosing a screenshot background](docs/demo/backgrounds.gif) | **Resize the canvas** and set a color or transparency<br>![Changing the canvas and fill](docs/demo/canvas-background.gif) |
| **Extend the canvas** by dragging past an edge<br>![Auto-extending the workspace](docs/demo/auto-extend.gif) | **Copy and paste** images, text or editable annotations<br>![Duplicating annotations and pasting content](docs/demo/copy-paste.gif) |

### Picking and annotating

- The loupe shows a 17 × 17 pixel grid, the cursor position, the size of
  the current target and the color under the pointer. **I** copies the
  color as `#RRGGBB` while you’re picking.
- On macOS, BlueSnap uses the window’s own corner pixels to preserve its
  shape and anti-aliased transparency. On Windows 11, it clips rounded
  corners and omits the translucent 1 px frame border.
- Drag a handle to resize the selection or drag inside it to move it.
  Adjusting a window selection turns it into a rectangular region.
- Click an annotation to move, resize, restyle or delete it. Use
  **Ctrl/Cmd+Z** to undo and **Ctrl/Cmd+Shift+Z** to redo. Windows also
  supports **Ctrl+Y**.
- Hold **Shift** to draw squares and circles or snap arrows and brush
  strokes to 45° increments. You can press or release Shift mid-drag.

| Tool | What you can do |
|---|---|
| Shapes and arrows | Draw rectangles, ellipses and freehand strokes. Switch arrows between straight, elbow and curved styles. |
| Highlighter | Mark text with a translucent chisel tip. Overlapping strokes stay the same shade. |
| Text | Preview Standard, Rounded, Monospaced, Outlined, Boxed, Rounded Boxed and Monospaced Boxed in your chosen color. |
| Counter | Number steps with digits, letters or Roman numerals. Drag a marker to move it. Deleting one renumbers the rest. |
| Spotlight | Frame one or more areas and dim the rest by 15–90%. Annotations stay bright. |
| Redact | Brush over details or draw an area. Choose mosaic, blur or solid gray. Adjust the effect or resize the area after drawing. |
| Auto redact | Use optional [AI](#ai-features) to find sensitive information and apply editable redactions. Review the results before sharing. Undo removes the set in one step. |
| To text | Copy recognized text to the clipboard. Recognition uses the visible image with redactions applied. |

### Scrolling screenshots

Select the part of the page you want to capture and click the page icon
with the down arrow. Scroll inside the blue frame with the mouse wheel
or trackpad. The live preview shows the stitched result.

Scroll at a steady pace so consecutive frames overlap. If BlueSnap loses
its place, scroll back a little to resume. Sticky headers and footers appear
once. The image keeps the full width of the selection, including sidebars
and scrollbars, and can reach 30,000 pixels in height.

Click **✓** or press the capture shortcut again to copy. **Add to editor**
keeps your annotations editable. In the editor, scroll to navigate the image
and use **Ctrl/Cmd+wheel** to zoom.

### Copy and save

| Action | How |
|---|---|
| Copy the image | Click **✓**, double-click the selection, or press **Enter** or **Ctrl/Cmd+C**. |
| Save | Click the download icon or press **Ctrl/Cmd+S**. Choose `.png` for an image or `.bs` to keep the canvas, images and annotations editable. |
| Choose again | Right-click to return to window picking. Right-click again to exit. |
| Cancel | Click **✕** or press **Esc**. |

BlueSnap copies screenshots as lossless PNGs at their original resolution.
On Windows, it also supplies a bitmap for apps that need one. Some clipboard
managers show the memory used by the decoded pixels, which can be much
larger than the PNG.

### Composition Editor

Click **Add to editor** to bring the screenshot and its annotations into
the Composition Editor. Use **Add image** to take another screenshot.
The editor hides until you click **✓** or cancel the capture.

![Selecting multiple layers with Shift+drag and moving them between editor windows](docs/demo/multi-select.gif)

- **Arrange layers.** Press **V** for the pointer. Move, resize, reorder
  or restyle an image or annotation. Hold Shift while dragging a corner
  to keep an image’s proportions.
- **Select several layers.** Shift+drag around them or press **Ctrl/Cmd+A**
  to select all. Move, cut or delete the group in one step.
- **Work across windows.** Press **Ctrl/Cmd+N** to open another editor.
  **Ctrl/Cmd+C**, **X** and **V** copy, cut and paste editable layers.
  With nothing selected, copying takes the whole canvas. An item under a
  redaction copies as a flattened image of the visible pixels. You can
  also paste images and plain text from other apps.
- **Frame a screenshot.** Press **B** to choose a gradient, wallpaper,
  photo, solid color or transparency. Adjust padding, corners and shadow.
- **Resize the canvas.** Drag an edge or corner to expand or crop it.
  Dragging an item past the edge extends the canvas automatically.
  Right-click the canvas to choose a fill color or enter a hex value.
- **Continue later.** Save a `.bs` project to keep its layers and
  background. Click **Open** or double-click the file in Explorer or Finder.

## Shortcuts and settings

Find BlueSnap in the Windows system tray or Mac menu bar. Its menu opens
the capture tools, editor, saved projects and settings. On Windows,
left-clicking the tray icon takes a screenshot.

**Start with Windows** and **Open at Login** are off by default. When
enabled, the app updates its login entry the next time you run it from
a new location.

| Action | Windows default | macOS default |
| --- | --- | --- |
| Start a screenshot or stop a recording | Ctrl+Alt+A | Ctrl+Cmd+A |
| Open a new Composition Editor window | Ctrl+Alt+E | Ctrl+Cmd+E |
| Pause or resume a recording, when available | Ctrl+Alt+P | Ctrl+Cmd+P |

If a shortcut is taken at startup, **Shortcut Setup** lets you choose a
replacement or retry. In **Edit Settings…**, click a shortcut and press the
new combination to apply it. **Esc** cancels the change. You can also set the
default save folder here.

Settings live in `config.toml` under `%APPDATA%\bluesnap` on Windows or
`~/Library/Application Support/bluesnap` on macOS. Recording toolbar
preferences live in `recording.toml` in the same folder. To reset those
preferences, quit BlueSnap and delete `recording.toml`. Crash reports go
to `crash.log` in that folder.

## AI features

Optional, and off until set up in **AI Settings…** in the tray / menu bar menu.
Two services can be configured, each with a URL (like `https://api.example.com`),
token and model; either or both:

- an **LLM** behind an OpenAI-compatible Responses API (`/v1/responses`);
- a **decision model** behind a Decisions API (`/v1/decisions`).

Each section has a **Test connection** button. The settings are saved to `ai.json` beside
`config.toml`, readable only by the user (it holds the tokens).

### Auto redaction

Text is recognized locally on the computer with the same OCR as To text, while (when
an LLM is configured) a compact thumbnail is analyzed in parallel so the models know
what kind of screen or dashboard is shown and which figures or identifiers are
confidential in context. Tall images (scrolling screenshots) are read in bands of
1200 rows, with progress in the toast; recognition, about 1 s per 1000 rows of dense
text at 900 px wide, runs concurrently with the screen-context step. Recognized lines
are then checked in reading order alongside that screen context, 8 per LLM request
and one per decision request, all in parallel (up to 16 at a time per model; busy
responses are retried). Each finding is then placed on the screen: the line's words
are matched to the clusters of ink in the pixels, so boxes fit the actual glyphs in
any font, descenders included.

How this was chosen: 12 synthetic screenshots (settings page, terminal, chat,
Chinese form and chat, config file, email, bank page, code diff, admin table, and
two with nothing sensitive) with 48 known sensitive spans, scored by the share of
spans covered and the share of redacted area that is sensitive:

| approach | found | precision | time |
|---|---|---|---|
| screenshot image to the LLM, asked for boxes | 8–12% | — | 27 s |
| OCR lines to the LLM, reasoning on | 100% | 92% | 2–4 s |
| **OCR lines to the LLM, no reasoning, 8 lines per request** | 96–100% | 95% | 0.4 s |
| OCR lines to the decision model, one per line | 96% | 69% | 0.5 s |
| **both: decision model adds lines it is sure about** | 98–100% | 93% | 0.4 s |

(Times are for the AI requests after OCR, with DeepSeek V4.1 Flash and d3-ultra.)
The image route places boxes far from the text; local OCR boxes are exact, so no
extra model is downloaded. The decision model alone redacts whole lines minus a
short label, so it works best next to an LLM.

## Layout

```
crates/
  core/       bluesnap-core: no OS or UI code. Unified Editor & Composition engine
              (window picking, resizable canvas, placed images, annotations, Z-order,
              undo, text editing), BSON 1.1 `.bs` file format, tiny-skia rasterizer
              and scrolling-screenshot stitcher.
  platform/   bluesnap-platform: every OS API call, behind the `Platform` trait.
              windows.rs  GDI capture, EnumWindows + DWM window bounds, topmost overlay,
                          Win32 image, document and recording dialogs
              macos.rs    CoreGraphics capture and window list, AppKit overlay & panels
              macos/live.rs, recording_video.m, recording_audio.m
                          ScreenCaptureKit, AVFoundation and microphone audio
              recording.rs, windows/audio.rs
                          recording targets, pointer and shortcut state, WASAPI
              linux/      X11 and Wayland screen capture, V4L2 camera discovery,
                          PulseAudio and PipeWire audio, isolated demo sources
  ocr/        bluesnap-ocr: embedded PP-OCRv6 models (small det + medium rec) run by tract.
  ai/         bluesnap-ai: optional AI endpoints (settings, Responses / Decisions API
              calls) and finding sensitive text in OCR lines for Auto redaction.
  app/        bluesnap: the GPUI frontend.
              canvas_view.rs    first-class canvas view shared by the capture overlay
                                and the multi-image Composition Editor
              capture.rs        configurable capture entry point (Standard / ForEditor / Record)
              recording/        capture controls, effects, audio, camera and FFmpeg
                                preview, trim, native Save As and temporary files
              editor_window.rs  Composition Editor session & `.bs` / image file loader
              scrolling.rs      scrolling capture session (dim layer, bar, stitching loop)
              toolbar.rs        reusable toolbars, style bars, and layer-order controls
              viewport.rs, gpu_image.rs  image <-> window mapping, tiled GPU atlases
              clipboard.rs      shared clipboard worker for captures, editor items and recordings
              output.rs         finished captures and the `.png` / `.bs` save dialog
              settings.rs       general and AI settings windows
packaging/          app icons (generated, source in packaging/icon), macOS Info.plist
crates/platform/assets/fonts  Nunito (SIL Open Font License, Nunito-OFL.txt), the
                    rounded text face on Windows and Linux
```

Text recognition is per OS: macOS uses the built-in Vision framework (Simplified and
Traditional Chinese plus English), Windows uses embedded PP-OCRv6 models (`small`
detection + `medium` recognition, covering Simplified/Traditional Chinese, English,
Japanese and 46 Latin-script languages). The models are only compiled into non-macOS
builds; with `float16` weight storage on the recognizer they add about 48 MB to the
binary (about 36 MB compressed).

The overlay displays a screenshot taken before the overlay opens. Video
capture starts after the overlay closes and the countdown finishes.

## Building

BlueSnap is written in Rust with [GPUI](https://github.com/KevinWang15/gpui).

```
cargo run --release -p bluesnap
```

- **Windows**: MSVC toolchain. The GPUI fork embeds precompiled Direct3D shaders.
- **macOS**: Xcode (gpui compiles Metal shaders). CI builds `bluesnap.app`
  (menu bar app, no Dock icon) and uploads it zipped.
- **Linux** builds need the GPUI development libraries, including
  `libxkbcommon-x11-dev` on Debian and Ubuntu.

### macOS Screen Recording permission

macOS shows only the wallpaper (or plain gray) in place of windows until bluesnap
has Screen Recording permission. bluesnap shows a banner with an "Open Settings"
button when the permission is missing.

The complete app bundle must be code-signed, but an Apple-issued identity is not
required for local use. CI ad-hoc signs the app when no certificate is configured;
local builds can do the same:

```bash
codesign --force --sign - bluesnap.app
codesign --verify --deep --strict --verbose=2 bluesnap.app
```

A "Developer ID Application" or "Apple Development" identity is still recommended
for distribution and can preserve permission grants across rebuilds. For local
builds, pass that identity to `codesign` instead of `-`. CI accepts these repository
secrets:

- `MACOS_CERTIFICATE_P12`: base64 of a `.p12` containing the certificate and key
- `MACOS_CERTIFICATE_PASSWORD`: the `.p12` password
- `MACOS_SIGNING_IDENTITY`: for example, `Developer ID Application: Your Name (TEAMID)`

Open the app, enable it under System Settings → Privacy & Security → Screen &
System Audio Recording, and restart it from the menu bar icon (Quit, then reopen).
Ad-hoc permission grants can be tied to a build's code hash, so rebuilds may require
re-enabling permission. If an old entry gets in the way:
`tccutil reset ScreenCapture com.kevinwang15.bluesnap`.

`cargo test --workspace` runs the editor, geometry, layout and rendering tests.
`RUST_LOG=bluesnap=debug` logs capture and overlay timings. For recordings
it also shows the selected H.264 encoder, active duration, and how many
frames the recorder collected and repeated to keep pace.

### Linux preview

Run `bluesnap` to open the launcher, or use `bluesnap --capture` or
`bluesnap --record` to go straight to selection. The launcher also opens
the editor and settings. Close it to quit.

- **X11** supports selecting a window, dragging an area or pressing **F**
  for the display under the pointer. Window recording requires XComposite.
  Use **Ctrl+Alt+A** to stop or **Ctrl+Alt+P** to pause and resume.
- **Wayland** uses the desktop's screen-sharing portal and PipeWire. Share
  one display or window, then drag an area or press **F** for the entire
  source. Available sources and cursor visibility depend on the compositor.
  The portal doesn't provide global hotkeys, shortcut labels or click effects.
- **Recording controls** start minimized on Wayland and when they would
  overlap the captured area on X11. Switch back to the recording window
  to pause or stop. If your window manager ignores minimize, move the
  controls outside the recorded area or to another workspace.
- **Audio** uses the default microphone and the monitor of the default
  output through PulseAudio or PipeWire's PulseAudio service. Select the
  devices in your desktop sound settings before recording. **Camera** uses
  the first accessible V4L2 video capture device.
- **Save** uses the desktop file picker. Use an `.mp4` or `.gif` extension
  to choose the format.

On Ubuntu or Debian, install the packages for the features you use.

```sh
sudo apt install ffmpeg                     # Recording, including V4L2 cameras
sudo apt install pulseaudio-utils           # Microphone and computer audio
sudo apt install xdg-desktop-portal gstreamer1.0-plugins-base gstreamer1.0-pipewire  # Wayland
```

Wayland also needs a running PipeWire session and a ScreenCast portal
backend for the desktop, such as GNOME, KDE or wlroots. Keep the audio
server that came with your desktop. Screenshots work without FFmpeg.

### Testing the recorder

On Linux, install FFmpeg and ffprobe and supply a PNG at least 320 × 240
pixels. The tests use the demo desktop and a generated camera feed. They
exercise pause, restart, cleanup, audio mixing and MP4 and GIF export.

```sh
BLUESNAP_DEMO_SCREEN=/path/to/desktop.png cargo test -p bluesnap recording:: -- --include-ignored
```

With Xvfb and GStreamer's base plugins installed, exercise Linux window
isolation and frame cropping on private test sources.

```sh
cargo test -p bluesnap-platform linux:: -- --include-ignored
```

### Demo recordings

Run `demo/record.sh` on Linux to build BlueSnap and record the README GIFs.
You can also name individual scenes.

```sh
demo/record.sh full-screen recording-setup recording-controls trim-and-edit
```

The scripts use Xvfb, xdotool, ImageMagick, FFmpeg, Python 3 with Pillow,
NumPy and Tk, and the DejaVu fonts. Install xcompmgr for translucent windows.
The recording scenes use the same FFmpeg build as the app.

The scripts drive the real app on a private display with sample content
from `demo/desktop.py`. The editing scene records a scrolling page, then
opens that clip in Trim & Edit. The scripts keep temporary frames, settings
and recordings under `demo/out/` and write the GIFs to `docs/demo/`.

Auto redact requires `BLUESNAP_DEMO_AI_URL`, `BLUESNAP_DEMO_AI_TOKEN` and
at least one of `BLUESNAP_DEMO_AI_LLM` or `BLUESNAP_DEMO_AI_DECISIONS`.
The script skips that scene when no model is configured.

## Performance

`cargo bench -p bluesnap-core` measures the hot paths (4K screen, full-screen
selection, 20 annotations). On a 20-thread x86 Linux machine:

| benchmark | time |
|---|---|
| capture buffer → GPU image + editor copy | 3.3 ms |
| frame while drawing with the pen | 0.6 ms |
| frame while moving the selection | ~0 (no re-render) |
| frame while typing text | 0.7 ms |
| export (copy/save) | 7 ms |
| first mosaic stroke | 1.0 ms |
| frame while drawing a 600-point highlighter stroke | 2.6 ms |
| re-rendering 55 annotations of every kind (after committing one) | 10 ms |
| frame while dragging the blur slider (1200×800 area) | 11 ms |
| blur of 1000 rows of a 1600×30000 scrolling screenshot | 5 ms |
| stitching one 1600×1000 frame of a scrolling capture | 5 ms |

Annotations are split into a cached layer of finished shapes and a small layer for
the shape being edited; both are clipped to the selection on the GPU, so only the
edited shape is re-rasterized and uploaded per mouse move. With
`RUST_LOG=bluesnap=debug` the app logs a timeline from hotkey to first presented
frame (65–115 ms under WSLg, most of it gpui window creation and the first frame).

Fonts are memory-mapped and each face is loaded once, shared by the three
families: large CJK fallbacks (tens of MB each) cost no private memory, where a
copy per family took about 50 MB more on Linux and far more on macOS and Windows.

Redaction effects are computed in 256×256 tiles, only under redactions, in
parallel, and cached for the four most recent effect settings, so slider drags
and very tall images stay responsive. The blur's horizontal passes run down the
columns of the transposed tile, which vectorizes, and use AVX2 when the CPU has it.

On macOS, opening the capture overlay starts warming Vision in the background so
its model loading usually finishes before you use To text.

Text recognition with the embedded models (Windows) caps detection on large high-DPI
captures at their logical size (at least 1600 px) while always cropping recognition
lines from the full-resolution image, so small UI text and dense CJK strokes stay
sharp across any display scale. The `PP-OCRv6_medium` recognizer is compiled once
with a symbolic width dimension, keeping memory around 0.2–0.5 GB without per-width
plan recompilation, and unloads after a minute idle.

## Known limitations

- Only the display under the cursor is captured.
- The initial screenshot on macOS still uses the deprecated
  `CGDisplayCreateImage` API. Live recording uses
  [ScreenCaptureKit on supported versions](#recording-on-macos).
- On Linux/X11, the `global-hotkey` crate misses a hotkey press made within about a
  second of closing the overlay. Windows and macOS use different hotkey backends.
