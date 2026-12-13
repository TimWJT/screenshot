//! The full-screen capture window: pick a region, draw on it, then copy, save or pin.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Matrix3x2;

use crate::annot::{contrast, Annot, Tool};
use crate::capture::{self, Image, Shot};
use crate::gfx::{self, affine, brush, rf, v2};
use crate::util::{hinstance, x_lparam, y_lparam};
use crate::{dialogs, settings};

pub const ACCENT: u32 = 0x2f80ed;
/// Undo steps kept per capture.
const UNDO_LIMIT: usize = 100;

fn push_limited(undo: &mut Vec<Vec<Annot>>, snapshot: Vec<Annot>) {
    if undo.len() >= UNDO_LIMIT {
        undo.remove(0);
    }
    undo.push(snapshot);
}
const PALETTE: [(u32, &str); 8] = [
    (0xe53935, "Red"),
    (0xfb8c00, "Orange"),
    (0xfdd835, "Yellow"),
    (0x43a047, "Green"),
    (0x1e88e5, "Blue"),
    (0x8e24aa, "Purple"),
    (0x111111, "Black"),
    (0xffffff, "White"),
];
const SIZES: [(f32, &str); 3] = [(3.0, "Thin (1)"), (6.0, "Medium (2)"), (12.0, "Thick (3)")];
const BAR_BG: u32 = 0x202124;
const BAR_HOVER: u32 = 0x3c4043;
const ICON: u32 = 0xe8eaed;

const EDGE_L: u8 = 1;
const EDGE_T: u8 = 2;
const EDGE_R: u8 = 4;
const EDGE_B: u8 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Btn {
    Tool(Tool),
    Undo,
    Redo,
    Pin,
    Save,
    Copy,
    Close,
    Size(usize),
    Fill,
    Color(usize),
    Custom,
}

