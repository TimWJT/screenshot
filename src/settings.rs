//! Saved preferences and the Settings window.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::{GetLocaleInfoEx, MultiByteToWideChar, LOCALE_IDEFAULTANSICODEPAGE, LOCALE_NAME_SYSTEM_DEFAULT, LOCALE_RETURN_NUMBER, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::annot::Tool;
use crate::util::{colorref, config_dir, default_save_dir, hinstance, pcwstr, wide, x_lparam, y_lparam};

pub const TB_SELECT: u32 = 1 << 0;
pub const TB_RECT: u32 = 1 << 1;
pub const TB_ELLIPSE: u32 = 1 << 2;
pub const TB_ARROW: u32 = 1 << 3;
pub const TB_LINE: u32 = 1 << 4;
pub const TB_PEN: u32 = 1 << 5;
pub const TB_HIGHLIGHTER: u32 = 1 << 6;
pub const TB_TEXT: u32 = 1 << 7;
pub const TB_DROPPER: u32 = 1 << 8;
pub const TB_UNDO_REDO: u32 = 1 << 9;
pub const TB_PIN: u32 = 1 << 10;
pub const TB_SAVE: u32 = 1 << 11;
pub const TB_COPY: u32 = 1 << 12;
pub const TB_CLOSE: u32 = 1 << 13;
pub const TB_ALL: u32 = (1 << 14) - 1;
/// Default toolbar buttons: everything except Ellipse.
pub const TB_DEFAULT: u32 = TB_ALL & !TB_ELLIPSE;

pub fn tool_bit(t: Tool) -> u32 {
    match t {
        Tool::Select => TB_SELECT,
        Tool::Rect => TB_RECT,
        Tool::Ellipse => TB_ELLIPSE,
        Tool::Arrow => TB_ARROW,
        Tool::Line => TB_LINE,
        Tool::Pen => TB_PEN,
        Tool::Highlighter => TB_HIGHLIGHTER,
        Tool::Text => TB_TEXT,
        Tool::Dropper => TB_DROPPER,
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// MOD_ALT / MOD_CONTROL / MOD_SHIFT / MOD_WIN bits.
    pub hotkey_mods: u32,
    /// Virtual-key code; 0 means no custom shortcut.
    pub hotkey_vk: u32,
    pub printscreen: bool,
    pub save_dir: String,
    pub autosave: bool,
    pub color: u32,
    pub size: f32,
    pub fill: bool,
    pub check_updates: bool,
    /// Copied screenshots are resized to this percent of their real size.
    pub copy_scale: u32,
    /// Show the magnifier while selecting without holding Shift.
    pub magnifier: bool,
    /// Copy as soon as an area is picked, without the editor; the notification opens it to edit.
    pub instant_copy: bool,
    /// The colour dialog's row of saved custom colours, 0xRRGGBB.
    pub custom_colors: [u32; 16],
    /// Bitmask of `TB_*` items shown on the capture toolbar.
    pub toolbar_items: u32,
    /// Pin close triggers.
    pub pin_close_alt_dblclick: bool,
    pub pin_close_middle: bool,
    pub pin_close_delete: bool,
    pub pin_close_dblclick: bool,
    pub pin_close_esc: bool,
    /// Optional custom shortcut (mods + VK) to close the focused pin; 0 means none.
    pub pin_close_mods: u32,
    pub pin_close_vk: u32,
}

/// The choices for `copy_scale`.
pub const COPY_SCALES: [u32; 6] = [50, 75, 100, 125, 150, 200];

impl Default for Config {
    fn default() -> Self {
        Config {
            hotkey_mods: MOD_ALT.0,
            hotkey_vk: VK_F1.0 as u32,
            printscreen: true,
            save_dir: String::new(),
            autosave: false,
            color: 0xe53935,
            size: 3.0,
            fill: false,
            check_updates: true,
            copy_scale: 100,
            magnifier: false,
            instant_copy: false,
            custom_colors: [0xffffff; 16],
            toolbar_items: TB_DEFAULT,
            pin_close_alt_dblclick: true,
            pin_close_middle: true,
            pin_close_delete: true,
            pin_close_dblclick: false,
            pin_close_esc: false,
            pin_close_mods: 0,
            pin_close_vk: 0,
        }
    }
}

impl Config {
    pub fn save_path(&self) -> PathBuf {
        if self.save_dir.trim().is_empty() {
            default_save_dir()
        } else {
            PathBuf::from(&self.save_dir)
        }
    }

    pub fn has_toolbar(&self, bit: u32) -> bool {
        self.toolbar_items & bit != 0
    }
}

thread_local! {
    static CONFIG: RefCell<Config> = RefCell::new(Config::default());
    static WINDOW: RefCell<Option<SettingsWindow>> = const { RefCell::new(None) };
    /// The control that had focus when Settings was last switched away from.
    static LAST_FOCUS: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

fn file() -> PathBuf {
    config_dir().join("settings.ini")
}

/// Load settings. Returns false when there was no settings file yet (first run). A file that
/// exists but can't be read right now leaves the settings as they were, rather than looking like
/// a first run and having the defaults written over it.
pub fn load() -> bool {
    let bytes = match std::fs::read(file()) {
        Ok(b) => b,
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    let c = parse(&decode(&bytes));
    CONFIG.with(|cfg| *cfg.borrow_mut() = c);
    true
}

/// The file's text. This app writes UTF-8, but Notepad can save it back as UTF-16 or in the
/// system's ANSI code page. (Not CP_ACP: the manifest makes that UTF-8 for this process.)
fn decode(bytes: &[u8]) -> String {
    let utf16 = |b: &[u8], read: fn([u8; 2]) -> u16| String::from_utf16_lossy(&b.as_chunks::<2>().0.iter().map(|&c| read(c)).collect::<Vec<_>>());
    if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        return utf16(rest, u16::from_be_bytes);
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    unsafe {
        let mut cp = [0u16; 2];
        GetLocaleInfoEx(LOCALE_NAME_SYSTEM_DEFAULT, LOCALE_IDEFAULTANSICODEPAGE | LOCALE_RETURN_NUMBER, Some(&mut cp));
        let cp = match u32::from(cp[0]) | u32::from(cp[1]) << 16 {
            0 => 1252,
            cp => cp,
        };
        let n = MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        let mut w = vec![0u16; n.max(0) as usize];
        let n = MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut w));
        String::from_utf16_lossy(&w[..n.max(0) as usize])
    }
}

fn parse(text: &str) -> Config {
    let mut c = Config::default();
    let mut seen = std::collections::HashSet::new();
    // Notepad and others may start the file with a byte-order mark.
    for line in text.trim_start_matches('\u{feff}').lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        seen.insert(k.trim());
        let v = v.trim();
        let num = || v.parse::<u32>().ok();
        let flag = v == "1" || v.eq_ignore_ascii_case("true");
        match k.trim() {
            "hotkey_mods" => c.hotkey_mods = num().unwrap_or(c.hotkey_mods),
            "hotkey_vk" => c.hotkey_vk = num().unwrap_or(c.hotkey_vk),
            "printscreen" => c.printscreen = flag,
            "save_dir" => c.save_dir = v.to_string(),
            "autosave" => c.autosave = flag,
            "color" => c.color = u32::from_str_radix(v.trim_start_matches('#'), 16).unwrap_or(c.color),
            "size" => c.size = v.parse::<f32>().ok().filter(|s| s.is_finite()).unwrap_or(c.size).clamp(1.0, 40.0),
            "fill" => c.fill = flag,
            "check_updates" => c.check_updates = flag,
            "copy_scale" => c.copy_scale = num().filter(|n| COPY_SCALES.contains(n)).unwrap_or(c.copy_scale),
            "magnifier" => c.magnifier = flag,
            "instant_copy" => c.instant_copy = flag,
            "custom_colors" => {
                for (slot, hex) in c.custom_colors.iter_mut().zip(v.split(',')) {
                    *slot = u32::from_str_radix(hex.trim().trim_start_matches('#'), 16).ok().filter(|&n| n <= 0xffffff).unwrap_or(*slot);
                }
            }
            "toolbar_items" => c.toolbar_items = num().map(|n| n & TB_ALL).unwrap_or(c.toolbar_items),
            "pin_close_alt_dblclick" => c.pin_close_alt_dblclick = flag,
            "pin_close_middle" => c.pin_close_middle = flag,
            "pin_close_delete" => c.pin_close_delete = flag,
            "pin_close_dblclick" => c.pin_close_dblclick = flag,
            "pin_close_esc" => c.pin_close_esc = flag,
            "pin_close_mods" => c.pin_close_mods = num().unwrap_or(c.pin_close_mods),
            "pin_close_vk" => c.pin_close_vk = num().unwrap_or(c.pin_close_vk),
            _ => {}
        }
    }
    // Only Ctrl, Alt, Shift and Win mean anything here, and a shortcut Settings wouldn't accept
    // (a bare letter would fire on every keypress, system-wide) falls back to the default.
    c.hotkey_mods &= MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0 | MOD_WIN.0;
    if c.hotkey_vk > 0xff || (c.hotkey_vk != 0 && !valid_shortcut(c.hotkey_mods, c.hotkey_vk)) {
        let d = Config::default();
        (c.hotkey_mods, c.hotkey_vk) = (d.hotkey_mods, d.hotkey_vk);
    }
    // A settings file from before these options keeps what that version did: every toolbar
    // button, and Esc and double-click closing a pin (on top of the new ways to close).
    // An empty file has no keys at all, so it stays on the current defaults.
    if !seen.is_empty() {
        if !seen.contains("toolbar_items") {
            c.toolbar_items = TB_ALL;
        }
        if !seen.contains("pin_close_esc") {
            c.pin_close_esc = true;
        }
        if !seen.contains("pin_close_dblclick") {
            c.pin_close_dblclick = true;
        }
    }
    c.pin_close_mods &= MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0 | MOD_WIN.0;
    if c.pin_close_vk > 0xff || pin_key_use(c.pin_close_mods, c.pin_close_vk).is_some() {
        (c.pin_close_mods, c.pin_close_vk) = (0, 0);
    }
    c
}

