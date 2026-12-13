//! Direct2D, DirectWrite and WIC plumbing: shared factories, image export, clipboard.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use windows::core::{Result, GUID};
use windows::Win32::Foundation::{GlobalFree, GENERIC_WRITE, HANDLE, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_UNICODETEXT};
use windows_numerics::{Matrix3x2, Vector2};

use crate::capture::Image;
use crate::util::wide;

pub struct Gfx {
    pub d2d: ID2D1Factory,
    pub dw: IDWriteFactory,
    pub wic: IWICImagingFactory,
    pub round: ID2D1StrokeStyle,
    pub dash: ID2D1StrokeStyle,
    formats: RefCell<HashMap<(u32, bool), IDWriteTextFormat>>,
}

thread_local! {
    static GFX: Gfx = Gfx::new().expect("Direct2D is unavailable");
}

impl Gfx {
    fn new() -> Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let mut props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_FLAT,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let round = d2d.CreateStrokeStyle(&props, None)?;
            props.startCap = D2D1_CAP_STYLE_FLAT;
            props.endCap = D2D1_CAP_STYLE_FLAT;
            props.dashStyle = D2D1_DASH_STYLE_CUSTOM;
            let dash = d2d.CreateStrokeStyle(&props, Some(&[4.0, 3.0]))?;
            Ok(Gfx { d2d, dw, wic, round, dash, formats: RefCell::new(HashMap::new()) })
        }
    }

    pub fn format(&self, size: f32, bold: bool) -> IDWriteTextFormat {
        let key = ((size * 10.0) as u32, bold);
        if let Some(f) = self.formats.borrow().get(&key) {
            return f.clone();
        }
        let family = wide("Segoe UI");
        let locale = wide("en-us");
        let f = unsafe {
            self.dw
                .CreateTextFormat(
                    crate::util::pcwstr(&family),
                    None,
                    if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    crate::util::pcwstr(&locale),
                )
                .expect("CreateTextFormat")
        };
        self.formats.borrow_mut().insert(key, f.clone());
        f
    }

    pub fn layout(&self, text: &str, size: f32, bold: bool) -> IDWriteTextLayout {
        let t: Vec<u16> = text.encode_utf16().collect();
        unsafe { self.dw.CreateTextLayout(&t, &self.format(size, bold), 100_000.0, 100_000.0).expect("CreateTextLayout") }
    }

    pub fn path(&self, build: impl FnOnce(&ID2D1GeometrySink)) -> Option<ID2D1PathGeometry> {
        unsafe {
            let g = self.d2d.CreatePathGeometry().ok()?;
            let sink = g.Open().ok()?;
            build(&sink);
            sink.Close().ok()?;
            Some(g)
        }
    }
}

pub fn with<R>(f: impl FnOnce(&Gfx) -> R) -> R {
    GFX.with(f)
}

pub fn text_size(layout: &IDWriteTextLayout) -> (f32, f32) {
    let mut m = DWRITE_TEXT_METRICS::default();
    unsafe {
        let _ = layout.GetMetrics(&mut m);
    }
    (m.widthIncludingTrailingWhitespace, m.height)
}

pub fn col(rgb: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 0xff) as f32 / 255.0,
        g: ((rgb >> 8) & 0xff) as f32 / 255.0,
        b: (rgb & 0xff) as f32 / 255.0,
        a,
    }
}

pub fn rf(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

pub fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

pub fn affine(scale: f32, dx: f32, dy: f32) -> Matrix3x2 {
    Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: dx, M32: dy }
}

pub fn brush(rt: &ID2D1RenderTarget, rgb: u32, a: f32) -> ID2D1SolidColorBrush {
    unsafe { rt.CreateSolidColorBrush(&col(rgb, a), None).expect("brush") }
}

fn bitmap_props() -> D2D1_BITMAP_PROPERTIES {
    D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
    }
}

/// A Direct2D bitmap of the sub-rectangle (x, y, w, h) of `img`.
pub fn bitmap_of(rt: &ID2D1RenderTarget, img: &Image, x: u32, y: u32, w: u32, h: u32) -> Option<ID2D1Bitmap> {
    // Direct2D reads `h` rows of `stride` bytes from `start`, so the rectangle must fit.
    if w == 0 || h == 0 || x.checked_add(w)? > img.w || y.checked_add(h)? > img.h {
        return None;
    }
    let stride = img.w * 4;
    let start = y as usize * stride as usize + x as usize * 4;
    unsafe {
        rt.CreateBitmap(
            D2D_SIZE_U { width: w, height: h },
            Some(img.px[start..].as_ptr() as *const _),
            stride,
            &bitmap_props(),
        )
        .ok()
    }
}

