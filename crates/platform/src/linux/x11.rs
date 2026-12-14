//! One X connection per live selection. The server releases any Composite
//! redirection and named pixmap as soon as the last selection owner goes away.
use std::sync::Mutex;

use anyhow::{Context, Result, bail, ensure};
use raw_window_handle::RawWindowHandle;
use x11rb::connection::Connection;
use x11rb::protocol::{composite, randr, shape, xproto::*};
use x11rb::rust_connection::RustConnection;

use crate::{CapturedWindow, DisplayInfo, Image, NativeRect, PixelRect, WindowRef, recording};

pub(crate) struct Desktop {
    conn: RustConnection,
    index: usize,
    root: u32,
    isolated: Mutex<Option<(Window, Pixmap)>>,
}

fn xid(handle: WindowRef) -> Result<u32> {
    match handle.0 {
        RawWindowHandle::Xcb(h) => Ok(h.window.get()),
        RawWindowHandle::Xlib(h) => Ok(h.window.try_into()?),
        _ => bail!("Expected an X11 window"),
    }
}

pub(super) fn full(display: &DisplayInfo) -> PixelRect {
    PixelRect { x: 0, y: 0, width: display.bounds.width as i32, height: display.bounds.height as i32 }
}

impl Desktop {
    pub(super) fn connect() -> Result<Self> {
        let (conn, index) = x11rb::connect(None).context("Cannot connect to the X server")?;
        Self::from_connection(conn, index)
    }