fn format(c: &Config) -> String {
    format!(
        "hotkey_mods={}\nhotkey_vk={}\nprintscreen={}\nsave_dir={}\nautosave={}\ncolor=#{:06X}\nsize={}\nfill={}\ncheck_updates={}\ncopy_scale={}\nmagnifier={}\ninstant_copy={}\ncustom_colors={}\ntoolbar_items={}\npin_close_alt_dblclick={}\npin_close_middle={}\npin_close_delete={}\npin_close_dblclick={}\npin_close_esc={}\npin_close_mods={}\npin_close_vk={}\n",
        c.hotkey_mods,
        c.hotkey_vk,
        c.printscreen as u8,
        c.save_dir,
        c.autosave as u8,
        c.color,
        c.size,
        c.fill as u8,
        c.check_updates as u8,
        c.copy_scale,
        c.magnifier as u8,
        c.instant_copy as u8,
        c.custom_colors.iter().map(|c| format!("#{c:06X}")).collect::<Vec<_>>().join(","),
        c.toolbar_items,
        c.pin_close_alt_dblclick as u8,
        c.pin_close_middle as u8,
        c.pin_close_delete as u8,
        c.pin_close_dblclick as u8,
        c.pin_close_esc as u8,
        c.pin_close_mods,
        c.pin_close_vk,
    )
}

fn save() -> std::io::Result<()> {
    std::fs::create_dir_all(config_dir())?;
    // Write a temp file and swap it in, so the other process never reads a half-written file.
    let tmp = config_dir().join(format!("settings.{}.tmp", std::process::id()));
    std::fs::write(&tmp, format(&get()))?;
    std::fs::rename(&tmp, file()).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Is this usable as a global shortcut? A key with no Ctrl, Alt or Win would fire on normal
/// typing, so on its own only a function key, Pause, Scroll Lock or Print Screen will do.
pub fn valid_shortcut(mods: u32, vk: u32) -> bool {
    mods & (MOD_CONTROL.0 | MOD_ALT.0 | MOD_WIN.0) != 0 || matches!(vk, 0x70..=0x87 | 0x13 | 0x91 | 0x2c)
}

/// What a pin already does with this key, if anything: a close key there would take it over.
pub fn pin_key_use(mods: u32, vk: u32) -> Option<&'static str> {
    let ctrl = mods & MOD_CONTROL.0 != 0;
    let alt = mods & MOD_ALT.0 != 0;
    let shift = mods & MOD_SHIFT.0 != 0;
    match vk {
        0x45 if !ctrl && !alt => Some("E draws on the pin"),
        0x09 if !ctrl && !alt => Some("Tab makes the pin click-through"),
        0x43 if ctrl && !alt && !shift => Some("Ctrl+C copies the pin"),
        0x53 if ctrl && !alt => Some("Ctrl+S and Ctrl+Shift+S save the pin"),
        0x30 if ctrl && !alt && !shift => Some("Ctrl+0 sets the pin back to actual size"),
        _ => None,
    }
}

pub fn get() -> Config {
    CONFIG.with(|c| c.borrow().clone())
}

/// Change settings and write them out. Re-reads the file first, because the capture process
/// and the tray process both write to it. The change applies either way; the error says why it
/// couldn't be kept for next time.
pub fn update(f: impl FnOnce(&mut Config)) -> std::io::Result<()> {
    load();
    CONFIG.with(|c| f(&mut c.borrow_mut()));
    save()
}

/// "Ctrl+Shift+S", "Alt+F1", "Print Screen".
pub fn hotkey_name(mods: u32, vk: u32) -> String {
    let mut s = String::new();
    for (bit, name) in [(MOD_CONTROL.0, "Ctrl+"), (MOD_ALT.0, "Alt+"), (MOD_SHIFT.0, "Shift+"), (MOD_WIN.0, "Win+")] {
        if mods & bit != 0 {
            s.push_str(name);
        }
    }
    let key = match vk {
        0x70..=0x87 => format!("F{}", vk - 0x6f),
        0x30..=0x39 | 0x41..=0x5a => char::from_u32(vk).unwrap().to_string(),
        0x2c => "Print Screen".into(),
        _ => unsafe {
            let ext = matches!(vk, 0x21..=0x2e) as i32; // navigation keys live on the extended scan codes
            let sc = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) as i32;
            let mut buf = [0u16; 64];
            let n = GetKeyNameTextW((sc << 16) | (ext << 24), &mut buf);
            if n > 0 {
                String::from_utf16_lossy(&buf[..n as usize])
            } else {
                format!("Key {vk}")
            }
        },
    };
    s + &key
}

// ---- start with Windows ------------------------------------------------------------------

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("Screenshot");

pub fn autostart_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, None).is_ok() }
}

pub fn set_autostart(on: bool) {
    unsafe {
        if on {
            let exe = std::env::current_exe().unwrap_or_default();
            let cmd = wide(&format!("\"{}\" --tray", exe.display()));
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                REG_SZ.0,
                Some(cmd.as_ptr() as *const _),
                (cmd.len() * 2) as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        }
    }
}

// ---- graphics chip -----------------------------------------------------------------------

const GPU_KEY: PCWSTR = w!("Software\\Microsoft\\DirectX\\UserGpuPreferences");