impl Btn {
    fn label(self) -> String {
        match self {
            Btn::Tool(t) => t.label().into(),
            Btn::Undo => "Undo (Ctrl+Z)".into(),
            Btn::Redo => "Redo (Ctrl+Y)".into(),
            Btn::Pin => "Pin to screen (Ctrl+P)".into(),
            Btn::Save => "Save (Ctrl+S)".into(),
            Btn::Copy => "Copy and close (Enter)".into(),
            Btn::Close => "Cancel (Esc)".into(),
            Btn::Size(i) => SIZES[i].1.into(),
            Btn::Fill => "Filled shape (F)".into(),
            Btn::Color(i) => PALETTE[i].1.into(),
            Btn::Custom => "More colours…".into(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct IRect {
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}

impl IRect {
    fn span(ax: i32, ay: i32, bx: i32, by: i32) -> Self {
        IRect { l: ax.min(bx), t: ay.min(by), r: ax.max(bx), b: ay.max(by) }
    }
    /// The pixels from (ax, ay) to (bx, by), both included: a drag keeps the pixel it started on
    /// and the one it ended on, whichever way it went.
    fn pixels(ax: i32, ay: i32, bx: i32, by: i32) -> Self {
        IRect { l: ax.min(bx), t: ay.min(by), r: ax.max(bx) + 1, b: ay.max(by) + 1 }
    }
    fn w(&self) -> i32 {
        self.r - self.l
    }
    fn h(&self) -> i32 {
        self.b - self.t
    }
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
    fn clip(&self, o: &IRect) -> Option<IRect> {
        let c = IRect { l: self.l.max(o.l), t: self.t.max(o.t), r: self.r.min(o.r), b: self.b.min(o.b) };
        (c.w() > 0 && c.h() > 0).then_some(c)
    }
    fn f(&self) -> D2D_RECT_F {
        rf(self.l as f32, self.t as f32, self.r as f32, self.b as f32)
    }
}

fn inside(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

enum Drag {
    None,
    NewRegion { ax: i32, ay: i32 },
    MoveRegion { ax: i32, ay: i32, orig: IRect },
    Resize { edges: u8, ax: i32, ay: i32, orig: IRect },
    Draw,
    MoveAnnot { idx: usize, lx: f32, ly: f32, moved: bool },
    Button(Btn),
}

#[derive(Default)]
enum Act {
    #[default]
    None,
    Copy,
    /// Straight into the save folder.
    Save,
    /// Through the Save As dialog.
    SaveAs,
    Pin,
    Close,
    ColorDialog,
    /// Copy a colour's hex code; close too when it's true (a tap of C before a region is picked).
    CopyColor(u32, bool),
    /// Pin whatever image is currently on the clipboard (Ctrl+V before selecting).
    PinClipboard,
    /// Take a click-through pin out of click-through mode (right-click on it before selecting).
    UnlockPin(isize),
}

enum Item {
    Btn(Btn),
    Sep,
}

struct Bars {
    rects: Vec<D2D_RECT_F>,
    items: Vec<(Btn, D2D_RECT_F)>,
    seps: Vec<D2D_RECT_F>,
    below: bool,
}

/// The screenshot as GDI bitmaps, plain and dimmed, for the frames drawn before Direct2D is up.
struct GdiShot {
    plain: (HDC, HBITMAP, HGDIOBJ),
    dim: (HDC, HBITMAP, HGDIOBJ),
}

impl GdiShot {
    fn new(img: &Image) -> Option<Self> {
        let make = |dim: bool| unsafe {
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: img.w as i32,
                    biHeight: -(img.h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let out = std::slice::from_raw_parts_mut(bits as *mut u8, img.px.len());
            if dim {
                // The same 45% black the Direct2D frame lays over everything outside the selection.
                for (o, &p) in out.iter_mut().zip(&img.px) {
                    *o = ((p as u32 * 141) >> 8) as u8;
                }
            } else {
                out.copy_from_slice(&img.px);
            }
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            Some((dc, bmp, old))
        };
        let plain = make(false)?;
        let Some(dim) = make(true) else {
            let (dc, bmp, old) = plain;
            unsafe {
                SelectObject(dc, old);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
            }
            return None;
        };
        Some(GdiShot { plain, dim })
    }
}

impl Drop for GdiShot {
    fn drop(&mut self) {
        for (dc, bmp, old) in [self.plain, self.dim] {
            unsafe {
                SelectObject(dc, old);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
            }
        }
    }
}

/// Starting the graphics driver is most of the time it takes to show the first Direct2D frame
/// (one to two seconds on some laptops), so a capture starts it on another thread, alongside
/// grabbing the screen, while GDI draws meanwhile. The device is only kept until the window's own render target exists.
static WARM_DONE: AtomicBool = AtomicBool::new(false);
static WARM_DEVICE: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
static OVERLAY_HWND: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Start the graphics driver now, on this thread.
#[cfg(test)]
pub fn warm_gpu_now() {
    warm();
}

/// Start the graphics driver on another thread, unless it already is.
pub fn warm_gpu() {
    if !WARM_DONE.load(Ordering::Acquire) {
        std::thread::spawn(warm);
    }
}

fn warm() {
    unsafe {
        let mut dev: Option<ID3D11Device> = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let _ = D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut dev), None, None);
        if let Some(d) = dev {
            WARM_DEVICE.store(d.into_raw(), Ordering::Release);
        }
        WARM_DONE.store(true, Ordering::Release);
        let hwnd = HWND(OVERLAY_HWND.load(Ordering::Acquire));
        if !hwnd.is_invalid() {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// The graphics device the warm-up made, while it's still kept: the screen grab uses it.
pub fn warm_device() -> Option<ID3D11Device> {
    let p = WARM_DEVICE.load(Ordering::Acquire);
    unsafe { ID3D11Device::from_raw_borrowed(&p).cloned() }
}

fn release_warm_device() {
    let p = WARM_DEVICE.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !p.is_null() {
        drop(unsafe { ID3D11Device::from_raw(p) });
    }
}

struct Overlay {
    hwnd: HWND,
    rt: Option<ID2D1HwndRenderTarget>,
    gdi: Option<GdiShot>,
    /// The screenshot, uploaded to `rt`.
    tiles: gfx::Tiles,
    shot: Shot,
    wins: Vec<IRect>,
    mons: Vec<(IRect, f32)>,
    region: Option<IRect>,
    hover: Option<IRect>,
    mx: i32,
    my: i32,
    drag: Drag,
    tool: Tool,
    color: u32,
    size: f32,
    fill: bool,
    annots: Vec<Annot>,
    undo: Vec<Vec<Annot>>,
    redo: Vec<Vec<Annot>>,
    /// The redo steps a drawing being moved set aside, given back if the move is cancelled.
    drag_redo: Vec<Vec<Annot>>,
    current: Option<Annot>,
    typing: bool,
    /// Text being edited again: where it sat in the stack, and how it was.
    typing_orig: Option<(usize, Annot)>,
    selected: Option<usize>,
    hot: Option<Btn>,
    /// Show the magnifier without Shift held.
    magnifier: bool,
    /// Bitmask of `settings::TB_*` buttons shown on the capture toolbar.
    toolbar_items: u32,
    /// Scrolling not yet acted on: touchpads send many small steps per notch.
    wheel: i32,
    /// C is held: the magnifier shows, a click copies the colour and scrolling changes `sample`.
    pick: bool,
    /// Something was clicked or scrolled during this hold, so letting go of C copies nothing.
    pick_used: bool,
    /// Width of the square of pixels a colour pick averages: 1, 3, 5 … SAMPLE_MAX.
    sample: i32,
    /// "Copied #RRGGBB", its colour and where it was copied, shown briefly near the cursor.
    toast: Option<(String, u32, i32, i32)>,
    /// Copy as soon as an area is picked (the "copy as soon as I select" setting).
    instant: bool,
    /// Drawing on a pinned screenshot: the pin's window in the tray app, which gets the result.
    pin: Option<isize>,
}

const SAMPLE_MAX: i32 = 15;
const TIMER_TOAST: usize = 1;

thread_local! {
    static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
    static HIGH_SURROGATE: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
}

pub const CLASS: PCWSTR = w!("TimWJT.Screenshot.Overlay");

/// Is an editor on screen, in any process? Only visible windows count.
pub fn any_shown() -> bool {
    unsafe {
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, after, CLASS, None) {
            if IsWindowVisible(h).as_bool() {
                return true;
            }
            after = Some(h);
        }
    }
    false
}

pub fn is_open() -> bool {
    OVERLAY.with(|o| o.try_borrow().map(|o| o.is_some()).unwrap_or(true))
}

/// Run `f` on the open overlay. Re-entrant calls (from a nested message loop) are skipped.
fn with<R: Default>(f: impl FnOnce(&mut Overlay) -> R) -> R {
    OVERLAY.with(|o| match o.try_borrow_mut() {
        Ok(mut o) => o.as_mut().map(f).unwrap_or_default(),
        Err(_) => R::default(),
    })
}

fn register_class() {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

/// A render target for `hwnd`, `w`×`h` pixels: on the GPU, or in software when the desktop is
/// wider than the GPU allows.
fn create_target(hwnd: HWND, w: u32, h: u32) -> Option<ID2D1HwndRenderTarget> {
    let props = D2D1_RENDER_TARGET_PROPERTIES { dpiX: 96.0, dpiY: 96.0, ..Default::default() };
    let hp = D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd, pixelSize: D2D_SIZE_U { width: w, height: h }, presentOptions: D2D1_PRESENT_OPTIONS_NONE };
    gfx::with(|g| unsafe {
        g.d2d
            .CreateHwndRenderTarget(&props, &hp)
            .ok()
            .filter(|rt| rt.GetMaximumBitmapSize() >= w.max(h))
            .or_else(|| {
                let soft = D2D1_RENDER_TARGET_PROPERTIES { r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE, ..props };
                g.d2d.CreateHwndRenderTarget(&soft, &hp).ok()
            })
    })
}

/// `select`, in the screenshot's coordinates (left, top, right, bottom), starts with that area
/// selected, as when an earlier screenshot is opened again for editing. `pin` is the pinned
/// screenshot being drawn on, if it's one: finishing puts the result back on that pin.
pub fn open(shot: Shot, full: bool, select: Option<(i32, i32, i32, i32)>, pin: Option<isize>) {
    if is_open() {
        return;
    }
    register_class();
    unsafe {
        let (ox, oy) = (shot.x, shot.y);
        let to_client = |r: RECT| IRect { l: r.left - ox, t: r.top - oy, r: r.right - ox, b: r.bottom - oy };
        let screen = IRect { l: 0, t: 0, r: shot.img.w as i32, b: shot.img.h as i32 };
        let wins = capture::window_rects().into_iter().filter_map(|r| to_client(r).clip(&screen)).collect();
        // Clipped like `wins`: if the monitor layout changed since the grab, a monitor can poke
        // outside the captured image, and selecting it would index past the pixels.
        let mons: Vec<(IRect, f32)> =
            capture::monitors().into_iter().filter_map(|(r, s)| Some((to_client(r).clip(&screen)?, s))).collect();

        let mut cur = POINT::default();
        let _ = GetCursorPos(&mut cur);
        let (mx, my) = (cur.x - ox, cur.y - oy);
        let cfg = settings::get();

        let (w, h) = (shot.img.w, shot.img.h);
        let Ok(hwnd) = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, CLASS, w!("Screenshot"), WS_POPUP, ox, oy, w as i32, h as i32, None, None, Some(hinstance()), None) else {
            return;
        };
        let rt = None;

        let mut o = Overlay {
            hwnd,
            rt,
            gdi: None,
            tiles: Vec::new(),
            shot,
            wins,
            mons,
            region: None,
            hover: None,
            mx,
            my,
            drag: Drag::None,
            tool: Tool::Select,
            color: cfg.color,
            size: cfg.size,
            fill: cfg.fill,
            annots: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            drag_redo: Vec::new(),
            current: None,
            typing: false,
            typing_orig: None,
            selected: None,
            hot: None,
            magnifier: cfg.magnifier,
            toolbar_items: cfg.toolbar_items,
            wheel: 0,
            pick: false,
            pick_used: false,
            sample: 1,
            toast: None,
            instant: cfg.instant_copy && select.is_none(),
            pin,
        };
        if pin.is_some() {
            // Opened to draw on, so start with a drawing tool rather than Select.
            o.tool = Tool::Pen;
        }
        if let Some((l, t, r, b)) = select {
            o.region = IRect { l, t, r, b }.clip(&o.screen());
        } else if full {
            o.region = Some(o.monitor_at(mx, my).0);
        } else {
            o.update_hover();
        }
        if !WARM_DONE.load(Ordering::Acquire) {
            o.gdi = GdiShot::new(&o.shot.img);
        }
        OVERLAY.with(|cell| *cell.borrow_mut() = Some(o));
        OVERLAY_HWND.store(hwnd.0, Ordering::Release);

        // Shown without taking the focus, and drawn, before taking it: taking the focus waits
        // for the app that had it to let go, and that shouldn't hold up the first frame.
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(hwnd);
        crate::util::force_foreground(hwnd);
    }
}

fn close() {
    let taken = OVERLAY.with(|o| o.try_borrow_mut().ok().and_then(|mut o| o.take()));
    if let Some(o) = taken {
        let cfg = settings::get();
        if (cfg.color, cfg.size, cfg.fill) != (o.color, o.size, o.fill) {
            let _ = settings::update(|c| {
                c.color = o.color;
                c.size = o.size;
                c.fill = o.fill;
            });
        }
        let hwnd = o.hwnd;
        OVERLAY_HWND.store(std::ptr::null_mut(), Ordering::Release);
        drop(o);
        release_warm_device();
        // It's behind the editor, so going first can't flash anything.
        crate::dim::close();
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        crate::check_exit();
    }
}

/// The finished image, and the editor's window. None, after saying so, when it couldn't be made.
fn exported() -> Option<(HWND, Image)> {
    let (hwnd, img) = with(|o| Some((o.hwnd, o.export())))?;
    if img.is_none() {
        crate::error_box(hwnd, "Could not make the image. The selected area may be too big; try a smaller one.");
    }
    Some((hwnd, img?))
}

/// Copy at once, without showing the editor's tools: a full-screen capture with the "copy as
/// soon as I select" setting on.
pub fn copy_now() {
    run(Act::Copy);
}

/// Where the result goes back to, when drawing on a pinned screenshot: the pin and the
/// screen position of the selection's top-left.
fn pin_target() -> Option<(isize, i32, i32)> {
    with(|o| o.pin.and_then(|id| o.region.map(|r| (id, r.l + o.shot.x, r.t + o.shot.y))))
}

/// After copying or saving a pinned screenshot that was drawn on, put it back on its pin.
fn put_back(target: Option<(isize, i32, i32)>, img: Image) {
    if let Some((id, x, y)) = target {
        crate::repin_image(id, img, x, y);
    }
}

fn run(act: Act) {
    let target = pin_target();
    match act {
        Act::None => {}
        Act::Close => close(),
        Act::Copy => {
            let Some((hwnd, img)) = exported() else { return };
            // Keep the editor open on either failure so the capture isn't lost.
            let scaled = match crate::copy_size(&img) {
                Ok(s) => s,
                Err(msg) => return crate::error_box(hwnd, &msg),
            };
            if !gfx::copy_image(hwnd, scaled.as_ref().unwrap_or(&img)) {
                crate::error_box(hwnd, "Could not copy to the clipboard. Another app may be using it; try again.");
                return;
            }
            drop(scaled);
            close();
            // After closing, so a "could not save" message isn't hidden behind the editor.
            crate::after_copy(&img);
            put_back(target, img);
        }
        Act::Save => {
            let Some((hwnd, img)) = exported() else { return };
            match crate::save_to_folder(&img) {
                Ok(path) => {
                    close();
                    crate::notify_saved(&path);
                    put_back(target, img);
                }
                // Keep the editor open so the capture isn't lost.
                Err(msg) => crate::error_box(hwnd, &msg),
            }
        }
        Act::SaveAs => {
            let Some((hwnd, img)) = exported() else { return };
            let cfg = settings::get();
            if let Some(path) = dialogs::save_as(hwnd, &cfg.save_path(), &crate::util::timestamp_name()) {
                if let Err(e) = gfx::save_image(&img, &path) {
                    crate::error_box(hwnd, &format!("Could not save {}\n\n{e}", path.display()));
                    return;
                }
                close();
                crate::notify_saved(&path);
                put_back(target, img);
            }
        }
        Act::Pin => {
            let Some((x, y)) = with(|o| o.region.map(|r| (r.l + o.shot.x, r.t + o.shot.y))) else { return };
            let Some((_, img)) = exported() else { return };
            close();
            match target {
                Some(_) => put_back(target, img),
                None => crate::pin_image(img, x, y),
            }
        }
        Act::ColorDialog => {
            let Some((hwnd, color)) = with(|o| Some((o.hwnd, o.color))) else { return };
            let mut custom = settings::get().custom_colors;
            let picked = dialogs::choose_color(hwnd, color, &mut custom);
            // The dialog's own custom colours are kept even if it was cancelled, as Windows does.
            if custom != settings::get().custom_colors {
                let _ = settings::update(|c| c.custom_colors = custom);
            }
            if let Some(c) = picked {
                with(|o| {
                    o.color = c;
                    o.recolor_selected();
                    o.redraw();
                });
            }
        }
        Act::CopyColor(rgb, done) => {
            let Some(hwnd) = with(|o| Some(o.hwnd)) else { return };
            let hex = format!("#{rgb:06X}");
            if !gfx::copy_text(hwnd, &hex) {
                crate::error_box(hwnd, "Could not copy to the clipboard. Another app may be using it; try again.");
                return;
            }
            if done {
                close();
                crate::notify_color(&hex);
            } else {
                // The editor stays open, so say so right there rather than in a notification.
                with(|o| o.show_toast(format!("Copied {hex}"), rgb));
            }
        }
        Act::PinClipboard => {
            let Some((hwnd, mon, ox, oy)) = with(|o| Some((o.hwnd, o.monitor_at(o.mx, o.my).0, o.shot.x, o.shot.y))) else { return };
            let Some(img) = gfx::paste_image(hwnd) else {
                with(|o| o.show_toast("No image on clipboard".into(), 0x5f6368));
                return;
            };
            let mx = ox + mon.l + (mon.w() - img.w as i32) / 2;
            let my = oy + mon.t + (mon.h() - img.h as i32) / 2;
            let x = mx.max(ox + mon.l);
            let y = my.max(oy + mon.t);
            close();
            crate::pin_image(img, x, y);
        }
        Act::UnlockPin(id) => {
            close();
            crate::unlock_pin(id);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = (x_lparam(lp), y_lparam(lp));
    let act = match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            with(|o| o.paint());
            let _ = ValidateRect(Some(hwnd), None);
            return LRESULT(0);
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
            let id = with(|o| Some(o.cursor())).unwrap_or(IDC_ARROW);
            if let Ok(c) = LoadCursorW(None, id) {
                SetCursor(Some(c));
            }
            return LRESULT(1);
        }
        WM_LBUTTONDOWN => with(|o| o.on_down(x, y, false)),
        WM_LBUTTONDBLCLK => with(|o| o.on_down(x, y, true)),
        WM_MOUSEMOVE => {
            with(|o| o.on_move(x, y));
            Act::None
        }
        WM_LBUTTONUP => with(|o| o.on_up(x, y)),
        WM_RBUTTONUP => with(|o| o.on_right()),
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16;
            with(|o| o.on_wheel(delta));
            Act::None
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = VIRTUAL_KEY(wp.0 as u16);
            if msg == WM_SYSKEYDOWN && vk == VK_F4 {
                Act::Close
            } else {
                // Bit 30: the key was already down, i.e. this is auto-repeat.
                let repeat = lp.0 & (1 << 30) != 0;
                with(|o| o.on_key(vk, repeat))
            }
        }
        WM_KEYUP if wp.0 as u16 == VK_SHIFT.0 => {
            with(|o| o.redraw());
            Act::None
        }
        WM_KEYUP if wp.0 as u16 == VK_C.0 => with(|o| o.end_pick()),
        // Switched away with C still held: it'll never see C come up.
        WM_KILLFOCUS => {
            with(|o| {
                o.pick = false;
                o.redraw();
            });
            Act::None
        }
        WM_TIMER if wp.0 == TIMER_TOAST => {
            let _ = KillTimer(Some(hwnd), TIMER_TOAST);
            with(|o| {
                o.toast = None;
                o.redraw();
            });
            Act::None
        }
        // Swallow Alt on its own so it does not enter menu mode on a window with no menu.
        WM_SYSKEYUP | WM_SYSCHAR => return LRESULT(0),
        WM_CHAR => {
            // Characters beyond U+FFFF (emoji) arrive as two WM_CHARs, one per surrogate.
            let unit = wp.0 as u16;
            let c = HIGH_SURROGATE.with(|high| match unit {
                0xd800..=0xdbff => {
                    high.set(unit);
                    None
                }
                0xdc00..=0xdfff => char::decode_utf16([high.replace(0), unit]).next()?.ok(),
                _ => char::from_u32(unit as u32),
            });
            if let Some(c) = c {
                with(|o| o.on_char(c));
            }
            Act::None
        }
        // Lost the mouse mid-drag (Alt+Tab, a dialog, Ctrl+Alt+Del): drop the drag.
        WM_CAPTURECHANGED => {
            with(|o| {
                if HWND(lp.0 as *mut _) != o.hwnd {
                    o.cancel_drag();
                }
            });
            Act::None
        }
        // The window spans every monitor on purpose; ignore the size Windows suggests.
        WM_DPICHANGED => return LRESULT(0),
        WM_CLOSE => Act::Close,
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    };
    run(act);
    LRESULT(0)
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

impl Overlay {
    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn screen(&self) -> IRect {
        IRect { l: 0, t: 0, r: self.shot.img.w as i32, b: self.shot.img.h as i32 }
    }

    // ---- colour picking ------------------------------------------------------------------

    /// The colour a pick at (x, y) copies: that pixel, or the average of the square around it.
    fn sampled(&self, x: i32, y: i32) -> u32 {
        self.shot.img.average(x, y, self.sample)
    }

    /// C went down. Key repeats while it's held change nothing.
    fn start_pick(&mut self) {
        if !self.pick {
            self.pick = true;
            self.pick_used = false;
        }
    }

    /// C came up. A tap, with no click or scroll while it was held, copies the colour under
    /// the cursor; before a region is picked that also closes, as a quick way to grab a colour.
    fn end_pick(&mut self) -> Act {
        if !std::mem::replace(&mut self.pick, false) {
            return Act::None;
        }
        self.redraw();
        if self.pick_used {
            return Act::None;
        }
        Act::CopyColor(self.sampled(self.mx, self.my), self.region.is_none())
    }

    /// Scrolling while picking a colour: a bigger or smaller square to average.
    fn change_sample(&mut self, steps: i32) {
        self.sample = (self.sample + steps * 2).clamp(1, SAMPLE_MAX);
        if self.pick {
            self.pick_used = true;
        }
        self.redraw();
    }

    fn show_toast(&mut self, text: String, rgb: u32) {
        self.toast = Some((text, rgb, self.mx, self.my));
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_TOAST, 1500, None);
        }
        self.redraw();
    }

    fn monitor_at(&self, x: i32, y: i32) -> (IRect, f32) {
        if let Some(m) = self.mons.iter().find(|m| m.0.contains(x, y)) {
            return *m;
        }
        let dist = |r: &IRect| {
            let dx = (r.l - x).max(0).max(x - r.r);
            let dy = (r.t - y).max(0).max(y - r.b);
            dx as i64 * dx as i64 + dy as i64 * dy as i64
        };
        self.mons.iter().min_by_key(|m| dist(&m.0)).copied().unwrap_or((self.screen(), 1.0))
    }

    /// Ctrl+A: the monitor under the cursor without the taskbar, then with it, and back again.
    fn select_all(&mut self) {
        let (mon, _) = self.monitor_at(self.mx, self.my);
        let Some(mon) = mon.clip(&self.screen()) else { return };
        let (ox, oy) = (self.shot.x, self.shot.y);
        let work = capture::work_area(RECT { left: mon.l + ox, top: mon.t + oy, right: mon.r + ox, bottom: mon.b + oy })
            .and_then(|w| IRect { l: w.left - ox, t: w.top - oy, r: w.right - ox, b: w.bottom - oy }.clip(&mon))
            .unwrap_or(mon);
        self.region = Some(if self.region == Some(work) { mon } else { work });
    }

    fn update_hover(&mut self) {
        let (x, y) = (self.mx, self.my);
        self.hover = self
            .wins
            .iter()
            .find(|r| r.contains(x, y))
            .copied()
            .or_else(|| self.monitor_at(x, y).0.clip(&self.screen()));
    }

    /// Region as shown right now, including one being dragged out.
    fn live_region(&self) -> Option<IRect> {
        if let Drag::NewRegion { ax, ay } = self.drag {
            return Some(IRect::pixels(ax, ay, self.mx, self.my).clip(&self.screen()).unwrap_or(IRect { l: ax, t: ay, r: ax, b: ay }));
        }
        self.region
    }

    /// Enter or a double-click: copy, or put a pinned screenshot back on its pin.
    fn done(&self) -> Act {
        if self.pin.is_some() {
            Act::Pin
        } else {
            Act::Copy
        }
    }

    fn editing(&self) -> bool {
        self.region.is_some() && !matches!(self.drag, Drag::NewRegion { .. })
    }

    fn scale(&self) -> f32 {
        match self.live_region() {
            Some(r) => self.monitor_at(r.r - 1, r.b - 1).1,
            None => self.monitor_at(self.mx, self.my).1,
        }
    }

    // ---- toolbar -------------------------------------------------------------------------

    fn bars(&self) -> Option<Bars> {
        let r = self.region?;
        if !self.editing() {
            return None;
        }
        let s = self.scale();
        let (btn, pad, sep, gap) = (30.0 * s, 4.0 * s, 9.0 * s, 6.0 * s);

        let has = |bit: u32| self.toolbar_items & bit != 0;
        let mut main: Vec<Item> = Tool::ALL
            .iter()
            .copied()
            .filter(|&t| has(settings::tool_bit(t)))
            .map(|t| Item::Btn(Btn::Tool(t)))
            .collect();
        if has(settings::TB_UNDO_REDO) {
            if !main.is_empty() {
                main.push(Item::Sep);
            }
            main.extend([Item::Btn(Btn::Undo), Item::Btn(Btn::Redo)]);
        }
        let actions: Vec<Item> = [
            (settings::TB_PIN, Btn::Pin),
            (settings::TB_SAVE, Btn::Save),
            (settings::TB_COPY, Btn::Copy),
            (settings::TB_CLOSE, Btn::Close),
        ]
        .into_iter()
        .filter(|&(bit, _)| has(bit))
        .map(|(_, b)| Item::Btn(b))
        .collect();
        if !actions.is_empty() {
            if !main.is_empty() {
                main.push(Item::Sep);
            }
            main.extend(actions);
        }
        if main.is_empty() {
            return None;
        }

        let mut rows = vec![main];
        if !matches!(self.tool, Tool::Select | Tool::Dropper) {
            let mut props: Vec<Item> = (0..SIZES.len()).map(|i| Item::Btn(Btn::Size(i))).collect();
            if self.tool.fillable() {
                props.extend([Item::Sep, Item::Btn(Btn::Fill)]);
            }
            if !self.tool.colorless() {
                props.push(Item::Sep);
                props.extend((0..PALETTE.len()).map(|i| Item::Btn(Btn::Color(i))));
                props.push(Item::Btn(Btn::Custom));
            }
            rows.push(props);
        }

        let width = |row: &[Item]| row.iter().map(|i| if matches!(i, Item::Sep) { sep } else { btn }).sum::<f32>() + pad * 2.0;
        let row_h = btn + pad * 2.0;
        let total_h = rows.len() as f32 * row_h + (rows.len() - 1) as f32 * gap;
        let (mon, _) = self.monitor_at(r.r - 1, r.b - 1);
        let (mt, mb) = (mon.t as f32 + 4.0 * s, mon.b as f32 - 4.0 * s);

        let (mut y, below) = if r.b as f32 + 8.0 * s + total_h <= mb {
            (r.b as f32 + 8.0 * s, true)
        } else if r.t as f32 - 8.0 * s - total_h >= mt {
            (r.t as f32 - 8.0 * s - total_h, false)
        } else {
            ((r.b as f32 - 8.0 * s - total_h).max(mt), true)
        };

        let mut bars = Bars { rects: vec![], items: vec![], seps: vec![], below };
        for row in &rows {
            let w = width(row);
            let x0 = (r.r as f32 - w).min(mon.r as f32 - 4.0 * s - w).max(mon.l as f32 + 4.0 * s);
            bars.rects.push(rf(x0, y, x0 + w, y + row_h));
            let mut x = x0 + pad;
            for item in row {
                match item {
                    Item::Sep => {
                        bars.seps.push(rf(x + sep / 2.0, y + pad + 6.0 * s, x + sep / 2.0, y + row_h - pad - 6.0 * s));
                        x += sep;
                    }
                    Item::Btn(b) => {
                        bars.items.push((*b, rf(x, y + pad, x + btn, y + pad + btn)));
                        x += btn;
                    }
                }
            }
            y += row_h + gap;
        }
        Some(bars)
    }

    fn bar_hit(&self, x: i32, y: i32) -> (bool, Option<Btn>) {
        let Some(b) = self.bars() else { return (false, None) };
        let (fx, fy) = (x as f32, y as f32);
        let on_bar = b.rects.iter().any(|r| inside(r, fx, fy));
        (on_bar, b.items.iter().find(|(_, r)| inside(r, fx, fy)).map(|(b, _)| *b))
    }

    fn press(&mut self, b: Btn) -> Act {
        match b {
            Btn::Tool(t) => self.set_tool(t),
            Btn::Undo => self.undo(),
            Btn::Redo => self.redo(),
            Btn::Pin => return Act::Pin,
            Btn::Save => return Act::Save,
            Btn::Copy => return Act::Copy,
            Btn::Close => return Act::Close,
            Btn::Size(i) => {
                self.size = SIZES[i].0;
                self.resize_selected();
            }
            Btn::Fill => {
                // With a shape selected, flip that shape, and carry its new fill on to the next.
                let sel = self.selected.filter(|&i| self.annots.get(i).is_some_and(|a| a.tool.fillable()));
                self.fill = !sel.map_or(self.fill, |i| self.annots[i].fill);
                if let Some(i) = sel {
                    self.save_undo();
                    self.annots[i].fill = self.fill;
                }
            }
            Btn::Color(i) => {
                self.color = PALETTE[i].0;
                self.recolor_selected();
            }
            Btn::Custom => return Act::ColorDialog,
        }
        self.redraw();
        Act::None
    }

    fn set_tool(&mut self, t: Tool) {
        self.commit_text();
        self.tool = t;
        self.selected = None;
    }

    fn recolor_selected(&mut self) {
        if let Some(i) = self.selected {
            if !self.annots[i].tool.colorless() && self.annots[i].color != self.color {
                self.save_undo();
                self.annots[i].color = self.color;
            }
        }
        if let Some(c) = self.current.as_mut() {
            c.color = self.color;
        }
    }

    fn resize_selected(&mut self) {
        if let Some(i) = self.selected {
            if self.annots[i].size != self.size {
                self.save_undo();
                self.annots[i].size = self.size;
            }
        }
        if let Some(c) = self.current.as_mut() {
            c.size = self.size;
        }
    }

    // ---- history -------------------------------------------------------------------------

    fn save_undo(&mut self) {
        self.push_undo(self.annots.clone());
        self.redo.clear();
    }

    /// Adds an undo step, dropping the oldest past `UNDO_LIMIT` so a long session can't
    /// keep every snapshot of every drawing.
    fn push_undo(&mut self, snapshot: Vec<Annot>) {
        push_limited(&mut self.undo, snapshot);
    }

    /// For a new region: undo or redo would bring back drawings made for the old one.
    fn forget_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    fn undo(&mut self) {
        self.commit_text();
        if let Some(prev) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.annots, prev));
            self.selected = None;
        }
    }

