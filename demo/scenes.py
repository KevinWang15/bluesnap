"""The demo scenes: one function per GIF in docs/demo/, each showing one feature
with the real app.

Use the fake desktop's layout and the app's control reports (for example,
`rec.press("Tool(Redact)")`). In recording windows, positions are relative to
the toolbar or window in logical pixels.
"""

import subprocess
import time

import desktop
from record import App, Rec, ai_settings, run, wait_window


def scene(name, layout, ai=None):
    """A fresh app with its capture open, and a recorder for `name`."""
    app = App(layout, ai=ai)
    return app, Rec(app, name)


def pick(rec, rect, caption=None, at=(0.62, 0.45)):
    """Hovers a window and clicks it, like a user picking it."""
    if caption:
        rec.caption(caption)
    x, y, w, h = rect
    rec.goto((x + w * at[0], y + h * at[1]), 700)
    rec.pause(400)
    rec.click()
    rec.include(rect)
    rec.pause(300)


def spot(layout, prefix):
    """The first spot whose name starts with `prefix`."""
    return next(r for name, r in layout.spots.items() if name.startswith(prefix))


def full_screen(layout):
    app, rec = scene("full-screen", layout)
    rec.mouse((1300, 1250))
    rec.caption("Press F to select the whole display")
    rec.goto(spot(layout, "docs:bar2")[:2], 480)
    rec.pause(1050)
    rec.caption("Press F to select the whole display", top=True)
    rec.key("f", 950)
    rec.rect("selection")
    rec.cursor("arrow")
    rec.goto(rec.control("Done"), 600)
    rec.caption("Press Enter to copy the screenshot", top=True)
    rec.pause(1150)
    rec.key("Return", 300)
    rec.pause(600)
    rec.save(crop=(0, 0, desktop.W, desktop.H), width=1000)
    app.close()


def logical(x, y):
    return x * desktop.SCALE, y * desktop.SCALE


def recording_setup(layout):
    app, rec = scene("recording-setup", layout)
    rec.mouse(spot(layout, "docs:bar1")[:2])
    rec.caption("Select a window and click Record", top=True)
    rec.pause(550)
    rec.click()
    rec.cursor("arrow")
    rec.pause(400)
    rec.press("Record")
    x, y, w, h = rec.rect("recording-bar")
    rec.pause(700)
    rec.caption("Turn on Show shortcuts to preview a label", top=True)
    rec.click((x + w - 245 * desktop.SCALE, y + h / 2))
    rec.pause(1100)
    rec.caption("Choose a corner and a style", top=True)
    arrow = (x + w - 122 * desktop.SCALE, y + h / 2)
    rec.click(arrow)
    # The menu opens below this toolbar, aligned to its right edge.
    right = x + w - 22 * desktop.SCALE
    rec.click((right, y + h + 74 * desktop.SCALE))  # bottom right
    rec.pause(600)
    rec.click((right - 14 * desktop.SCALE, y + h + 112 * desktop.SCALE))  # light
    rec.pause(600)
    rec.click(arrow)
    rec.caption("Click Record or press Enter to start", top=True)
    rec.goto((x + w - 54 * desktop.SCALE, y + h / 2))
    rec.pause(1300)
    rec.save(crop=(*logical(570, 240), *logical(710, 480)), width=960)
    app.close()


def start_take(app, rec):
    """Record the scrollable Docs window with the default three-second countdown."""
    rec.mouse(logical(925, 515))
    rec.focus_window()
    run("xdotool", "click", "1", "key", "r")
    rec.rect("recording-bar")
    run("xdotool", "key", "Return")
    bar = app.wait_window(lambda w: w.h == 44 * desktop.SCALE)
    rec.switch_window(bar)
    rec.cursor("arrow")
    time.sleep(4)


def stop_take(app, rec):
    rec.click(logical(70, 22), 360)
    preview = app.wait_window(lambda w: w.w == 300 * desktop.SCALE and w.h > 150 * desktop.SCALE)
    rec.switch_window(preview)
    time.sleep(0.5)


def recording_controls(layout):
    app, rec = scene("recording-controls", layout)
    start_take(app, rec)
    rec.caption("Pause while you get ready for the next step", top=True)
    rec.pause(650)
    rec.click(logical(21, 22), 520)
    rec.pause(600)
    for offset in range(40, 441, 40):
        app.scroll_file.write_text(str(offset))
        rec.frame(70)
    rec.caption("Resume when you’re ready", top=True)
    rec.pause(700)
    rec.click()
    rec.pause(550)
    rec.caption("Stop to preview the recording", top=True)
    stop_take(app, rec)
    rec.pause(800)
    rec.caption("Play, edit or save the clip", top=True)
    rec.goto(logical(112, 170), 600)
    rec.pause(1300)
    rec.save(crop=(*logical(570, 240), *logical(710, 480)), width=960)
    app.close()