/// Ask Windows to run this exe on the power-saving graphics chip. NVIDIA's driver sends any
/// program called screenshot.exe to the dedicated GPU on laptops that have one, which then
/// can't power down while a capture process waits, and takes a second or two to wake for each
/// capture. A screenshot tool never needs the dedicated GPU, so this is set on every start.
pub fn prefer_power_saving_gpu() {
    let Ok(exe) = std::env::current_exe() else { return };
    let name = wide(&exe.to_string_lossy());
    unsafe {
        // Keep any other per-app flags Windows stores in the same value.
        let mut buf = [0u16; 512];
        let mut size = (buf.len() * 2) as u32;
        let old = if RegGetValueW(HKEY_CURRENT_USER, GPU_KEY, pcwstr(&name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)).is_ok() {
            crate::util::from_wide(&buf)
        } else {
            String::new()
        };
        let rest: String = old.split(';').filter(|f| !f.is_empty() && !f.starts_with("GpuPreference=")).map(|f| format!("{f};")).collect();
        let data = wide(&format!("GpuPreference=1;{rest}"));
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, GPU_KEY, pcwstr(&name), REG_SZ.0, Some(data.as_ptr() as *const _), (data.len() * 2) as u32);
    }
}

// ---- window ------------------------------------------------------------------------------

const ID_HOTKEY: i32 = 101;
const ID_PRTSC: i32 = 102;
const ID_STARTUP: i32 = 103;
const ID_DIR: i32 = 104;
const ID_BROWSE: i32 = 105;
const ID_AUTOSAVE: i32 = 106;
const ID_LINK: i32 = 107;
const ID_UPDATES: i32 = 108;
const ID_SCALE: i32 = 109;
const ID_MAGNIFIER: i32 = 110;
const ID_INSTANT: i32 = 111;
// Toolbar tab checkboxes (base + bit index 0..14)
const ID_TB_BASE: i32 = 200;
const ID_TB_RESET: i32 = 220;
// Pins tab controls
const ID_PIN_ALT_DBL: i32 = 301;
const ID_PIN_MIDDLE: i32 = 302;
const ID_PIN_DELETE: i32 = 303;
const ID_PIN_DBL: i32 = 304;
const ID_PIN_ESC: i32 = 305;
const ID_PIN_HOTKEY: i32 = 306;
const ID_PIN_HK_CLEAR: i32 = 307;
const ID_OK: i32 = 1;
const ID_CANCEL: i32 = 2;

const NAV_ITEMS: [&str; 3] = ["General", "Toolbar", "Pins"];
const WIN_W: i32 = 548;
const WIN_H: i32 = 442;
const SIDEBAR_W: i32 = 136;
const FOOTER_Y: i32 = 392;
const NAV_Y0: i32 = 68;
const NAV_H: i32 = 34;
const NAV_GAP: i32 = 4;

const COL_SIDEBAR: u32 = 0xf5f6f8;
const COL_FOOTER: u32 = 0xf8f9fa;
const COL_BORDER: u32 = 0xe4e6eb;
const COL_TEXT: u32 = 0x1f1f1f;
const COL_MUTED: u32 = 0x5f6368;
const COL_ACCENT: u32 = 0x1a73e8;
const COL_ACTIVE_BG: u32 = 0xe8f0fe;
const COL_HOVER_BG: u32 = 0xeaecef;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Normal,
    Heading,
    Muted,
    Footer,
}

const TOOLBAR_CHECKS: &[(u32, &str, i32, i32)] = &[
    (TB_SELECT, "Select and move (V)", 0, 0),
    (TB_RECT, "Rectangle (R)", 0, 1),
    (TB_ELLIPSE, "Ellipse (E)", 0, 2),
    (TB_ARROW, "Arrow (A)", 0, 3),
    (TB_LINE, "Line (L)", 0, 4),
    (TB_PEN, "Pen (P)", 0, 5),
    (TB_HIGHLIGHTER, "Highlighter (H)", 0, 6),
    (TB_TEXT, "Text (T)", 0, 7),
    (TB_DROPPER, "Eyedropper (I)", 0, 8),
    (TB_UNDO_REDO, "Undo / Redo", 1, 0),
    (TB_PIN, "Pin to screen", 1, 1),
    (TB_SAVE, "Save", 1, 2),
    (TB_COPY, "Copy", 1, 3),
    (TB_CLOSE, "Close", 1, 4),
];

const HKM_SETHOTKEY: u32 = WM_USER + 1;
const HKM_GETHOTKEY: u32 = WM_USER + 2;
const HOTKEYF_SHIFT: u32 = 0x1;
const HOTKEYF_CONTROL: u32 = 0x2;
const HOTKEYF_ALT: u32 = 0x4;

/// A child control: its handle, base 96-DPI (x, y, w, h), page (None = always shown) and style role.
type Control = (HWND, i32, i32, i32, i32, Option<usize>, Role);

#[derive(Clone, Copy)]
struct Theme {
    bg: COLORREF,
    sidebar: COLORREF,
    footer: COLORREF,
    border: COLORREF,
    text: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    active_bg: COLORREF,
    active_text: COLORREF,
    hover_bg: COLORREF,
}

impl Theme {
    /// Modern light palette on standard Windows; system colours in High Contrast / custom themes.
    unsafe fn current() -> Self {
        let sys_bg = GetSysColor(COLOR_WINDOW);
        let sys_text = GetSysColor(COLOR_WINDOWTEXT);
        if sys_bg != 0x00ff_ffff || sys_text != 0x0000_0000 {
            let face = COLORREF(GetSysColor(COLOR_3DFACE));
            let hi = COLORREF(GetSysColor(COLOR_HIGHLIGHT));
            let hi_text = COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT));
            return Self {
                bg: COLORREF(sys_bg),
                sidebar: face,
                footer: face,
                border: COLORREF(GetSysColor(COLOR_WINDOWFRAME)),
                text: COLORREF(sys_text),
                muted: COLORREF(GetSysColor(COLOR_GRAYTEXT)),
                accent: hi_text,
                active_bg: hi,
                active_text: hi_text,
                hover_bg: COLORREF(sys_bg),
            };
        }
        Self {
            bg: colorref(0xffffff),
            sidebar: colorref(COL_SIDEBAR),
            footer: colorref(COL_FOOTER),
            border: colorref(COL_BORDER),
            text: colorref(COL_TEXT),
            muted: colorref(COL_MUTED),
            accent: colorref(COL_ACCENT),
            active_bg: colorref(COL_ACTIVE_BG),
            active_text: colorref(COL_ACCENT),
            hover_bg: colorref(COL_HOVER_BG),
        }
    }
}

struct SettingsWindow {
    hwnd: HWND,
    dpi: u32,
    font: HFONT,
    font_heading: HFONT,
    font_title: HFONT,
    theme: Theme,
    br_bg: HBRUSH,
    br_footer: HBRUSH,
    page: usize,
    hover_nav: Option<usize>,
    controls: Vec<Control>,
}

unsafe fn make_fonts(dpi: u32) -> (HFONT, HFONT, HFONT) {
    let mut ncm = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
    let _ = SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, ncm.cbSize, Some(&mut ncm as *mut _ as *mut _), 0, dpi);
    let font = CreateFontIndirectW(&ncm.lfMessageFont);
    let mut h_lf = ncm.lfMessageFont;
    h_lf.lfWeight = FW_SEMIBOLD.0 as i32;
    h_lf.lfHeight = (h_lf.lfHeight as f32 * 1.12).round() as i32;
    let font_heading = CreateFontIndirectW(&h_lf);
    let mut t_lf = ncm.lfMessageFont;
    t_lf.lfWeight = FW_SEMIBOLD.0 as i32;
    t_lf.lfHeight = (t_lf.lfHeight as f32 * 1.35).round() as i32;
    let font_title = CreateFontIndirectW(&t_lf);
    (font, font_heading, font_title)
}