    fn redo(&mut self) {
        self.commit_text();
        if let Some(next) = self.redo.pop() {
            let prev = std::mem::replace(&mut self.annots, next);
            self.push_undo(prev);
            self.selected = None;
        }
    }

    // ---- text ----------------------------------------------------------------------------

    fn start_text(&mut self, x: i32, y: i32) {
        self.commit_text();
        let hit = self.annots.iter().rposition(|a| a.tool == Tool::Text && a.hit(x as f32, y as f32));
        if let Some(i) = hit {
            let a = self.annots.remove(i);
            self.typing_orig = Some((i, a.clone()));
            self.current = Some(a);
        } else {
            // Put the click at the middle of the first line rather than its top.
            let px = crate::annot::text_px(self.size) * self.scale();
            self.current = Some(Annot::new(Tool::Text, self.color, self.size, false, self.scale(), [x as f32, y as f32 - px * 0.66]));
            self.typing_orig = None;
        }
        self.typing = true;
        self.selected = None;
    }

    fn commit_text(&mut self) {
        if !self.typing {
            return;
        }
        self.typing = false;
        if let Some(a) = self.current.take() {
            match self.typing_orig.take() {
                // Text edited again goes back where it was in the stack, and is an undo step
                // only if it actually changed.
                Some((i, orig)) => {
                    let i = i.min(self.annots.len());
                    if a.text != orig.text || a.color != orig.color || a.size != orig.size {
                        let mut before = self.annots.clone();
                        before.insert(i, orig);
                        self.push_undo(before);
                        self.redo.clear();
                    }
                    if a.meaningful() {
                        self.annots.insert(i, a);
                    }
                }
                None => {
                    if a.meaningful() {
                        self.save_undo();
                        self.annots.push(a);
                    }
                }
            }
        }
        self.redraw();
    }

    fn on_char(&mut self, c: char) {
        if !self.typing {
            return;
        }
        let Some(a) = self.current.as_mut() else { return };
        match c {
            '\u{8}' => {
                a.text.pop();
            }
            '\r' => a.text.push('\n'),
            c if !c.is_control() => a.text.push(c),
            _ => {}
        }
        self.redraw();
    }

    // ---- mouse ---------------------------------------------------------------------------

    fn edges_at(&self, x: i32, y: i32) -> u8 {
        let Some(r) = self.region else { return 0 };
        let tol = (6.0 * self.scale()).round() as i32;
        let near = |a: i32, b: i32| (a - b).abs() <= tol;
        let in_y = y >= r.t - tol && y <= r.b + tol;
        let in_x = x >= r.l - tol && x <= r.r + tol;
        let mut e = 0;
        if in_y && near(x, r.l) {
            e |= EDGE_L;
        }
        if in_y && near(x, r.r) {
            e |= EDGE_R;
        }
        if in_x && near(y, r.t) {
            e |= EDGE_T;
        }
        if in_x && near(y, r.b) {
            e |= EDGE_B;
        }
        if e & EDGE_L != 0 && e & EDGE_R != 0 {
            e &= !EDGE_L;
        }
        if e & EDGE_T != 0 && e & EDGE_B != 0 {
            e &= !EDGE_T;
        }
        if self.tool != Tool::Select {
            // Drawing tools only resize from the handles, so strokes can start near the edge.
            let (cx, cy) = ((r.l + r.r) / 2, (r.t + r.b) / 2);
            let on_handle = (e & (EDGE_L | EDGE_R) != 0 && (near(y, r.t) || near(y, r.b) || near(y, cy)))
                || (e & (EDGE_T | EDGE_B) != 0 && (near(x, r.l) || near(x, r.r) || near(x, cx)));
            if !on_handle {
                e = 0;
            }
        }
        e
    }