    fn from_connection(conn: RustConnection, index: usize) -> Result<Self> {
        let setup = conn.setup();
        let screen = &setup.roots[index];
        let root = screen.root;
        let visual = screen
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == screen.root_visual)
            .context("Unknown X11 visual")?;
        ensure!(
            setup.image_byte_order == ImageOrder::LSB_FIRST
                && (visual.red_mask, visual.green_mask, visual.blue_mask) == (0xff0000, 0xff00, 0xff)
                && setup.pixmap_formats.iter().any(|p| p.depth == screen.root_depth && p.bits_per_pixel == 32),
            "BlueSnap needs a 24-bit or 32-bit TrueColor X display"
        );
        Ok(Self { conn, index, root, isolated: Mutex::new(None) })
    }

    pub(super) fn display(&self) -> Result<DisplayInfo> {
        let c = &self.conn;
        let p = c.query_pointer(self.root)?.reply()?;
        let screen = c.get_geometry(self.root)?.reply()?;
        let mut bounds = NativeRect { x: 0., y: 0., width: screen.width.into(), height: screen.height.into() };
        let mut dpi = None;
        if let Ok(cookie) = randr::get_monitors(c, self.root, true)
            && let Ok(monitors) = cookie.reply()
        {
            for m in monitors.monitors {
                let (x, y) = (i32::from(p.root_x) - i32::from(m.x), i32::from(p.root_y) - i32::from(m.y));
                if (0..i32::from(m.width)).contains(&x) && (0..i32::from(m.height)).contains(&y) {
                    bounds =
                        NativeRect { x: m.x.into(), y: m.y.into(), width: m.width.into(), height: m.height.into() };
                    if m.width_in_millimeters > 0 && m.height_in_millimeters > 0 {
                        let pixels = m.width as f32 * m.height as f32;
                        let mm = m.width_in_millimeters as f32 * m.height_in_millimeters as f32;
                        dpi = Some(((pixels / mm).sqrt() * 25.4 / 8.).round().max(12.) / 12.);
                    }
                    break;
                }
            }
        }
        let scale = std::env::var("GPUI_X11_SCALE_FACTOR")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .or_else(|| {
                x11rb::resource_manager::new_from_default(c)
                    .ok()?
                    .get_value::<f32>("Xft.dpi", "Xft.dpi")
                    .ok()
                    .flatten()
                    .map(|v| v / 96.)
            })
            .or(dpi)
            .filter(|v| v.is_finite() && *v > 0.)
            .unwrap_or(1.);
        Ok(DisplayInfo::new(self.index as u64, bounds, scale))
    }

    fn pixels(&self, drawable: Drawable, x: i32, y: i32, rect: PixelRect) -> Result<Image> {
        let (w, h) = (u16::try_from(rect.width)?, u16::try_from(rect.height)?);
        ensure!(w > 0 && h > 0, "Empty X11 capture");
        let reply = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, drawable, x.try_into()?, y.try_into()?, w, h, u32::MAX)?
            .reply()
            .context("Could not read the selected X11 pixels")?;
        ensure!(
            matches!(reply.depth, 24 | 32) && reply.data.len() == usize::from(w) * usize::from(h) * 4,
            "Unsupported X11 image format"
        );
        Ok(Image { width: w.into(), height: h.into(), bgrx: reply.data })
    }

    pub(super) fn screen(&self, display: &DisplayInfo, r: PixelRect) -> Result<Image> {
        let bounds = display.bounds;
        ensure!(
            r.x >= 0
                && r.y >= 0
                && r.x.saturating_add(r.width) <= bounds.width as i32
                && r.y.saturating_add(r.height) <= bounds.height as i32,
            "Selection outside the display"
        );
        self.pixels(self.root, r.x + bounds.x as i32, r.y + bounds.y as i32, r)
    }

    fn geometry(&self, display: &DisplayInfo, id: Window) -> Result<PixelRect> {
        let c = &self.conn;
        let attr = c.get_window_attributes(id)?;
        let geo = c.get_geometry(id)?;
        let at = c.translate_coordinates(id, self.root, 0, 0)?;
        let attr = attr.reply()?;
        ensure!(
            attr.map_state == MapState::VIEWABLE && attr.class == WindowClass::INPUT_OUTPUT,
            "Window is no longer visible"
        );
        let (g, p) = (geo.reply()?, at.reply()?);
        Ok(PixelRect {
            x: p.dst_x as i32 - display.bounds.x as i32,
            y: p.dst_y as i32 - display.bounds.y as i32,
            width: g.width.into(),
            height: g.height.into(),
        })
    }

    fn stacking(&self) -> Result<Vec<Window>> {
        let c = &self.conn;
        let prop = c.intern_atom(true, b"_NET_CLIENT_LIST_STACKING")?.reply()?.atom;
        if prop != 0 {
            let list = c.get_property(false, self.root, prop, AtomEnum::WINDOW, 0, 65536)?.reply()?;
            if let Some(ids) = list.value32() {
                return Ok(ids.collect());
            }
        }
        Ok(c.query_tree(self.root)?.reply()?.children)
    }

    pub(super) fn windows(&self, display: &DisplayInfo) -> Vec<CapturedWindow> {
        let (w, h) = (display.bounds.width as i32, display.bounds.height as i32);
        self.stacking()
            .unwrap_or_default()
            .into_iter()
            .rev()
            .filter_map(|id| {
                let r = self.geometry(display, id).ok()?;
                (r.width > 1 && r.height > 1 && r.x < w && r.y < h && r.x + r.width > 0 && r.y + r.height > 0)
                    .then_some(CapturedWindow { bounds: r, corner_radius: 0., xid: Some(id) })
            })
            .collect()
    }

    pub(super) fn window(&self, display: &DisplayInfo, window: CapturedWindow) -> Result<(Image, PixelRect)> {
        let id = window.xid.context("No selected X11 window")?;
        let r = self.geometry(display, id).context("The selected window closed")?;
        ensure!((r.width, r.height) == (window.bounds.width, window.bounds.height), "The recorded window changed size");
        let mut active = self.isolated.lock().unwrap();
        let c = &self.conn;
        let pixmap = match *active {
            Some((source, pixmap)) if source == id => pixmap,
            Some(_) => bail!("The recorded window changed"),
            None => {
                composite::query_version(c, 0, 4)?
                    .reply()
                    .context("Window recording needs XComposite. Drag an area to record instead.")?;
                composite::redirect_window(c, id, composite::Redirect::AUTOMATIC)?.check()?;
                let pixmap = c.generate_id()?;
                composite::name_window_pixmap(c, id, pixmap)?.check().context("Cannot isolate the selected window")?;
                *active = Some((id, pixmap));
                pixmap
            }
        };
        Ok((self.pixels(pixmap, 0, 0, r)?, r))
    }

    pub(super) fn input(&self, display: &DisplayInfo) -> Result<recording::Input> {
        let p = self.conn.query_pointer(self.root)?.reply()?;
        Ok(recording::Input {
            pointer: Some((p.root_x as i32 - display.bounds.x as i32, p.root_y as i32 - display.bounds.y as i32)),
            pressed: p.mask.intersects(KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3),
        })
    }

    pub(super) fn place(
        &self,
        handle: WindowRef,
        display: &DisplayInfo,
        r: PixelRect,
        hole: Option<PixelRect>,
        focus: bool,
    ) -> Result<()> {
        let (id, c) = (xid(handle)?, &self.conn);
        let at = ConfigureWindowAux::new()
            .x(display.bounds.x as i32 + r.x)
            .y(display.bounds.y as i32 + r.y)
            .width(r.width as u32)
            .height(r.height as u32)
            .stack_mode(StackMode::ABOVE);
        c.configure_window(id, &at)?.check()?;
        if let Some(h) = hole {
            let hole = [Rectangle {
                x: h.x.try_into()?,
                y: h.y.try_into()?,
                width: h.width.try_into()?,
                height: h.height.try_into()?,
            }];
            shape::rectangles(c, shape::SO::SET, shape::SK::INPUT, ClipOrdering::UNSORTED, id, 0, 0, &[])?.check()?;
            shape::rectangles(c, shape::SO::SUBTRACT, shape::SK::BOUNDING, ClipOrdering::UNSORTED, id, 0, 0, &hole)?
                .check()?;
        }
        if focus {
            c.set_input_focus(InputFocus::POINTER_ROOT, id, x11rb::CURRENT_TIME)?.check()?;
        }
        Ok(())
    }
}

