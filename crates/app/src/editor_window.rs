//! Multi-image Composition Editor window manager:
//! - supports multiple simultaneous Composition Editor windows,
//! - creates a fresh empty Editor window on demand (shortcut or tray),
//! - appends captured slices into the requesting / most recently active Editor,
//! - temporarily hides the requesting Editor while capturing a new screenshot (`Add image`),
//! - opens `.bs` BSON compositions and raster image files from disk.

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use bluesnap_core::pixels::pixmap_from_straight_rgba;
use bluesnap_core::{Composition, Editor};
use bluesnap_platform::{Platform, WindowRef};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, DisplayId, PathPromptOptions, TitlebarOptions, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, point, px, size,
};

use crate::{AppState, EditorEntry, run_mode};
use crate::canvas_view::CanvasView;
use crate::capture::{self, CaptureMode, CapturedSlice};
use crate::toast::{self, Toast};

/// Extra window chrome around the initial canvas (toolbar + workspace margins).
const CHROME: (f32, f32) = (96.0, 148.0);
const MIN_WIN: (f32, f32) = (740.0, 460.0);
const DEFAULT_EMPTY_CANVAS: (u32, u32) = (1200, 800);
const CASCADE_STEP: f32 = 28.0;

/// Adds `slice` to the requesting hidden Editor (during `"Add image"`), or the
/// most recently active open Editor, or opens a new Editor window sized to `slice`.
pub fn add_slice(slice: CapturedSlice, cx: &mut App) {
    let hidden_target = hidden_editor(cx);
    let target = hidden_target.or_else(|| active_editor(cx));
    let was_hidden = hidden_target.is_some();
    let CapturedSlice { image, scale, shapes, display } = slice;
    let mut pending = Some((image, shapes));
    if let Some(existing) = target {
        let updated = existing.update(cx, |view, window, cx| {
            if let Some((image, shapes)) = pending.take() {
                view.append_slice(image, scale, shapes, window, cx);
            }
            if !was_hidden {
                window.focus(view.focus_handle(), cx);
                window.activate_window();
            }
        });
        if updated.is_ok() {
            reveal_or_activate(existing, was_hidden, cx);
            return;
        }
    }
    cx.global_mut::<AppState>().hidden_editor = None;
    if let Some((image, shapes)) = pending {
        let opened = Composition::from_capture(image, scale, shapes)
            .map_err(anyhow::Error::from)
            .and_then(|comp| open_window_with(comp, display, "bluesnap editor", cx));
        if let Err(e) = opened {
            log::error!("could not open editor window: {e:#}");
        }
    }
}

/// Always opens a brand-new, clean, empty Composition Editor window.
pub fn open_new_empty(cx: &mut App) {
    let scale = cx
        .primary_display()
        .and_then(|_| bluesnap_platform::native().notification_area().ok().map(|(d, _)| d.scale_factor))
        .unwrap_or(1.0);
    let opened = Composition::new_empty(
        (DEFAULT_EMPTY_CANVAS.0 as f32 * scale).round() as u32,
        (DEFAULT_EMPTY_CANVAS.1 as f32 * scale).round() as u32,
        scale,
    )
    .map_err(anyhow::Error::from)
    .and_then(|comp| open_window_with(comp, None, "bluesnap editor", cx));
    if let Err(e) = opened {
        log::error!("could not open editor window: {e:#}");
    }
}

/// Loads a `.bs` composition (or raster image file) from `path` into the Editor.
///
/// - `.bs` files replace `target` only when `target` is a clean empty editor;
///   otherwise they open in a new Editor window so existing work isn't lost.
/// - Raster images append into `target` (or the active editor if `target` is
///   `None` and one is open), or open in a new Editor window.
pub fn open_file(path: &Path, target: Option<WindowHandle<CanvasView>>, cx: &mut App) -> anyhow::Result<()> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    let title = match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => format!("bluesnap editor — {name}"),
        None => "bluesnap editor".to_string(),
    };

    if ext == "bs" {
        let comp = bluesnap_core::format::load_bs(path).with_context(|| format!("reading {}", path.display()))?;
        return show_composition(comp, &title, target, cx);
    }

    // Try `.bs` first if extensionless, else decode as a raster image and append/open.
    if ext.is_empty()
        && let Ok(comp) = bluesnap_core::format::load_bs(path)
    {
        return show_composition(comp, &title, target, cx);
    }

    let dyn_img = image::open(path).with_context(|| format!("opening image {}", path.display()))?;
    bluesnap_core::composition::check_canvas_size(dyn_img.width(), dyn_img.height())?;
    let rgba = dyn_img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let pixmap = pixmap_from_straight_rgba(w, h, rgba.into_raw()).context("invalid image dimensions")?;

    let dest = target.filter(|h| is_live(*h, cx)).or_else(|| active_editor(cx));
    let is_hidden_dest = dest.is_some() && dest == cx.global::<AppState>().hidden_editor;
    let mut pending = Some(pixmap);
    if let Some(existing) = dest {
        let ok = existing
            .update(cx, |view, window, cx| {
                let scale = view.editor().scale();
                if let Some(img) = pending.take() {
                    view.append_slice(img, scale, Vec::new(), window, cx);
                }
                if !is_hidden_dest {
                    window.focus(view.focus_handle(), cx);
                    window.activate_window();
                }
            })
            .is_ok();
        if ok {
            reveal_or_activate(existing, is_hidden_dest, cx);
            return Ok(());
        }
    }
    if let Some(pixmap) = pending {
        let comp = Composition::from_slice(pixmap, 1.0, Vec::new())?;
        return open_window_with(comp, None, &title, cx);
    }
    Ok(())
}