fn nav_hit(x: i32, y: i32, dpi: u32) -> Option<usize> {
    let px = |v: i32| v * dpi.max(96) as i32 / 96;
    if x < px(10) || x >= px(SIDEBAR_W - 10) {
        return None;
    }
    for i in 0..NAV_ITEMS.len() {
        let top = px(NAV_Y0 + i as i32 * (NAV_H + NAV_GAP));
        let bot = top + px(NAV_H);
        if y >= top && y < bot {
            return Some(i);
        }
    }
    None
}

/// Show settings page `page`. Keyboard focus moves to its first control, so keys never go to a
/// control on a page that's now hidden.
unsafe fn select_page(hwnd: HWND, page: usize) {
    let first = WINDOW.with(|w| {
        let Ok(mut w) = w.try_borrow_mut() else { return None };
        let w = w.as_mut()?;
        if w.page == page {
            return None;
        }
        w.page = page;
        let mut first = None;
        for &(c, _, _, _, _, p, _) in &w.controls {
            if let Some(idx) = p {
                let _ = ShowWindow(c, if idx == page { SW_SHOW } else { SW_HIDE });
                if idx == page && first.is_none() && GetWindowLongW(c, GWL_STYLE) as u32 & WS_TABSTOP.0 != 0 {
                    first = Some(c);
                }
            }
        }
        Some(first)
    });
    if let Some(first) = first {
        if let Some(c) = first {
            let _ = SetFocus(Some(c));
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = UpdateWindow(hwnd);
    }
}

/// Ctrl+Tab / Ctrl+Shift+Tab and Ctrl+PgDn / Ctrl+PgUp switch Settings pages. Called from the
/// message loop before `IsDialogMessageW`, which would otherwise take Ctrl+Tab as plain Tab.
pub fn page_key(msg: &MSG) -> bool {
    unsafe {
        let Some(hwnd) = window() else { return false };
        if msg.message != WM_KEYDOWN || (msg.hwnd != hwnd && !IsChild(hwnd, msg.hwnd).as_bool()) {
            return false;
        }
        if GetKeyState(VK_CONTROL.0 as i32) >= 0 || GetKeyState(VK_MENU.0 as i32) < 0 {
            return false;
        }
        let vk = VIRTUAL_KEY(msg.wParam.0 as u16);
        let in_hotkey = msg.hwnd == item(hwnd, ID_HOTKEY) || msg.hwnd == item(hwnd, ID_PIN_HOTKEY);
        // Let the shortcut boxes record Ctrl+PgUp / Ctrl+PgDn instead of switching pages,
        // while keeping Ctrl+Tab working everywhere (hotkey boxes don't capture Tab).
        if in_hotkey && matches!(vk, VK_PRIOR | VK_NEXT) {
            return false;
        }
        let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
        let step = match vk {
            VK_TAB if back => NAV_ITEMS.len() - 1,
            VK_TAB | VK_NEXT => 1,
            VK_PRIOR => NAV_ITEMS.len() - 1,
            _ => return false,
        };
        let Some(cur) = WINDOW.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|s| s.page))) else { return false };
        select_page(hwnd, (cur + step) % NAV_ITEMS.len());
        true
    }
}

unsafe fn paint_chrome(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    WINDOW.with(|w| {
        let Ok(w) = w.try_borrow() else { return };
        let Some(w) = w.as_ref() else { return };
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (cw, ch) = (rc.right, rc.bottom);
        if cw <= 0 || ch <= 0 {
            return;
        }
        let px = |v: i32| v * w.dpi.max(96) as i32 / 96;

        let mem_dc = CreateCompatibleDC(Some(dc));
        let mem_bmp = if !mem_dc.is_invalid() { CreateCompatibleBitmap(dc, cw, ch) } else { HBITMAP::default() };
        let (target, buffered) = if !mem_dc.is_invalid() && !mem_bmp.is_invalid() {
            let old = SelectObject(mem_dc, mem_bmp.into());
            (mem_dc, Some(old))
        } else {
            (dc, None)
        };

        let th = w.theme;
        let fill = |r: RECT, col: COLORREF| {
            let br = CreateSolidBrush(col);
            FillRect(target, &r, br);
            let _ = DeleteObject(br.into());
        };

        let sb_w = px(SIDEBAR_W);
        let ft_y = px(FOOTER_Y);

        // Main content background, left sidebar, and bottom footer.
        fill(RECT { left: sb_w, top: 0, right: cw, bottom: ft_y }, th.bg);
        fill(RECT { left: 0, top: 0, right: sb_w, bottom: ft_y }, th.sidebar);
        fill(RECT { left: 0, top: ft_y, right: cw, bottom: ch }, th.footer);

        // Crisp 1px structural dividers.
        fill(RECT { left: sb_w - 1, top: 0, right: sb_w, bottom: ft_y }, th.border);
        fill(RECT { left: 0, top: ft_y, right: cw, bottom: ft_y + 1 }, th.border);

        // Page-specific subtle section dividers in content area.
        let div_ys: &[i32] = match w.page {
            0 => &[172, 296],
            2 => &[248],
            _ => &[],
        };
        for &dy in div_ys {
            fill(RECT { left: px(158), top: px(dy), right: px(WIN_W - 24), bottom: px(dy) + 1 }, th.border);
        }

        // Sidebar title + version.
        SetBkMode(target, TRANSPARENT);
        let old_font = SelectObject(target, w.font_title.into());
        SetTextColor(target, th.text);
        let mut title = wide("Screenshot");
        let mut tr = RECT { left: px(18), top: px(18), right: sb_w - px(8), bottom: px(40) };
        DrawTextW(target, &mut title[..10], &mut tr, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);

        SelectObject(target, w.font.into());
        SetTextColor(target, th.muted);
        let ver_str = format!("v{}", env!("CARGO_PKG_VERSION"));
        let mut ver = wide(&ver_str);
        let mut vr = RECT { left: px(18), top: px(40), right: sb_w - px(8), bottom: px(56) };
        DrawTextW(target, &mut ver[..ver_str.len()], &mut vr, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX);

        // Sidebar nav pills.
        for (i, label) in NAV_ITEMS.iter().enumerate() {
            let active = w.page == i;
            let hovered = w.hover_nav == Some(i);
            let top = px(NAV_Y0 + i as i32 * (NAV_H + NAV_GAP));
            let bot = top + px(NAV_H);
            let left = px(10);
            let right = sb_w - px(10);

            if active || hovered {
                let bg_col = if active { th.active_bg } else { th.hover_bg };
                let br = CreateSolidBrush(bg_col);
                let pen = CreatePen(PS_SOLID, 1, bg_col);
                let ob = SelectObject(target, br.into());
                let op = SelectObject(target, pen.into());
                let rad = px(8);
                let _ = RoundRect(target, left, top, right, bot, rad, rad);
                SelectObject(target, ob);
                SelectObject(target, op);
                let _ = DeleteObject(br.into());
                let _ = DeleteObject(pen.into());
            }

            if active {
                let bar_br = CreateSolidBrush(th.accent);
                let bar_pen = CreatePen(PS_SOLID, 1, th.accent);
                let ob = SelectObject(target, bar_br.into());
                let op = SelectObject(target, bar_pen.into());
                let _ = RoundRect(target, left + px(3), top + px(7), left + px(6), bot - px(7), px(3), px(3));
                SelectObject(target, ob);
                SelectObject(target, op);
                let _ = DeleteObject(bar_br.into());
                let _ = DeleteObject(bar_pen.into());
                SelectObject(target, w.font_heading.into());
                SetTextColor(target, th.active_text);
            } else {
                SelectObject(target, w.font.into());
                SetTextColor(target, th.text);
            }

            let mut t = wide(label);
            let mut nr = RECT { left: left + px(14), top, right: right - px(6), bottom: bot };
            DrawTextW(target, &mut t[..label.len()], &mut nr, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        }

        SelectObject(target, old_font);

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
}

pub fn window() -> Option<HWND> {
    WINDOW.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|s| s.hwnd)))
}

