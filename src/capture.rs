use std::ffi::c_void;

use windows::core::{Interface, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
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
    /// Does `img` fit on the captured screen whole? One that doesn't can't be drawn on: laying it
    /// over the screen would cut off whatever hangs past the edge.
    pub fn fits(&self, img: &Image) -> bool {
        img.w <= self.img.w && img.h <= self.img.h
    }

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

/// Largest image, in bytes of pixels, kept in a raw temp file or taken from the clipboard (256 MiB,
/// well above a dual-4K capture), so no allocation is unbounded. The 8-byte header is on top.
pub const MAX_RAW_BYTES: u64 = 256 << 20;

/// Can a raw temp file of `len` bytes (header included) hold an image within `MAX_RAW_BYTES`?
fn raw_len_ok(len: u64) -> bool {
    len >= 8 && len - 8 <= MAX_RAW_BYTES
}

impl Image {
    pub fn write_raw(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;
        // Never write a file `read_raw` would refuse, which would look like a lost screenshot.
        if self.px.len() as u64 > MAX_RAW_BYTES {
            return Err(std::io::Error::other("image too large"));
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = std::path::PathBuf::from(tmp);
        // Header and pixels written straight from where they are, without first copying a
        // full-screen image into one buffer.
        let written = std::fs::File::create(&tmp).and_then(|mut f| {
            f.write_all(&self.w.to_le_bytes())?;
            f.write_all(&self.h.to_le_bytes())?;
            f.write_all(&self.px)
        });
        written.and_then(|()| std::fs::rename(&tmp, path)).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    pub fn read_raw(path: &std::path::Path) -> Option<Image> {
        use std::io::Read;
        let mut f = std::fs::File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        if !raw_len_ok(len) {
            return None;
        }
        let mut head = [0u8; 8];
        f.read_exact(&mut head).ok()?;
        let w = u32::from_le_bytes(head[0..4].try_into().ok()?);
        let h = u32::from_le_bytes(head[4..8].try_into().ok()?);
        if w == 0 || h == 0 || len - 8 != w as u64 * h as u64 * 4 {
            return None;
        }
        // Read straight into the pixel buffer, not into one buffer and then copied out of it.
        let mut px = Vec::with_capacity((len - 8) as usize);
        f.read_to_end(&mut px).ok()?;
        (px.len() as u64 == len - 8).then_some(Image { w, h, px })
    }
}

/// Set every pixel's alpha byte to 255. Four bytes at a time where the buffer allows, which
/// is several times quicker than a byte at a time on a full-screen image.
pub fn set_opaque(px: &mut [u8]) {
    // SAFETY: any bit pattern is a valid u32; `align_to_mut` only hands out aligned words.
    let (pre, words, post) = unsafe { px.align_to_mut::<u32>() };
    if pre.is_empty() {
        for p in words {
            *p |= u32::from_le_bytes([0, 0, 0, 255]);
        }
        for a in post.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
    } else {
        for a in px.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
    }
}

/// Everything on every monitor. Through the graphics card when `gpu` is given and it drives
/// every monitor, which takes a few milliseconds; otherwise, or if that fails, through GDI,
/// which waits for the compositor to copy the screen back and takes 40 to 60.
pub fn grab_screen(gpu: Option<&ID3D11Device>) -> Option<Shot> {
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if w <= 0 || h <= 0 {
        return None;
    }
    let img = gpu.and_then(|d| grab_dxgi(d, x, y, w, h)).or_else(|| grab_gdi(x, y, w, h))?;
    Some(Shot { x, y, img })
}

/// Desktop Duplication: the compositor's own copy of each monitor, read straight off the GPU.
/// None whenever its picture might differ from GDI's (a rotated or HDR monitor, or one driven
/// by another graphics card), so the caller falls back to GDI.
fn grab_dxgi(dev: &ID3D11Device, vx: i32, vy: i32, w: i32, h: i32) -> Option<Image> {
    unsafe {
        let adapter = dev.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?;
        let ctx = dev.GetImmediateContext().ok()?;
        let mut outputs = Vec::new();
        let mut i = 0;
        while let Ok(out) = adapter.EnumOutputs(i) {
            i += 1;
            let d = out.GetDesc().ok()?;
            if !d.AttachedToDesktop.as_bool() {
                continue;
            }
            if d.Rotation != DXGI_MODE_ROTATION_IDENTITY && d.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
                return None;
            }
            // HDR: GDI tones it down to SDR the way the README promises; keep that.
            if let Ok(d1) = out.cast::<IDXGIOutput6>().and_then(|o| o.GetDesc1()) {
                if d1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
                    return None;
                }
            }
            outputs.push((out.cast::<IDXGIOutput1>().ok()?, d.DesktopCoordinates));
        }
        // Every monitor must come from this graphics card, or some would be left black.
        if outputs.is_empty() || outputs.len() != GetSystemMetrics(SM_CMONITORS) as usize {
            return None;
        }
        let mut px = vec![0u8; w as usize * h as usize * 4];
        let mut covered = 0usize;
        for (out, r) in outputs {
            let dup = out.DuplicateOutput(dev).ok()?;
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            // The first frame of a new duplication is often empty (nothing presented yet); the
            // compositor sends a full one a few milliseconds later. Give up after a short wait
            // and use GDI.
            for tries in 0.. {
                if res.take().is_some() {
                    let _ = dup.ReleaseFrame();
                }
                if tries == 4 {
                    return None;
                }
                dup.AcquireNextFrame(50, &mut info, &mut res).ok()?;
                if info.LastPresentTime != 0 {
                    break;
                }
            }
            let staged = (|| {
                let tex: ID3D11Texture2D = res?.cast().ok()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                let (tw, th) = (r.right - r.left, r.bottom - r.top);
                if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.Width as i32 != tw || desc.Height as i32 != th {
                    return None;
                }
                let sdesc = D3D11_TEXTURE2D_DESC {
                    MipLevels: 1,
                    ArraySize: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    ..desc
                };
                let mut staging = None;
                dev.CreateTexture2D(&sdesc, None, Some(&mut staging)).ok()?;
                let staging = staging?;
                ctx.CopyResource(&staging, &tex);
                Some(staging)
            })();
            let _ = dup.ReleaseFrame();
            let staging = staged?;
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).ok()?;
            // This monitor's part of the virtual screen, clipped in case the layout just changed.
            let (l, t) = ((r.left - vx).max(0), (r.top - vy).max(0));
            let (rr, b) = ((r.right - vx).min(w), (r.bottom - vy).min(h));
            if rr > l && b > t {
                let (sx, sy) = (l - (r.left - vx), t - (r.top - vy));
                let n = (rr - l) as usize * 4;
                for row in 0..(b - t) as usize {
                    let src = (map.pData as *const u8).add((sy as usize + row) * map.RowPitch as usize + sx as usize * 4);
                    let dst = ((t as usize + row) * w as usize + l as usize) * 4;
                    std::ptr::copy_nonoverlapping(src, px.as_mut_ptr().add(dst), n);
                    // While the row is still in the cache, rather than a second pass over it all.
                    set_opaque(&mut px[dst..dst + n]);
                }
                covered += n / 4 * (b - t) as usize;
            }
            ctx.Unmap(&staging, 0);
        }
        // Monitors of different sizes leave gaps in the virtual screen: black, like GDI's.
        if covered < w as usize * h as usize {
            set_opaque(&mut px);
        }
        Some(Image { w: w as u32, h: h as u32, px })
    }
}