/// Prompts the user to pick a `.bs` (or image) file and opens it in the Editor.
pub fn prompt_open_file(
    bs_only: bool,
    target: Option<WindowHandle<CanvasView>>,
    owner: Option<WindowRef>,
    cx: &mut App,
) {
    let dir = cx.global::<AppState>().config.save_dir();
    cx.activate(true);
    run_mode::begin_job(cx);
    let platform = bluesnap_platform::native();
    cx.spawn(async move |cx| {
        async {
            // Run `open_dialog` outside `cx.update` so `RefCell<App>` is NOT borrowed
            // while the OS modal file dialog runs its message loop.
            let native_choice = platform.open_dialog(owner, &dir, bs_only);

            let picked = match native_choice {
                Ok(Some(res)) => res,
                Ok(None) => {
                    let rx = cx.update(|cx| {
                        cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some(if bs_only { "Open .bs File".into() } else { "Open .bs or Image".into() }),
                        })
                    });
                    match rx.await {
                        Ok(Ok(Some(mut paths))) => paths.pop(),
                        _ => None,
                    }
                }
                Err(e) => {
                    log::error!("open dialog failed: {e:#}");
                    None
                }
            };

            let Some(path) = picked else { return };
            cx.update(|cx| {
                if let Err(e) = open_file(&path, target, cx) {
                    log::error!("could not open {}: {e:#}", path.display());
                    let toast_target = target.filter(|h| is_live(*h, cx)).or_else(|| active_editor(cx));
                    if let Some(ed) = toast_target {
                        ed.update(cx, |view, window, cx| {
                            view.show_toast(
                                Toast::new(toast::Kind::Error, "Could not open file").detail(format!("{e:#}")),
                                window,
                                cx,
                            );
                        })
                        .ok();
                    } else {
                        crate::show_error(format!("Could not open {}:\n\n{e:#}", path.display()), cx);
                    }
                }
            });
        }
        .await;
        cx.update(run_mode::end_job);
    })
    .detach();
}

/// Prompts the user to pick a custom local image file to use as the Editor's
/// canvas wallpaper backdrop.
pub fn prompt_custom_wallpaper(
    target: WindowHandle<CanvasView>,
    owner: Option<WindowRef>,
    cx: &mut App,
) {
    let dir = cx.global::<AppState>().config.save_dir();
    cx.activate(true);
    run_mode::begin_job(cx);
    let platform = bluesnap_platform::native();
    cx.spawn(async move |cx| {
        async {
            let native_choice = platform.open_dialog(owner, &dir, false);
            let picked = match native_choice {
                Ok(Some(res)) => res,
                Ok(None) => {
                    let rx = cx.update(|cx| {
                        cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("Choose Wallpaper Image".into()),
                        })
                    });
                    match rx.await {
                        Ok(Ok(Some(mut paths))) => paths.pop(),
                        _ => None,
                    }
                }
                Err(e) => {
                    log::error!("wallpaper dialog failed: {e:#}");
                    None
                }
            };
            let Some(path) = picked else { return };
            let loaded = cx
                .background_executor()
                .spawn(async move { crate::background_panel::load_custom_wallpaper(&path) })
                .await;
            cx.update(|cx| {
                if !is_live(target, cx) {
                    return;
                }
                let _ = target.update(cx, |view, window, cx| match loaded {
                    Ok(asset) => {
                        view.editor_mut().set_backdrop_image(asset, None);
                        cx.notify();
                    }
                    Err(e) => {
                        log::error!("could not load custom wallpaper: {e:#}");
                        view.show_toast(
                            Toast::new(toast::Kind::Error, "Could not load wallpaper").detail(format!("{e:#}")),
                            window,
                            cx,
                        );
                    }
                });
            });
        }
        .await;
        cx.update(run_mode::end_job);
    })
    .detach();
}