pub type Tiles = Vec<(D2D_RECT_F, ID2D1Bitmap)>;

/// The sub-rectangle (x, y, w, h) of `img` as bitmaps no bigger than `rt` allows, each with
/// where it goes relative to (x, y). GPUs stop at 16384 px, which a row of monitors can pass.
pub fn tiles_of(rt: &ID2D1RenderTarget, img: &Image, x: u32, y: u32, w: u32, h: u32) -> Tiles {
    let max = unsafe { rt.GetMaximumBitmapSize() }.max(256);
    let mut out = Vec::new();
    for ty in (0..h).step_by(max as usize) {
        for tx in (0..w).step_by(max as usize) {
            let (tw, th) = (max.min(w - tx), max.min(h - ty));
            if let Some(b) = bitmap_of(rt, img, x + tx, y + ty, tw, th) {
                out.push((rf(tx as f32, ty as f32, (tx + tw) as f32, (ty + th) as f32), b));
            }
        }
    }
    out
}

pub fn draw_tiles(rt: &ID2D1RenderTarget, tiles: &Tiles) {
    for (dest, b) in tiles {
        unsafe {
            rt.DrawBitmap(b, Some(dest), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None);
        }
    }
}

/// Render something off-screen into a new `w`×`h` image.
pub fn render_image(w: u32, h: u32, draw: impl FnOnce(&ID2D1RenderTarget)) -> Option<Image> {
    with(|g| unsafe {
        let bmp = g.wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).ok()?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let rt = g.d2d.CreateWicBitmapRenderTarget(&bmp, &props).ok()?;
        rt.BeginDraw();
        rt.Clear(Some(&col(0xffffff, 1.0)));
        draw(&rt);
        rt.EndDraw(None, None).ok()?;
        drop(rt);
        let mut px = vec![0u8; w as usize * h as usize * 4];
        bmp.CopyPixels(std::ptr::null(), w * 4, &mut px).ok()?;
        crate::capture::set_opaque(&mut px);
        Some(Image { w, h, px })
    })
}

/// Write `img` as PNG, or JPEG when the path ends in .jpg/.jpeg. It's written to a temporary
/// file first, so a failure never leaves a file it was replacing cut short.
pub fn save_image(img: &Image, path: &Path) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    let written = encode_image(img, path, &tmp);
    let done = written.and_then(|()| std::fs::rename(&tmp, path).map_err(io_err));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

fn io_err(e: std::io::Error) -> windows::core::Error {
    windows::core::Error::new(windows::core::HRESULT::from_win32(e.raw_os_error().unwrap_or(0) as u32), e.to_string())
}

