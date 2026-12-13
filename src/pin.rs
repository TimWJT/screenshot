//! Screenshots pinned to the screen as small always-on-top windows.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::Image;
use crate::util::{colorref, hinstance, timestamp_name, wide, x_lparam, y_lparam};
use crate::{dialogs, gfx, settings};

struct Pin {
    num: u32,
    img: Image,
    /// Cached GDI DIB section for fast repaints without re-uploading from RAM each frame.
    gdi: Option<(HDC, HBITMAP, HGDIOBJ)>,
    zoom: f32,
    alpha: u8,
    click_through: bool,
    /// True after enabling click-through while the pin still has focus (Tab undoes it until click-off).
    ct_pending: bool,
    /// Short on-pin feedback pill ("Click-through · Tab to undo", "Unlocked").
    badge: Option<String>,
    /// Cursor offset inside the window while dragging.
    grab: Option<POINT>,
    /// Scrolling not yet acted on: touchpads send many small steps per notch.
    wheel: i32,
    /// The editor drawing on this pin, while it's open; the pin is hidden until it ends.
    editing: Option<HANDLE>,
}

#[derive(Clone, Debug)]
pub struct PinInfo {
    pub hwnd: HWND,
    pub num: u32,
    pub w: u32,
    pub h: u32,
    pub click_through: bool,
}

impl Drop for Pin {
    fn drop(&mut self) {
        if let Some(h) = self.editing.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        free_gdi(self.gdi.take());
    }
}

fn free_gdi(gdi: Option<(HDC, HBITMAP, HGDIOBJ)>) {
    if let Some((dc, bmp, old)) = gdi {
        unsafe {
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
        }
    }
}

fn make_pin_gdi(img: &Image) -> Option<(HDC, HBITMAP, HGDIOBJ)> {
    unsafe {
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
        if bits.is_null() {
            let _ = DeleteObject(bmp.into());
            return None;
        }
        std::ptr::copy_nonoverlapping(img.px.as_ptr(), bits as *mut u8, img.px.len());
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            let _ = DeleteObject(bmp.into());
            return None;
        }
        let old = SelectObject(dc, bmp.into());
        Some((dc, bmp, old))
    }
}

thread_local! {
    static PINS: RefCell<HashMap<isize, Pin>> = RefCell::new(HashMap::new());
    static NEXT_NUM: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
}

fn with_pin<R>(hwnd: HWND, f: impl FnOnce(&mut Pin) -> R) -> Option<R> {
    PINS.with(|pins| {
        let mut map = pins.try_borrow_mut().ok()?;
        map.get_mut(&(hwnd.0 as isize)).map(f)
    })
}

pub const CLASS: PCWSTR = w!("TimWJT.Screenshot.Pin");
const BORDER: i32 = 1;
/// wParam bit for "left button down" in mouse messages.
const MK_LBUTTON: usize = 0x0001;

pub fn count() -> usize {
    PINS.with(|p| p.borrow().len())
}

/// Pins open in every capture process. Each capture runs in its own process, so `count`
/// alone rarely sees more than one.
fn count_all() -> usize {
    let mut n = 0;
    unsafe {
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, after, CLASS, None) {
            n += 1;
            after = Some(h);
        }
    }
    n
}

/// Is any pin open, in any capture process?
pub fn any_open() -> bool {
    unsafe { FindWindowW(CLASS, None).is_ok() }
}

/// Close every pin, including those owned by other capture processes.
pub fn close_all() {
    unsafe {
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, after, CLASS, None) {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            after = Some(h);
        }
    }
}

pub fn list() -> Vec<PinInfo> {
    let mut out: Vec<PinInfo> = PINS.with(|ps| {
        ps.borrow()
            .iter()
            .map(|(&id, p)| PinInfo {
                hwnd: HWND(id as *mut _),
                num: p.num,
                w: p.img.w,
                h: p.img.h,
                click_through: p.click_through,
            })
            .collect()
    });
    out.sort_by_key(|p| p.num);
    out
}