/// Hides the requesting Editor window temporarily and triggers a
/// `CaptureMode::ForEditor` capture so the user can add another screenshot
/// without capturing that Editor.
pub fn request_add_image(target: WindowHandle<CanvasView>, cx: &mut App) {
    let win_ref = editor_ref_for(target, cx);
    let platform = bluesnap_platform::native();
    cx.spawn(async move |cx| {
        // Let mouse-up / input capture release finish before hiding the window.
        cx.background_executor().timer(Duration::from_millis(16)).await;
        // Run `set_window_visible` outside `cx.update` so Win32/AppKit activation
        // callbacks never re-enter GPUI while `RefCell<App>` is borrowed.
        if let Some(win_ref) = win_ref {
            if let Err(e) = platform.set_window_visible(win_ref, false) {
                log::warn!("could not hide editor window before capture: {e:#}");
            } else {
                cx.update(|cx| cx.global_mut::<AppState>().hidden_editor = Some(target));
            }
        }
        // Let WindowServer / DWM finish any remaining frame flip before grabbing pixels.
        cx.background_executor().timer(Duration::from_millis(30)).await;
        cx.update(|cx| capture::start_with_mode(CaptureMode::ForEditor, cx));
    })
    .detach();
}

/// Unhides and focuses the Editor window hidden for an `"Add image"` capture.
pub fn restore_if_hidden(cx: &mut App) {
    let Some(handle) = cx.global_mut::<AppState>().hidden_editor.take() else {
        return;
    };
    let win_ref = editor_ref_for(handle, cx);
    let live = is_live(handle, cx);
    let platform = bluesnap_platform::native();
    cx.spawn(async move |cx| {
        // Run `set_window_visible(true)` outside `cx.update` so Win32 `WM_SHOWWINDOW`
        // (`draw_window` -> `on_request_frame`) can borrow `App` cleanly.
        if let Some(win_ref) = win_ref
            && let Err(e) = platform.set_window_visible(win_ref, true)
        {
            log::warn!("could not restore editor window: {e:#}");
        }
        if live {
            cx.update(|cx| {
                handle
                    .update(cx, |view, window, cx| {
                        window.focus(view.focus_handle(), cx);
                        window.activate_window();
                    })
                    .ok();
                mark_active(handle.into(), cx);
                cx.activate(true);
            });
        }
    })
    .detach();
}

/// Native window handle of the hidden `"Add image"` Editor window, if any.
pub fn hidden_editor_ref(cx: &mut App) -> Option<WindowRef> {
    let handle = hidden_editor(cx)?;
    editor_ref_for(handle, cx)
}

/// Native window handle of the most recently active open Editor window, if any.
pub fn active_editor_ref(cx: &mut App) -> Option<WindowRef> {
    let handle = active_editor(cx)?;
    editor_ref_for(handle, cx)
}

/// Moves `handle` to the top of the editor recency list when it receives focus.
pub fn mark_active(handle: AnyWindowHandle, cx: &mut App) {
    if cx.try_global::<AppState>().is_none() {
        return;
    }
    let state = cx.global_mut::<AppState>();
    if let Some(pos) = state.editors.iter().position(|e| AnyWindowHandle::from(e.handle) == handle) {
        let entry = state.editors.remove(pos);
        state.editors.push(entry);
    }
}

/// Removes a closed Editor window from tracking without affecting other open editors.
pub fn unregister(handle: AnyWindowHandle, cx: &mut App) {
    if cx.try_global::<AppState>().is_none() {
        return;
    }
    let state = cx.global_mut::<AppState>();
    state.editors.retain(|e| AnyWindowHandle::from(e.handle) != handle);
    if state.hidden_editor.is_some_and(|h| AnyWindowHandle::from(h) == handle) {
        state.hidden_editor = None;
    }
}

fn reveal_or_activate(handle: WindowHandle<CanvasView>, was_hidden: bool, cx: &mut App) {
    if was_hidden {
        restore_if_hidden(cx);
    } else {
        mark_active(handle.into(), cx);
        cx.activate(true);
    }
}