/// Write `img` as a new PNG in `dir`, named `stem.png`, or `stem (2).png` and so on if that's
/// taken. Never replaces a file, even one another save picked the same name for a moment ago:
/// the name is claimed with an empty file that only this save can create, then filled.
pub fn save_new_image(img: &Image, dir: &Path, stem: &str) -> Result<std::path::PathBuf> {
    let tmp = dir.join(format!("{stem}.png.{}.tmp", std::process::id()));
    let done = encode_image(img, Path::new("new.png"), &tmp).and_then(|()| {
        let mut n = 1;
        loop {
            let path = if n == 1 { dir.join(format!("{stem}.png")) } else { dir.join(format!("{stem} ({n}).png")) };
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(claimed) => {
                    drop(claimed);
                    return std::fs::rename(&tmp, &path).map(|()| path.clone()).map_err(|e| {
                        let _ = std::fs::remove_file(&path);
                        io_err(e)
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 10_000 => n += 1,
                Err(e) => return Err(io_err(e)),
            }
        }
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// Encode `img` into `out`, in the format `path`'s extension asks for.
fn encode_image(img: &Image, path: &Path, out: &Path) -> Result<()> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let (container, mut format): (GUID, GUID) = if ext == "jpg" || ext == "jpeg" {
        (GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR)
    } else {
        (GUID_ContainerFormatPng, GUID_WICPixelFormat24bppBGR)
    };
    let name = wide(&out.to_string_lossy());
    // Its own imaging factory rather than `with`'s, so saving from a pin doesn't bring Direct2D
    // into the tray app.
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let src = wic.CreateBitmapFromMemory(img.w, img.h, &GUID_WICPixelFormat32bppBGR, img.w * 4, &img.px)?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromFilename(crate::util::pcwstr(&name), GENERIC_WRITE.0)?;
        let enc = wic.CreateEncoder(&container, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut bag = None;
        enc.CreateNewFrame(&mut frame, &mut bag)?;
        let frame = frame.unwrap();
        frame.Initialize(bag.as_ref())?;
        frame.SetSize(img.w, img.h)?;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(&src, std::ptr::null())?;
        frame.Commit()?;
        enc.Commit()?;
        Ok(())
    }
}

/// `img` resized to `pct` percent, smoothly. Its own imaging factory rather than `with`'s, so
/// copying from a pin doesn't bring Direct2D into the tray app.
pub fn scale_image(img: &Image, pct: u32) -> Option<Image> {
    let w = (img.w as u64 * pct as u64 / 100).max(1) as u32;
    let h = (img.h as u64 * pct as u64 / 100).max(1) as u32;
    if w as u64 * h as u64 * 4 > crate::capture::MAX_RAW_BYTES {
        return None;
    }
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let src = wic.CreateBitmapFromMemory(img.w, img.h, &GUID_WICPixelFormat32bppBGR, img.w * 4, &img.px).ok()?;
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&src, w, h, WICBitmapInterpolationModeHighQualityCubic).ok()?;
        let mut px = vec![0u8; w as usize * h as usize * 4];
        scaler.CopyPixels(std::ptr::null(), w * 4, &mut px).ok()?;
        crate::capture::set_opaque(&mut px);
        Some(Image { w, h, px })
    }
}

pub fn copy_image(owner: HWND, img: &Image) -> bool {
    let header = size_of::<BITMAPINFOHEADER>();
    let row = img.w as usize * 4;
    let size = header + row * img.h as usize;
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, size) else { return false };
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        let bih = BITMAPINFOHEADER {
            biSize: header as u32,
            biWidth: img.w as i32,
            biHeight: img.h as i32, // bottom-up: the layout every app understands
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: (row * img.h as usize) as u32,
            ..Default::default()
        };
        std::ptr::copy_nonoverlapping(&bih as *const _ as *const u8, p, header);
        for y in 0..img.h as usize {
            let src = &img.px[y * row..(y + 1) * row];
            let dst = p.add(header + (img.h as usize - 1 - y) * row);
            std::ptr::copy_nonoverlapping(src.as_ptr(), dst, row);
        }
        let _ = GlobalUnlock(mem);
        set_clipboard(owner, CF_DIB.0 as u32, mem)
    }
}

pub fn copy_text(owner: HWND, text: &str) -> bool {
    let w = wide(text);
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) else { return false };
        let p = GlobalLock(mem) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
        let _ = GlobalUnlock(mem);
        set_clipboard(owner, CF_UNICODETEXT.0 as u32, mem)
    }
}