pub fn any_click_through() -> bool {
    PINS.with(|ps| ps.borrow().values().any(|p| p.click_through))
}

pub fn set_click_through(hwnd: HWND, on: bool) {
    let focused = unsafe { GetFocus() == hwnd || GetForegroundWindow() == hwnd };
    let changed = with_pin(hwnd, |p| {
        if p.click_through == on {
            return false;
        }
        p.click_through = on;
        if on {
            p.grab = None;
            p.ct_pending = focused;
            p.badge = Some(if focused { "Click-through · Tab to undo".into() } else { "Click-through".into() });
        } else {
            p.ct_pending = false;
            p.badge = Some("Unlocked".into());
        }
        true
    });
    if changed != Some(true) {
        return;
    }
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let bits = WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0;
        let next = if on { ex | bits } else { ex & !bits };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        if on {
            let _ = ReleaseCapture();
            if focused {
                let _ = KillTimer(Some(hwnd), TIMER_BADGE);
            } else {
                SetTimer(Some(hwnd), TIMER_BADGE, 1400, None);
                crate::notify_click_through();
            }
        } else {
            SetTimer(Some(hwnd), TIMER_BADGE, 800, None);
            crate::util::force_foreground(hwnd);
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = UpdateWindow(hwnd);
    }
}

pub fn unlock_all() {
    let locked: Vec<HWND> = PINS.with(|ps| {
        ps.borrow()
            .iter()
            .filter(|(_, p)| p.click_through)
            .map(|(&id, _)| HWND(id as *mut _))
            .collect()
    });
    for h in locked {
        set_click_through(h, false);
    }
}

pub fn bring_to_front(hwnd: HWND) {
    if with_pin(hwnd, |_| ()).is_none() {
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        crate::util::force_foreground(hwnd);
    }
}

pub fn reset_view(hwnd: HWND) {
    if let Some((w, h)) = with_pin(hwnd, |p| {
        p.zoom = 1.0;
        p.alpha = 255;
        (p.img.w, p.img.h)
    }) {
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            resize(hwnd, w, h, 1.0, None);
        }
    }
}

pub fn close_one(hwnd: HWND) {
    if with_pin(hwnd, |_| ()).is_none() {
        return;
    }
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// Topmost visible click-through pin covering screen point `(sx, sy)`, across all processes.
pub fn click_through_pin_at(sx: i32, sy: i32) -> Option<(HWND, RECT)> {
    unsafe {
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, after, CLASS, None) {
            if IsWindowVisible(h).as_bool() {
                let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
                if ex & WS_EX_TRANSPARENT.0 != 0 {
                    let mut r = RECT::default();
                    if GetWindowRect(h, &mut r).is_ok() && sx >= r.left && sx < r.right && sy >= r.top && sy < r.bottom {
                        return Some((h, r));
                    }
                }
            }
            after = Some(h);
        }
    }
    None
}

pub fn open(img: Image, x: i32, y: i32) {
    unsafe {
        static REGISTERED: std::sync::Once = std::sync::Once::new();
        REGISTERED.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS | CS_DROPSHADOW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance(),
                hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let (w, h) = (img.w as i32 + BORDER * 2, img.h as i32 + BORDER * 2);
        let gdi = make_pin_gdi(&img);
        let num = NEXT_NUM.with(|n| {
            let v = n.get();
            n.set(v + 1);
            v
        });
        let pin = Pin { num, img, gdi, zoom: 1.0, alpha: 255, click_through: false, ct_pending: false, badge: None, grab: None, wheel: 0, editing: None };
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            CLASS,
            w!("Pinned screenshot"),
            WS_POPUP,
            x - BORDER,
            y - BORDER,
            w,
            h,
            None,
            None,
            Some(hinstance()),
            None,
        ) else {
            return;
        };
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        PINS.with(|p| p.borrow_mut().insert(hwnd.0 as isize, pin));
        let _ = ShowWindow(hwnd, SW_SHOW);
        crate::util::force_foreground(hwnd);
    }
}