    fn annot_at(&self, x: i32, y: i32) -> Option<usize> {
        // Drawings are cut off at the selection's edge, so the parts outside it can't be clicked.
        if !self.region.is_some_and(|r| r.contains(x, y)) {
            return None;
        }
        self.annots.iter().rposition(|a| a.hit(x as f32, y as f32))
    }

    fn on_down(&mut self, x: i32, y: i32, dbl: bool) -> Act {
        self.mx = x;
        self.my = y;
        if self.pick {
            // A click while C is held copies, whatever is under it, and keeps the editor open
            // for picking another.
            self.pick_used = true;
            return Act::CopyColor(self.sampled(x, y), false);
        }
        unsafe {
            SetCapture(self.hwnd);
        }
        let (on_bar, btn) = self.bar_hit(x, y);
        if on_bar {
            self.drag = btn.map(Drag::Button).unwrap_or(Drag::None);
            self.redraw();
            return Act::None;
        }

        if self.typing {
            if let Some(a) = &self.current {
                if a.hit(x as f32, y as f32) {
                    return Act::None;
                }
            }
            self.commit_text();
            if self.tool == Tool::Text {
                // A click away from the text just finishes it; the next click starts another.
                return Act::None;
            }
        }

        let Some(r) = self.region else {
            self.drag = Drag::NewRegion { ax: x, ay: y };
            self.redraw();
            return Act::None;
        };

        let edges = self.edges_at(x, y);
        if edges != 0 {
            self.drag = Drag::Resize { edges, ax: x, ay: y, orig: r };
            return Act::None;
        }

        match self.tool {
            Tool::Select => {
                if let Some(i) = self.annot_at(x, y) {
                    self.selected = Some(i);
                    self.drag = Drag::MoveAnnot { idx: i, lx: x as f32, ly: y as f32, moved: false };
                } else if r.contains(x, y) {
                    if dbl {
                        return self.done();
                    }
                    self.selected = None;
                    self.drag = Drag::MoveRegion { ax: x, ay: y, orig: r };
                } else if self.annots.is_empty() {
                    self.selected = None;
                    self.region = None;
                    self.forget_history();
                    self.drag = Drag::NewRegion { ax: x, ay: y };
                } else {
                    self.selected = None;
                }
            }
            Tool::Dropper => {
                let rgb = self.sampled(x, y);
                self.color = rgb;
                return Act::CopyColor(rgb, false);
            }
            _ if !r.contains(x, y) => {}
            Tool::Text => self.start_text(x, y),
            t => {
                self.selected = None;
                self.current = Some(Annot::new(t, self.color, self.size, self.fill, self.scale(), [x as f32, y as f32]));
                self.drag = Drag::Draw;
            }
        }
        self.redraw();
        Act::None
    }

    fn on_move(&mut self, x: i32, y: i32) {
        self.mx = x;
        self.my = y;
        let shift = key_down(VK_SHIFT);
        let screen = self.screen();
        match &mut self.drag {
            Drag::None => {
                let mut pin_changed = false;
                let mut hover_changed = false;
                if self.region.is_none() {
                    let prev = self.hover;
                    self.update_hover();
                    hover_changed = self.hover != prev;
                    let cur_pin = crate::pin::click_through_pin_at(x + self.shot.x, y + self.shot.y)
                        .map(|(h, _)| h.0 as isize)
                        .unwrap_or(0);
                    thread_local! {
                        static LAST_HOVER_PIN: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
                    }
                    pin_changed = LAST_HOVER_PIN.with(|p| p.replace(cur_pin) != cur_pin);
                }
                let hot = self.bar_hit(x, y).1;
                // Nothing else on screen follows the mouse, and repainting every monitor on
                // every move is slow on a desktop too big for the GPU.
                let magnifier = (self.region.is_none() && self.magnifier) || shift || self.pick || self.tool == Tool::Dropper;
                if hot == self.hot && !magnifier && !hover_changed && !pin_changed {
                    return;
                }
                self.hot = hot;
            }
            Drag::NewRegion { .. } | Drag::Button(_) => {}
            Drag::MoveRegion { ax, ay, orig } => {
                let dx = (x - *ax).clamp(-orig.l, screen.r - orig.r);
                let dy = (y - *ay).clamp(-orig.t, screen.b - orig.b);
                self.region = Some(IRect { l: orig.l + dx, t: orig.t + dy, r: orig.r + dx, b: orig.b + dy });
            }
            Drag::Resize { edges, ax, ay, orig } => {
                let (dx, dy) = (x - *ax, y - *ay);
                let mut n = *orig;
                if *edges & EDGE_L != 0 {
                    n.l += dx;
                }
                if *edges & EDGE_R != 0 {
                    n.r += dx;
                }
                if *edges & EDGE_T != 0 {
                    n.t += dy;
                }
                if *edges & EDGE_B != 0 {
                    n.b += dy;
                }
                let n = IRect::span(n.l, n.t, n.r, n.b);
                if let Some(c) = n.clip(&screen) {
                    self.region = Some(c);
                }
            }
            Drag::Draw => {
                if let Some(a) = self.current.as_mut() {
                    let p = [x as f32, y as f32];
                    match a.tool {
                        Tool::Pen | Tool::Highlighter => {
                            let last = *a.pts.last().unwrap();
                            if shift {
                                // Shift draws a straight stroke from where it began.
                                a.pts.truncate(1);
                                a.pts.push(p);
                            } else if (last[0] - p[0]).abs() + (last[1] - p[1]).abs() >= 1.5 {
                                a.pts.push(p);
                            }
                        }
                        Tool::Line | Tool::Arrow => {
                            a.pts[1] = if shift { snap_angle(a.pts[0], p) } else { p };
                        }
                        _ => {
                            a.pts[1] = if shift { square(a.pts[0], p) } else { p };
                        }
                    }
                }
            }
            Drag::MoveAnnot { idx, lx, ly, moved } => {
                let (dx, dy) = (x as f32 - *lx, y as f32 - *ly);
                if dx != 0.0 || dy != 0.0 {
                    let i = *idx;
                    if !*moved {
                        *moved = true;
                        push_limited(&mut self.undo, self.annots.clone());
                        self.drag_redo = std::mem::take(&mut self.redo);
                    }
                    *lx = x as f32;
                    *ly = y as f32;
                    if let Some(a) = self.annots.get_mut(i) {
                        a.translate(dx, dy);
                    }
                }
            }
        }
        self.redraw();
    }

    fn on_up(&mut self, x: i32, y: i32) -> Act {
        unsafe {
            let _ = ReleaseCapture();
        }
        let drag = std::mem::replace(&mut self.drag, Drag::None);
        self.drag_redo.clear();
        let mut act = Act::None;
        match drag {
            Drag::Button(b) => {
                if self.bar_hit(x, y).1 == Some(b) {
                    act = self.press(b);
                }
            }
            Drag::NewRegion { ax, ay } => {
                let tiny = (x - ax).abs() < 4 && (y - ay).abs() < 4;
                // The window under the click, not whatever was hovered before a region was picked.
                self.region = if tiny {
                    self.update_hover();
                    self.hover
                } else {
                    IRect::pixels(ax, ay, x, y).clip(&self.screen())
                };
                if self.region.is_some_and(|r| r.w() < 2 || r.h() < 2) {
                    self.region = None;
                }
                if self.region.is_none() {
                    self.update_hover();
                } else if self.instant && !key_down(VK_CONTROL) {
                    // Holding Ctrl when letting go keeps the editor open instead.
                    act = Act::Copy;
                }
            }
            Drag::Draw => {
                if let Some(a) = self.current.take() {
                    if a.meaningful() {
                        self.save_undo();
                        self.annots.push(a);
                    }
                }
            }
            _ => {}
        }
        self.redraw();
        act
    }

    fn on_right(&mut self) -> Act {
        if self.typing {
            self.commit_text();
            return Act::None;
        }
        if !matches!(self.drag, Drag::None) {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.cancel_drag();
            return Act::None;
        }
        match self.region {
            None => {
                if let Some((h, _)) = crate::pin::click_through_pin_at(self.mx + self.shot.x, self.my + self.shot.y) {
                    return Act::UnlockPin(h.0 as isize);
                }
                Act::Close
            }
            Some(_) if self.annots.is_empty() => {
                // Back to picking a region.
                self.region = None;
                self.forget_history();
                self.tool = Tool::Select;
                self.update_hover();
                self.redraw();
                Act::None
            }
            Some(_) => Act::None,
        }
    }

