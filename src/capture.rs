use std::ffi::c_void;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

/// 32-bit BGRA pixels, top-down, alpha always 255.
#[derive(Clone)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Image {
    pub fn pixel(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return 0;
        }
        let i = (y as usize * self.w as usize + x as usize) * 4;
        (self.px[i + 2] as u32) << 16 | (self.px[i + 1] as u32) << 8 | self.px[i] as u32
    }

    /// The average colour of the `n`×`n` square centred on (x, y), leaving out any part of it
    /// outside the image. 0xRRGGBB.
    pub fn average(&self, x: i32, y: i32, n: i32) -> u32 {
        let half = n / 2;
        let (l, t) = ((x - half).max(0), (y - half).max(0));
        let (r, b) = ((x - half + n).min(self.w as i32), (y - half + n).min(self.h as i32));
        let (mut sum, mut count) = ([0u64; 3], 0u64);
        for py in t..b {
            for px in l..r {
                let c = self.pixel(px, py);
                sum[0] += (c >> 16) as u64 & 255;
                sum[1] += (c >> 8) as u64 & 255;
                sum[2] += c as u64 & 255;
                count += 1;
            }
        }
        if count == 0 {
            return 0;
        }
        let avg = |s: u64| ((s + count / 2) / count) as u32;
        avg(sum[0]) << 16 | avg(sum[1]) << 8 | avg(sum[2])
    }

    /// The sub-rectangle (x, y, w, h), clamped to the image.
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Image {
        let x = x.min(self.w);
        let y = y.min(self.h);
        let w = w.min(self.w - x);
        let h = h.min(self.h - y);
        let mut px = Vec::with_capacity(w as usize * h as usize * 4);
        for row in y..y + h {
            let start = (row as usize * self.w as usize + x as usize) * 4;
            px.extend_from_slice(&self.px[start..start + w as usize * 4]);
        }
        Image { w, h, px }
    }
}

/// Everything on every monitor, plus where its top-left sits on the virtual desktop.
pub struct Shot {
    pub x: i32,
    pub y: i32,
    pub img: Image,
}

impl Shot {
    /// Lay `img` over the screenshot, centred in the work area of the monitor under (cx, cy)
    /// (screen coordinates), and keep it on the captured screen. Returns where it went, in the
    /// screenshot's own coordinates (left, top, right, bottom).
    pub fn paste_centered(&mut self, img: &Image, cx: i32, cy: i32) -> (i32, i32, i32, i32) {
        let (sw, sh) = (self.img.w as i32, self.img.h as i32);
        let at = RECT { left: cx, top: cy, right: cx + 1, bottom: cy + 1 };
        let area = work_area(at).unwrap_or(RECT { left: self.x, top: self.y, right: self.x + sw, bottom: self.y + sh });
        let (w, h) = ((img.w as i32).min(sw), (img.h as i32).min(sh));
        let mid_x = (area.left + area.right) / 2 - w / 2;
        let mid_y = (area.top + area.bottom) / 2 - h / 2;
        self.paste_at(img, mid_x, mid_y)
    }

    /// Lay `img` over the screenshot with its top-left at (x, y) (screen coordinates), moved
    /// just enough to stay on the captured screen. Returns where it went, as `paste_centered`.
    pub fn paste_at(&mut self, img: &Image, x: i32, y: i32) -> (i32, i32, i32, i32) {
        let (sw, sh) = (self.img.w as i32, self.img.h as i32);
        let (w, h) = ((img.w as i32).min(sw), (img.h as i32).min(sh));
        let l = (x - self.x).clamp(0, sw - w);
        let t = (y - self.y).clamp(0, sh - h);
        for row in 0..h as usize {
            let src = row * img.w as usize * 4;
            let dst = ((t as usize + row) * self.img.w as usize + l as usize) * 4;
            self.img.px[dst..dst + w as usize * 4].copy_from_slice(&img.px[src..src + w as usize * 4]);
        }
        (l, t, l + w, t + h)
    }
}