def trim_and_edit(layout):
    app, rec = scene("trim-and-edit", layout)
    start_take(app, rec)
    # Scroll during the take so seeking and trimming reveal different frames.
    time.sleep(0.9)
    for offset in range(0, 641, 32):
        app.scroll_file.write_text(str(offset))
        time.sleep(0.06)
    time.sleep(0.7)
    for offset in range(640, -1, -32):
        app.scroll_file.write_text(str(offset))
        time.sleep(0.06)
    stop_take(app, rec)
    rec.click(logical(112, 170), 80)
    editor = app.wait_window(lambda w: "Trim & Edit" in w.name)
    rec.switch_window(editor)
    time.sleep(1.2)
    rec.frames.clear()  # Start the demo in the editor, after the filmstrip loads.
    rec.mouse(logical(245, 372))
    rec.caption("Drag the blue handles to trim both ends")
    rec.pause(700)
    rec.drag(logical(26, 438), logical(105, 438), 560)
    rec.pause(450)
    rec.drag(logical(540, 438), logical(449, 438), 560)
    rec.pause(550)
    rec.caption("Choose a square crop and drag it into place")
    rec.click(logical(850, 135), 680)
    rec.pause(700)
    rec.drag(logical(270, 219), logical(184, 219), 720)
    rec.pause(750)
    rec.caption("Choose Balanced for a smaller file")
    rec.click(logical(808, 262), 640)
    rec.pause(700)
    rec.caption("Save as MP4 or GIF")
    rec.goto(logical(862, 550), 440)
    rec.pause(1300)
    rec.save(crop=(editor.x, editor.y, editor.w, editor.h), width=1000)
    app.close()


def pick_window(layout):
    app, rec = scene("pick-window", layout)
    chat, term, docs = layout.windows
    rec.caption("Hover to pick a window")
    rec.mouse((1300, 1300))
    rec.pause(400)
    for win in (term, docs, chat):
        rec.goto((win[0] + win[2] * 0.55, win[1] + win[3] * 0.5), 800)
        rec.pause(650)
    rec.caption("Click to select it")
    rec.click()
    rec.cursor("arrow")
    rec.goto(rec.control("Done"), 700)
    rec.pause(1400)
    rec.save(crop=(0, 0, desktop.W, desktop.H), width=1000)
    app.close()


def select_region(layout):
    app, rec = scene("select-region", layout)
    rec.caption("Drag out any region")
    rec.mouse((1240, 140))
    rec.pause(300)
    rec.drag((1330, 70), (2470, 690), 900)
    rec.pause(400)
    rec.caption("Adjust it with the handles")
    rec.cursor("arrow")
    x, y, w, h = rec.rect("selection")
    rec.drag((x + w, y + h), (x + w - 200, y + h + 220), 800)
    rec.pause(300)
    rec.caption("Drag inside the selection to move it", top=True)
    x, y, w, h = rec.rect("selection")
    rec.drag((x + w * 0.5, y + h * 0.4), (x + w * 0.5 - 60, y + h * 0.4 + 480), 900)
    rec.pause(1200)
    rec.save(crop=(0, 0, desktop.W, desktop.H), width=1000)
    app.close()


def loupe(layout):
    app, rec = scene("loupe", layout)
    rec.caption("A magnifier shows the exact pixels and their color")
    bars = [layout.spots[f"docs:bar{i}"] for i in range(6)]
    rec.mouse((bars[0][0] - 120, bars[0][1] - 100))
    rec.pause(300)
    for bar in bars[:4]:
        rec.goto((bar[0] + bar[2] * 0.5, bar[1] + 30), 600)
        rec.pause(450)
    rec.caption("Press I to copy the color")
    rec.key("i", 700)
    rec.pause(900)
    x, y, w, h = desktop.DOCS
    rec.save(crop=(x - 60, y - 220, w + 120, h + 320), width=900)
    app.close()