/// The classic way: BitBlt the screen into a bitmap whose pixels this process can read.
fn grab_gdi(x: i32, y: i32, w: i32, h: i32) -> Option<Image> {
    unsafe {
        let bi = BITMAPINFO {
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
        // A DIB section rather than a screen-compatible bitmap: BitBlt writes straight into
        // memory this process can read, with no GetDIBits copy afterwards.
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY | CAPTUREBLT).is_ok();
        let _ = GdiFlush();
        let mut px = Vec::new();
        if ok && !bits.is_null() {
            px = std::slice::from_raw_parts(bits as *const u8, w as usize * h as usize * 4).to_vec();
            set_opaque(&mut px);
        }
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        (!px.is_empty()).then_some(Image { w: w as u32, h: h as u32, px })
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

    fn solid(w: u32, h: u32) -> Image {
        Image { w, h, px: vec![255; w as usize * h as usize * 4] }
    }

    #[test]
    fn only_images_that_fit_are_drawn_on() {
        let shot = Shot { x: 0, y: 0, img: solid(800, 600) };
        assert!(shot.fits(&solid(800, 600)));
        assert!(shot.fits(&solid(10, 10)));
        assert!(!shot.fits(&solid(1200, 900)));
        assert!(!shot.fits(&solid(801, 10)));
        assert!(!shot.fits(&solid(10, 601)));
    }

    /// An 8192 x 8192 image is exactly MAX_RAW_BYTES of pixels; its header must not push it over.
    #[test]
    fn raw_limit_counts_pixels_not_header() {
        assert!(raw_len_ok(8 + 8192 * 8192 * 4));
        assert!(!raw_len_ok(8 + 8192 * 8192 * 4 + 1));
        assert!(!raw_len_ok(7));
    }

    /// The GPU grab must give the same picture as GDI. A clock or a blinking caret may change
    /// between the two, so nearly every pixel, not every one, has to match. A playing video
    /// changes far more, so the check is skipped when two GDI grabs in a row already differ.
    #[test]
    fn gpu_grab_matches_gdi() {
        crate::overlay::warm_gpu_now();
        let Some(dev) = crate::overlay::warm_device() else { return };
        let Some(gdi) = grab_screen(None) else { return };
        let (x, y, w, h) = unsafe {
            (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
        };
        // Build machines and remote sessions may have no duplication: GDI is used there.
        let Some(gpu) = grab_dxgi(&dev, x, y, w, h) else { return };
        let Some(gdi2) = grab_screen(None) else { return };
        assert_eq!((gpu.w, gpu.h), (gdi.img.w, gdi.img.h));
        let same = |a: &[u8], b: &[u8]| a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).filter(|(a, b)| a == b).count();
        let total = (gpu.w * gpu.h) as usize;
        let still = same(&gdi.img.px, &gdi2.img.px);
        if still * 100 < total * 99 {
            eprintln!("screen is changing ({still} of {total} pixels stayed), so GPU and GDI grabs can't be compared");
        } else {
            let same = same(&gpu.px, &gdi.img.px).max(same(&gpu.px, &gdi2.img.px));
            assert!(same * 100 >= total * 99, "only {same} of {total} pixels match");
        }
        assert!(gpu.px.iter().skip(3).step_by(4).all(|&a| a == 255));
    }

    #[test]
    fn set_opaque_sets_every_alpha() {
        for len in [0usize, 4, 8, 12, 400] {
            let mut px = vec![7u8; len];
            set_opaque(&mut px);
            for (i, &b) in px.iter().enumerate() {
                assert_eq!(b, if i % 4 == 3 { 255 } else { 7 });
            }
        }
    }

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