/// The last copied screenshot, kept so clicking the "copied" notification can open it again.
/// Raw pixels rather than a PNG: writing it is quick and reading it needs no decoder.
pub fn last_copy_path() -> std::path::PathBuf {
    std::env::temp_dir().join("Screenshot_last_copy.bin")
}

/// A pinned screenshot handed to the editor to draw on, named after the pin's window.
pub fn pin_edit_path(pin: isize) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("Screenshot_pin_{pin:x}.bin"))
}

/// Cap raw temp-file reads (256 MiB, well above a dual-4K capture) to prevent unbounded allocation.
const MAX_RAW_BYTES: u64 = 256 << 20;

impl Image {
    pub fn write_raw(&self, path: &std::path::Path) -> std::io::Result<()> {
        let mut out = Vec::with_capacity(8 + self.px.len());
        out.extend_from_slice(&self.w.to_le_bytes());
        out.extend_from_slice(&self.h.to_le_bytes());
        out.extend_from_slice(&self.px);
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = std::path::PathBuf::from(tmp);
        std::fs::write(&tmp, out)?;
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    pub fn read_raw(path: &std::path::Path) -> Option<Image> {
        let meta = std::fs::metadata(path).ok()?;
        if meta.len() > MAX_RAW_BYTES {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        let w = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?);
        let h = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
        let px = bytes.get(8..)?;
        (w > 0 && h > 0 && px.len() as u64 == w as u64 * h as u64 * 4).then(|| Image { w, h, px: px.to_vec() })
    }
}

pub fn grab_screen() -> Option<Shot> {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w <= 0 || h <= 0 {
            return None;
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return None;
        }
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY | CAPTUREBLT).is_ok();
        SelectObject(mem, old);
        let mut px = Vec::new();
        if ok {
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let len = w as usize * h as usize * 4;
            px = vec![0u8; len];
            let lines = GetDIBits(mem, bmp, 0, h as u32, Some(px.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
            if lines == 0 {
                px.clear();
            } else {
                for a in px.iter_mut().skip(3).step_by(4) {
                    *a = 255;
                }
            }
        }
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if px.is_empty() {
            return None;
        }
        Some(Shot { x, y, img: Image { w: w as u32, h: h as u32, px } })
    }
}

/// Visible top-level windows, front to back, as their on-screen frame (no invisible resize border).
pub fn window_rects() -> Vec<RECT> {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<RECT>);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return true.into();
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TRANSPARENT.0 != 0 {
            return true.into();
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut c_void, 4);
        if cloaked != 0 {
            return true.into();
        }
        let mut class = [0u16; 32];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        if class == "Progman" || class == "WorkerW" {
            return true.into();
        }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut c_void, size_of::<RECT>() as u32).is_err() {
            let _ = GetWindowRect(hwnd, &mut r);
        }
        if r.right - r.left > 1 && r.bottom - r.top > 1 {
            out.push(r);
        }
        true.into()
    }
    let mut out: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// Every monitor's rectangle with its UI scale (1.0 = 96 DPI).
pub fn monitors() -> Vec<(RECT, f32)> {
    unsafe extern "system" fn each(mon: HMONITOR, _: HDC, r: *mut RECT, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<(RECT, f32)>);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        out.push((*r, dx as f32 / 96.0));
        true.into()
    }
    let mut out: Vec<(RECT, f32)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// The part of the monitor at `r` not covered by the taskbar, in screen coordinates.
pub fn work_area(r: RECT) -> Option<RECT> {
    unsafe {
        let mon = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(mon, &mut mi).as_bool().then_some(mi.rcWork)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_image_round_trip_and_validation() {
        let dir = std::env::temp_dir().join(format!("ss-raw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("last.bin");
        let img = Image { w: 3, h: 2, px: (0..24u8).collect() };
        img.write_raw(&path).unwrap();
        let back = Image::read_raw(&path).unwrap();
        assert_eq!((back.w, back.h, back.px), (3, 2, img.px));

        // Truncated file is rejected.
        std::fs::write(&path, [3, 0, 0, 0, 2, 0, 0, 0, 1, 2]).unwrap();
        assert!(Image::read_raw(&path).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
