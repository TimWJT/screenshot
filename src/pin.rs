//! Screenshots pinned to the screen as small always-on-top windows.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::Image;
use crate::util::{colorref, hinstance, timestamp_name, wide, x_lparam, y_lparam};
use crate::{dialogs, gfx, settings};

struct Pin {
    img: Image,
    /// Cached GDI DIB section for fast repaints without re-uploading from RAM each frame.
    gdi: Option<(HDC, HBITMAP, HGDIOBJ)>,
    zoom: f32,
    alpha: u8,
    /// Cursor offset inside the window while dragging.
    grab: Option<POINT>,
    /// Scrolling not yet acted on: touchpads send many small steps per notch.
    wheel: i32,
    /// The editor drawing on this pin, while it's open; the pin is hidden until it ends.
    editing: Option<HANDLE>,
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
        let pin = Pin { img, gdi, zoom: 1.0, alpha: 255, grab: None, wheel: 0, editing: None };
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
    let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    let _ = InvalidateRect(Some(hwnd), None, false);
}

const CMD_COPY: usize = 1;
const CMD_SAVE: usize = 2;
const CMD_ZOOM: usize = 3;
const CMD_CLOSE: usize = 4;
const CMD_CLOSE_ALL: usize = 5;
const CMD_SAVE_AS: usize = 6;
const CMD_EDIT: usize = 7;
/// Checks whether the editor drawing on a pin has ended.
const TIMER_EDIT: usize = 1;

/// Hide the pin and open it in the editor, where it sits, to draw on. Finishing there puts the
/// result back here (`replace`); however the editor ends, the pin comes back (`TIMER_EDIT`).
unsafe fn start_edit(hwnd: HWND) {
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

unsafe fn command(hwnd: HWND, cmd: usize) {
    match cmd {
        CMD_COPY => {
            let Some(img) = with_pin(hwnd, |p| p.img.clone()) else { return };
            if gfx::copy_image(hwnd, &img) {
                let _ = img.write_raw(&crate::capture::last_copy_path());
                crate::notify_copied(None);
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
        _ => {}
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
                let border = CreateSolidBrush(colorref(crate::overlay::ACCENT));
                FillRect(dc, &rc, border);
                let _ = DeleteObject(border.into());
                let (dw, dh) = (rc.right - BORDER * 2, rc.bottom - BORDER * 2);
                SetStretchBltMode(dc, if p.zoom < 1.0 { HALFTONE } else { COLORONCOLOR });
                if let Some((src_dc, _, _)) = p.gdi {
                    let _ = StretchBlt(dc, BORDER, BORDER, dw, dh, Some(src_dc), 0, 0, p.img.w as i32, p.img.h as i32, SRCCOPY);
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
                        dc,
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
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16;
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let action = with_pin(hwnd, |p| {
                // One step per full notch (120), however finely the device reports it.
                p.wheel += delta as i32;
                let steps = p.wheel / WHEEL_DELTA as i32;
                if steps == 0 {
                    return None;
                }
                p.wheel -= steps * WHEEL_DELTA as i32;
                if ctrl {
                    let a = p.alpha as i32 + steps * 25;
                    p.alpha = a.clamp(40, 255) as u8;
                    Some((Some(p.alpha), None))
                } else {
                    let old = p.zoom;
                    p.zoom = (p.zoom * 1.1f32.powi(steps)).clamp(0.1, 8.0);
                    if (p.zoom - 1.0).abs() < 0.04 {
                        p.zoom = 1.0;
                    }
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
        WM_KEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE => command(hwnd, CMD_CLOSE),
                VK_C if ctrl => command(hwnd, CMD_COPY),
                VK_S if ctrl && GetKeyState(VK_SHIFT.0 as i32) < 0 => command(hwnd, CMD_SAVE_AS),
                VK_S if ctrl => command(hwnd, CMD_SAVE),
                VK_0 if ctrl => command(hwnd, CMD_ZOOM),
                VK_E if !ctrl => command(hwnd, CMD_EDIT),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CONTEXTMENU => {
            let menu = CreatePopupMenu().unwrap_or_default();
            let item = |id: usize, text: &str| {
                let t = wide(text);
                let _ = AppendMenuW(menu, MF_STRING, id, crate::util::pcwstr(&t));
            };
            item(CMD_EDIT, "Draw on it\tE");
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            item(CMD_COPY, "Copy\tCtrl+C");
            item(CMD_SAVE, "Save\tCtrl+S");
            item(CMD_SAVE_AS, "Save as…\tCtrl+Shift+S");
            item(CMD_ZOOM, "Actual size\tCtrl+0");
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            item(CMD_CLOSE, "Close\tEsc");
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
            PINS.with(|ps| ps.borrow_mut().remove(&(hwnd.0 as isize)));
            crate::check_exit();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