unsafe fn set_clipboard(owner: HWND, format: u32, mem: windows::Win32::Foundation::HGLOBAL) -> bool {
    // Another app can hold the clipboard for a moment; retry briefly.
    let mut opened = false;
    for _ in 0..10 {
        if OpenClipboard(Some(owner)).is_ok() {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if !opened {
        let _ = GlobalFree(Some(mem));
        return false;
    }
    let _ = EmptyClipboard();
    let ok = SetClipboardData(format, Some(HANDLE(mem.0))).is_ok();
    if !ok {
        let _ = GlobalFree(Some(mem));
    }
    let _ = CloseClipboard();
    ok
}

pub fn paste_text(owner: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(Some(owner)).ok()?;
        let out = (|| {
            let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let mem = windows::Win32::Foundation::HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u16;
            if p.is_null() {
                return None;
            }
            // Stop at the end of the block even if the app that put it there left off the NUL.
            let max = GlobalSize(mem) / 2;
            let mut n = 0;
            while n < max && *p.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(mem);
            Some(s)
        })();
        let _ = CloseClipboard();
        out
    }
}

/// Largest clipboard image `paste_image` takes, in bytes of pixels: beyond that the allocation
/// could fail, and with `panic = "abort"` that closes the window. The same as the raw temp files
/// hold, so a pasted image can always be pinned, copied and opened again.
const MAX_PASTE_BYTES: u64 = crate::capture::MAX_RAW_BYTES;

/// Read an image from the clipboard, if one is there. A 32-bit `CF_DIBV5`/`CF_DIB` (browsers,
/// Discord) is read directly so see-through parts come out white rather than black; anything else
/// goes through `CF_BITMAP`, which Windows synthesises from whatever format the image is in.
pub fn paste_image(owner: HWND) -> Option<Image> {
    unsafe {
        OpenClipboard(Some(owner)).ok()?;
        let out = [CF_DIBV5, CF_DIB].iter().find_map(|f| read_dib32(f.0 as u32)).or_else(|| {
            let h = GetClipboardData(CF_BITMAP.0 as u32).ok()?;
            let bmp = HBITMAP(h.0);
            let mut bm = BITMAP::default();
            if GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
                return None;
            }
            let (w, h) = (u32::try_from(bm.bmWidth).ok()?, u32::try_from(bm.bmHeight).ok()?);
            if w == 0 || h == 0 || w as u64 * h as u64 * 4 > MAX_PASTE_BYTES {
                return None;
            }
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down, matching capture::Image
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; w as usize * h as usize * 4];
            let dc = GetDC(None);
            let lines = GetDIBits(dc, bmp, 0, h, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
            let _ = ReleaseDC(None, dc);
            if lines == 0 {
                return None;
            }
            for a in px.iter_mut().skip(3).step_by(4) {
                *a = 255;
            }
            Some(Image { w, h, px })
        });
        let _ = CloseClipboard();
        out
    }
}

/// The clipboard's `format` (a DIB), if it's a 32-bit image this can read. Clipboard is open.
unsafe fn read_dib32(format: u32) -> Option<Image> {
    let h = GetClipboardData(format).ok()?;
    let mem = windows::Win32::Foundation::HGLOBAL(h.0);
    let p = GlobalLock(mem) as *const u8;
    if p.is_null() {
        return None;
    }
    let img = decode_dib32(std::slice::from_raw_parts(p, GlobalSize(mem)));
    let _ = GlobalUnlock(mem);
    img
}