pub(super) fn visible(window: WindowRef, visible: bool) -> Result<()> {
    let (conn, _) = x11rb::connect(None)?;
    let id = xid(window)?;
    if visible {
        conn.map_window(id)?.check()?
    } else {
        conn.unmap_window(id)?.check()?
    }
    Ok(())
}

// Resolve the current X keycodes once, only when shortcut labels are enabled.
struct Keyboard {
    conn: RustConnection,
    codes: std::collections::HashMap<u32, u8>,
}

impl Keyboard {
    fn new() -> Result<Self> {
        let (conn, _) = x11rb::connect(None)?;
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let reply = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let mut codes = std::collections::HashMap::new();
        for (code, group) in (min..=max).zip(reply.keysyms.chunks(reply.keysyms_per_keycode as usize)) {
            for &sym in group.iter().take(2) {
                codes.entry(sym).or_insert(code);
            }
        }
        Ok(Self { conn, codes })
    }
    fn shortcut(&self) -> Option<String> {
        let keys = self.conn.query_keymap().ok()?.reply().ok()?.keys;
        let down =
            |sym: u16| self.codes.get(&u32::from(sym)).is_some_and(|&k| keys[k as usize / 8] & (1 << (k % 8)) != 0);
        recording::shortcut(
            &[
                (down(0xffe3) || down(0xffe4), "Ctrl"),
                (down(0xffe9) || down(0xffea), "Alt"),
                (down(0xffeb) || down(0xffec), "Super"),
                (down(0xffe1) || down(0xffe2), "Shift"),
            ],
            &std::array::from_fn(|i| b'a' as u16 + i as u16),
            &std::array::from_fn(|i| b'0' as u16 + i as u16),
            &[
                (0xff0d, "Enter"),
                (0xff09, "Tab"),
                (0xff1b, "Esc"),
                (0xff51, "Left"),
                (0xff53, "Right"),
                (0xff52, "Up"),
                (0xff54, "Down"),
                (0xff08, "Backspace"),
            ],
            down,
        )
    }
}

pub(super) fn shortcut() -> Option<String> {
    thread_local! {static KEYBOARD:Option<Keyboard>=Keyboard::new().ok();}
    KEYBOARD.with(|k| k.as_ref()?.shortcut())
}

#[test]
#[ignore = "needs Xvfb with XComposite"]
fn captured_window_follows_moves_and_ignores_covering_windows() -> Result<()> {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    // Always allocate a private display. Never read the developer's desktop.
    let mut server = Server(
        Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", "400x300x24", "-nolisten", "tcp"])
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut number = String::new();
    BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut number)?;
    let display = format!(":{}", number.trim().parse::<u16>()?);
    let (conn, index) = x11rb::connect(Some(&display))?;
    let desktop = Desktop::from_connection(conn, index)?;
    let c = &desktop.conn;
    let info = desktop.display()?;
    let show = |x, color| -> Result<Window> {
        let id = c.generate_id()?;
        c.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            id,
            desktop.root,
            x,
            30,
            120,
            80,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().background_pixel(color),
        )?
        .check()?;
        c.map_window(id)?.check()?;
        Ok(id)
    };
    let id = show(10, 0xff0000)?;
    let selected = desktop.windows(&info).into_iter().find(|w| w.xid == Some(id)).unwrap();
    let (image, bounds) = desktop.window(&info, selected)?;
    assert_eq!(bounds.x, 10);
    assert_eq!(&image.bgrx[..3], &[0, 0, 255]);
    c.configure_window(id, &ConfigureWindowAux::new().x(150))?.check()?;
    show(150, 0x0000ff)?;
    let (image, moved) = desktop.window(&info, selected)?;
    assert_eq!(moved.x, 150);
    assert_eq!(&desktop.screen(&info, moved)?.bgrx[..3], &[255, 0, 0]);
    assert_eq!(&image.bgrx[..3], &[0, 0, 255]);
    c.destroy_window(id)?.check()?;
    assert!(desktop.window(&info, selected).is_err());
    Ok(())
}