fn show_composition(
    comp: Composition,
    title: &str,
    target: Option<WindowHandle<CanvasView>>,
    cx: &mut App,
) -> anyhow::Result<()> {
    // Reuse `target` only if it is an empty clean editor; otherwise open a fresh
    // window so existing editor sessions stay intact alongside the newly opened file.
    if let Some(existing) = target.filter(|h| is_live(*h, cx)) {
        let is_empty = existing.read_with(cx, |view, _| view.editor().elements().is_empty()).unwrap_or(false);
        if is_empty {
            let is_hidden = cx.global::<AppState>().hidden_editor == Some(existing);
            let title_owned = title.to_string();
            let mut pending = Some(comp);
            if existing
                .update(cx, |view, window, cx| {
                    if let Some(c) = pending.take() {
                        view.replace_composition(c, window, cx);
                    }
                    window.set_window_title(&title_owned);
                    if !is_hidden {
                        window.focus(view.focus_handle(), cx);
                        window.activate_window();
                    }
                })
                .is_ok()
            {
                reveal_or_activate(existing, is_hidden, cx);
                return Ok(());
            }
            if let Some(comp) = pending {
                return open_window_with(comp, None, title, cx);
            }
            return Ok(());
        }
    }
    open_window_with(comp, None, title, cx)
}

fn prune_dead(cx: &mut App) {
    let live_windows = cx.windows();
    let state = cx.global_mut::<AppState>();
    state.editors.retain(|e| live_windows.contains(&AnyWindowHandle::from(e.handle)));
    if let Some(hidden) = state.hidden_editor
        && !live_windows.contains(&AnyWindowHandle::from(hidden))
    {
        state.hidden_editor = None;
    }
}

fn is_live(handle: WindowHandle<CanvasView>, cx: &App) -> bool {
    cx.windows().contains(&AnyWindowHandle::from(handle))
}

fn hidden_editor(cx: &mut App) -> Option<WindowHandle<CanvasView>> {
    prune_dead(cx);
    cx.global::<AppState>().hidden_editor
}

fn active_editor(cx: &mut App) -> Option<WindowHandle<CanvasView>> {
    prune_dead(cx);
    cx.global::<AppState>().editors.last().map(|e| e.handle)
}

fn editor_ref_for(handle: WindowHandle<CanvasView>, cx: &App) -> Option<WindowRef> {
    cx.global::<AppState>()
        .editors
        .iter()
        .find(|e| e.handle == handle)
        .and_then(|e| e.win_ref)
}

fn open_window_with(comp: Composition, display: Option<DisplayId>, title: &str, cx: &mut App) -> anyhow::Result<()> {
    prune_dead(cx);
    let existing_count = cx.global::<AppState>().editors.len();
    let (width, height, scale) = (comp.width, comp.height, comp.scale);
    let fonts = cx.global::<AppState>().fonts.clone();
    let editor = Editor::from_composition(comp, fonts);

    let screen_bounds = display
        .and_then(|id| cx.displays().into_iter().find(|d| d.id() == id))
        .or_else(|| cx.primary_display())
        .map(|d| d.bounds())
        .context("no display")?;
    let screen = screen_bounds.size;
    let (max_w, max_h) = (f32::from(screen.width) * 0.88, f32::from(screen.height) * 0.88);
    let w = (width as f32 / scale + CHROME.0).clamp(MIN_WIN.0, max_w.max(MIN_WIN.0));
    let h = (height as f32 / scale + CHROME.1).clamp(MIN_WIN.1, max_h.max(MIN_WIN.1));

    let mut bounds = Bounds::centered(display, size(px(w), px(h)), cx);
    if existing_count > 0 {
        let step = ((existing_count % 8) as f32) * CASCADE_STEP;
        let max_x = f32::from(screen_bounds.origin.x + screen.width) - w - 12.0;
        let max_y = f32::from(screen_bounds.origin.y + screen.height) - h - 12.0;
        let min_x = f32::from(screen_bounds.origin.x) + 12.0;
        let min_y = f32::from(screen_bounds.origin.y) + 12.0;
        bounds.origin = point(
            px((f32::from(bounds.origin.x) + step).clamp(min_x, max_x.max(min_x))),
            px((f32::from(bounds.origin.y) + step).clamp(min_y, max_y.max(min_y))),
        );
    }

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions { title: Some(title.to_string().into()), ..Default::default() }),
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_resizable: true,
        display_id: display,
        window_min_size: Some(size(px(MIN_WIN.0), px(MIN_WIN.1))),
        ..Default::default()
    };
    let handle = cx.open_window(options, |window, cx| cx.new(|cx| CanvasView::new_editor(editor, window, cx)))?;
    let win_ref = handle.update(cx, |view, window, cx| {
        window.focus(view.focus_handle(), cx);
        window.activate_window();
        let window_ref = bluesnap_platform::window_ref(window).ok();
        if let Some(window_ref) = window_ref {
            bluesnap_platform::native().present_as_srgb(window_ref);
        }
        window_ref
    })?;
    let count = {
        let state = cx.global_mut::<AppState>();
        state.editors.push(EditorEntry { handle, win_ref });
        state.editors.len()
    };
    cx.activate(true);
    log::info!("opened editor window #{count} ({width}x{height})");
    Ok(())
}