/// A packed 32-bit DIB (header, optional masks, pixels) as an opaque top-down `Image`. Partly
/// see-through pixels are laid over white; an alpha channel that's all 0 means "no alpha".
fn decode_dib32(b: &[u8]) -> Option<Image> {
    let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()));
    let i32_at = |o: usize| u32_at(o).map(|v| v as i32);
    let size = u32_at(0)? as usize;
    let (w, h) = (i32_at(4)?, i32_at(8)?);
    let bits = b.get(14..16).map(|s| u16::from_le_bytes([s[0], s[1]]))?;
    let compression = u32_at(16)?;
    if size < 40 || bits != 32 || w <= 0 || h == 0 {
        return None;
    }
    let (w, top_down, h) = (w as u32, h < 0, h.unsigned_abs());
    if w as u64 * h as u64 * 4 > MAX_PASTE_BYTES {
        return None;
    }
    let mut offset = size;
    let mut has_alpha = true;
    match compression {
        0 => {} // BI_RGB: BGRx
        3 => {
            // BI_BITFIELDS: only the usual BGRA order. The masks follow a plain 40-byte header.
            let at = if size >= 52 { 40 } else { size };
            if (u32_at(at)?, u32_at(at + 4)?, u32_at(at + 8)?) != (0xff0000, 0xff00, 0xff) {
                return None;
            }
            if size >= 56 {
                match u32_at(52)? {
                    0 => has_alpha = false,
                    0xff00_0000 => {}
                    _ => return None,
                }
            }
            if size < 52 {
                offset = offset.checked_add(12)?;
            }
        }
        _ => return None,
    }
    let clr_bytes = (u32_at(32)? as usize).checked_mul(4)?;
    offset = offset.checked_add(clr_bytes)?; // colour table, rarely there at 32 bits
    let len = w as usize * h as usize * 4;
    let src = b.get(offset..offset.checked_add(len)?)?;
    let row = w as usize * 4;
    let mut px = Vec::with_capacity(len);
    for y in 0..h as usize {
        let sy = if top_down { y } else { h as usize - 1 - y };
        px.extend_from_slice(&src[sy * row..(sy + 1) * row]);
    }
    let alphas = || px.iter().skip(3).step_by(4);
    if !has_alpha || alphas().all(|&a| a == 0) || alphas().all(|&a| a == 255) {
        px.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
    } else {
        // Premultiplied (every colour <= its alpha, as Chrome writes it) or straight alpha.
        let premul = px.as_chunks::<4>().0.iter().all(|c| c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3]);
        for c in px.as_chunks_mut::<4>().0 {
            let a = c[3] as u32;
            for v in &mut c[..3] {
                let fg = if premul { *v as u32 } else { (*v as u32 * a + 127) / 255 };
                *v = (fg + (255 * (255 - a) + 127) / 255).min(255) as u8;
            }
            c[3] = 255;
        }
    }
    Some(Image { w, h, px })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 40-byte-header DIB of `w`×`h` with the given BGRA rows, bottom row first unless `top_down`.
    fn dib(w: i32, h: i32, compression: u32, masks: bool, px: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 40];
        b[0..4].copy_from_slice(&40u32.to_le_bytes());
        b[4..8].copy_from_slice(&w.to_le_bytes());
        b[8..12].copy_from_slice(&h.to_le_bytes());
        b[12..14].copy_from_slice(&1u16.to_le_bytes());
        b[14..16].copy_from_slice(&32u16.to_le_bytes());
        b[16..20].copy_from_slice(&compression.to_le_bytes());
        if masks {
            for m in [0xff0000u32, 0xff00, 0xff] {
                b.extend_from_slice(&m.to_le_bytes());
            }
        }
        b.extend_from_slice(px);
        b
    }

    #[test]
    fn clipboard_dibs_decode() {
        // Bottom-up, no alpha: rows flip, alpha becomes opaque.
        let img = decode_dib32(&dib(1, 2, 0, false, &[1, 2, 3, 0, 4, 5, 6, 0])).unwrap();
        assert_eq!(img.px, [4, 5, 6, 255, 1, 2, 3, 255]);
        // Top-down with masks; straight half-transparent black lands on grey over white.
        let img = decode_dib32(&dib(2, -1, 3, true, &[0, 0, 0, 128, 10, 20, 30, 255])).unwrap();
        assert_eq!(img.px, [127, 127, 127, 255, 10, 20, 30, 255]);
        // Premultiplied: a fully see-through pixel is white.
        let img = decode_dib32(&dib(2, 1, 0, false, &[0, 0, 0, 0, 200, 200, 200, 200])).unwrap();
        assert_eq!(img.px, [255, 255, 255, 255, 255, 255, 255, 255]);
        // Too short, wrong depth or too big: refused instead of read past the end or allocated.
        assert!(decode_dib32(&dib(2, 2, 0, false, &[0; 8])).is_none());
        let mut d24 = dib(1, 1, 0, false, &[0; 4]);
        d24[14] = 24;
        assert!(decode_dib32(&d24).is_none());
        assert!(decode_dib32(&dib(20000, 20000, 0, false, &[])).is_none());

        // V5 header with BI_BITFIELDS: alpha_mask=0 ignores padding bytes, 0xff000000 composites, other masks rejected.
        let dib_v5 = |alpha_mask: u32, px: &[u8]| {
            let mut b = vec![0u8; 124];
            b[0..4].copy_from_slice(&124u32.to_le_bytes());
            b[4..8].copy_from_slice(&1i32.to_le_bytes());
            b[8..12].copy_from_slice(&(-1i32).to_le_bytes());
            b[12..14].copy_from_slice(&1u16.to_le_bytes());
            b[14..16].copy_from_slice(&32u16.to_le_bytes());
            b[16..20].copy_from_slice(&3u32.to_le_bytes());
            b[40..44].copy_from_slice(&0xff0000u32.to_le_bytes());
            b[44..48].copy_from_slice(&0xff00u32.to_le_bytes());
            b[48..52].copy_from_slice(&0xffu32.to_le_bytes());
            b[52..56].copy_from_slice(&alpha_mask.to_le_bytes());
            b.extend_from_slice(px);
            b
        };
        let img = decode_dib32(&dib_v5(0, &[10, 20, 30, 128])).unwrap();
        assert_eq!(img.px, [10, 20, 30, 255], "alpha_mask=0 treats 4th byte as padding");
        let img = decode_dib32(&dib_v5(0xff00_0000, &[0, 0, 0, 128])).unwrap();
        assert_eq!(img.px, [127, 127, 127, 255], "alpha_mask=0xff000000 composites over white");
        assert!(decode_dib32(&dib_v5(0x0000_00ff, &[0, 0, 0, 128])).is_none(), "non-standard alpha mask rejected");
    }
}