def shapes(layout):
    app, rec = scene("shapes", layout)
    pick(rec, desktop.CHAT, "Select a window, then annotate")
    card = layout.spots["line:Use the company card: 4539 1488 0343 6467,"]
    time_ = layout.spots["msg:Priya Raman:10:07"]
    rec.caption("Rectangles and ellipses")
    rec.press("Tool(Rect)")
    rec.drag((card[0] - 14, card[1] - 10), (card[0] + card[2] + 14, card[1] + 80), 700)
    rec.press("Tool(Ellipse)")
    rec.drag((time_[0] + 80, time_[1] - 12), (time_[0] + 330, time_[1] + 50), 700)
    rec.caption("Arrows: straight, elbow or curved")
    rec.press("Tool(Arrow)")
    rec.drag((card[0] + card[2] + 120, card[1] - 90), (card[0] + card[2] + 24, card[1] + 6), 700)
    # A new arrow stays selected and a style applies to it, so deselect first.
    empty = (desktop.CHAT[0] + 160, desktop.CHAT[1] + desktop.CHAT[3] - 60)
    rec.click(empty, 300)
    rec.press("style:arrow-style:Elbow")
    phone = layout.spots["line:anything breaks: (415) 555-0198"]
    rec.drag((phone[0] + 676, phone[1] - 118), (phone[0] + phone[2] + 16, phone[1] + 16), 800)
    rec.click(empty, 300)
    rec.press("style:arrow-style:Curved")
    invoice = layout.spots["line:Can someone pay the hosting invoice?"]
    rec.drag((invoice[0] + 706, invoice[1] - 84), (invoice[0] + invoice[2] + 16, invoice[1] + 16), 800)
    rec.caption("The pen, in any color")
    rec.press("Tool(Pen)")
    rec.press("style:color:3")
    pw = layout.spots["line:to Harbor-Lights-2026"]
    rec.drag((pw[0], pw[1] + 38), (pw[0] + pw[2], pw[1] + 38), 800,
             path=[(pw[0] + pw[2] * 0.25, pw[1] + 44), (pw[0] + pw[2] * 0.5, pw[1] + 34), (pw[0] + pw[2] * 0.75, pw[1] + 44)])
    rec.pause(1500)
    rec.save()
    app.close()


def text_styles(layout):
    app, rec = scene("text-styles", layout)
    pick(rec, desktop.DOCS)
    rec.caption("Text in seven styles")
    rec.press("Tool(Text)")
    rec.press("style:text-style")
    rec.pause(1100)
    head = layout.spots["docs:h:What's new"]
    for style, dy, words in [("RoundedBoxed", -380, "Ship it!"), ("Outlined", -230, "New in 2.4")]:
        rec.press(f"menu:{style}")
        rec.cursor("cross")
        rec.click((head[0] + 760, head[1] + dy))
        rec.type(words, 90)
        rec.key("Escape", 300)
        # Toggle tool off then on so the next style change applies to the next label, not this one.
        rec.press("Tool(Text)", ms=250)
        rec.press("Tool(Text)", ms=250)
        rec.press("style:text-style")
        rec.pause(600)
    rec.press("menu:MonospacedBoxed")
    rec.cursor("cross")
    rec.click((head[0] + 330, head[1] + 4))
    rec.type("v2.4.0", 90)
    rec.key("Escape", 300)
    rec.press("Tool(Text)", ms=250)
    rec.pause(1400)
    rec.save()
    app.close()


def highlighter(layout):
    app, rec = scene("highlighter", layout)
    pick(rec, desktop.DOCS)
    rec.caption("The highlighter: hold Shift for a straight line")
    rec.press("Tool(Highlighter)")
    rec.cursor("cross")
    line = layout.spots["docs:h:What's new"]
    sub = layout.spots["docs:bar0"]
    # The subtitle line, straight.
    y = sub[1] - 160
    rec.shift_drag((desktop.DOCS[0] + 50, y), (desktop.DOCS[0] + 640, y + 8), 900)
    rec.caption("…or freehand, with a chisel tip")
    rec.press("Tool(Highlighter)", ms=250)
    rec.press("Tool(Highlighter)", ms=250)
    rec.press("style:size:Large")
    rec.cursor("cross")
    x0 = desktop.DOCS[0] + 520
    rec.drag((x0, line[1] - 300), (x0 + 380, line[1] - 300), 900,
             path=[(x0 + 120, line[1] - 260), (x0 + 60, line[1] - 200), (x0 + 260, line[1] - 220), (x0 + 330, line[1] - 300)])
    rec.pause(1500)
    rec.save()
    app.close()