    fn cancel_drag(&mut self) {
        if matches!(self.drag, Drag::None) {
            return;
        }
        // Put back whatever the drag had moved.
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Draw => self.current = None,
            Drag::MoveRegion { orig, .. } | Drag::Resize { orig, .. } => self.region = Some(orig),
            Drag::MoveAnnot { moved: true, .. } => {
                if let Some(before) = self.undo.pop() {
                    self.annots = before;
                }
                self.redo = std::mem::take(&mut self.drag_redo);
            }
            _ => {}
        }
        self.redraw();
    }

    fn on_wheel(&mut self, delta: i16) {
        let dropper = self.pick || self.tool == Tool::Dropper;
        if !dropper && (self.region.is_none() || self.tool == Tool::Select) {
            return;
        }
        // One step per full notch (120), however finely the device reports it.
        self.wheel += delta as i32;
        let steps = self.wheel / WHEEL_DELTA as i32;
        if steps == 0 {
            return;
        }
        self.wheel -= steps * WHEEL_DELTA as i32;
        if dropper {
            self.change_sample(steps);
            return;
        }
        self.size = (self.size + steps as f32).clamp(1.0, 40.0);
        self.resize_selected();
        self.redraw();
    }

    fn on_key(&mut self, vk: VIRTUAL_KEY, repeat: bool) -> Act {
        let ctrl = key_down(VK_CONTROL);
        let shift = key_down(VK_SHIFT);

        // Holding Shift shows the magnifier.
        if vk == VK_SHIFT {
            self.redraw();
            return Act::None;
        }

        if self.typing {
            if ctrl && matches!(vk, VK_C | VK_S | VK_P) {
                // Copy, save and pin work mid-text too: finish the text, then go on below.
                self.commit_text();
            } else {
                match vk {
                    VK_ESCAPE => self.commit_text(),
                    VK_RETURN if ctrl => self.commit_text(),
                    VK_V if ctrl => {
                        if let Some(t) = gfx::paste_text(self.hwnd) {
                            if let Some(a) = self.current.as_mut() {
                                a.text.push_str(&t.replace("\r\n", "\n"));
                            }
                        }
                    }
                    _ => return Act::None,
                }
                self.redraw();
                return Act::None;
            }
        }

        if vk == VK_ESCAPE {
            if !matches!(self.drag, Drag::None) {
                return self.on_right();
            }
            if self.selected.take().is_some() {
                self.redraw();
                return Act::None;
            }
            return Act::Close;
        }

        // Keys mid-drag (undo, delete, nudging, fill) would change the drawings under it, and
        // leave Esc nothing right to put back.
        if !matches!(self.drag, Drag::None) {
            return Act::None;
        }

        let Some(r) = self.region else {
            // Still picking.
            match vk {
                VK_RETURN | VK_SPACE => {
                    self.region = self.hover;
                    if self.instant && self.region.is_some() {
                        return Act::Copy;
                    }
                }
                VK_F => {
                    self.region = Some(self.monitor_at(self.mx, self.my).0);
                    if self.instant {
                        return Act::Copy;
                    }
                }
                VK_A if ctrl => self.select_all(),
                VK_V if ctrl => return Act::PinClipboard,
                VK_C if !ctrl => self.start_pick(),
                VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => nudge_cursor(vk, if shift { 10 } else { 1 }),
                _ => {}
            }
            self.redraw();
            return Act::None;
        };

        if ctrl {
            match vk {
                VK_C => return Act::Copy,
                VK_S if shift => return Act::SaveAs,
                VK_S => return Act::Save,
                VK_P => return Act::Pin,
                VK_Z if shift => self.redo(),
                VK_Z => self.undo(),
                VK_Y => self.redo(),
                VK_A => self.select_all(),
                _ => return Act::None,
            }
            self.redraw();
            return Act::None;
        }

        match vk {
            VK_RETURN => return self.done(),
            VK_C => self.start_pick(),
            VK_DELETE | VK_BACK => {
                if let Some(i) = self.selected.take() {
                    self.save_undo();
                    self.annots.remove(i);
                }
            }
            VK_F => {
                return self.press(Btn::Fill);
            }
            VK_1 | VK_2 | VK_3 => {
                return self.press(Btn::Size((vk.0 - VK_1.0) as usize));
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => {
                let n = if shift { 10 } else { 1 };
                let (dx, dy) = match vk {
                    VK_LEFT => (-n, 0),
                    VK_RIGHT => (n, 0),
                    VK_UP => (0, -n),
                    _ => (0, n),
                };
                if let Some(i) = self.selected {
                    // Holding an arrow key is one move, so one undo step.
                    if !repeat {
                        self.save_undo();
                    }
                    self.annots[i].translate(dx as f32, dy as f32);
                } else {
                    let s = self.screen();
                    let dx = dx.clamp(-r.l, s.r - r.r);
                    let dy = dy.clamp(-r.t, s.b - r.b);
                    self.region = Some(IRect { l: r.l + dx, t: r.t + dy, r: r.r + dx, b: r.b + dy });
                }
            }
            _ => match Tool::from_key(vk.0) {
                Some(t) => self.set_tool(t),
                None => return Act::None,
            },
        }
        self.redraw();
        Act::None
    }

    fn cursor(&self) -> PCWSTR {
        if self.pick {
            return IDC_CROSS;
        }
        if self.bar_hit(self.mx, self.my).0 {
            return IDC_ARROW;
        }
        let edge_cursor = |e: u8| match e {
            e if e == EDGE_L | EDGE_T || e == EDGE_R | EDGE_B => IDC_SIZENWSE,
            e if e == EDGE_R | EDGE_T || e == EDGE_L | EDGE_B => IDC_SIZENESW,
            EDGE_L | EDGE_R => IDC_SIZEWE,
            _ => IDC_SIZENS,
        };
        match &self.drag {
            Drag::NewRegion { .. } | Drag::Draw => return IDC_CROSS,
            Drag::MoveRegion { .. } | Drag::MoveAnnot { .. } => return IDC_SIZEALL,
            Drag::Resize { edges, .. } => return edge_cursor(*edges),
            Drag::Button(_) => return IDC_ARROW,
            Drag::None => {}
        }
        let Some(r) = self.region else { return IDC_CROSS };
        let e = self.edges_at(self.mx, self.my);
        if e != 0 {
            return edge_cursor(e);
        }
        let within = r.contains(self.mx, self.my);
        match self.tool {
            Tool::Select if self.annot_at(self.mx, self.my).is_some() || within => IDC_SIZEALL,
            Tool::Select => IDC_ARROW,
            Tool::Dropper => IDC_CROSS,
            _ if !within => IDC_ARROW,
            Tool::Text => IDC_IBEAM,
            _ => IDC_CROSS,
        }
    }

    // ---- output --------------------------------------------------------------------------

    fn export(&mut self) -> Option<Image> {
        self.commit_text();
        let r = self.region?;
        let img = &self.shot.img;
        if self.annots.is_empty() {
            // Nothing drawn on it: just the pixels, without a round trip through Direct2D.
            return Some(img.crop(r.l as u32, r.t as u32, r.w() as u32, r.h() as u32));
        }
        let annots = &self.annots;
        gfx::render_image(r.w() as u32, r.h() as u32, |rt| unsafe {
            gfx::draw_tiles(rt, &gfx::tiles_of(rt, img, r.l as u32, r.t as u32, r.w() as u32, r.h() as u32));
            rt.SetTransform(&Matrix3x2::translation(-r.l as f32, -r.t as f32));
            for a in annots {
                a.draw(rt);
            }
        })
    }

    // ---- painting ------------------------------------------------------------------------

    fn ensure_target(&mut self) -> Option<()> {
        if self.rt.is_none() {
            self.rt = Some(create_target(self.hwnd, self.shot.img.w, self.shot.img.h)?);
            self.tiles.clear();
        }
        if self.tiles.is_empty() {
            let img = &self.shot.img;
            self.tiles = gfx::tiles_of(self.rt.as_ref()?, img, 0, 0, img.w, img.h);
            self.gdi = None;
            release_warm_device();
        }
        Some(())
    }

    fn paint(&mut self) {
        if self.rt.is_none() && self.gdi.is_some() && !WARM_DONE.load(Ordering::Acquire) {
            self.paint_gdi();
            return;
        }
        if self.ensure_target().is_none() {
            return;
        }
        let rt: ID2D1RenderTarget = (*self.rt.clone().unwrap()).clone();
        unsafe {
            rt.BeginDraw();
            rt.SetTransform(&Matrix3x2::identity());
            gfx::draw_tiles(&rt, &self.tiles);
            self.paint_scene(&rt);
            if let Err(e) = rt.EndDraw(None, None) {
                if e.code() == D2DERR_RECREATE_TARGET {
                    self.rt = None;
                    self.tiles.clear();
                    self.redraw();
                }
            }
        }
    }

    /// Just the screenshot, dimmed outside the selection, with its border.
    fn paint_gdi(&self) {
        let Some(g) = &self.gdi else { return };
        let (w, h) = (self.shot.img.w as i32, self.shot.img.h as i32);
        unsafe {
            let hdc = GetDC(Some(self.hwnd));
            let blt = |src: HDC, l: i32, t: i32, r: i32, b: i32| {
                if r > l && b > t {
                    let _ = BitBlt(hdc, l, t, r - l, b - t, Some(src), l, t, SRCCOPY);
                }
            };
            match self.live_region() {
                Some(r) => {
                    blt(g.dim.0, 0, 0, w, r.t);
                    blt(g.dim.0, 0, r.b, w, h);
                    blt(g.dim.0, 0, r.t, r.l, r.b);
                    blt(g.dim.0, r.r, r.t, w, r.b);
                    blt(g.plain.0, r.l, r.t, r.r, r.b);
                    let bw = (1.5 * self.scale()).round().max(1.0) as i32;
                    let accent = CreateSolidBrush(crate::util::colorref(ACCENT));
                    for (l, t, rr, b) in [
                        (r.l - bw, r.t - bw, r.r + bw, r.t),
                        (r.l - bw, r.b, r.r + bw, r.b + bw),
                        (r.l - bw, r.t, r.l, r.b),
                        (r.r, r.t, r.r + bw, r.b),
                    ] {
                        FillRect(hdc, &RECT { left: l, top: t, right: rr, bottom: b }, accent);
                    }
                    let _ = DeleteObject(accent.into());
                }
                None => blt(g.dim.0, 0, 0, w, h),
            }
            ReleaseDC(Some(self.hwnd), hdc);
        }
    }

    unsafe fn paint_scene(&self, rt: &ID2D1RenderTarget) {
        let s = self.scale();
        let (w, h) = (self.shot.img.w as f32, self.shot.img.h as f32);
        // Reuse a single solid brush across the frame via SetColor instead of allocating ~40 COM brushes per WM_PAINT.
        let br = brush(rt, 0x000000, 0.45);
        let set = |rgb: u32, a: f32| br.SetColor(&gfx::col(rgb, a));

        // Until something is selected the whole screen dims evenly. Lighting up the window
        // under the mouse made the taskbar and the rest of the screen look highlighted apart.
        let lit = self.live_region();
        match lit {
            Some(r) => {
                let (l, t, rr, b) = (r.l as f32, r.t as f32, r.r as f32, r.b as f32);
                rt.FillRectangle(&rf(0.0, 0.0, w, t), &br);
                rt.FillRectangle(&rf(0.0, b, w, h), &br);
                rt.FillRectangle(&rf(0.0, t, l, b), &br);
                rt.FillRectangle(&rf(rr, t, w, b), &br);
            }
            None => rt.FillRectangle(&rf(0.0, 0.0, w, h), &br),
        }

        if let Some(r) = lit {
            rt.PushAxisAlignedClip(&r.f(), D2D1_ANTIALIAS_MODE_ALIASED);
            for a in &self.annots {
                a.draw(rt);
            }
            if let Some(a) = &self.current {
                a.draw(rt);
            }
            rt.PopAxisAlignedClip();

            let bw = (1.5 * s).max(1.0);
            let f = r.f();
            set(ACCENT, 1.0);
            rt.DrawRectangle(&rf(f.left - bw / 2.0, f.top - bw / 2.0, f.right + bw / 2.0, f.bottom + bw / 2.0), &br, bw, None);

            if self.region.is_some() || matches!(self.drag, Drag::NewRegion { .. }) {
                self.size_label(rt, &br, r, s);
            }
            if self.editing() {
                let hs = (7.0 * s).round();
                let (cx, cy) = ((f.left + f.right) / 2.0, (f.top + f.bottom) / 2.0);
                for (x, y) in [
                    (f.left, f.top),
                    (cx, f.top),
                    (f.right, f.top),
                    (f.left, cy),
                    (f.right, cy),
                    (f.left, f.bottom),
                    (cx, f.bottom),
                    (f.right, f.bottom),
                ] {
                    let hr = rf(x - hs / 2.0, y - hs / 2.0, x + hs / 2.0, y + hs / 2.0);
                    set(0xffffff, 1.0);
                    rt.FillRectangle(&hr, &br);
                    set(ACCENT, 1.0);
                    rt.DrawRectangle(&hr, &br, 1.0 * s, None);
                }
            }
        }

        if let Some(a) = self.selected.and_then(|i| self.annots.get(i)) {
            let (l, t, r, b) = a.bounds();
            set(0xffffff, 1.0);
            gfx::with(|g| rt.DrawRectangle(&rf(l - 4.0, t - 4.0, r + 4.0, b + 4.0), &br, 1.0 * s, &g.dash));
        }

        if self.typing {
            if let Some(a) = &self.current {
                let ([x, y], ch) = a.caret();
                set(a.color, 1.0);
                rt.DrawLine(v2(x + 1.0, y), v2(x + 1.0, y + ch), &br, (1.5 * s).max(1.0), None);
            }
        }

        self.paint_bars(rt, &br, s);

        let picking = self.region.is_none() || matches!(self.drag, Drag::NewRegion { .. } | Drag::Resize { .. });
        // Shift also squares shapes, snaps lines and types capitals: no magnifier in the way then.
        let shift = key_down(VK_SHIFT) && !self.typing && !matches!(self.drag, Drag::Draw | Drag::MoveAnnot { .. });
        let dropper = self.tool == Tool::Dropper && !self.bar_hit(self.mx, self.my).0;
        if (picking && self.magnifier) || shift || self.pick || dropper {
            self.magnifier(rt, &br, s);
        }
        if self.region.is_none() && matches!(self.drag, Drag::None) {
            if let Some((_, pr)) = crate::pin::click_through_pin_at(self.mx + self.shot.x, self.my + self.shot.y) {
                let l = (pr.left - self.shot.x) as f32;
                let t = (pr.top - self.shot.y) as f32;
                let r = (pr.right - self.shot.x) as f32;
                let b = (pr.bottom - self.shot.y) as f32;
                set(ACCENT, 1.0);
                gfx::with(|g| rt.DrawRectangle(&rf(l, t, r, b), &br, (2.0 * s).max(1.0), &g.dash));
                let lh = 22.0 * s;
                let mon = self.monitor_at(l as i32, t as i32).0;
                let above = t - lh - 6.0 * s >= mon.t as f32;
                let (lx, ly) = if above { (l, t - lh - 6.0 * s) } else { (l + 6.0 * s, t + 6.0 * s) };
                self.label(rt, &br, "Right-click to unlock pin", lx, ly, s);
            }
        }

        if let Some((text, rgb, x, y)) = &self.toast {
            self.toast(rt, &br, text, *rgb, (*x, *y), s);
        }
    }

    /// "Copied #RRGGBB" with a swatch, up and to the right of where it was copied.
    unsafe fn toast(&self, rt: &ID2D1RenderTarget, br: &ID2D1SolidColorBrush, text: &str, rgb: u32, (x, y): (i32, i32), s: f32) {
        let (mon, _) = self.monitor_at(x, y);
        let est_w = 170.0 * s;
        let lh = 24.0 * s;
        let mut lx = x as f32 + 16.0 * s;
        let mut ly = y as f32 - 16.0 * s - lh;
        if lx + est_w > mon.r as f32 {
            lx = x as f32 - 16.0 * s - est_w;
        }
        if ly < mon.t as f32 {
            ly = y as f32 + 16.0 * s;
        }
        self.label_with_swatch(rt, br, text, rgb, (lx, ly), s);
    }

    /// A label followed by a square of `rgb`. Its width and height.
    unsafe fn label_with_swatch(&self, rt: &ID2D1RenderTarget, br: &ID2D1SolidColorBrush, text: &str, rgb: u32, (x, y): (f32, f32), s: f32) -> (f32, f32) {
        let (lw, lh) = self.label(rt, br, text, x, y, s);
        let sw = lh - 6.0 * s;
        let sx = x + lw + 4.0 * s;
        let sr = rf(sx, y + 3.0 * s, sx + sw, y + 3.0 * s + sw);
        br.SetColor(&gfx::col(rgb, 1.0));
        rt.FillRectangle(&sr, br);
        br.SetColor(&gfx::col(contrast(rgb), 0.6));
        rt.DrawRectangle(&sr, br, 1.0, None);
        (lw + 4.0 * s + sw, lh)
    }

    unsafe fn label(&self, rt: &ID2D1RenderTarget, br: &ID2D1SolidColorBrush, text: &str, x: f32, y: f32, s: f32) -> (f32, f32) {
        let layout = gfx::with(|g| g.layout(text, 12.0 * s, false));
        let (tw, th) = gfx::text_size(&layout);
        let (px, py) = (7.0 * s, 3.0 * s);
        br.SetColor(&gfx::col(BAR_BG, 0.92));
        let r = rf(x, y, x + tw + px * 2.0, y + th + py * 2.0);
        rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 4.0 * s, radiusY: 4.0 * s }, br);
        br.SetColor(&gfx::col(0xffffff, 1.0));
        rt.DrawTextLayout(v2(x + px, y + py), &layout, br, D2D1_DRAW_TEXT_OPTIONS_NONE);
        (r.right - r.left, r.bottom - r.top)
    }

    unsafe fn size_label(&self, rt: &ID2D1RenderTarget, br: &ID2D1SolidColorBrush, r: IRect, s: f32) {
        let text = format!("{} × {}", r.w(), r.h());
        let lh = 22.0 * s;
        // Above the selection when it fits on that monitor, otherwise just inside its corner.
        let above = r.t as f32 - lh - 6.0 * s >= self.monitor_at(r.l, r.t).0.t as f32;
        let (x, y) = if above { (r.l as f32, r.t as f32 - lh - 6.0 * s) } else { (r.l as f32 + 6.0 * s, r.t as f32 + 6.0 * s) };
        self.label(rt, br, &text, x, y, s);
    }

    unsafe fn paint_bars(&self, rt: &ID2D1RenderTarget, br: &ID2D1SolidColorBrush, s: f32) {
        let Some(bars) = self.bars() else { return };
        for r in &bars.rects {
            let rr = D2D1_ROUNDED_RECT { rect: *r, radiusX: 7.0 * s, radiusY: 7.0 * s };
            br.SetColor(&gfx::col(BAR_BG, 0.96));
            rt.FillRoundedRectangle(&rr, br);
            br.SetColor(&gfx::col(0x5f6368, 0.6));
            rt.DrawRoundedRectangle(&rr, br, 1.0, None);
        }
        br.SetColor(&gfx::col(0x5f6368, 0.6));
        for r in &bars.seps {
            rt.DrawLine(v2(r.left, r.top), v2(r.left, r.bottom), br, 1.0, None);
        }
        let pressed = match self.drag {
            Drag::Button(b) => Some(b),
            _ => None,
        };
        for &(b, r) in &bars.items {
            let active = match b {
                Btn::Tool(t) => t == self.tool,
                Btn::Size(i) => (SIZES[i].0 - self.size).abs() < 0.01,
                Btn::Fill => self.fill,
                _ => false,
            };
            let inner = rf(r.left + 1.0 * s, r.top + 1.0 * s, r.right - 1.0 * s, r.bottom - 1.0 * s);
            let rr = D2D1_ROUNDED_RECT { rect: inner, radiusX: 5.0 * s, radiusY: 5.0 * s };
            if active {
                br.SetColor(&gfx::col(ACCENT, 1.0));
                rt.FillRoundedRectangle(&rr, br);
            } else if self.hot == Some(b) || pressed == Some(b) {
                br.SetColor(&gfx::col(BAR_HOVER, 1.0));
                rt.FillRoundedRectangle(&rr, br);
            }
            let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
            let k = 0.9 * s;
            rt.SetTransform(&affine(k, cx - 10.0 * k, cy - 10.0 * k));
            br.SetColor(&gfx::col(ICON, 1.0));
            self.icon(rt, b, br);
            rt.SetTransform(&Matrix3x2::identity());
        }

        if let (Some(b), None) = (self.hot, pressed) {
            if let Some((_, r)) = bars.items.iter().find(|(x, _)| *x == b) {
                let text = b.label();
                let lh = 22.0 * s;
                let top = bars.rects.iter().map(|r| r.top).fold(f32::MAX, f32::min);
                let bottom = bars.rects.iter().map(|r| r.bottom).fold(f32::MIN, f32::max);
                let y = if bars.below { bottom + 6.0 * s } else { top - 6.0 * s - lh };
                let (mon, _) = self.monitor_at(r.left as i32, r.top as i32);
                let y = if y + lh > mon.b as f32 { top - 6.0 * s - lh } else { y };
                let x = r.left.min(mon.r as f32 - 220.0 * s);
                self.label(rt, br, &text, x, y, s);
            }
        }
    }

    /// Toolbar glyphs, drawn in a 20×20 box.
    unsafe fn icon(&self, rt: &ID2D1RenderTarget, b: Btn, fg: &ID2D1SolidColorBrush) {
        gfx::with(|g| {
            let sw = 1.6;
            let st = &g.round;
            let line = |x0: f32, y0: f32, x1: f32, y1: f32| rt.DrawLine(v2(x0, y0), v2(x1, y1), fg, sw, st);
            let poly = |pts: &[(f32, f32)], close: bool, fill: bool| {
                if let Some(p) = g.path(|s| {
                    s.BeginFigure(v2(pts[0].0, pts[0].1), if fill { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW });
                    for &(x, y) in &pts[1..] {
                        s.AddLine(v2(x, y));
                    }
                    s.EndFigure(if close { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
                }) {
                    if fill {
                        rt.FillGeometry(&p, fg, None);
                    }
                    rt.DrawGeometry(&p, fg, sw, st);
                }
            };
            match b {
                Btn::Tool(Tool::Select) => poly(&[(6.0, 3.0), (6.0, 16.0), (9.3, 12.8), (11.6, 17.6), (13.6, 16.7), (11.4, 12.0), (15.8, 12.0)], true, false),
                Btn::Tool(Tool::Rect) => rt.DrawRectangle(&rf(3.0, 5.0, 17.0, 15.0), fg, sw, st),
                Btn::Tool(Tool::Ellipse) => rt.DrawEllipse(&D2D1_ELLIPSE { point: v2(10.0, 10.0), radiusX: 7.5, radiusY: 5.8 }, fg, sw, st),
                Btn::Tool(Tool::Arrow) => {
                    line(4.0, 16.0, 15.0, 5.0);
                    poly(&[(9.0, 5.0), (15.0, 5.0), (15.0, 11.0)], false, false);
                }
                Btn::Tool(Tool::Line) => line(4.0, 16.0, 16.0, 4.0),
                Btn::Tool(Tool::Pen) => {
                    if let Some(p) = g.path(|s| {
                        s.BeginFigure(v2(3.0, 14.0), D2D1_FIGURE_BEGIN_HOLLOW);
                        s.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v2(6.0, 3.0), point2: v2(9.0, 19.0), point3: v2(12.0, 9.0) });
                        s.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v2(13.5, 5.0), point2: v2(16.0, 6.0), point3: v2(17.0, 8.0) });
                        s.EndFigure(D2D1_FIGURE_END_OPEN);
                    }) {
                        rt.DrawGeometry(&p, fg, sw, st);
                    }
                }
                Btn::Tool(Tool::Highlighter) => {
                    fg.SetColor(&gfx::col(0xfdd835, 0.75));
                    rt.DrawLine(v2(4.0, 13.0), v2(16.0, 7.0), fg, 5.0, st);
                    fg.SetColor(&gfx::col(ICON, 1.0));
                    line(4.0, 17.0, 16.0, 17.0);
                }
                Btn::Tool(Tool::Text) => {
                    line(5.0, 4.5, 15.0, 4.5);
                    line(10.0, 4.5, 10.0, 16.0);
                }
                Btn::Tool(Tool::Dropper) => {
                    // Eyedropper pipette angled from top-right bulb to bottom-left tip.
                    poly(&[(12.5, 4.0), (16.0, 7.5), (13.8, 9.7), (10.3, 6.2)], true, true);
                    line(9.0, 5.5, 14.5, 11.0);
                    poly(&[(11.0, 7.5), (12.5, 9.0), (6.5, 15.0), (4.0, 16.0), (5.0, 13.5)], true, false);
                }
                Btn::Undo | Btn::Redo => {
                    let m = |x: f32| if b == Btn::Redo { 20.0 - x } else { x };
                    if let Some(p) = g.path(|s| {
                        s.BeginFigure(v2(m(5.0), 8.0), D2D1_FIGURE_BEGIN_HOLLOW);
                        s.AddLine(v2(m(12.0), 8.0));
                        s.AddArc(&D2D1_ARC_SEGMENT {
                            point: v2(m(12.0), 16.0),
                            size: D2D_SIZE_F { width: 4.0, height: 4.0 },
                            rotationAngle: 0.0,
                            sweepDirection: if b == Btn::Redo { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_CLOCKWISE },
                            arcSize: D2D1_ARC_SIZE_SMALL,
                        });
                        s.AddLine(v2(m(8.0), 16.0));
                        s.EndFigure(D2D1_FIGURE_END_OPEN);
                    }) {
                        rt.DrawGeometry(&p, fg, sw, st);
                    }
                    poly(&[(m(8.5), 4.5), (m(5.0), 8.0), (m(8.5), 11.5)], false, false);
                }
                Btn::Pin => {
                    poly(&[(7.0, 3.0), (13.0, 3.0), (12.0, 8.5), (15.0, 11.5), (5.0, 11.5), (8.0, 8.5)], true, false);
                    line(10.0, 11.5, 10.0, 17.5);
                }
                Btn::Save => {
                    line(10.0, 3.0, 10.0, 12.5);
                    poly(&[(6.0, 8.5), (10.0, 12.5), (14.0, 8.5)], false, false);
                    poly(&[(4.0, 12.5), (4.0, 16.5), (16.0, 16.5), (16.0, 12.5)], false, false);
                }
                Btn::Copy => {
                    let rr = D2D1_ROUNDED_RECT { rect: rf(7.5, 7.0, 16.0, 17.0), radiusX: 1.5, radiusY: 1.5 };
                    rt.DrawRoundedRectangle(&rr, fg, sw, st);
                    poly(&[(4.5, 13.5), (4.5, 4.5), (12.5, 4.5)], false, false);
                }
                Btn::Close => {
                    line(5.0, 5.0, 15.0, 15.0);
                    line(15.0, 5.0, 5.0, 15.0);
                }
                Btn::Size(i) => {
                    let r = [2.0, 3.5, 5.5][i];
                    rt.FillEllipse(&D2D1_ELLIPSE { point: v2(10.0, 10.0), radiusX: r, radiusY: r }, fg);
                }
                Btn::Fill => {
                    rt.FillRectangle(&rf(4.0, 5.0, 16.0, 15.0), fg);
                }
                Btn::Color(i) => {
                    let c = PALETTE[i].0;
                    let e = D2D1_ELLIPSE { point: v2(10.0, 10.0), radiusX: 6.5, radiusY: 6.5 };
                    fg.SetColor(&gfx::col(c, 1.0));
                    rt.FillEllipse(&e, fg);
                    if c == 0x111111 {
                        fg.SetColor(&gfx::col(0x80868b, 1.0));
                        rt.DrawEllipse(&e, fg, 1.0, None);
                    }
                    if c == self.color {
                        fg.SetColor(&gfx::col(ICON, 1.0));
                        let ring = D2D1_ELLIPSE { point: v2(10.0, 10.0), radiusX: 9.0, radiusY: 9.0 };
                        rt.DrawEllipse(&ring, fg, 1.6, None);
                    }
                }
                Btn::Custom => {
                    let custom = !PALETTE.iter().any(|p| p.0 == self.color);
                    let e = D2D1_ELLIPSE { point: v2(10.0, 10.0), radiusX: 6.5, radiusY: 6.5 };
                    if custom {
                        fg.SetColor(&gfx::col(self.color, 1.0));
                        rt.FillEllipse(&e, fg);
                        fg.SetColor(&gfx::col(ICON, 1.0));
                        let ring = D2D1_ELLIPSE { point: v2(10.0, 10.0), radiusX: 9.0, radiusY: 9.0 };
                        rt.DrawEllipse(&ring, fg, 1.6, None);
                    } else {
                        rt.DrawEllipse(&e, fg, 1.2, None);
                        rt.DrawLine(v2(10.0, 6.5), v2(10.0, 13.5), fg, 1.4, None);
                        rt.DrawLine(v2(6.5, 10.0), v2(13.5, 10.0), fg, 1.4, None);
                    }
                }
            }
        });
    }

    unsafe fn magnifier(&self, rt: &ID2D1RenderTarget, br: &ID2D1SolidColorBrush, s: f32) {
        let (mx, my) = (self.mx, self.my);
        let cells = 15;
        let cell = (8.0 * s).round();
        let size = cells as f32 * cell;
        let (mon, _) = self.monitor_at(mx, my);
        // The coordinates label, and the hint under it while picking a colour.
        let picking_color = self.pick || self.tool == Tool::Dropper;
        let label_h = if picking_color { 50.0 } else { 24.0 } * s;
        let mut x = mx as f32 + 22.0 * s;
        let mut y = my as f32 + 22.0 * s;
        if x + size > mon.r as f32 {
            x = mx as f32 - 22.0 * s - size;
        }
        if y + size + label_h > mon.b as f32 {
            y = my as f32 - 22.0 * s - size - label_h;
        }
        let dest = rf(x, y, x + size, y + size);
        br.SetColor(&gfx::col(0x000000, 1.0));
        rt.FillRectangle(&dest, br);

        let half = cells / 2;
        let src = IRect { l: mx - half, t: my - half, r: mx - half + cells, b: my - half + cells };
        if let Some(vis) = src.clip(&self.screen()) {
            let d = rf(
                x + (vis.l - src.l) as f32 * cell,
                y + (vis.t - src.t) as f32 * cell,
                x + (vis.r - src.l) as f32 * cell,
                y + (vis.b - src.t) as f32 * cell,
            );
            // Just the few pixels around the cursor, so it doesn't depend on how the screenshot is tiled.
            if let Some(bmp) = gfx::bitmap_of(rt, &self.shot.img, vis.l as u32, vis.t as u32, vis.w() as u32, vis.h() as u32) {
                rt.DrawBitmap(&bmp, Some(&d), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None);
            }
        }
        br.SetColor(&gfx::col(ACCENT, 0.35));
        let c0 = half as f32 * cell;
        rt.FillRectangle(&rf(x, y + c0, x + size, y + c0 + cell), br);
        rt.FillRectangle(&rf(x + c0, y, x + c0 + cell, y + size), br);
        br.SetColor(&gfx::col(0xffffff, 1.0));
        rt.DrawRectangle(&rf(x + c0, y + c0, x + c0 + cell, y + c0 + cell), br, 1.0, None);
        if self.sample > 1 {
            // The square a pick averages, outlined dark then light so it shows on any colour.
            let a = (half - self.sample / 2) as f32 * cell;
            let b = a + self.sample as f32 * cell;
            let sq = rf(x + a, y + a, x + b, y + b);
            br.SetColor(&gfx::col(0x000000, 0.8));
            rt.DrawRectangle(&sq, br, 3.0 * s, None);
            br.SetColor(&gfx::col(0xffffff, 1.0));
            rt.DrawRectangle(&sq, br, 1.5 * s, None);
        }
        br.SetColor(&gfx::col(0xffffff, 0.9));
        rt.DrawRectangle(&dest, br, 1.0, None);

        let rgb = self.sampled(mx, my);
        let avg = if self.sample > 1 { format!("   {0}×{0} average", self.sample) } else { String::new() };
        let text = format!("{}, {}   #{:06X}{avg}", mx + self.shot.x, my + self.shot.y, rgb);
        let ly = y + size + 4.0 * s;
        let (_, lh) = self.label_with_swatch(rt, br, &text, rgb, (x, ly), s);
        if picking_color {
            let hint = if self.pick {
                "Click to copy · scroll to average more pixels"
            } else {
                "Click to pick & copy · scroll to average more pixels"
            };
            self.label(rt, br, hint, x, ly + lh + 2.0 * s, s);
        }
    }
}