unsafe fn resize(hwnd: HWND, img_w: u32, img_h: u32, zoom: f32, anchor: Option<POINT>) {
    let mut r = RECT::default();
    let _ = GetWindowRect(hwnd, &mut r);
    let w = (img_w as f32 * zoom).round() as i32 + BORDER * 2;
    let h = (img_h as f32 * zoom).round() as i32 + BORDER * 2;
    // Keep the point under the cursor still while zooming.
    let (x, y) = match anchor {
        Some(a) => {
            let fx = (a.x - r.left) as f32 / (r.right - r.left).max(1) as f32;
            let fy = (a.y - r.top) as f32 / (r.bottom - r.top).max(1) as f32;
            (a.x - (fx * w as f32).round() as i32, a.y - (fy * h as f32).round() as i32)
        }
        None => (r.left, r.top),
    };
    let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS);
    let _ = InvalidateRect(Some(hwnd), None, false);
    let _ = UpdateWindow(hwnd);
}

const CMD_COPY: usize = 1;
const CMD_SAVE: usize = 2;
const CMD_ZOOM: usize = 3;
const CMD_CLOSE: usize = 4;
const CMD_CLOSE_ALL: usize = 5;
const CMD_SAVE_AS: usize = 6;
const CMD_EDIT: usize = 7;
const CMD_CLICK_THROUGH: usize = 8;
/// Checks whether the editor drawing on a pin has ended.
const TIMER_EDIT: usize = 1;
/// Hides the short on-pin feedback pill ("Click-through", "Unlocked").
const TIMER_BADGE: usize = 2;

unsafe fn draw_badge(hwnd: HWND, dc: HDC, cw: i32, ch: i32, text: &str, accent: u32) {
    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
    let px = |v: i32| v * dpi / 96;
    let mut t = wide(text);
    let len = (t.len() - 1) as i32;
    let font = CreateFontW(-px(13), 0, 0, 0, FW_SEMIBOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH.0 as u32, w!("Segoe UI"));
    let old_font = if !font.is_invalid() { Some(SelectObject(dc, font.into())) } else { None };
    let mut tr = RECT::default();
    DrawTextW(dc, &mut t[..len as usize], &mut tr, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    let pad_x = px(10);
    let pad_y = px(5);
    let bw = (tr.right - tr.left + pad_x * 2).min((cw - px(8)).max(px(20)));
    let bh = (tr.bottom - tr.top + pad_y * 2).min((ch - px(8)).max(px(16)));
    let bx = (cw - bw) / 2;
    let by = ((ch - bh) / 2).clamp(px(4), px(12));
    let rad = px(8);

    let bg = CreateSolidBrush(colorref(0x202124));
    let pen = CreatePen(PS_SOLID, 1, colorref(accent));
    let old_br = SelectObject(dc, bg.into());
    let old_pen = SelectObject(dc, pen.into());
    let _ = RoundRect(dc, bx, by, bx + bw, by + bh, rad, rad);
    SelectObject(dc, old_br);
    SelectObject(dc, old_pen);
    let _ = DeleteObject(bg.into());
    let _ = DeleteObject(pen.into());

    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, colorref(0xffffff));
    let inset = px(4);
    let mut box_r = RECT { left: bx + inset, top: by, right: bx + bw - inset, bottom: by + bh };
    DrawTextW(dc, &mut t[..len as usize], &mut box_r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);

    if let Some(old) = old_font {
        SelectObject(dc, old);
        let _ = DeleteObject(font.into());
    }
}