def counter(layout):
    app, rec = scene("counter", layout)
    pick(rec, desktop.DOCS)
    rec.caption("Counters number the steps as you click")
    rec.press("Tool(Counter)")
    rec.cursor("cross")
    for i in (0, 2, 3, 5):
        bar = layout.spots[f"docs:bar{i}"]
        rec.click((bar[0] + bar[2] / 2, bar[1] - 34), 500)
    rec.pause(500)
    rec.caption("1, 2, 3 or A, B, C or I, II, III")
    for fmt in ("UpperAlpha", "Roman", "Decimal"):
        rec.press(f"style:numbering:{fmt}")
        rec.pause(700)
    rec.pause(900)
    rec.save()
    app.close()


def spotlight(layout):
    app, rec = scene("spotlight", layout)
    pick(rec, desktop.CHAT, "Spotlight dims everything outside your focus")
    card = layout.spots["line:Use the company card: 4539 1488 0343 6467,"]
    standup = layout.spots["line:Standup moved to 10:30. Call me if"]
    phone = layout.spots["line:anything breaks: (415) 555-0198"]
    priya = layout.spots["msg:Priya Raman:10:07"]
    rec.press("Tool(Spotlight)")
    rec.cursor("cross")
    rec.drag((card[0] - 18, card[1] - 12), (card[0] + card[2] + 22, card[1] + 84), 750)
    rec.pause(450)

    rec.caption("Add more spotlight areas to highlight multiple details")
    right2 = max(standup[0] + standup[2], phone[0] + phone[2]) + 22
    rec.drag((priya[0] - 16, priya[1] - 10), (right2, phone[1] + 44), 750)
    rec.pause(450)

    rec.caption("Adjust the dim darkness live")
    sx, sy, sw, sh = rec.rect("style:slider")
    rec.cursor("arrow")
    rec.drag((sx + sw * 0.48, sy + sh / 2), (sx + sw * 0.88, sy + sh / 2), 700)
    rec.pause(350)
    rec.drag((sx + sw * 0.88, sy + sh / 2), (sx + sw * 0.62, sy + sh / 2), 600)
    rec.pause(350)

    rec.caption("Arrows and labels stay bright on top")
    rec.press("Tool(Arrow)")
    rec.press("style:arrow-style:Curved")
    rec.cursor("cross")
    rec.drag((card[0] + card[2] + 70, card[1] - 90), (card[0] + card[2] + 28, card[1] + 10), 700)
    rec.press("Tool(Text)")
    rec.press("style:text-style")
    rec.press("menu:RoundedBoxed")
    rec.cursor("cross")
    rec.click((card[0] + card[2] - 110, card[1] - 135), 400)
    rec.type("Review this", 80)
    rec.key("Escape", 300)
    rec.press("Tool(Text)", ms=300)
    rec.pause(1500)
    rec.save()
    app.close()


def redact(layout):
    app, rec = scene("redact", layout)
    pick(rec, desktop.CHAT)
    rec.press("Tool(Redact)")
    rec.cursor("cross")
    rec.caption("Redact with a mosaic brush…")
    pw = layout.spots["line:to Harbor-Lights-2026"]
    rec.drag((pw[0] + 40, pw[1] + 16), (pw[0] + pw[2], pw[1] + 16), 800)
    rec.caption("…or blur an area, as strong as you like")
    rec.press("Tool(Redact)", ms=250)
    rec.press("Tool(Redact)", ms=250)
    rec.press("style:area:Rect")
    rec.press("style:effect:Blur")
    rec.cursor("cross")
    card = layout.spots["line:Use the company card: 4539 1488 0343 6467,"]
    rec.drag((card[0] + 330, card[1] - 6), (card[0] + card[2] + 10, card[1] + 74), 700)
    x, y, w, h = rec.rect("style:slider")
    rec.cursor("arrow")
    rec.drag((x + w * 0.35, y + h / 2), (x + w * 0.95, y + h / 2), 900)
    rec.caption("…or cover it with a solid block")
    rec.press("Tool(Redact)", ms=250)
    rec.press("Tool(Redact)", ms=250)
    rec.press("style:effect:Gray")
    rec.cursor("cross")
    phone = layout.spots["line:anything breaks: (415) 555-0198"]
    rec.drag((phone[0] + 300, phone[1] - 4), (phone[0] + phone[2] + 10, phone[1] + 36), 700)
    rec.press("Tool(Redact)", ms=250)
    rec.pause(1500)
    rec.save()
    app.close()