fn snap_angle(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = (dx * dx + dy * dy).sqrt();
    let step = std::f32::consts::FRAC_PI_4;
    let ang = (dy.atan2(dx) / step).round() * step;
    [a[0] + len * ang.cos(), a[1] + len * ang.sin()]
}

fn square(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let m = dx.abs().max(dy.abs());
    [a[0] + m * dx.signum(), a[1] + m * dy.signum()]
}

fn nudge_cursor(vk: VIRTUAL_KEY, n: i32) {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        match vk {
            VK_LEFT => p.x -= n,
            VK_RIGHT => p.x += n,
            VK_UP => p.y -= n,
            _ => p.y += n,
        }
        let _ = SetCursorPos(p.x, p.y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An editor on `shot` with a region picked and nothing drawn, without a window.
    fn editor(shot: Shot) -> Overlay {
        let (w, h) = (shot.img.w, shot.img.h);
        let mons = vec![(IRect { l: 0, t: 0, r: w as i32, b: h as i32 }, 1.5)];
        Overlay {
            hwnd: HWND::default(),
            rt: None,
            gdi: None,
            tiles: vec![],
            shot,
            wins: vec![],
            mons,
            region: Some(IRect { l: 400, t: 250, r: 1900, b: 1150 }),
            hover: None,
            mx: 1000,
            my: 700,
            drag: Drag::None,
            tool: Tool::Rect,
            color: 0xe53935,
            size: 6.0,
            fill: false,
            annots: vec![],
            undo: vec![],
            redo: vec![],
            drag_redo: vec![],
            current: None,
            typing: false,
            typing_orig: None,
            selected: None,
            hot: Some(Btn::Tool(Tool::Arrow)),
            magnifier: true,
            toolbar_items: settings::TB_DEFAULT,
            wheel: 0,
            pick: false,
            pick_used: false,
            sample: 1,
            toast: None,
            instant: false,
            pin: None,
        }
    }

    fn blank(w: u32, h: u32) -> Shot {
        Shot { x: 0, y: 0, img: Image { w, h, px: vec![255; (w * h * 4) as usize] } }
    }

    fn rect(x: f32, y: f32) -> Annot {
        Annot { tool: Tool::Rect, color: 0xe53935, size: 6.0, fill: false, scale: 1.0, pts: vec![[x, y], [x + 100.0, y + 80.0]], text: String::new() }
    }

    #[test]
    fn fill_flips_the_selected_shape() {
        let mut o = editor(blank(2400, 1500));
        o.annots = vec![rect(500.0, 300.0)];
        o.annots[0].fill = true;
        o.selected = Some(0);
        o.press(Btn::Fill);
        assert!(!o.annots[0].fill, "one press unfills a filled shape, whatever the next shape would get");
        assert!(!o.fill);
        assert_eq!(o.undo.len(), 1);
    }

    #[test]
    fn esc_deselects_before_closing() {
        let mut o = editor(blank(2400, 1500));
        o.annots = vec![rect(500.0, 300.0)];
        o.selected = Some(0);
        assert!(matches!(o.on_key(VK_ESCAPE, false), Act::None));
        assert_eq!(o.selected, None);
        assert!(matches!(o.on_key(VK_ESCAPE, false), Act::Close));
    }

    #[test]
    fn cancelled_move_puts_everything_back() {
        let mut o = editor(blank(2400, 1500));
        o.annots = vec![rect(500.0, 300.0)];
        o.redo = vec![vec![], vec![]];
        o.selected = Some(0);
        o.drag = Drag::MoveAnnot { idx: 0, lx: 520.0, ly: 320.0, moved: false };
        o.on_move(600, 400);
        assert_eq!(o.annots[0].pts[0], [580.0, 380.0]);
        // Keys mid-drag are ignored, so they can't push undo steps Esc would then undo instead.
        assert!(matches!(o.on_key(VK_RIGHT, false), Act::None));
        assert!(matches!(o.on_key(VK_F, false), Act::None));
        o.on_key(VK_ESCAPE, false);
        assert_eq!(o.annots[0].pts[0], [500.0, 300.0]);
        assert_eq!((o.undo.len(), o.redo.len()), (0, 2), "the redo steps are still there");
    }

    #[test]
    fn new_region_forgets_old_drawings() {
        let mut o = editor(blank(2400, 1500));
        o.tool = Tool::Select;
        o.undo = vec![vec![rect(500.0, 300.0)]];
        o.on_right();
        assert_eq!(o.region, None);
        assert!(o.undo.is_empty() && o.redo.is_empty(), "redo can't bring back drawings from the old region");
    }


    /// Four pixels left to right: red, green, blue, white; the rest black.
    fn stripes() -> Shot {
        let (w, h) = (2400u32, 1500u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        for (i, rgb) in [0xff0000u32, 0x00ff00, 0x0000ff, 0xffffff].iter().enumerate() {
            let p = ((700 * w + 999 + i as u32) * 4) as usize;
            px[p] = (rgb & 255) as u8;
            px[p + 1] = (rgb >> 8 & 255) as u8;
            px[p + 2] = (rgb >> 16) as u8;
        }
        Shot { x: 0, y: 0, img: Image { w, h, px } }
    }

    #[test]
    fn tapping_c_copies_the_pixel_under_the_cursor() {
        let mut o = editor(stripes());
        assert!(matches!(o.on_key(VK_C, false), Act::None), "nothing until C comes up");
        assert!(o.pick, "holding C shows the magnifier");
        o.on_key(VK_C, true); // a key repeat
        assert!(matches!(o.end_pick(), Act::CopyColor(0x00ff00, false)), "the editor stays open after selecting");
        assert!(!o.pick);
        assert!(matches!(o.end_pick(), Act::None), "a stray key-up copies nothing");

        o.region = None;
        o.on_key(VK_C, false);
        assert!(matches!(o.end_pick(), Act::CopyColor(0x00ff00, true)), "before selecting, a tap also closes");
    }

    #[test]
    fn hold_c_scroll_and_click_copies_an_average() {
        let mut o = editor(stripes());
        o.on_key(VK_C, false);
        o.on_wheel(120);
        assert_eq!(o.sample, 3);
        assert_eq!(o.size, 6.0, "scrolling with C held leaves the pen size alone");
        // 3×3 around (1000, 700): red, green and blue once each, six black.
        let want = o.shot.img.average(1000, 700, 3);
        assert_eq!(want, 0x1c1c1c);
        assert!(matches!(o.on_down(1000, 700, false), Act::CopyColor(c, false) if c == want));
        assert!(matches!(o.drag, Drag::None), "the click didn't start drawing");
        assert!(o.annots.is_empty());
        assert!(matches!(o.end_pick(), Act::None), "letting go after clicking copies nothing more");

        o.on_key(VK_C, false);
        for _ in 0..20 {
            o.on_wheel(120);
        }
        assert_eq!(o.sample, SAMPLE_MAX);
        for _ in 0..20 {
            o.on_wheel(-120);
        }
        assert_eq!(o.sample, 1);
        assert!(matches!(o.end_pick(), Act::None), "letting go after scrolling copies nothing");
    }

    #[test]
    fn average_leaves_out_what_is_off_the_image() {
        let img = Image { w: 2, h: 1, px: vec![0, 0, 255, 255, 255, 0, 0, 255] };
        assert_eq!(img.average(0, 0, 3), 0x800080, "red and blue, nothing for the missing pixels");
        assert_eq!(img.average(0, 0, 1), 0xff0000);
        assert_eq!(img.average(-10, -10, 3), 0);
    }

    #[test]
    fn dropper_picks_and_copies_color() {
        let mut o = editor(stripes());
        o.on_key(VIRTUAL_KEY(b'I' as u16), false);
        assert_eq!(o.tool, Tool::Dropper);
        // Clicking samples the pixel, sets active drawing colour, and copies hex.
        assert!(matches!(o.on_down(1000, 700, false), Act::CopyColor(0x00ff00, false)));
        assert_eq!(o.color, 0x00ff00);
        // Scrolling with dropper active changes sample size without changing stroke size.
        o.on_wheel(120);
        assert_eq!(o.sample, 3);
        assert_eq!(o.size, 6.0);
        // Dropper also works outside the selected region.
        assert!(matches!(o.on_down(10, 10, false), Act::CopyColor(0x000000, false)));
        assert_eq!(o.color, 0x000000);
    }

    /// Renders the editor off-screen to target/*.png so the UI can be looked at without
    /// opening a window or touching the mouse.
    #[test]
    fn render_scenes() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        // A made-up desktop: a gradient with a few light "windows", so no real screen is involved.
        let (w, h) = (2400u32, 1500u32);
        let mut px = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let win = (x / 300 + y / 250) % 3 == 0;
                px[i] = if win { 240 } else { (x * 255 / w) as u8 };
                px[i + 1] = if win { 236 } else { (y * 255 / h) as u8 };
                px[i + 2] = if win { 230 } else { 90 };
            }
        }
        let shot = Shot { x: 0, y: 0, img: Image { w, h, px } };
        let mut o = editor(shot);
        let mk = |t: Tool, c: u32, pts: Vec<[f32; 2]>, text: &str| Annot { tool: t, color: c, size: 6.0, fill: false, scale: 1.5, pts, text: text.into() };
        o.annots = vec![
            mk(Tool::Rect, 0xe53935, vec![[450.0, 300.0], [800.0, 500.0]], ""),
            mk(Tool::Ellipse, 0x43a047, vec![[850.0, 300.0], [1150.0, 500.0]], ""),
            mk(Tool::Arrow, 0x1e88e5, vec![[1200.0, 520.0], [1500.0, 320.0]], ""),
            mk(Tool::Line, 0x8e24aa, vec![[1550.0, 320.0], [1850.0, 500.0]], ""),
            mk(Tool::Pen, 0xfb8c00, (0..60).map(|i| [450.0 + i as f32 * 6.0, 650.0 + (i as f32 / 5.0).sin() * 40.0]).collect(), ""),
            mk(Tool::Highlighter, 0xfdd835, vec![[850.0, 650.0], [1150.0, 650.0]], ""),
            mk(Tool::Text, 0xffffff, vec![[450.0, 800.0]], "Hello there\nsecond line"),
        ];
        o.selected = Some(2);
        o.current = Some(mk(Tool::Text, 0xe53935, vec![[1000.0, 850.0]], "typing"));
        o.typing = true;

        let render = |o: &mut Overlay, name: &str| {
            let img = gfx::render_image(w, h, |rt| unsafe {
                o.tiles = gfx::tiles_of(rt, &o.shot.img, 0, 0, w, h);
                gfx::draw_tiles(rt, &o.tiles);
                o.paint_scene(rt);
            })
            .unwrap();
            gfx::save_image(&img, std::path::Path::new(&format!("target/{name}.png"))).unwrap();
        };
        render(&mut o, "scene-edit");

        o.typing = false;
        o.pick = true;
        o.sample = 5;
        o.toast = Some(("Copied #5A3C8F".into(), 0x5a3c8f, 1000, 700));
        render(&mut o, "scene-colour-pick");
        o.pick = false;
        o.sample = 1;
        o.toast = None;
        o.typing = true;

        o.typing = false;
        o.current = None;
        let exported = o.export().unwrap();
        gfx::save_image(&exported, std::path::Path::new("target/scene-export.png")).unwrap();

        o.region = None;
        o.hover = Some(IRect { l: 300, t: 200, r: 1700, b: 1000 });
        o.hot = None;
        render(&mut o, "scene-pick");
    }

    /// Memory after each step of a capture, in the order a real one takes them. Run with:
    /// cargo test --release mem_steps -- --ignored --nocapture
    #[test]
    #[ignore]
    fn mem_steps() {
        #[repr(C)]
        #[derive(Default)]
        struct Pmc { cb: u32, faults: u32, peak_ws: usize, ws: usize, a: usize, b: usize, c: usize, d: usize, pf: usize, peak_pf: usize, private: usize }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn K32GetProcessMemoryInfo(p: isize, m: *mut Pmc, cb: u32) -> i32;
        }
        let mut last = 0f64;
        let mut mem = |step: &str| {
            let mut m = Pmc { cb: size_of::<Pmc>() as u32, ..Default::default() };
            unsafe { K32GetProcessMemoryInfo(-1, &mut m, m.cb) };
            let p = m.private as f64 / 1048576.0;
            println!("MEM {step:<40} set aside {p:>7.1} MB  (+{:>6.1})   in RAM {:>7.1} MB", p - last, m.ws as f64 / 1048576.0);
            last = p;
        };
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        mem("start");
        let shot = capture::grab_screen(None).unwrap();
        mem("1. screen copied (GDI)");
        let g = GdiShot::new(&shot.img);
        mem("2. quick-start copies (plain + greyed)");
        drop(g);
        mem("   ...and freed again");
        warm_gpu_now();
        mem("3. graphics driver started");
        unsafe {
            open(Shot { x: shot.x, y: shot.y, img: shot.img.clone() }, false, Some((100, 100, 900, 700)), None);
            let _ = ShowWindow(HWND(OVERLAY_HWND.load(Ordering::Acquire)), SW_HIDE);
        }
        mem("4. editor window open (+ its own copy)");
        with(|o| {
            o.gdi = None;
            o.paint()
        });
        mem("5. first graphics-card frame");
        for _ in 0..30 {
            with(|o| o.paint());
        }
        mem("6. after 30 more frames");
        drop(shot);
        mem("7. test's own copy dropped");
    }

    /// Times each step of a capture on the real screen. Run with:
    /// cargo test --release bench_capture -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_capture() {
        use std::time::Instant;
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        fn time<R>(name: &str, n: usize, mut f: impl FnMut() -> R) -> R {
            let mut ms: Vec<f64> = Vec::new();
            let mut last = None;
            for _ in 0..n {
                let t = Instant::now();
                last = Some(f());
                ms.push(t.elapsed().as_secs_f64() * 1000.0);
            }
            ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!("BENCH {name:<28} median {:>8.3} ms   min {:>8.3} ms", ms[ms.len() / 2], ms[0]);
            last.unwrap()
        }
        let t0 = Instant::now();
        warm_gpu_now();
        println!("BENCH {:<28} once   {:>8.3} ms", "warm_gpu (D3D11 device)", t0.elapsed().as_secs_f64() * 1000.0);
        let dev = warm_device();
        println!("BENCH gpu device: {}", dev.is_some());
        time("grab_screen GDI", 9, || capture::grab_screen(None).unwrap());
        let shot = time("grab_screen", 15, || capture::grab_screen(dev.as_ref()).unwrap());
        println!("BENCH screen {}x{}", shot.img.w, shot.img.h);
        time("window_rects + monitors", 15, || (capture::window_rects(), capture::monitors()));
        time("GdiShot::new", 9, || GdiShot::new(&shot.img));
        let (w, h) = (shot.img.w, shot.img.h);

        // A hidden window the size of the desktop, as the editor has, to time real frames.
        let hwnd = unsafe {
            open(Shot { x: shot.x, y: shot.y, img: shot.img.clone() }, false, Some((100, 100, 900, 700)), None);
            let h = HWND(OVERLAY_HWND.load(Ordering::Acquire));
            let _ = ShowWindow(h, SW_HIDE);
            h
        };
        assert!(!hwnd.is_invalid());
        let first = Instant::now();
        with(|o| {
            o.gdi = None;
            o.paint()
        });
        println!("BENCH {:<28} once   {:>8.3} ms", "first frame (target+upload)", first.elapsed().as_secs_f64() * 1000.0);
        time("frame: region picked", 60, || with(|o| o.paint()));
        with(|o| {
            o.region = None;
            o.magnifier = true;
        });
        time("frame: picking + magnifier", 60, || {
            with(|o| {
                o.mx = (o.mx + 7) % w as i32;
                o.my = (o.my + 5) % h as i32;
                o.update_hover();
                o.paint()
            })
        });
        with(|o| o.region = Some(IRect { l: 0, t: 0, r: w as i32, b: h as i32 }));
        let img = time("export full (no drawings)", 15, || with(|o| o.export()).unwrap());
        with(|o| o.annots = vec![rect(100.0, 100.0), rect(300.0, 300.0)]);
        time("export full (2 shapes)", 9, || with(|o| o.export()).unwrap());
        close();
        time("scale_image 50%", 5, || gfx::scale_image(&img, 50).unwrap());
        let dir = std::env::temp_dir().join(format!("ss-bench-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        time("write_raw (last copy)", 9, || img.write_raw(&dir.join("last.bin")).unwrap());
        time("read_raw", 9, || Image::read_raw(&dir.join("last.bin")).unwrap());
        time("save PNG", 5, || gfx::save_image(&img, &dir.join("s.png")).unwrap());
        println!("BENCH PNG size {} KB", std::fs::metadata(dir.join("s.png")).unwrap().len() / 1024);
        time("save JPEG", 5, || gfx::save_image(&img, &dir.join("s.jpg")).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A drag keeps both the pixel it started on and the one it ended on, either way round.
    /// With "copy as soon as I select", picking an area copies it at once; without, it stays open.
    #[test]
    fn instant_copy_copies_on_select() {
        for instant in [true, false] {
            let mut o = editor(blank(2400, 1500));
            o.region = None;
            o.instant = instant;
            o.on_down(100, 100, false);
            let act = o.on_up(600, 400);
            assert_eq!(matches!(act, Act::Copy), instant, "drag, instant={instant}");
            assert!(o.region.is_some());

            let mut o = editor(blank(2400, 1500));
            o.region = None;
            o.instant = instant;
            assert_eq!(matches!(o.on_key(VK_F, false), Act::Copy), instant, "F, instant={instant}");
        }
    }

    /// Drawing on a pin: Enter and double-click put it back on the pin instead of copying.
    #[test]
    fn pin_edit_finishes_back_on_the_pin() {
        let mut o = editor(blank(2400, 1500));
        assert!(matches!(o.on_key(VK_RETURN, false), Act::Copy));
        o.pin = Some(42);
        assert!(matches!(o.on_key(VK_RETURN, false), Act::Pin));
        o.tool = Tool::Select;
        assert!(matches!(o.on_down(1000, 700, true), Act::Pin));
    }

    #[test]
    fn drag_includes_both_end_pixels() {
        let down = IRect::pixels(10, 20, 14, 23);
        let up = IRect::pixels(14, 23, 10, 20);
        assert_eq!((down.l, down.t, down.w(), down.h()), (10, 20, 5, 4));
        assert_eq!((up.l, up.t, up.w(), up.h()), (10, 20, 5, 4));
        assert!(down.contains(10, 20) && down.contains(14, 23));
    }

    /// Saving over a file replaces it whole and leaves no temporary file behind.
    #[test]
    fn save_replaces_and_cleans_up() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let dir = std::env::temp_dir().join(format!("ss-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        std::fs::write(&path, b"old contents").unwrap();
        let img = Image { w: 4, h: 3, px: vec![200; 48] };
        gfx::save_image(&img, &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[1..4], b"PNG");
        assert!(!dir.join(format!("shot.png.{}.tmp", std::process::id())).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Automatic saves never replace a file: two saves with the same name both survive, and a
    /// name that's already taken (even by another save part-way through) is skipped.
    #[test]
    fn automatic_saves_never_replace() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let dir = std::env::temp_dir().join(format!("ss-autosave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("shot.png"), b"someone else's").unwrap();
        let a = Image { w: 4, h: 3, px: vec![10; 48] };
        let b = Image { w: 5, h: 2, px: vec![90; 40] };
        let pa = gfx::save_new_image(&a, &dir, "shot").unwrap();
        let pb = gfx::save_new_image(&b, &dir, "shot").unwrap();
        assert_eq!(pa, dir.join("shot (2).png"));
        assert_eq!(pb, dir.join("shot (3).png"));
        assert_eq!(std::fs::read(dir.join("shot.png")).unwrap(), b"someone else's");
        for p in [&pa, &pb] {
            assert_eq!(&std::fs::read(p).unwrap()[1..4], b"PNG");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "no temporary files left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A resize too big to hold fails rather than copying the original size.
    #[test]
    fn oversized_resize_fails() {
        // Pixels are never read: the size check comes first.
        let huge = Image { w: 6000, h: 6000, px: Vec::new() };
        assert!(gfx::scale_image(&huge, 200).is_none());
    }

    /// Cropping gives the same pixels as drawing through Direct2D, and copies resize.
    #[test]
    fn crop_and_scale() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let (w, h) = (300u32, 200u32);
        let px = (0..w * h * 4).map(|i| if i % 4 == 3 { 255 } else { (i * 7 % 251) as u8 }).collect();
        let img = Image { w, h, px };
        let crop = img.crop(40, 30, 120, 90);
        let drawn = gfx::render_image(120, 90, |rt| gfx::draw_tiles(rt, &gfx::tiles_of(rt, &img, 40, 30, 120, 90))).unwrap();
        assert_eq!(crop.px, drawn.px);
        let big = gfx::scale_image(&crop, 150).unwrap();
        assert_eq!((big.w, big.h, big.px.len()), (180, 135, 180 * 135 * 4));
    }

    /// An image wider than any GPU texture still comes out whole, via tiles.
    #[test]
    fn tiles_cover_wide_images() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let (w, h) = (20_000u32, 40u32);
        let mut px = vec![255u8; (w * h * 4) as usize];
        for x in 0..w {
            for y in 0..h {
                px[((y * w + x) * 4) as usize] = (x % 251) as u8;
            }
        }
        let img = Image { w, h, px };
        let out = gfx::render_image(w, h, |rt| gfx::draw_tiles(rt, &gfx::tiles_of(rt, &img, 0, 0, w, h))).unwrap();
        for x in [0, 16_383, 16_384, 19_999] {
            assert_eq!(out.pixel(x, 20), img.pixel(x, 20), "pixel at x = {x}");
        }
    }
}