pub fn show() {
    if let Some(h) = window() {
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNORMAL);
            crate::util::force_foreground(h);
        }
        return;
    }
    unsafe {
        static REGISTERED: std::sync::Once = std::sync::Once::new();
        let class = w!("TimWJT.Screenshot.Settings");
        REGISTERED.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance(),
                hIcon: LoadIconW(Some(hinstance()), PCWSTR(1 as _)).unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("Screenshot Settings"),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            400,
            300,
            None,
            None,
            Some(hinstance()),
            None,
        ) else {
            return;
        };
        build(hwnd, style);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        crate::util::force_foreground(hwnd);
    }
}

unsafe fn build(hwnd: HWND, style: WINDOW_STYLE) {
    let dpi = GetDpiForWindow(hwnd).max(96);
    let px = |v: i32| v * dpi as i32 / 96;
    let (font, font_heading, font_title) = make_fonts(dpi);
    let theme = Theme::current();
    let br_bg = CreateSolidBrush(theme.bg);
    let br_footer = CreateSolidBrush(theme.footer);

    let mut controls = Vec::new();
    let mut child = |page: Option<usize>, role: Role, class: PCWSTR, text: &str, style: u32, id: i32, x: i32, y: i32, w: i32, h: i32| -> HWND {
        let t = wide(text);
        let vis = if page.is_none() || page == Some(0) { WS_VISIBLE } else { WINDOW_STYLE(0) };
        let h_ctrl = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            pcwstr(&t),
            WS_CHILD | vis | WINDOW_STYLE(style),
            px(x),
            px(y),
            px(w),
            px(h),
            Some(hwnd),
            Some(HMENU(id as isize as *mut _)),
            Some(hinstance()),
            None,
        )
        .unwrap_or_default();
        let f = if role == Role::Heading { font_heading } else { font };
        SendMessageW(h_ctrl, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
        controls.push((h_ctrl, x, y, w, h, page, role));
        h_ctrl
    };

    let cfg = get();
    let tab_stop = WS_TABSTOP.0;
    let check = BS_AUTOCHECKBOX as u32 | tab_stop;

    // ---- Page 0: General ----
    child(Some(0), Role::Heading, w!("STATIC"), "Capture", 0, -1, 158, 16, 360, 22);
    child(Some(0), Role::Normal, w!("STATIC"), "Shortcut", 0, -1, 158, 46, 76, 20);
    let hk = child(Some(0), Role::Normal, w!("msctls_hotkey32"), "", tab_stop | WS_BORDER.0, ID_HOTKEY, 238, 43, 286, 24);
    child(Some(0), Role::Muted, w!("STATIC"), "Click the box, then press the keys you want.", 0, -1, 238, 70, 286, 16);
    let prtsc = child(Some(0), Role::Normal, w!("BUTTON"), "Print Screen key also captures", check, ID_PRTSC, 158, 92, 366, 22);
    let magnifier = child(Some(0), Role::Normal, w!("BUTTON"), "Always show the magnifier (otherwise hold Shift)", check, ID_MAGNIFIER, 158, 116, 366, 22);
    let instant = child(Some(0), Role::Normal, w!("BUTTON"), "Copy as soon as I select (click the notification to edit)", check, ID_INSTANT, 158, 140, 366, 22);

    child(Some(0), Role::Heading, w!("STATIC"), "Saving & clipboard", 0, -1, 158, 182, 360, 22);
    child(Some(0), Role::Normal, w!("STATIC"), "Save folder", 0, -1, 158, 211, 76, 20);
    child(Some(0), Role::Normal, w!("EDIT"), &cfg.save_path().to_string_lossy(), ES_AUTOHSCROLL as u32 | tab_stop | WS_BORDER.0, ID_DIR, 238, 208, 202, 24);
    child(Some(0), Role::Normal, w!("BUTTON"), "Browse…", BS_PUSHBUTTON as u32 | tab_stop, ID_BROWSE, 446, 207, 78, 26);
    let auto = child(Some(0), Role::Normal, w!("BUTTON"), "Also save every copied screenshot to this folder", check, ID_AUTOSAVE, 158, 238, 366, 22);
    child(Some(0), Role::Normal, w!("STATIC"), "Copy size", 0, -1, 158, 267, 76, 20);
    let scale = child(Some(0), Role::Normal, w!("COMBOBOX"), "", CBS_DROPDOWNLIST as u32 | tab_stop | WS_VSCROLL.0, ID_SCALE, 238, 264, 150, 200);

    child(Some(0), Role::Heading, w!("STATIC"), "App", 0, -1, 158, 306, 360, 22);
    let startup = child(Some(0), Role::Normal, w!("BUTTON"), "Start with Windows (stays in the tray)", check, ID_STARTUP, 158, 332, 366, 22);
    let updates = child(Some(0), Role::Normal, w!("BUTTON"), "Tell me when there's a new version", check, ID_UPDATES, 158, 356, 366, 22);

    // ---- Page 1: Toolbar ----
    child(Some(1), Role::Heading, w!("STATIC"), "Capture toolbar", 0, -1, 158, 16, 360, 22);
    child(Some(1), Role::Muted, w!("STATIC"), "Choose which tools and buttons appear when you select an area.", 0, -1, 158, 40, 366, 18);
    child(Some(1), Role::Muted, w!("STATIC"), "Drawing tools", 0, -1, 158, 70, 180, 18);
    child(Some(1), Role::Muted, w!("STATIC"), "Actions", 0, -1, 356, 70, 160, 18);
    for (idx, &(bit, label, col, row)) in TOOLBAR_CHECKS.iter().enumerate() {
        let x = if col == 0 { 158 } else { 356 };
        let y = 92 + row * 25;
        let w = if col == 0 { 188 } else { 168 };
        let cb = child(Some(1), Role::Normal, w!("BUTTON"), label, check, ID_TB_BASE + idx as i32, x, y, w, 22);
        SendMessageW(cb, BM_SETCHECK, Some(WPARAM(if cfg.has_toolbar(bit) { 1 } else { 0 })), None);
    }
    child(Some(1), Role::Normal, w!("BUTTON"), "Reset defaults", BS_PUSHBUTTON as u32 | tab_stop, ID_TB_RESET, 356, 236, 120, 26);

    // ---- Page 2: Pins ----
    child(Some(2), Role::Heading, w!("STATIC"), "Closing pinned screenshots", 0, -1, 158, 16, 360, 22);
    child(Some(2), Role::Muted, w!("STATIC"), "Right-click → Close always works. Enable extra ways to close:", 0, -1, 158, 40, 366, 18);
    let pin_alt_dbl = child(Some(2), Role::Normal, w!("BUTTON"), "Alt + double-click", check, ID_PIN_ALT_DBL, 158, 66, 360, 22);
    let pin_middle = child(Some(2), Role::Normal, w!("BUTTON"), "Middle-click", check, ID_PIN_MIDDLE, 158, 90, 360, 22);
    let pin_delete = child(Some(2), Role::Normal, w!("BUTTON"), "Delete key (when the pin is focused)", check, ID_PIN_DELETE, 158, 114, 360, 22);
    let pin_dbl = child(Some(2), Role::Normal, w!("BUTTON"), "Double-click", check, ID_PIN_DBL, 158, 138, 360, 22);
    let pin_esc = child(Some(2), Role::Normal, w!("BUTTON"), "Esc key (when the pin is focused)", check, ID_PIN_ESC, 158, 162, 360, 22);
    child(Some(2), Role::Normal, w!("STATIC"), "Extra key", 0, -1, 158, 195, 76, 20);
    let pin_hk = child(Some(2), Role::Normal, w!("msctls_hotkey32"), "", tab_stop | WS_BORDER.0, ID_PIN_HOTKEY, 238, 192, 206, 24);
    child(Some(2), Role::Normal, w!("BUTTON"), "Clear", BS_PUSHBUTTON as u32 | tab_stop, ID_PIN_HK_CLEAR, 450, 191, 74, 26);
    child(Some(2), Role::Muted, w!("STATIC"), "Optional shortcut to close the focused pin (e.g. Ctrl+W).", 0, -1, 238, 220, 286, 16);

    child(Some(2), Role::Heading, w!("STATIC"), "Quick reference", 0, -1, 158, 258, 360, 22);
    child(
        Some(2),
        Role::Muted,
        w!("STATIC"),
        "Scroll — resize   ·   Shift + scroll — finer resize\nAlt + scroll — adjust opacity\nTab — click-through (press Tab again before clicking off to undo)\nUnlock — tray menu, or capture shortcut + right-click pin",
        0,
        -1,
        158,
        284,
        366,
        92,
    );

    // ---- Footer bar (all pages) ----
    child(
        None,
        Role::Footer,
        WC_LINK,
        "By Tim  ·  <a href=\"https://github.com/TimWJT/screenshot\">GitHub</a>",
        tab_stop,
        ID_LINK,
        18,
        409,
        200,
        20,
    );
    child(None, Role::Footer, w!("BUTTON"), "Save", BS_DEFPUSHBUTTON as u32 | tab_stop, ID_OK, 358, 403, 80, 28);
    child(None, Role::Footer, w!("BUTTON"), "Cancel", BS_PUSHBUTTON as u32 | tab_stop, ID_CANCEL, 444, 403, 80, 28);

    let set_hk = |h: HWND, mods: u32, vk: u32| {
        let mut flags = 0;
        if mods & MOD_SHIFT.0 != 0 {
            flags |= HOTKEYF_SHIFT;
        }
        if mods & MOD_CONTROL.0 != 0 {
            flags |= HOTKEYF_CONTROL;
        }
        if mods & MOD_ALT.0 != 0 {
            flags |= HOTKEYF_ALT;
        }
        SendMessageW(h, HKM_SETHOTKEY, Some(WPARAM(((flags << 8) | vk) as usize)), None);
    };
    set_hk(hk, cfg.hotkey_mods, cfg.hotkey_vk);
    set_hk(pin_hk, cfg.pin_close_mods, cfg.pin_close_vk);
    let set = |h: HWND, on: bool| {
        SendMessageW(h, BM_SETCHECK, Some(WPARAM(if on { 1 } else { 0 })), None);
    };
    set(prtsc, cfg.printscreen);
    set(startup, autostart_enabled());
    set(auto, cfg.autosave);
    set(updates, cfg.check_updates);
    set(magnifier, cfg.magnifier);
    set(instant, cfg.instant_copy);
    set(pin_alt_dbl, cfg.pin_close_alt_dblclick);
    set(pin_middle, cfg.pin_close_middle);
    set(pin_delete, cfg.pin_close_delete);
    set(pin_dbl, cfg.pin_close_dblclick);
    set(pin_esc, cfg.pin_close_esc);
    for (i, pct) in COPY_SCALES.iter().enumerate() {
        let label = if *pct == 100 { "100% (actual size)".to_string() } else { format!("{pct}%") };
        let t = wide(&label);
        SendMessageW(scale, CB_ADDSTRING, None, Some(LPARAM(t.as_ptr() as isize)));
        if *pct == cfg.copy_scale {
            SendMessageW(scale, CB_SETCURSEL, Some(WPARAM(i)), None);
        }
    }

    // Size the window around a WIN_W×WIN_H client area and centre it on the primary monitor.
    let mut r = RECT { left: 0, top: 0, right: px(WIN_W), bottom: px(WIN_H) };
    let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE::default(), dpi);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let mut work = RECT::default();
    let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    let x = work.left + (work.right - work.left - w) / 2;
    let y = work.top + (work.bottom - work.top - h) / 2;
    let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER);

    WINDOW.with(|wnd| {
        *wnd.borrow_mut() = Some(SettingsWindow {
            hwnd,
            dpi,
            font,
            font_heading,
            font_title,
            theme,
            br_bg,
            br_footer,
            page: 0,
            hover_nav: None,
            controls,
        });
    });
    let _ = SetFocus(Some(hk));
}