def auto_redact(layout):
    ai = ai_settings()
    if not ai:
        print("  skipped: set BLUESNAP_DEMO_AI_URL, _TOKEN and _LLM and/or _DECISIONS")
        return
    app, rec = scene("auto-redact", layout, ai=ai)
    pick(rec, desktop.CHAT)
    rec.caption("Auto finds what to hide, with the AI model you set up")
    rec.press("Tool(Redact)")
    rec.press("style:effect:Gray")
    rec.press("style:auto")
    rec.goto((desktop.CHAT[0] + 900, desktop.CHAT[1] + 260), 500)
    rec.wait_until(lambda: app.logged("auto redact:"), timeout=90, every=300)
    rec.pause(2200)
    rec.save()
    app.close()


def scrolling(layout):
    app, rec = scene("scrolling", layout)
    x, y, w, h = desktop.DOCS_CONTENT
    rec.caption("Scrolling screenshots: select, then press the scroll button")
    rec.drag((x + 20, y + 10), (x + w - 20, y + h - 40), 700)
    rec.press("Scrolling")
    # The overlay closes; the bar and the frame around the region stay.
    bar = None
    for _ in range(50):
        try:
            _, controls = app.controls("scrolling-bar")
            bar = controls
            break
        except RuntimeError:
            time.sleep(0.2)
    rec.caption("Scroll the page: it's captured and stitched as you go")
    offset = 0
    while offset < 1500:
        offset += 60
        app.scroll_file.write_text(str(offset))
        rec.pause(120)
    rec.pause(600)
    rec.caption("Add to editor opens it in a window with the same tools")
    bar_win = app.wait_window(lambda win: (win.w, win.h) != (desktop.W, desktop.H) and win.h < 200 and win.w > 400)
    rec.win = bar_win
    rec.press("AddToEditor", window="scrolling-bar")
    editor = app.wait_window(lambda win: "bluesnap editor" in win.name)
    rec.win = editor
    rec.pause(800)
    for _ in range(6):
        run("xdotool", "mousemove", editor.x + editor.w // 2, editor.y + editor.h // 2)
        run("xdotool", "click", "5")
        rec.pause(160)
    rec.pause(1200)
    rec.save(crop=(0, 0, desktop.W, desktop.H), width=1000)
    app.close()


def to_text(layout):
    app, rec = scene("to-text", layout)
    pick(rec, desktop.TERMINAL, "To text copies the text in the selection")
    rec.press("ToText")
    rec.wait_until(lambda: app.logged("copied") or app.logged("characters"), timeout=60, every=250)
    text = subprocess.run(["xclip", "-o", "-selection", "clipboard"], capture_output=True, text=True).stdout
    lines = [l for l in text.splitlines() if l.strip()]
    rec.caption(f"Copied {len(lines)} lines: “{lines[0][:28]}…”" if lines else "Copied")
    rec.frames[-1]["caption"] = rec.text
    rec.pause(2000)
    x, y, w, h = desktop.TERMINAL
    rec.save(crop=(x - 80, y - 60, w + 160, h + 220), width=900)
    app.close()


def composition_editor(layout):
    app, rec = scene("composition-editor", layout)
    pick(rec, desktop.CHAT, "Capture with annotations, then send to the Editor")
    card = layout.spots["line:Use the company card: 4539 1488 0343 6467,"]
    rec.press("Tool(Rect)")
    rec.drag((card[0] - 14, card[1] - 10), (card[0] + card[2] + 14, card[1] + 80), 650)
    rec.press("AddToEditor")
    editor = app.wait_window(lambda win: "bluesnap editor" in win.name)
    rec.switch_window(editor)
    rec.cursor("arrow")
    rec.pause(600)

    rec.caption("Add another capture straight into the same canvas")
    existing_ids = {app.overlay.id, editor.id}
    rec.press("AddImage", window="editor")
    overlay2 = app.wait_window(lambda win: (win.w, win.h) == (desktop.W, desktop.H) and win.id not in existing_ids)
    rec.switch_window(overlay2)
    rec.cursor("cross")
    rec.pause(350)
    pick(rec, desktop.TERMINAL)
    rec.press("Done")
    rec.switch_window(editor)
    rec.cursor("arrow")
    rec.pause(800)

    rec.caption("Drag to arrange and resize images freely")
    x1, y1, w1, h1 = rec.rect("image:1", window="editor")
    x0, y0, w0, h0 = rec.rect("image:0", window="editor")
    # Drag the second screenshot over the first and resize it cleanly inside the canvas.
    rec.drag((x1 + w1 * 0.5, y1 + h1 * 0.45), (x0 + w0 * 0.48, y0 + h0 * 0.54), 750)
    rec.pause(250)
    x1, y1, w1, h1 = rec.rect("image:1", window="editor")
    rec.drag((x1 + w1, y1 + h1), (x1 + w1 * 0.72, y1 + h1 * 0.72), 650)
    rec.pause(350)

    rec.caption("Reorder layers forward or backward")
    # Send behind both the red annotation and the first screenshot, then bring back on top.
    rec.press("style:layer:backward", window="editor")
    rec.pause(250)
    rec.press("style:layer:backward", window="editor")
    rec.pause(850)
    rec.press("style:layer:forward", window="editor")
    rec.pause(250)
    rec.press("style:layer:forward", window="editor")
    rec.pause(1300)
    rec.save(crop=(0, 0, desktop.W, desktop.H), width=1000)
    app.close()


def canvas_background(layout):
    app, rec = scene("canvas-background", layout)
    pick(rec, desktop.TERMINAL, "Open a capture in the Editor")
    rec.press("AddToEditor")
    editor = app.wait_window(lambda win: "bluesnap editor" in win.name)
    rec.switch_window(editor)
    rec.cursor("arrow")
    rec.pause(550)

    rec.caption("Drag any canvas edge or corner to expand the workspace")
    cx, cy, cw, ch = rec.rect("selection", window="editor")
    # Drag the right edge outward, then bottom-right corner outward.
    rec.drag((cx + cw, cy + ch * 0.5), (cx + cw + 220, cy + ch * 0.5), 700)
    rec.pause(250)
    cx, cy, cw, ch = rec.rect("selection", window="editor")
    rec.drag((cx + cw, cy + ch), (cx + cw + 90, cy + ch + 140), 700)
    rec.pause(350)

    rec.caption("Right-click the background to pick a color, type #HEX or set transparent")
    cx, cy, cw, ch = rec.rect("selection", window="editor")
    exposed = (cx + cw - 90, cy + ch - 60)
    rec.right_click(exposed, 450)
    rec.pause(350)
    rec.press("bg:Soft blue (#DBEAFE)", window="editor")
    rec.pause(700)

    rec.right_click(exposed, 450)
    rec.pause(300)
    rec.press("bg:hex", window="editor")
    rec.key("ctrl+a", 150)
    rec.type("#1E293B", 85)
    rec.key("Return", 450)
    rec.pause(700)

    rec.right_click(exposed, 450)
    rec.pause(300)
    rec.press("bg:Transparent", window="editor")
    rec.pause(1100)
    rec.save(crop=(editor.x, editor.y, editor.w, editor.h), width=960)
    app.close()


def backgrounds(layout):
    app, rec = scene("backgrounds", layout)
    pick(rec, desktop.CHAT, "Frame captures with Background & Wallpaper in the Editor")
    rec.press("AddToEditor")
    editor = app.wait_window(lambda win: "bluesnap editor" in win.name)
    rec.switch_window(editor)
    editor = rec.resize_move_window(editor, 140, 70, 2280, 1300)
    rec.cursor("arrow")
    rec.pause(500)

    rec.caption("Open the Background sidebar (B) for gradients & wallpapers")
    rec.press("Background", window="editor")
    rec.rect("preset:grad_01_azure_lavender", window="bg-panel")
    rec.pause(450)

    rec.press("preset:grad_01_azure_lavender", window="bg-panel")
    rec.pause(650)
    rec.press("preset:grad_06_sunset_peach", window="bg-panel")
    rec.pause(600)
    rec.press("toggle-more", window="bg-panel")
    rec.pause(450)
    rec.press("preset:grad_13_iridescent_silk", window="bg-panel")
    rec.pause(650)
    rec.press("toggle-more", window="bg-panel")
    rec.pause(350)

    rec.caption("Studio wallpapers & blurred presets, or add your own (+)")
    rec.press("preset:wall_01_blue_dunes", window="bg-panel")
    rec.pause(700)
    rec.press("preset:wall_06_chromatic_glass", window="bg-panel")
    rec.pause(650)
    rec.press("preset:blur_01_blue_mist", window="bg-panel")
    rec.pause(650)
    rec.press("preset:grad_01_azure_lavender", window="bg-panel")
    rec.pause(450)

    rec.caption("Adjust Padding, Corners and Shadow live")
    sbx, sby, sbw, sbh = rec.rect("bg-sidebar", window="editor")
    # Scroll the sidebar down if sliders sit near/below the bottom edge.
    _, _, _, _ = rec.rect("slider:Shadow", window="bg-panel")
    srx, sry, srw, srh = rec.rect("slider:Shadow", window="bg-panel")
    if sry + srh > sby + sbh - 16:
        rec.scroll((sbx + sbw * 0.5, sby + sbh * 0.5), ticks=7, button="5", per_tick=80)
        rec.pause(250)

    px_, py_, pw_, ph_ = rec.rect("slider:Padding", window="bg-panel")
    rec.drag((px_ + pw_ * 0.35, py_ + ph_ / 2), (px_ + pw_ * 0.78, py_ + ph_ / 2), 700)
    rec.pause(300)
    crx, cry, crw, crh = rec.rect("slider:Corners", window="bg-panel")
    rec.drag((crx + crw * 0.38, cry + crh / 2), (crx + crw * 0.85, cry + crh / 2), 650)
    rec.pause(300)
    shx, shy, shw, shh = rec.rect("slider:Shadow", window="bg-panel")
    rec.drag((shx + shw * 0.45, shy + shh / 2), (shx + shw * 0.92, shy + shh / 2), 650)
    rec.pause(1400)
    rec.save(crop=(editor.x, editor.y, editor.w, editor.h), width=1000)
    app.close()


def auto_extend(layout):
    app, rec = scene("auto-extend", layout)
    pick(rec, desktop.TERMINAL, "Open a capture and add an annotation")
    rec.press("AddToEditor")
    editor = app.wait_window(lambda win: "bluesnap editor" in win.name)
    rec.switch_window(editor)
    editor = rec.resize_move_window(editor, 220, 120, 2120, 1180)
    rec.cursor("arrow")
    rec.pause(450)

    cx, cy, cw, ch = rec.rect("selection", window="editor")
    rec.press("Tool(Text)", window="editor")
    rec.press("style:text-style", window="editor")
    rec.press("menu:RoundedBoxed", window="editor")
    rec.cursor("cross")
    rec.click((cx + cw * 0.72, cy + ch * 0.38), 450)
    rec.type("All tests pass!", 80)
    rec.key("Escape", 350)

    rec.caption("Drag any element past the edge — the canvas auto-extends live")
    sx, sy, sw, sh = rec.rect("selected", window="editor")
    rec.press("Pointer", window="editor")
    rec.cursor("arrow")
    target = (cx + cw + 190, cy + ch + 90)
    rec.drag((sx + sw * 0.5, sy + sh * 0.5), target, 950)
    rec.pause(700)

    rec.caption("Connect it with an arrow — then drag bounds back manually if you want")
    sx, sy, sw, sh = rec.rect("selected", window="editor")
    rec.press("Tool(Arrow)", window="editor")
    rec.press("style:arrow-style:Curved", window="editor")
    rec.cursor("cross")
    rec.drag((sx - 12, sy + sh * 0.5), (cx + cw * 0.36, cy + ch * 0.85), 750)
    rec.pause(500)

    rec.press("Pointer", window="editor")
    rec.cursor("arrow")
    rec.key("Escape", 250)
    cx2, cy2, cw2, ch2 = rec.rect("selection", window="editor")
    rec.drag((cx2 + cw2, cy2 + ch2 * 0.5), (cx2 + cw2 - 140, cy2 + ch2 * 0.5), 700)
    rec.pause(600)
    rec.key("ctrl+z", 650)
    rec.pause(1200)
    rec.save(crop=(editor.x, editor.y, editor.w, editor.h), width=960)
    app.close()


def multi_select(layout):
    app, rec = scene("multi-select", layout)
    pick(rec, desktop.DOCS, "Multi-select, Cut & multiple Editor windows")
    rec.press("AddToEditor")
    editor1 = app.wait_window(lambda win: "bluesnap editor" in win.name)
    rec.switch_window(editor1)
    editor1 = rec.resize_move_window(editor1, 40, 50, 1480, 1080)
    rec.cursor("arrow")
    rec.pause(450)

    cx, cy, cw, ch = rec.rect("selection", window="editor")
    rec.press("Tool(Rect)", window="editor")
    rec.cursor("cross")
    rec.drag((cx + cw * 0.08, cy + ch * 0.24), (cx + cw * 0.50, cy + ch * 0.44), 550)
    rec.press("Tool(Arrow)", window="editor")
    rec.press("style:color:3", window="editor")
    rec.cursor("cross")
    rec.drag((cx + cw * 0.72, cy + ch * 0.26), (cx + cw * 0.52, cy + ch * 0.34), 550)
    rec.press("Tool(Text)", window="editor")
    rec.press("style:text-style", window="editor")
    rec.press("menu:RoundedBoxed", window="editor")
    rec.cursor("cross")
    rec.click((cx + cw * 0.66, cy + ch * 0.16), 400)
    rec.type("v0.3", 80)
    rec.key("Escape", 300)
    tx, ty, tw, th = rec.rect("selected", window="editor")

    rec.caption("Pointer (V) + Shift-drag to multi-select annotations")
    rec.press("Pointer", window="editor")
    rec.cursor("arrow")
    rec.shift_drag((cx + cw * 0.03, cy + ch * 0.05), (cx + cw * 0.96, cy + ch * 0.54), 850)
    rec.pause(550)

    rec.caption("Move the selection together, then Cut (Ctrl/Cmd+X)")
    rec.drag((tx + tw * 0.5, ty + th * 0.5), (tx + tw * 0.5, ty + th * 0.5 + ch * 0.34), 750)
    rec.pause(550)
    rec.press("style:selection:cut", window="editor")
    rec.pause(600)

    rec.caption("Open a second Editor window (Ctrl/Cmd+N) and paste")
    known_ids = {app.overlay.id, editor1.id}
    rec.key("ctrl+n", 400)
    editor2 = app.wait_window(lambda win: "bluesnap editor" in win.name and win.id not in known_ids)
    rec.switch_window(editor2)
    editor2 = rec.resize_move_window(editor2, 1040, 270, 1480, 1080)
    rec.cursor("arrow")
    rec.pause(450)
    rec.key("ctrl+v", 700)
    rec.pause(1500)
    rec.save(crop=(0, 0, desktop.W, desktop.H), width=1000)
    app.close()


def copy_paste(layout):
    app, rec = scene("copy-paste", layout)
    pick(rec, desktop.DOCS, "Copy & paste live annotations in the Editor")
    rec.press("AddToEditor")
    editor = app.wait_window(lambda win: "bluesnap editor" in win.name)
    rec.switch_window(editor)
    rec.cursor("arrow")
    rec.pause(550)

    rec.caption("Create an annotation, then Ctrl/Cmd+C and Ctrl/Cmd+V")
    cx, cy, cw, ch = rec.rect("selection", window="editor")
    rec.press("Tool(Text)", window="editor")
    rec.press("style:text-style", window="editor")
    rec.press("menu:RoundedBoxed", window="editor")
    rec.cursor("cross")
    rec.click((cx + cw * 0.66, cy + ch * 0.28), 450)
    rec.type("NEW", 90)
    # Escape commits the text while keeping the annotation selected.
    rec.key("Escape", 350)
    rec.cursor("arrow")
    rec.key("ctrl+c", 550)
    rec.key("ctrl+v", 650)

    rec.caption("Pasted annotations stay live: move or restyle them")
    sx, sy, sw, sh = rec.rect("selected", window="editor")
    rec.drag((sx + sw * 0.5, sy + sh * 0.5), (cx + cw * 0.66, cy + ch * 0.50), 650)
    rec.press("style:color:3", window="editor")
    rec.pause(550)

    rec.caption("Paste text or images from any app straight onto the canvas")
    subprocess.run(
        ["xclip", "-selection", "clipboard", "-i"],
        input="Pasted from clipboard",
        text=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=True,
    )
    time.sleep(0.15)
    # Clear active tool & selection so Ctrl+V pastes fresh clipboard text onto the canvas.
    rec.key("Escape", 250)
    rec.key("Escape", 250)
    rec.key("ctrl+v", 700)
    sx, sy, sw, sh = rec.rect("selected", window="editor")
    rec.drag((sx + sw * 0.5, sy + sh * 0.5), (cx + cw * 0.60, cy + ch * 0.72), 650)
    rec.pause(1300)
    rec.save(crop=(editor.x, editor.y, editor.w, editor.h), width=960)
    app.close()


ALL = {
    "full-screen": full_screen,
    "recording-setup": recording_setup,
    "recording-controls": recording_controls,
    "trim-and-edit": trim_and_edit,
    "pick-window": pick_window,
    "select-region": select_region,
    "loupe": loupe,
    "shapes": shapes,
    "text-styles": text_styles,
    "highlighter": highlighter,
    "counter": counter,
    "spotlight": spotlight,
    "redact": redact,
    "auto-redact": auto_redact,
    "scrolling": scrolling,
    "to-text": to_text,
    "composition-editor": composition_editor,
    "backgrounds": backgrounds,
    "canvas-background": canvas_background,
    "auto-extend": auto_extend,
    "copy-paste": copy_paste,
    "multi-select": multi_select,
}