/// Hide the pin and open it in the editor, where it sits, to draw on. Finishing there puts the
/// result back here (`replace`); however the editor ends, the pin comes back (`TIMER_EDIT`).
unsafe fn start_edit(hwnd: HWND) {
    if crate::capture_busy() {
        let shown = with_pin(hwnd, |p| {
            if p.editing.is_none() && !p.ct_pending {
                p.badge = Some("Capture already open".into());
                return true;
            }
            false
        });
        if shown == Some(true) {
            SetTimer(Some(hwnd), TIMER_BADGE, 1400, None);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        return;
    }
    // Checked here too, before the pin is hidden, so it can say so without a flash. The
    // editor checks again against what it actually captured.
    let screen = {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN};
        (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    };
    if with_pin(hwnd, |p| p.img.w as i64 > screen.0 as i64 || p.img.h as i64 > screen.1 as i64) == Some(true) {
        crate::error_box(hwnd, "This screenshot is bigger than your screen, so it can't be drawn on without cutting part of it off. It hasn't been changed.");
        return;
    }
    let Some(img) = with_pin(hwnd, |p| p.editing.is_none().then(|| p.img.clone())).flatten() else { return };
    let id = hwnd.0 as isize;
    let path = crate::capture::pin_edit_path(id);
    if img.write_raw(&path).is_err() {
        crate::error_box(hwnd, "Could not open this pin to draw on. The temp folder may be full; try again.");
        return;
    }
    let mut r = RECT::default();
    let _ = GetWindowRect(hwnd, &mut r);
    // Out of the way before the editor takes its screenshot, which it lays the image over.
    let _ = ShowWindow(hwnd, SW_HIDE);
    let _ = windows::Win32::Graphics::Dwm::DwmFlush();
    match crate::edit_pin(id, r.left + BORDER, r.top + BORDER) {
        Some(h) => {
            with_pin(hwnd, |p| p.editing = Some(h));
            SetTimer(Some(hwnd), TIMER_EDIT, 200, None);
        }
        None => {
            let _ = std::fs::remove_file(&path);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
}

/// The editor has finished drawing on pin `id`: show `img` there instead, at (x, y), keeping
/// its zoom and see-through level. Opens a new pin if that one has been closed since.
pub fn replace(id: isize, img: Image, x: i32, y: i32) {
    let hwnd = HWND(id as *mut _);
    let (w, h) = (img.w, img.h);
    let mut gdi = make_pin_gdi(&img);
    let mut img = Some(img);
    let Some(zoom) = with_pin(hwnd, |p| {
        let gdi = gdi.take();
        p.img = img.take().unwrap();
        free_gdi(std::mem::replace(&mut p.gdi, gdi));
        p.zoom
    }) else {
        free_gdi(gdi);
        if let Some(img) = img {
            open(img, x, y);
        }
        return;
    };
    unsafe {
        let pw = (w as f32 * zoom).round() as i32 + BORDER * 2;
        let ph = (h as f32 * zoom).round() as i32 + BORDER * 2;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x - BORDER, y - BORDER, pw, ph, SWP_NOACTIVATE);
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = ShowWindow(hwnd, SW_SHOW);
        crate::util::force_foreground(hwnd);
    }
}

/// The zoom after `steps` wheel notches from `zoom`: 10% a notch, or 3% with Shift. Passing
/// through actual size stops there, so it's easy to get back to; leaving it always works.
fn next_zoom(zoom: f32, steps: i32, fine: bool) -> f32 {
    let step = if fine { 1.03f32 } else { 1.1f32 };
    let z = (zoom * step.powi(steps)).clamp(0.1, 8.0);
    let crossed = (zoom < 1.0 && z > 1.0) || (zoom > 1.0 && z < 1.0);
    if crossed || (z - 1.0).abs() < 0.001 {
        1.0
    } else {
        z
    }
}

unsafe fn command(hwnd: HWND, cmd: usize) {
    match cmd {
        CMD_COPY => {
            let Some(img) = with_pin(hwnd, |p| p.img.clone()) else { return };
            // The same size and autosave as copying from the editor.
            let scaled = match crate::copy_size(&img) {
                Ok(s) => s,
                Err(msg) => return crate::error_box(hwnd, &msg),
            };
            if gfx::copy_image(hwnd, scaled.as_ref().unwrap_or(&img)) {
                drop(scaled);
                crate::after_copy(&img);
            } else {
                crate::error_box(hwnd, "Could not copy to the clipboard. Another app may be using it; try again.");
            }
        }
        CMD_SAVE => {
            let Some(img) = with_pin(hwnd, |p| p.img.clone()) else { return };
            match crate::save_to_folder(&img) {
                Ok(path) => crate::notify_saved(&path),
                Err(msg) => crate::error_box(hwnd, &msg),
            }
        }
        CMD_SAVE_AS => {
            let Some(img) = with_pin(hwnd, |p| p.img.clone()) else { return };
            if let Some(path) = dialogs::save_as(hwnd, &settings::get().save_path(), &timestamp_name()) {
                match gfx::save_image(&img, &path) {
                    Ok(()) => crate::notify_saved(&path),
                    Err(e) => crate::error_box(hwnd, &format!("Could not save {}\n\n{e}", path.display())),
                }
            }
        }
        CMD_ZOOM => {
            if let Some((w, h)) = with_pin(hwnd, |p| {
                p.zoom = 1.0;
                (p.img.w, p.img.h)
            }) {
                resize(hwnd, w, h, 1.0, None);
            }
        }
        CMD_CLOSE => {
            let _ = DestroyWindow(hwnd);
        }
        CMD_CLOSE_ALL => close_all(),
        CMD_EDIT => start_edit(hwnd),
        CMD_CLICK_THROUGH => {
            let on = with_pin(hwnd, |p| !p.click_through).unwrap_or(false);
            set_click_through(hwnd, on);
        }
        _ => {}
    }
}

unsafe fn matches_custom_close(cfg: &settings::Config, vk: u32, ctrl: bool, alt: bool, shift: bool) -> bool {
    if cfg.pin_close_vk == 0 || vk != cfg.pin_close_vk {
        return false;
    }
    let want_ctrl = cfg.pin_close_mods & MOD_CONTROL.0 != 0;
    let want_alt = cfg.pin_close_mods & MOD_ALT.0 != 0;
    let want_shift = cfg.pin_close_mods & MOD_SHIFT.0 != 0;
    ctrl == want_ctrl && alt == want_alt && shift == want_shift
}

fn close_hint(cfg: &settings::Config) -> String {
    if cfg.pin_close_vk != 0 {
        format!("Close\t{}", settings::hotkey_name(cfg.pin_close_mods, cfg.pin_close_vk))
    } else if cfg.pin_close_delete {
        "Close\tDel".into()
    } else if cfg.pin_close_esc {
        "Close\tEsc".into()
    } else {
        "Close".into()
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            with_pin(hwnd, |p| {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let (cw, ch) = (rc.right, rc.bottom);
                if cw <= 0 || ch <= 0 {
                    return;
                }
                let (dw, dh) = (cw - BORDER * 2, ch - BORDER * 2);
                let border_col = if p.ct_pending {
                    0xfb8c00
                } else if p.click_through {
                    0x404040
                } else {
                    crate::overlay::ACCENT
                };

                // Double-buffer so the border fill and scaled image land on screen in one atomic blit
                // (prevents 1-frame border flashes and stale-pixel glitches while scroll-resizing).
                let mem_dc = CreateCompatibleDC(Some(dc));
                let mem_bmp = if !mem_dc.is_invalid() { CreateCompatibleBitmap(dc, cw, ch) } else { HBITMAP::default() };
                let (target, buffered) = if !mem_dc.is_invalid() && !mem_bmp.is_invalid() {
                    let old = SelectObject(mem_dc, mem_bmp.into());
                    (mem_dc, Some(old))
                } else {
                    (dc, None)
                };

                let border = CreateSolidBrush(colorref(border_col));
                FillRect(target, &rc, border);
                let _ = DeleteObject(border.into());

                // Smooth only when shrinking: zoomed in, every pixel stays a sharp square, so
                // zooming to inspect detail works and big pins redraw quickly.
                if dw < p.img.w as i32 || dh < p.img.h as i32 {
                    SetStretchBltMode(target, HALFTONE);
                    let _ = SetBrushOrgEx(target, 0, 0, None);
                } else {
                    SetStretchBltMode(target, COLORONCOLOR);
                }

                if let Some((src_dc, _, _)) = p.gdi {
                    let _ = StretchBlt(target, BORDER, BORDER, dw, dh, Some(src_dc), 0, 0, p.img.w as i32, p.img.h as i32, SRCCOPY);
                } else {
                    let bi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: p.img.w as i32,
                            biHeight: -(p.img.h as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    StretchDIBits(
                        target,
                        BORDER,
                        BORDER,
                        dw,
                        dh,
                        0,
                        0,
                        p.img.w as i32,
                        p.img.h as i32,
                        Some(p.img.px.as_ptr() as *const _),
                        &bi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }

                if let Some(text) = &p.badge {
                    let pill_accent = if p.click_through { 0xfb8c00 } else { crate::overlay::ACCENT };
                    draw_badge(hwnd, target, cw, ch, text, pill_accent);
                }

                if let Some(old) = buffered {
                    let _ = BitBlt(dc, 0, 0, cw, ch, Some(mem_dc), 0, 0, SRCCOPY);
                    SelectObject(mem_dc, old);
                    let _ = DeleteObject(mem_bmp.into());
                    let _ = DeleteDC(mem_dc);
                } else if !mem_dc.is_invalid() {
                    let _ = DeleteDC(mem_dc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if with_pin(hwnd, |p| {
                p.grab = Some(POINT { x: x_lparam(lp), y: y_lparam(lp) });
            })
            .is_some()
            {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(g) = with_pin(hwnd, |p| p.grab).flatten().filter(|_| wp.0 & MK_LBUTTON != 0) {
                let mut c = POINT::default();
                let _ = GetCursorPos(&mut c);
                let _ = SetWindowPos(hwnd, None, c.x - g.x, c.y - g.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            with_pin(hwnd, |p| p.grab = None);
            let _ = ReleaseCapture();
            LRESULT(0)
        }
        // Lost the mouse mid-drag (a capture started, Alt+Tab): stop following it.
        WM_CAPTURECHANGED => {
            with_pin(hwnd, |p| p.grab = None);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let alt = GetKeyState(VK_MENU.0 as i32) < 0;
            let cfg = settings::get();
            if (alt && cfg.pin_close_alt_dblclick) || (!alt && cfg.pin_close_dblclick) {
                command(hwnd, CMD_CLOSE);
            }
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            if settings::get().pin_close_middle {
                command(hwnd, CMD_CLOSE);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16;
            let alt = GetKeyState(VK_MENU.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let action = with_pin(hwnd, |p| {
                // One step per full notch (120), however finely the device reports it.
                p.wheel += delta as i32;
                let steps = p.wheel / WHEEL_DELTA as i32;
                if steps == 0 {
                    return None;
                }
                p.wheel -= steps * WHEEL_DELTA as i32;
                if alt {
                    let a = p.alpha as i32 + steps * 25;
                    p.alpha = a.clamp(40, 255) as u8;
                    Some((Some(p.alpha), None))
                } else {
                    let old = p.zoom;
                    p.zoom = next_zoom(old, steps, shift);
                    // Already as big or small as it goes: nothing to move or repaint.
                    (p.zoom != old).then_some((None, Some((p.img.w, p.img.h, p.zoom))))
                }
            })
            .flatten();
            if let Some((alpha, zoom)) = action {
                if let Some(a) = alpha {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), a, LWA_ALPHA);
                }
                if let Some((w, h, z)) = zoom {
                    resize(hwnd, w, h, z, Some(POINT { x: x_lparam(lp), y: y_lparam(lp) }));
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let alt = GetKeyState(VK_MENU.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let cfg = settings::get();
            let vk = wp.0 as u32;
            if matches_custom_close(&cfg, vk, ctrl, alt, shift) {
                command(hwnd, CMD_CLOSE);
                return LRESULT(0);
            }
            if msg == WM_SYSKEYDOWN {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE if cfg.pin_close_esc => command(hwnd, CMD_CLOSE),
                VK_DELETE if cfg.pin_close_delete => command(hwnd, CMD_CLOSE),
                VK_TAB if !ctrl && !alt => command(hwnd, CMD_CLICK_THROUGH),
                VK_C if ctrl => command(hwnd, CMD_COPY),
                VK_S if ctrl && shift => command(hwnd, CMD_SAVE_AS),
                VK_S if ctrl => command(hwnd, CMD_SAVE),
                VK_0 if ctrl => command(hwnd, CMD_ZOOM),
                VK_E if !ctrl && !alt => command(hwnd, CMD_EDIT),
                _ => {}
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let confirmed = with_pin(hwnd, |p| {
                if p.ct_pending {
                    p.ct_pending = false;
                    p.badge = None;
                    return true;
                }
                false
            });
            if confirmed == Some(true) {
                let _ = InvalidateRect(Some(hwnd), None, false);
                let _ = UpdateWindow(hwnd);
                crate::notify_click_through();
            }
            LRESULT(0)
        }
        WM_SYSCHAR => LRESULT(0),
        WM_CONTEXTMENU => {
            let cfg = settings::get();
            let menu = CreatePopupMenu().unwrap_or_default();
            let item = |id: usize, text: &str| {
                let t = wide(text);
                let _ = AppendMenuW(menu, MF_STRING, id, crate::util::pcwstr(&t));
            };
            item(CMD_EDIT, "Draw on it\tE");
            item(CMD_CLICK_THROUGH, "Click-through\tTab");
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            item(CMD_COPY, "Copy\tCtrl+C");
            item(CMD_SAVE, "Save\tCtrl+S");
            item(CMD_SAVE_AS, "Save as…\tCtrl+Shift+S");
            item(CMD_ZOOM, "Actual size\tCtrl+0");
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            item(CMD_CLOSE, &close_hint(&cfg));
            if count_all() > 1 {
                item(CMD_CLOSE_ALL, "Close all pins");
            }
            let mut c = POINT::default();
            let _ = GetCursorPos(&mut c);
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, c.x, c.y, None, hwnd, None);
            let _ = DestroyMenu(menu);
            command(hwnd, cmd.0 as usize);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_BADGE => {
            let _ = KillTimer(Some(hwnd), TIMER_BADGE);
            with_pin(hwnd, |p| {
                if !p.ct_pending {
                    p.badge = None;
                }
            });
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_EDIT => {
            // The editor has ended (finished, cancelled, or never got going): bring the pin back.
            let ended = with_pin(hwnd, |p| match p.editing {
                Some(h) if WaitForSingleObject(h, 0) != WAIT_TIMEOUT => {
                    let _ = CloseHandle(h);
                    p.editing = None;
                    true
                }
                _ => false,
            });
            if ended != Some(false) {
                let _ = KillTimer(Some(hwnd), TIMER_EDIT);
                let _ = std::fs::remove_file(crate::capture::pin_edit_path(hwnd.0 as isize));
                if !IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
            }
            LRESULT(0)
        }
        // A pinned image keeps its pixel size when dragged across monitors.
        WM_DPICHANGED => LRESULT(0),
        WM_NCDESTROY => {
            PINS.with(|ps| {
                let mut map = ps.borrow_mut();
                map.remove(&(hwnd.0 as isize));
                if map.is_empty() {
                    NEXT_NUM.with(|n| n.set(1));
                }
            });
            crate::check_exit();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::next_zoom;

    /// One fine (Shift) notch leaves actual size either way, and passing back through it stops there.
    #[test]
    fn fine_zoom_leaves_actual_size() {
        assert!((next_zoom(1.0, 1, true) - 1.03).abs() < 1e-5);
        assert!((next_zoom(1.0, -1, true) - 1.0 / 1.03).abs() < 1e-5);
        assert!((next_zoom(1.0, 1, false) - 1.1).abs() < 1e-5);
        assert_eq!(next_zoom(1.03, -1, true), 1.0);
        assert_eq!(next_zoom(0.95, 1, false), 1.0);
        assert_eq!(next_zoom(1.05, -1, false), 1.0);
        let mut z = 1.0;
        for _ in 0..5 {
            z = next_zoom(z, 1, true);
        }
        assert!(z > 1.15);
        assert_eq!(next_zoom(8.0, 1, false), 8.0);
        assert_eq!(next_zoom(0.1, -1, false), 0.1);
    }
}