unsafe fn item(hwnd: HWND, id: i32) -> HWND {
    GetDlgItem(Some(hwnd), id).unwrap_or_default()
}

unsafe fn checked(hwnd: HWND, id: i32) -> bool {
    SendMessageW(item(hwnd, id), BM_GETCHECK, None, None).0 == 1
}

unsafe fn text(hwnd: HWND, id: i32) -> String {
    let h = item(hwnd, id);
    let mut buf = vec![0u16; GetWindowTextLengthW(h).max(0) as usize + 1];
    let n = GetWindowTextW(h, &mut buf);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Save what's in the window. False, after telling the user why, when something needs fixing.
unsafe fn apply(hwnd: HWND) -> bool {
    let hk = SendMessageW(item(hwnd, ID_HOTKEY), HKM_GETHOTKEY, None, None).0 as u32;
    let vk = hk & 0xff;
    let flags = (hk >> 8) & 0xff;
    let mut mods = 0;
    if flags & HOTKEYF_SHIFT != 0 {
        mods |= MOD_SHIFT.0;
    }
    if flags & HOTKEYF_CONTROL != 0 {
        mods |= MOD_CONTROL.0;
    }
    if flags & HOTKEYF_ALT != 0 {
        mods |= MOD_ALT.0;
    }
    // The shortcut box can't show Win, so keep a Win shortcut from the settings file while the
    // box still holds the rest of it.
    let old = get();
    if vk == old.hotkey_vk && mods == old.hotkey_mods & !MOD_WIN.0 {
        mods = old.hotkey_mods;
    }
    let mut dir = text(hwnd, ID_DIR).trim().to_string();
    if Path::new(&dir) == default_save_dir() {
        dir.clear();
    }
    if vk != 0 && !valid_shortcut(mods, vk) {
        crate::error_box(hwnd, "Pick a shortcut with Ctrl or Alt in it, or a function key such as F9.\n\nA key on its own would start a capture every time you typed it.");
        select_page(hwnd, 0);
        let _ = SetFocus(Some(item(hwnd, ID_HOTKEY)));
        return false;
    }
    // A relative folder would depend on where the app was started from (System32, at sign-in).
    if !dir.is_empty() && !Path::new(&dir).is_absolute() {
        crate::error_box(hwnd, "The save folder needs to be a full path, such as C:\\Users\\you\\Pictures\\Screenshots.");
        select_page(hwnd, 0);
        let _ = SetFocus(Some(item(hwnd, ID_DIR)));
        return false;
    }
    // Make sure the folder exists and is usable (catches invalid names or missing drives even
    // if the path came from an edited settings.ini).
    if !dir.is_empty() {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            crate::error_box(hwnd, &format!("Can't use {dir} as the save folder.\n\n{e}"));
            select_page(hwnd, 0);
            let _ = SetFocus(Some(item(hwnd, ID_DIR)));
            return false;
        }
    }
    let prtsc = checked(hwnd, ID_PRTSC);
    let auto = checked(hwnd, ID_AUTOSAVE);
    let updates = checked(hwnd, ID_UPDATES);
    let magnifier = checked(hwnd, ID_MAGNIFIER);
    let instant = checked(hwnd, ID_INSTANT);
    let pick = SendMessageW(item(hwnd, ID_SCALE), CB_GETCURSEL, None, None).0;
    let scale = usize::try_from(pick).ok().and_then(|i| COPY_SCALES.get(i).copied());
    let mut toolbar_items = 0u32;
    for (idx, &(bit, _, _, _)) in TOOLBAR_CHECKS.iter().enumerate() {
        if checked(hwnd, ID_TB_BASE + idx as i32) {
            toolbar_items |= bit;
        }
    }
    let pin_alt_dbl = checked(hwnd, ID_PIN_ALT_DBL);
    let pin_middle = checked(hwnd, ID_PIN_MIDDLE);
    let pin_delete = checked(hwnd, ID_PIN_DELETE);
    let pin_dbl = checked(hwnd, ID_PIN_DBL);
    let pin_esc = checked(hwnd, ID_PIN_ESC);
    let pin_hk = SendMessageW(item(hwnd, ID_PIN_HOTKEY), HKM_GETHOTKEY, None, None).0 as u32;
    let pin_vk = pin_hk & 0xff;
    let pin_flags = (pin_hk >> 8) & 0xff;
    let mut pin_mods = 0;
    if pin_flags & HOTKEYF_SHIFT != 0 {
        pin_mods |= MOD_SHIFT.0;
    }
    if pin_flags & HOTKEYF_CONTROL != 0 {
        pin_mods |= MOD_CONTROL.0;
    }
    if pin_flags & HOTKEYF_ALT != 0 {
        pin_mods |= MOD_ALT.0;
    }
    if let Some(used) = pin_key_use(pin_mods, pin_vk) {
        crate::error_box(hwnd, &format!("Pick another key to close pins: {used}."));
        select_page(hwnd, 2);
        let _ = SetFocus(Some(item(hwnd, ID_PIN_HOTKEY)));
        return false;
    }
    let saved = update(|c| {
        c.hotkey_mods = mods;
        c.hotkey_vk = vk;
        c.printscreen = prtsc;
        c.save_dir = dir;
        c.autosave = auto;
        c.check_updates = updates;
        c.magnifier = magnifier;
        c.instant_copy = instant;
        if let Some(s) = scale {
            c.copy_scale = s;
        }
        c.toolbar_items = toolbar_items;
        c.pin_close_alt_dblclick = pin_alt_dbl;
        c.pin_close_middle = pin_middle;
        c.pin_close_delete = pin_delete;
        c.pin_close_dblclick = pin_dbl;
        c.pin_close_esc = pin_esc;
        c.pin_close_mods = pin_mods;
        c.pin_close_vk = pin_vk;
    });
    set_autostart(checked(hwnd, ID_STARTUP));
    crate::apply_hotkeys();
    if let Err(e) = saved {
        crate::error_box(hwnd, &format!("These settings work until Screenshot closes, but they couldn't be saved for next time.\n\n{}\n{e}", file().display()));
    }
    true
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint_chrome(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = (x_lparam(lp), y_lparam(lp));
            let changed = WINDOW.with(|w| {
                let Ok(mut w) = w.try_borrow_mut() else { return false };
                let Some(w) = w.as_mut() else { return false };
                let hit = nav_hit(x, y, w.dpi);
                if hit != w.hover_nav {
                    w.hover_nav = hit;
                    true
                } else {
                    false
                }
            });
            if changed {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = WINDOW.with(|w| {
                let Ok(mut w) = w.try_borrow_mut() else { return false };
                let Some(w) = w.as_mut() else { return false };
                w.hover_nav.take().is_some()
            });
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = (x_lparam(lp), y_lparam(lp));
            let hit = WINDOW.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().and_then(|s| nav_hit(x, y, s.dpi))));
            if let Some(p) = hit {
                select_page(hwnd, p);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lp.0 & 0xffff) as u32 == HTCLIENT {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                let on_nav = WINDOW.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().and_then(|s| nav_hit(pt.x, pt.y, s.dpi)))).is_some();
                if on_nav {
                    let _ = SetCursor(Some(LoadCursorW(None, IDC_HAND).unwrap_or_default()));
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_COMMAND => {
            let id = (wp.0 & 0xffff) as i32;
            match id {
                ID_OK => {
                    if apply(hwnd) {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                ID_CANCEL => {
                    let _ = DestroyWindow(hwnd);
                }
                ID_BROWSE => {
                    let cur = PathBuf::from(text(hwnd, ID_DIR));
                    if let Some(p) = crate::dialogs::pick_folder(hwnd, &cur) {
                        let t = wide(&p);
                        let _ = SetWindowTextW(item(hwnd, ID_DIR), pcwstr(&t));
                    }
                }
                ID_TB_RESET => {
                    for (idx, &(bit, _, _, _)) in TOOLBAR_CHECKS.iter().enumerate() {
                        let on = TB_DEFAULT & bit != 0;
                        SendMessageW(item(hwnd, ID_TB_BASE + idx as i32), BM_SETCHECK, Some(WPARAM(if on { 1 } else { 0 })), None);
                    }
                }
                ID_PIN_HK_CLEAR => {
                    SendMessageW(item(hwnd, ID_PIN_HOTKEY), HKM_SETHOTKEY, Some(WPARAM(0)), None);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_NOTIFY => {
            let hdr = &*(lp.0 as *const NMHDR);
            if hdr.idFrom == ID_LINK as usize && (hdr.code == NM_CLICK || hdr.code == NM_RETURN) {
                let link = &*(lp.0 as *const NMLINK);
                let url = crate::util::from_wide(&link.item.szUrl);
                let u = wide(&url);
                ShellExecuteW(None, w!("open"), pcwstr(&u), None, None, SW_SHOWNORMAL);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(wp.0 as *mut _);
            let ctrl = HWND(lp.0 as *mut _);
            SetBkMode(dc, TRANSPARENT);
            let (role, theme, br_bg, br_footer) = WINDOW.with(|w| {
                let Ok(w) = w.try_borrow() else { return (Role::Normal, None, HBRUSH::default(), HBRUSH::default()) };
                let Some(w) = w.as_ref() else { return (Role::Normal, None, HBRUSH::default(), HBRUSH::default()) };
                let role = w.controls.iter().find(|c| c.0 == ctrl).map(|c| c.6).unwrap_or(Role::Normal);
                (role, Some(w.theme), w.br_bg, w.br_footer)
            });
            let th = theme.unwrap_or_else(|| Theme::current());
            let col = match role {
                Role::Muted | Role::Footer => th.muted,
                Role::Heading | Role::Normal => th.text,
            };
            SetTextColor(dc, col);
            let br = if role == Role::Footer && !br_footer.is_invalid() {
                br_footer
            } else if !br_bg.is_invalid() {
                br_bg
            } else {
                GetSysColorBrush(COLOR_WINDOW)
            };
            LRESULT(br.0 as isize)
        }
        WM_SYSCOLORCHANGE => {
            WINDOW.with(|w| {
                let Ok(mut w) = w.try_borrow_mut() else { return };
                let Some(w) = w.as_mut() else { return };
                let _ = DeleteObject(w.br_bg.into());
                let _ = DeleteObject(w.br_footer.into());
                w.theme = Theme::current();
                w.br_bg = CreateSolidBrush(w.theme.bg);
                w.br_footer = CreateSolidBrush(w.theme.footer);
            });
            let _ = InvalidateRect(Some(hwnd), None, true);
            LRESULT(0)
        }
        // While Settings is in front, pressing the current shortcut should record it in the
        // shortcut box, not start a capture.
        WM_ACTIVATE => {
            if (wp.0 & 0xffff) as u32 == WA_INACTIVE {
                // Remember which control had focus, so switching back returns to it.
                let f = GetFocus();
                if IsChild(hwnd, f).as_bool() {
                    LAST_FOCUS.with(|l| l.set(f.0 as isize));
                }
                crate::apply_hotkeys();
            } else {
                crate::suspend_hotkeys();
                let f = HWND(LAST_FOCUS.with(|l| l.get()) as *mut _);
                // Else the first control on the page showing (never one on a hidden page).
                let f = if IsChild(hwnd, f).as_bool() && IsWindowVisible(f).as_bool() { f } else { GetNextDlgTabItem(hwnd, None, false).unwrap_or(item(hwnd, ID_HOTKEY)) };
                let _ = SetFocus(Some(f));
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        // Moved to a monitor with a different scale, or the scale changed: resize the controls
        // and their fonts to match, keeping what's typed in them.
        WM_DPICHANGED => {
            let new = (wp.0 & 0xffff) as u32;
            let r = *(lp.0 as *const RECT);
            WINDOW.with(|w| {
                let Ok(mut w) = w.try_borrow_mut() else { return };
                let Some(w) = w.as_mut() else { return };
                let (font, font_heading, font_title) = make_fonts(new);
                let px = |v: i32| v * new.max(96) as i32 / 96;
                for &(c, x, y, cw, ch, _, role) in &w.controls {
                    let _ = SetWindowPos(c, None, px(x), px(y), px(cw), px(ch), SWP_NOZORDER | SWP_NOACTIVATE);
                    let f = if role == Role::Heading { font_heading } else { font };
                    SendMessageW(c, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
                }
                let _ = DeleteObject(w.font.into());
                let _ = DeleteObject(w.font_heading.into());
                let _ = DeleteObject(w.font_title.into());
                w.font = font;
                w.font_heading = font_heading;
                w.font_title = font_title;
                w.dpi = new.max(96);
            });
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(w) = WINDOW.with(|w| w.borrow_mut().take()) {
                let _ = DeleteObject(w.font.into());
                let _ = DeleteObject(w.font_heading.into());
                let _ = DeleteObject(w.font_title.into());
                let _ = DeleteObject(w.br_bg.into());
                let _ = DeleteObject(w.br_footer.into());
            }
            crate::apply_hotkeys();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let c = Config {
            hotkey_mods: MOD_CONTROL.0 | MOD_SHIFT.0,
            hotkey_vk: 0x53,
            printscreen: false,
            save_dir: r"D:\Shots = mine".into(),
            autosave: true,
            color: 0x00ff7f,
            size: 7.0,
            fill: true,
            check_updates: false,
            copy_scale: 150,
            magnifier: true,
            instant_copy: true,
            custom_colors: [0x123456; 16],
            toolbar_items: TB_SELECT | TB_RECT | TB_COPY,
            pin_close_alt_dblclick: false,
            pin_close_middle: false,
            pin_close_delete: false,
            pin_close_dblclick: true,
            pin_close_esc: true,
            pin_close_mods: MOD_CONTROL.0,
            pin_close_vk: 0x57,
        };
        let back = parse(&format(&c));
        assert_eq!(format(&back), format(&c));
    }

    #[test]
    fn pin_close_key_cant_take_over_pin_keys() {
        assert!(pin_key_use(0, 0x45).is_some(), "E");
        assert!(pin_key_use(MOD_SHIFT.0, 0x09).is_some(), "Shift+Tab");
        assert!(pin_key_use(MOD_CONTROL.0 | MOD_SHIFT.0, 0x53).is_some(), "Ctrl+Shift+S");
        assert!(pin_key_use(MOD_CONTROL.0, 0x57).is_none(), "Ctrl+W is free");
        assert!(pin_key_use(MOD_CONTROL.0, 0x45).is_none(), "Ctrl+E is free");
        assert_eq!(parse("pin_close_mods=0\npin_close_vk=69\n").pin_close_vk, 0, "a stored E is dropped");
    }

    #[test]
    fn older_settings_keep_old_behaviour() {
        let c = parse("hotkey_mods=2\nhotkey_vk=83\n");
        assert_eq!(c.toolbar_items, TB_ALL);
        assert!(c.pin_close_esc && c.pin_close_dblclick);
        // Saved by this version: taken as written.
        let c = parse(&format(&Config::default()));
        assert_eq!(c.toolbar_items, TB_DEFAULT);
        assert!(!c.pin_close_esc && !c.pin_close_dblclick);
        // Empty file: stays on current defaults rather than triggering migration.
        let empty = parse("");
        assert_eq!(empty.toolbar_items, TB_DEFAULT);
        assert!(!empty.pin_close_esc && !empty.pin_close_dblclick);
    }

    #[test]
    fn bad_values_fall_back() {
        let c = parse("hotkey_vk=abc\ncolor=#zzzzzz\nsize=999\nnonsense\nunknown=1\n");
        let d = Config::default();
        assert_eq!((c.hotkey_vk, c.color, c.size), (d.hotkey_vk, d.color, 40.0));
        assert_eq!(parse("").hotkey_mods, d.hotkey_mods);
        let partial = parse("custom_colors=#ff0000,zz,#00ff00\n").custom_colors;
        assert_eq!(partial[..4], [0xff0000, 0xffffff, 0x00ff00, 0xffffff], "bad or missing colours keep their default");
        assert_eq!(parse("\u{feff}hotkey_mods=2\nhotkey_vk=65\r\n").hotkey_vk, 65, "a byte-order mark doesn't hide the first line");
        assert_eq!(parse("size=NaN\n").size, d.size, "NaN isn't a size");
        let bare = parse("hotkey_mods=0\nhotkey_vk=65\n");
        assert_eq!((bare.hotkey_mods, bare.hotkey_vk), (d.hotkey_mods, d.hotkey_vk), "a bare letter isn't a shortcut");
        assert_eq!(parse("hotkey_mods=2\nhotkey_vk=321\n").hotkey_vk, d.hotkey_vk, "not a key");
    }

    #[test]
    fn reads_what_notepad_saves() {
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("save_dir=D:\\Écran\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(parse(&decode(&utf16)).save_dir, "D:\\Écran");
        assert_eq!(parse(&decode("save_dir=D:\\Écran\n".as_bytes())).save_dir, "D:\\Écran");
        // Not UTF-8: read in the ANSI code page rather than thrown away.
        let ansi = parse(&decode(b"hotkey_mods=2\nhotkey_vk=66\nsave_dir=D:\\\xc9cran\n"));
        assert_eq!(ansi.hotkey_vk, 66);
        assert!(ansi.save_dir.starts_with("D:\\") && ansi.save_dir.ends_with("ran"));
    }

    #[test]
    fn shortcuts_need_a_modifier_unless_special() {
        assert!(valid_shortcut(MOD_ALT.0, VK_F1.0 as u32));
        assert!(valid_shortcut(MOD_CONTROL.0, 0x41));
        assert!(valid_shortcut(0, VK_F9.0 as u32));
        assert!(valid_shortcut(0, VK_SNAPSHOT.0 as u32));
        assert!(!valid_shortcut(0, 0x41), "a bare letter would fire while typing");
        assert!(!valid_shortcut(MOD_SHIFT.0, 0x41), "Shift+letter is just a capital");
        assert!(!valid_shortcut(0, VK_SPACE.0 as u32));
    }

    #[test]
    fn names_shortcuts() {
        assert_eq!(hotkey_name(MOD_ALT.0, VK_F1.0 as u32), "Alt+F1");
        assert_eq!(hotkey_name(MOD_CONTROL.0 | MOD_SHIFT.0, 0x53), "Ctrl+Shift+S");
        assert_eq!(hotkey_name(0, 0x2c), "Print Screen");
    }
}
