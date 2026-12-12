//! Screenshot: a tray app that captures a region, lets you draw on it, then copies, saves or pins it.

#![windows_subsystem = "windows"]

mod annot;
mod capture;
mod countdown;
mod dialogs;
mod dim;
mod gfx;
mod overlay;
mod pin;
mod settings;
mod update;
mod util;

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::Image;
use crate::util::{hinstance, pcwstr, wide};

const MAIN_CLASS: PCWSTR = w!("TimWJT.Screenshot.Main");
const WM_TRAY: u32 = WM_APP + 1;
const WM_HOOKED: u32 = WM_APP + 2;
const WM_UPDATE: u32 = WM_APP + 3;
const TIMER_CAPTURE: usize = 1;
const TIMER_TRAY: usize = 2;
const TIMER_STANDBY: usize = 3;
const TIMER_UPDATE: usize = 4;
const TIMER_INSTALL: usize = 5;
const HK_MAIN: i32 = 1;
const HK_PRTSC: i32 = 2;
const COPYDATA_ARGS: usize = 0x5353;
const COPYDATA_SAVED: usize = 0x5354;
const COPYDATA_COPIED: usize = 0x5355;
const COPYDATA_PIN: usize = 0x5356;
const COPYDATA_COLOR: usize = 0x5357;
const COPYDATA_REPIN: usize = 0x5358;
const COPYDATA_UNLOCK_PIN: usize = 0x5359;

const CMD_REGION: usize = 1;
const CMD_FULL: usize = 2;
const CMD_DELAY3: usize = 3;
const CMD_DELAY5: usize = 4;
const CMD_DELAY10: usize = 5;
const CMD_FOLDER: usize = 6;
const CMD_UNPIN: usize = 7;
const CMD_SETTINGS: usize = 8;
const CMD_EXIT: usize = 9;
const CMD_CHECK_UPDATE: usize = 10;
const CMD_UPDATE: usize = 11;
const CMD_UNLOCK_ALL: usize = 12;
const CMD_PIN_BASE: usize = 1000;

static MAIN: AtomicIsize = AtomicIsize::new(0);
/// The single-instance mutex, let go of just before running an update's installer.
static INSTANCE: AtomicIsize = AtomicIsize::new(0);
/// Its name. installer\screenshot.iss waits on the same name (AppMutex).
const INSTANCE_NAME: PCWSTR = w!("TimWJT.Screenshot.Instance");

thread_local! {
    static PENDING_FULL: Cell<bool> = const { Cell::new(false) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static LAST_LAUNCH: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    /// The timer that starts the next standby process is running.
    static STANDBY_PENDING: Cell<bool> = const { Cell::new(false) };
    static TRAY_TRIES: Cell<u32> = const { Cell::new(0) };
    /// The file the last "saved" notification was about, opened when it's clicked.
    static LAST_SAVED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// A newer release than this one, once a check has found it.
    static UPDATE: std::cell::RefCell<Option<update::Release>> = const { std::cell::RefCell::new(None) };
    /// The last notification shown said a screenshot was copied; clicking it opens it to edit.
    static COPY_BALLOON: Cell<bool> = const { Cell::new(false) };
    /// The last notification shown was about `UPDATE`.
    static UPDATE_BALLOON: Cell<bool> = const { Cell::new(false) };
    /// The version an automatic check last told the user about, so it only says so once.
    static UPDATE_TOLD: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static DOWNLOADING: Cell<bool> = const { Cell::new(false) };
    /// A downloaded installer and its verified signature, waiting for the capture being edited to finish.
    static PENDING_INSTALL: std::cell::RefCell<Option<(std::path::PathBuf, Vec<u8>)>> = const { std::cell::RefCell::new(None) };
    /// Per-instance token for standby event names, preventing other processes from squatting them.
    static STANDBY_TOKEN: std::cell::OnceCell<String> = const { std::cell::OnceCell::new() };
}

fn standby_token() -> String {
    STANDBY_TOKEN.with(|t| {
        t.get_or_init(|| {
            let pid = std::process::id();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{pid}-{nanos:x}")
        })
        .clone()
    })
}

fn standby_event_name(token: &str, full: bool) -> Vec<u16> {
    let kind = if full { "StandbyFull" } else { "Standby" };
    wide(&format!("Local\\TimWJT.Screenshot.{kind}.{token}"))
}

pub fn main_hwnd() -> HWND {
    HWND(MAIN.load(Ordering::Relaxed) as *mut _)
}

pub fn error_box(owner: HWND, text: &str) {
    let t = wide(text);
    // With no owner, keep it above anything topmost so it can't end up hidden.
    let top = if owner.is_invalid() { MB_TOPMOST } else { MESSAGEBOX_STYLE(0) };
    unsafe {
        MessageBoxW(Some(owner), pcwstr(&t), w!("Screenshot"), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | top);
    }
}

/// Save `img` as a new PNG in the save folder (Pictures\Screenshots unless Settings says
/// otherwise). The error is a message ready to show.
pub fn save_to_folder(img: &Image) -> Result<std::path::PathBuf, String> {
    let dir = settings::get().save_path();
    let _ = std::fs::create_dir_all(&dir);
    let path = util::unique_path(&dir, &util::timestamp_name(), "png");
    match gfx::save_image(img, &path) {
        Ok(()) => Ok(path),
        Err(e) => Err(format!("Could not save {}\n\n{e}", path.display())),
    }
}

/// When "also save every copied screenshot" is on, drop a PNG in the save folder.
pub fn autosave(img: &Image) -> Option<std::path::PathBuf> {
    if !settings::get().autosave {
        return None;
    }
    save_to_folder(img).map_err(|msg| error_box(HWND::default(), &msg)).ok()
}

/// Have the tray app say where a screenshot was saved; clicking the notification opens it.
pub fn notify_saved(path: &std::path::Path) {
    send_to_tray(COPYDATA_SAVED, &path.to_string_lossy());
}

/// Have the tray app say a screenshot is on the clipboard, and where it was saved too, if it was.
pub fn notify_copied(saved: Option<&std::path::Path>) {
    send_to_tray(COPYDATA_COPIED, &saved.map(|p| p.to_string_lossy()).unwrap_or_default());
}

/// Have the tray app say a colour's hex code is on the clipboard.
pub fn notify_color(hex: &str) {
    send_to_tray(COPYDATA_COLOR, hex);
}

/// Tell the user how to get a click-through pin back.
pub fn notify_click_through() {
    let keys = shortcut_text();
    let msg = if keys.is_empty() {
        "Use the tray menu to unlock it."
    } else {
        &format!("Press {keys} and right-click the pin, or use the tray menu, to unlock it.")
    };
    tray_balloon("Pin is click-through", msg);
}

/// Take a click-through pin out of click-through mode (from the capture overlay).
pub fn unlock_pin(id: isize) {
    let msg = (id as i64).to_le_bytes();
    let _ = send_bytes_to_tray(COPYDATA_UNLOCK_PIN, &msg);
}

/// Pass `text` to the running tray app. False when it isn't running.
fn send_to_tray(kind: usize, text: &str) -> bool {
    let words: Vec<u16> = text.encode_utf16().collect();
    let bytes = unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 2) };
    send_bytes_to_tray(kind, bytes)
}

/// Pass `bytes` to the running tray app. False when it isn't running or didn't take them.
fn send_bytes_to_tray(kind: usize, bytes: &[u8]) -> bool {
    unsafe {
        let Ok(tray) = FindWindowW(MAIN_CLASS, None) else { return false };
        // Let it come to the front if what it's asked to do opens a window (Settings, a pin).
        let mut pid = 0u32;
        GetWindowThreadProcessId(tray, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        let cds = COPYDATASTRUCT { dwData: kind, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut _ };
        // A timeout, so a busy or hung tray app can't freeze the caller.
        let mut answer = 0usize;
        let sent = SendMessageTimeoutW(tray, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 5000, Some(&mut answer));
        sent.0 != 0 && answer == 1
    }
}

/// Pin `img` at (x, y) on screen. Pins live in the tray app, so this capture process (and the
/// 100+ MB Direct2D holds on to) can exit; it only keeps the pin itself if the tray isn't there.
pub fn pin_image(img: capture::Image, x: i32, y: i32) {
    let mut msg = Vec::with_capacity(16 + img.px.len());
    for v in [x, y, img.w as i32, img.h as i32] {
        msg.extend_from_slice(&v.to_le_bytes());
    }
    msg.extend_from_slice(&img.px);
    if !send_bytes_to_tray(COPYDATA_PIN, &msg) {
        pin::open(img, x, y);
    }
}

/// Put a pinned screenshot that was drawn on back on its pin (`id`, the pin's window in the
/// tray app), at (x, y). Opens a new pin instead if that one is gone.
pub fn repin_image(id: isize, img: capture::Image, x: i32, y: i32) {
    let mut msg = Vec::with_capacity(24 + img.px.len());
    msg.extend_from_slice(&(id as i64).to_le_bytes());
    for v in [x, y, img.w as i32, img.h as i32] {
        msg.extend_from_slice(&v.to_le_bytes());
    }
    msg.extend_from_slice(&img.px);
    if !send_bytes_to_tray(COPYDATA_REPIN, &msg) {
        pin::open(img, x, y);
    }
}

/// The image `pin_image` sent, and where it goes.
fn read_pin(bytes: &[u8]) -> Option<(capture::Image, i32, i32)> {
    let head: Vec<i32> = bytes.get(..16)?.chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect();
    let (w, h) = (u32::try_from(head[2]).ok()?, u32::try_from(head[3]).ok()?);
    let px = bytes.get(16..)?;
    (w > 0 && h > 0 && px.len() as u64 == w as u64 * h as u64 * 4).then(|| (capture::Image { w, h, px: px.to_vec() }, head[0], head[1]))
}

#[derive(Default)]
struct Args {
    /// Internal: this process is a one-off capture started by the tray process.
    capture: bool,
    /// Internal: wait, ready, to be a capture for the tray process with this (PID, event token).
    standby: Option<(u32, String)>,
    /// Close the tray app, its pins and any open capture (the uninstaller uses this).
    quit: bool,
    tray_only: bool,
    settings: bool,
    full: bool,
    delay: u32,
    /// Internal, with `capture`: open the last copied screenshot to edit instead of capturing.
    edit: bool,
    /// Internal, with `capture`: draw on the pinned screenshot with this window, at (x, y).
    edit_pin: Option<(isize, i32, i32)>,
}

fn parse_args<I: IntoIterator<Item = String>>(it: I) -> Args {
    let mut a = Args::default();
    let mut it = it.into_iter().peekable();
    while let Some(s) = it.next() {
        match s.as_str() {
            "--tray" => a.tray_only = true,
            "--capture" => a.capture = true,
            "--standby" => {
                if let (Some(pid), Some(tok)) = (it.next().and_then(|n| n.parse().ok()), it.next()) {
                    a.standby = Some((pid, tok));
                }
            }
            "--quit" => a.quit = true,
            "--full" => a.full = true,
            "--edit" => a.edit = true,
            "--edit-pin" => {
                let mut num = || it.next().and_then(|n| n.parse::<i64>().ok());
                if let (Some(id), Some(x), Some(y)) = (num(), num(), num()) {
                    if let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) {
                        a.edit_pin = Some((id as isize, x, y));
                    }
                }
            }
            "--settings" => a.settings = true,
            // Only take the next word if it's a number, so "--delay --full" keeps --full.
            "--delay" => a.delay = it.next_if(|n| n.parse::<u32>().is_ok()).and_then(|n| n.parse().ok()).unwrap_or(3),
            _ => {}
        }
    }
    a
}

fn run_args(a: &Args) {
    if a.settings {
        settings::show();
        return;
    }
    if a.tray_only {
        return;
    }
    capture_after(a.full, a.delay, 0);
}

/// Capture after a countdown of `secs`, or after `ms` for menus to finish fading out.
pub fn capture_after(full: bool, secs: u32, ms: u32) {
    if capture_busy() {
        return;
    }
    if secs > 0 {
        countdown::start(secs, full);
        return;
    }
    // Capturing now during a countdown: drop the countdown, and give the compositor a moment
    // to take its bubble off screen so it isn't in the screenshot.
    let ms = if countdown::cancel() { ms.max(120) } else { ms };
    if ms == 0 {
        capture_now(full, false);
    } else {
        PENDING_FULL.with(|p| p.set(full));
        unsafe {
            SetTimer(Some(main_hwnd()), TIMER_CAPTURE, ms, None);
        }
    }
}

/// True while a capture window is up, or one was launched a moment ago and is still starting.
pub fn capture_busy() -> bool {
    let recent = LAST_LAUNCH.with(|t| t.get().is_some_and(|t| t.elapsed().as_millis() < 700));
    recent || unsafe { FindWindowW(overlay::CLASS, None).is_ok() }
}

// Each capture runs in a short-lived child process. Direct2D and the graphics driver keep
// 100+ MB of memory around after the editor closes, and only exiting gives it back, so the
// tray process never touches Direct2D and stays at a couple of megabytes. A standby child is
// started ahead of time, so a capture doesn't wait for a process to start up.
fn capture_now(full: bool, flush: bool) {
    if capture_busy() {
        return;
    }
    unsafe {
        if flush {
            let _ = DwmFlush();
        }
        // Let the child take the foreground; this process got the hotkey, so it may pass that on.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let started = wake_standby(full) || {
        let mut args = vec!["--capture".to_string()];
        if full {
            args.push("--full".into());
        }
        spawn_self(&args)
    };
    if started {
        LAST_LAUNCH.with(|t| t.set(Some(std::time::Instant::now())));
    }
    // Have the next one ready, once this one is done starting.
    unsafe {
        // Not pushed back by a second quick capture, which would leave it with none ready.
        if !STANDBY_PENDING.with(|p| p.replace(true)) {
            SetTimer(Some(main_hwnd()), TIMER_STANDBY, 1500, None);
        }
    }
}

/// Open the last copied screenshot in a new editor, unless one is already open.
fn edit_last_copy() {
    if capture_busy() {
        return;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    if spawn_self(&["--capture".into(), "--edit".into()]) {
        LAST_LAUNCH.with(|t| t.set(Some(std::time::Instant::now())));
    }
}

/// Draw on the pinned screenshot `pin`, whose image is already in `capture::pin_edit_path`,
/// with its top-left at (x, y). Returns the editor's process, which the pin watches so it
/// comes back however the editor ends. None when another capture is open.
pub fn edit_pin(pin: isize, x: i32, y: i32) -> Option<HANDLE> {
    if capture_busy() {
        return None;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let h = spawn_process(&["--capture".into(), "--edit-pin".into(), pin.to_string(), x.to_string(), y.to_string()])?;
    LAST_LAUNCH.with(|t| t.set(Some(std::time::Instant::now())));
    Some(h)
}

fn spawn_self(args: &[String]) -> bool {
    match spawn_process(args) {
        Some(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        None => false,
    }
}

/// Start this exe again with `args`. The caller closes the process handle.
fn spawn_process(args: &[String]) -> Option<HANDLE> {
    let Ok(exe) = std::env::current_exe() else { return None };
    let mut cmd = wide(&format!("\"{}\" {}", exe.display(), args.join(" ")));
    // Without FORCEOFFFEEDBACK the pointer spins for seconds after starting a standby process,
    // because Windows waits for it to show a window, which it doesn't.
    let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, dwFlags: STARTF_FORCEOFFFEEDBACK, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        let ok = CreateProcessW(None, Some(windows::core::PWSTR(cmd.as_mut_ptr())), None, None, false, PROCESS_CREATION_FLAGS(0), None, None, &si, &mut pi).is_ok();
        if !ok {
            return None;
        }
        let _ = CloseHandle(pi.hThread);
        Some(pi.hProcess)
    }
}

fn wake_standby(full: bool) -> bool {
    let name = standby_event_name(&standby_token(), full);
    unsafe {
        let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, pcwstr(&name)) else {
            return false;
        };
        let ok = SetEvent(ev).is_ok();
        let _ = CloseHandle(ev);
        ok
    }
}

fn start_standby() {
    let tok = standby_token();
    let name = standby_event_name(&tok, false);
    unsafe {
        if let Ok(ev) = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, pcwstr(&name)) {
            let _ = CloseHandle(ev);
            return;
        }
    }
    spawn_self(&["--standby".into(), std::process::id().to_string(), tok]);
}

/// Load everything a capture needs, then wait to be woken by the tray process.
fn standby_main(tray_pid: u32, token: &str) {
    let region_name = standby_event_name(token, false);
    let full_name = standby_event_name(token, true);
    unsafe {
        let Ok(tray) = OpenProcess(PROCESS_SYNCHRONIZE, false, tray_pid) else { return };
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        gfx::with(|_| ());
        overlay::warm_gpu_now();
        overlay::prepare();
        let Ok(region) = CreateEventW(None, false, false, pcwstr(&region_name)) else { return };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Another standby is already waiting.
            let _ = CloseHandle(region);
            return;
        }
        let Ok(full) = CreateEventW(None, false, false, pcwstr(&full_name)) else { return };
        dim::prepare();
        // The dim window is a top-level window, so keep its messages moving while waiting.
        let handles = [region, full, tray];
        let woke = loop {
            let w = MsgWaitForMultipleObjects(Some(&handles), false, INFINITE, QS_ALLINPUT);
            if w.0 != WAIT_OBJECT_0.0 + handles.len() as u32 {
                break w;
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        };
        // Gone from view at once, so the tray starts a new standby instead of waking this one.
        let _ = CloseHandle(region);
        let _ = CloseHandle(full);
        let _ = CloseHandle(tray);
        match woke {
            WAIT_OBJECT_0 => run_capture(false),
            w if w.0 == WAIT_OBJECT_0.0 + 1 => run_capture(true),
            _ => {}
        }
    }
}

/// Wake the capture process's message loop so it sees whether anything is left on screen.
pub fn check_exit() {
    unsafe {
        let _ = PostThreadMessageW(GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

fn capture_main(full: bool, edit: bool, edit_pin: Option<(isize, i32, i32)>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if let Some((id, x, y)) = edit_pin {
        run_edit_pin(id, x, y);
    } else if edit {
        run_edit();
    } else {
        run_capture(full);
    }
}

/// Open the last copied screenshot in the editor again: laid over the screen, centred on the
/// monitor under the mouse and already selected, so drawing on it works as on a new capture.
fn run_edit() {
    let path = capture::last_copy_path();
    let Some(img) = Image::read_raw(&path) else {
        error_box(HWND::default(), "That screenshot is no longer available. Copy a new one and click its notification.");
        return;
    };
    run_capture_with(false, Some((img, None)), None);
}

/// Draw on a pinned screenshot: laid over the screen exactly where the pin was (the tray app
/// hid it), already selected. Finishing puts the result back on the pin.
fn run_edit_pin(id: isize, x: i32, y: i32) {
    let path = capture::pin_edit_path(id);
    let img = Image::read_raw(&path);
    let _ = std::fs::remove_file(&path);
    let Some(img) = img else { return };
    run_capture_with(false, Some((img, Some((x, y)))), Some(id));
}

fn run_capture(full: bool) {
    run_capture_with(full, None, None);
}

/// `edit` is an earlier screenshot to lay over the screen and select: at a screen position,
/// or centred under the mouse. `pin` is the pin it came from, if it did.
fn run_capture_with(full: bool, edit: Option<(Image, Option<(i32, i32)>)>, pin: Option<isize>) {
    unsafe {
        // One editor at a time, even if two captures were started in quick succession.
        let Ok(busy) = CreateMutexW(None, false, w!("TimWJT.Screenshot.Overlay")) else { return };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(busy);
            return;
        }
        let mut busy = Some(busy);
        // Grey the screen out right away; the editor takes a few frames more to show.
        dim::show();
        overlay::warm_gpu();
        settings::load();
        match capture::grab_screen(overlay::warm_device().as_ref()) {
            Some(mut shot) => {
                let fresh = edit.is_none();
                let select = edit.map(|(img, at)| match at {
                    Some((x, y)) => shot.paste_at(&img, x, y),
                    None => {
                        let mut p = POINT::default();
                        let _ = GetCursorPos(&mut p);
                        shot.paste_centered(&img, p.x, p.y)
                    }
                });
                overlay::open(shot, full, select, pin);
                if !overlay::is_open() {
                    dim::close();
                    error_box(HWND::default(), "Could not open the capture window. Try again; if it keeps failing, restart Screenshot.");
                } else if full && fresh && settings::get().instant_copy {
                    // The whole monitor is already picked, so with "copy as soon as I select"
                    // there's nothing left to choose.
                    overlay::copy_now();
                }
            }
            None => {
                dim::close();
                error_box(HWND::default(), "Could not capture the screen. Windows refused to copy it; try again in a moment.");
            }
        }
        // Checked before every wait rather than on a posted message: a dialog's own message
        // loop would swallow that message and leave the process running with nothing on screen.
        let mut msg = MSG::default();
        while overlay::is_open() || pin::count() > 0 {
            if !overlay::is_open() {
                if let Some(h) = busy.take() {
                    let _ = CloseHandle(h);
                }
            }
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---- updates -----------------------------------------------------------------------------

fn update_done(done: update::Done) {
    let current = env!("CARGO_PKG_VERSION");
    match done {
        update::Done::Checked { manual, result: Ok(rel) } if update::is_newer(&rel.version, current) => {
            let v = rel.version.clone();
            UPDATE.with(|u| *u.borrow_mut() = Some(rel));
            if manual {
                offer_update();
            } else if UPDATE_TOLD.with(|t| t.replace(v.clone())) != v {
                tray_balloon(&format!("Screenshot {v} is available"), "Click here to update, or use \"Install update\" in the tray menu.");
                UPDATE_BALLOON.with(|u| u.set(true));
            }
        }
        update::Done::Checked { manual: true, result: Ok(_) } => {
            tray_balloon("Screenshot is up to date", &format!("You have the latest version, {current}."));
        }
        update::Done::Checked { manual: true, result: Err(e) } => error_box(HWND::default(), &format!("Could not check for updates.\n\n{e}")),
        // Automatic checks stay quiet when offline.
        update::Done::Checked { .. } => {}
        update::Done::Downloaded(Ok((path, sig))) => {
            PENDING_INSTALL.with(|p| *p.borrow_mut() = Some((path, sig)));
            install_when_free();
        }
        update::Done::Downloaded(Err(e)) => {
            DOWNLOADING.with(|d| d.set(false));
            error_box(HWND::default(), &format!("Could not download the update.\n\n{e}"));
        }
    }
}

fn ask(text: &str) -> bool {
    let t = wide(text);
    let style = MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST;
    unsafe { MessageBoxW(None, pcwstr(&t), w!("Screenshot update"), style) == IDYES }
}

fn offer_update() {
    if DOWNLOADING.with(|d| d.get()) {
        return;
    }
    let Some(rel) = UPDATE.with(|u| u.borrow().clone()) else { return };
    let head = format!("Screenshot {} is available. You have {}.", rel.version, env!("CARGO_PKG_VERSION"));
    if !update::installed() {
        // The portable exe: let the user download the new one themselves.
        if ask(&format!("{head}\n\nOpen the download page?")) {
            let page = wide(update::PAGE);
            unsafe {
                ShellExecuteW(None, w!("open"), pcwstr(&page), None, None, SW_SHOWNORMAL);
            }
        }
        return;
    }
    // Set before asking: the balloon and the tray menu can both ask, and two yeses would start
    // two downloads of the same file.
    DOWNLOADING.with(|d| d.set(true));
    if !ask(&format!("{head}\n\nDownload and install it now? Screenshot closes while it updates, then starts again. Pinned screenshots will close.")) {
        DOWNLOADING.with(|d| d.set(false));
    } else {
        tray_balloon("Downloading the update…", "Screenshot will restart when it's installed.");
        update::download(main_hwnd(), WM_UPDATE, rel);
    }
}

/// Run the downloaded installer, but not while a capture is being edited: the update closes
/// it, and whatever was drawn on it would be lost. Checked again every second until it's closed.
fn install_when_free() {
    unsafe {
        if FindWindowW(overlay::CLASS, None).is_ok() {
            SetTimer(Some(main_hwnd()), TIMER_INSTALL, 1000, None);
            return;
        }
        let _ = KillTimer(Some(main_hwnd()), TIMER_INSTALL);
    }
    if let Some((path, sig)) = PENDING_INSTALL.with(|p| p.borrow_mut().take()) {
        if !update::verify_file(&path, &sig) {
            DOWNLOADING.with(|d| d.set(false));
            let _ = std::fs::remove_file(&path);
            error_box(HWND::default(), "The downloaded installer changed on disk before it could run, so it was not started.");
            return;
        }
        run_installer(&path);
    }
}

/// Close this app's captures and pins, start the installer, then exit so it can replace the
/// exe. The installer starts the app again when it's done.
fn run_installer(path: &std::path::Path) {
    unsafe {
        // Setup refuses to run while this is held.
        let m = INSTANCE.swap(0, Ordering::Relaxed);
        if m != 0 {
            let _ = CloseHandle(HANDLE(m as *mut _));
        }
    }
    // Close captures and pins only once setup has started: Windows can refuse to run it
    // (Smart App Control, antivirus), and then they'd be lost for nothing.
    match std::process::Command::new(path).args(["/SILENT", "/NORESTART"]).spawn() {
        Ok(_) => unsafe {
            for class in [overlay::CLASS, pin::CLASS] {
                close_windows(class);
            }
            let _ = DestroyWindow(main_hwnd());
        },
        Err(e) => {
            DOWNLOADING.with(|d| d.set(false));
            if let Ok(m) = unsafe { CreateMutexW(None, false, INSTANCE_NAME) } {
                INSTANCE.store(m.0 as isize, Ordering::Relaxed);
            }
            error_box(HWND::default(), &format!("Could not start the installer.\n\n{e}"));
        }
    }
}

/// Ask every top-level window of `class`, in any process, to close.
fn close_windows(class: PCWSTR) {
    unsafe {
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, after, class, None) {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            after = Some(h);
        }
    }
}

/// Close every window of every running copy, then wait (briefly) for the processes to go.
fn quit_running() {
    let classes = [MAIN_CLASS, overlay::CLASS, pin::CLASS];
    unsafe {
        for class in classes {
            close_windows(class);
        }
        for _ in 0..50 {
            if classes.iter().all(|&c| FindWindowW(c, None).is_err()) {
                // The windows are gone; give the processes a moment to finish exiting.
                std::thread::sleep(std::time::Duration::from_millis(300));
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

// ---- hotkeys -----------------------------------------------------------------------------
//
// The custom shortcut goes through RegisterHotKey. Print Screen, and any shortcut another app
// already owns (Alt+F1 is also the NVIDIA overlay's), go through a low-level keyboard hook on
// its own thread instead, which sees the key before Windows' Snipping Tool binding does.

/// Packed (mods << 32 | vk) pairs the hook should catch, up to two.
static HOOK_KEYS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// Win32 thread ID of the low-level keyboard hook thread, or 0 when not running.
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
/// Whether a keyboard hook thread is currently desired (resolves start/stop races).
static HOOK_WANTED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn keyboard_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && (wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN) {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if k.flags.0 & LLKHF_INJECTED.0 == 0 {
            let down = |vk: VIRTUAL_KEY| GetAsyncKeyState(vk.0 as i32) < 0;
            let mut mods = 0;
            if down(VK_MENU) {
                mods |= MOD_ALT.0;
            }
            if down(VK_CONTROL) {
                mods |= MOD_CONTROL.0;
            }
            if down(VK_SHIFT) {
                mods |= MOD_SHIFT.0;
            }
            if down(VK_LWIN) || down(VK_RWIN) {
                mods |= MOD_WIN.0;
            }
            for slot in &HOOK_KEYS {
                let v = slot.load(Ordering::Relaxed);
                if v != 0 && (v & 0xffff_ffff) as u32 == k.vkCode && (v >> 32) as u32 == mods {
                    if mods & (MOD_ALT.0 | MOD_WIN.0) != 0 {
                        // Swallowing the key leaves Alt or Win pressed on its own, and releasing
                        // it would open the app's menu bar or the Start menu. A dummy key
                        // (0xE8 is unassigned) in between stops that.
                        let key = |flags| INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xe8), dwFlags: flags, ..Default::default() } },
                        };
                        SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
                    }
                    let _ = PostMessageW(Some(main_hwnd()), WM_HOOKED, WPARAM(0), LPARAM(0));
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

fn ensure_hook_thread() {
    HOOK_WANTED.store(true, Ordering::Release);
    if HOOK_THREAD.compare_exchange(0, u32::MAX, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    std::thread::spawn(|| unsafe {
        let tid = GetCurrentThreadId();
        // Force a message queue before publishing tid so stop_hook_thread can post WM_QUIT.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        HOOK_THREAD.store(tid, Ordering::Release);
        if HOOK_WANTED.load(Ordering::Acquire) {
            let install = || SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), Some(hinstance()), 0).ok();
            let mut hook = install();
            // Windows quietly removes a low-level hook that once answers too slowly (say, after the
            // idle tray app was paged out), and the shortcut would stop working. So put it back
            // every few minutes; the new one goes in first so no key slips past in between.
            let timer = SetTimer(None, 0, 5 * 60 * 1000, None);
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
                    let fresh = install();
                    if fresh.is_some() {
                        if let Some(old) = std::mem::replace(&mut hook, fresh) {
                            let _ = UnhookWindowsHookEx(old);
                        }
                    }
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = KillTimer(None, timer);
            if let Some(h) = hook {
                let _ = UnhookWindowsHookEx(h);
            }
        }
        let _ = HOOK_THREAD.compare_exchange(tid, 0, Ordering::AcqRel, Ordering::Acquire);
        // If another caller asked for the hook while we were shutting down, respawn cleanly.
        if HOOK_WANTED.load(Ordering::Acquire) {
            ensure_hook_thread();
        }
    });
}

fn stop_hook_thread() {
    HOOK_WANTED.store(false, Ordering::Release);
    let tid = HOOK_THREAD.load(Ordering::Acquire);
    if tid != 0 && tid != u32::MAX {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// Stop listening for the shortcuts while Settings is in front, so pressing them in the
/// shortcut box records them instead of starting a capture. `apply_hotkeys` turns them back on.
pub fn suspend_hotkeys() {
    unsafe {
        let _ = UnregisterHotKey(Some(main_hwnd()), HK_MAIN);
        let _ = UnregisterHotKey(Some(main_hwnd()), HK_PRTSC);
    }
    for slot in &HOOK_KEYS {
        slot.store(0, Ordering::Relaxed);
    }
}

pub fn apply_hotkeys() {
    let cfg = settings::get();
    let hwnd = main_hwnd();
    let mut hooked = Vec::new();
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HK_MAIN);
        let _ = UnregisterHotKey(Some(hwnd), HK_PRTSC);
        if cfg.hotkey_vk != 0 {
            let mods = HOT_KEY_MODIFIERS(cfg.hotkey_mods) | MOD_NOREPEAT;
            if RegisterHotKey(Some(hwnd), HK_MAIN, mods, cfg.hotkey_vk).is_err() {
                hooked.push(((cfg.hotkey_mods as u64) << 32) | cfg.hotkey_vk as u64);
            }
        }
        if cfg.printscreen {
            hooked.push(VK_SNAPSHOT.0 as u64);
            // The hook doesn't see keys pressed while a program running as administrator is
            // in front, so register the key too where Windows allows it. A key the hook
            // swallows never reaches this, so one press can't start two captures.
            let _ = RegisterHotKey(Some(hwnd), HK_PRTSC, MOD_NOREPEAT, VK_SNAPSHOT.0 as u32);
        }
    }
    for (i, slot) in HOOK_KEYS.iter().enumerate() {
        slot.store(hooked.get(i).copied().unwrap_or(0), Ordering::Relaxed);
    }
    if !hooked.is_empty() {
        ensure_hook_thread();
    } else {
        stop_hook_thread();
    }
    update_tray_tip();
}

fn shortcut_text() -> String {
    let cfg = settings::get();
    let mut parts = Vec::new();
    if cfg.hotkey_vk != 0 {
        parts.push(settings::hotkey_name(cfg.hotkey_mods, cfg.hotkey_vk));
    }
    if cfg.printscreen {
        parts.push("Print Screen".to_string());
    }
    parts.join(" or ")
}

// ---- tray --------------------------------------------------------------------------------

fn tray_data() -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: main_hwnd(),
        uID: 1,
        ..Default::default()
    };
    nid.uFlags = NIF_TIP | NIF_SHOWTIP;
    let tip = match shortcut_text() {
        s if s.is_empty() => "Screenshot".to_string(),
        s => format!("Screenshot ({s})"),
    };
    for (d, s) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *d = s;
    }
    nid
}

/// Add the tray icon. False when the taskbar isn't ready yet (early in sign-in).
fn add_tray() -> bool {
    let mut nid = tray_data();
    nid.uFlags |= NIF_ICON | NIF_MESSAGE;
    nid.uCallbackMessage = WM_TRAY;
    unsafe {
        nid.hIcon = LoadIconMetric(Some(hinstance()), PCWSTR(1 as _), LIM_SMALL).unwrap_or_default();
        // An add that timed out may still have gone through, so a working modify counts too.
        let ok = Shell_NotifyIconW(NIM_ADD, &nid).as_bool() || Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool();
        // The shell keeps its own copy.
        let _ = DestroyIcon(nid.hIcon);
        ok
    }
}

/// Add the tray icon, retrying every two seconds for a minute if the taskbar isn't up yet.
fn add_tray_retrying() {
    unsafe {
        let _ = KillTimer(Some(main_hwnd()), TIMER_TRAY);
        if !add_tray() {
            TRAY_TRIES.with(|t| t.set(0));
            SetTimer(Some(main_hwnd()), TIMER_TRAY, 2000, None);
        }
    }
}

fn update_tray_tip() {
    let nid = tray_data();
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn tray_balloon(title: &str, text: &str) {
    // Clicking this one shouldn't act on what an earlier notification was about.
    LAST_SAVED.with(|s| s.borrow_mut().take());
    UPDATE_BALLOON.with(|u| u.set(false));
    COPY_BALLOON.with(|c| c.set(false));
    let mut nid = tray_data();
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON;
    for (d, s) in nid.szInfoTitle.iter_mut().zip(title.encode_utf16().take(63)) {
        *d = s;
    }
    for (d, s) in nid.szInfo.iter_mut().zip(text.encode_utf16().take(255)) {
        *d = s;
    }
    nid.hBalloonIcon = balloon_icon();
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// The notifications' icon, loaded once and never destroyed: Windows draws the notification
/// after Shell_NotifyIcon returns, and drops it without a word if the icon is gone by then.
fn balloon_icon() -> HICON {
    thread_local! {
        static ICON: Cell<isize> = const { Cell::new(0) };
    }
    ICON.with(|i| {
        if i.get() == 0 {
            let icon = unsafe { LoadIconMetric(Some(hinstance()), PCWSTR(1 as _), LIM_LARGE) };
            i.set(icon.unwrap_or_default().0 as isize);
        }
        HICON(i.get() as *mut _)
    })
}

/// Reject UNC/network shares (including mixed-separator forms like `\/` or `/\`) and relative paths
/// before handing a path to Explorer or ShellExecute.
fn is_safe_local_path(path: &str) -> bool {
    let p = std::path::Path::new(path);
    !path.starts_with(['\\', '/']) && p.is_absolute()
}

/// Open Explorer on the file's folder with the file selected, or just the folder if the file
/// has gone since. Through the shell rather than an explorer.exe command line, so nothing in the
/// path can be read as an option.
fn show_in_folder(path: &str) {
    if !is_safe_local_path(path) {
        return;
    }
    let p = wide(path);
    unsafe {
        let item = ILCreateFromPathW(pcwstr(&p));
        if !item.is_null() {
            let _ = SHOpenFolderAndSelectItems(item, None, 0);
            ILFree(Some(item));
            return;
        }
    }
    if let Some(dir) = std::path::Path::new(path).parent().filter(|d| d.is_dir()) {
        let d = wide(&dir.to_string_lossy());
        unsafe {
            ShellExecuteW(None, w!("open"), pcwstr(&d), None, None, SW_SHOWNORMAL);
        }
    }
}

/// A notification about a file that was saved; clicking it shows the file in its folder.
fn saved_balloon(title: &str, path: String) {
    let p = std::path::Path::new(&path);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = p.parent().map(|p| p.display().to_string()).unwrap_or_default();
    tray_balloon(title, &format!("{name}\nin {folder}\nClick to show it."));
    LAST_SAVED.with(|s| *s.borrow_mut() = Some(path));
}

fn remove_tray() {
    let nid = tray_data();
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn tray_menu() {
    unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        let delay = CreatePopupMenu().unwrap_or_default();
        let add = |m: HMENU, id: usize, text: &str| {
            let t = wide(text);
            let _ = AppendMenuW(m, MF_STRING, id, pcwstr(&t));
        };
        let keys = shortcut_text();
        add(menu, CMD_REGION, &if keys.is_empty() { "Capture".to_string() } else { format!("Capture\t{keys}") });
        add(menu, CMD_FULL, "Capture whole screen");
        add(delay, CMD_DELAY3, "3 seconds");
        add(delay, CMD_DELAY5, "5 seconds");
        add(delay, CMD_DELAY10, "10 seconds");
        let t = wide("Capture after a delay");
        let _ = AppendMenuW(menu, MF_POPUP, delay.0 as usize, pcwstr(&t));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(menu, CMD_FOLDER, "Open screenshots folder");
        let pins = pin::list();
        if !pins.is_empty() || pin::any_open() {
            let pins_menu = CreatePopupMenu().unwrap_or_default();
            if pin::any_click_through() {
                add(pins_menu, CMD_UNLOCK_ALL, "Unlock all click-through");
            }
            add(pins_menu, CMD_UNPIN, "Close all");
            if !pins.is_empty() {
                let _ = AppendMenuW(pins_menu, MF_SEPARATOR, 0, None);
                for (i, p) in pins.iter().enumerate() {
                    let sub = CreatePopupMenu().unwrap_or_default();
                    let base = CMD_PIN_BASE + i * 4;
                    let ct_flags = MF_STRING | if p.click_through { MF_CHECKED } else { MF_UNCHECKED };
                    let t = wide("Click-through");
                    let _ = AppendMenuW(sub, ct_flags, base, pcwstr(&t));
                    add(sub, base + 1, "Bring to front");
                    add(sub, base + 2, "Reset size && opacity");
                    add(sub, base + 3, "Close");
                    let label = if p.click_through {
                        format!("Pin {} ({}×{}) — click-through", p.num, p.w, p.h)
                    } else {
                        format!("Pin {} ({}×{})", p.num, p.w, p.h)
                    };
                    let t = wide(&label);
                    let _ = AppendMenuW(pins_menu, MF_POPUP, sub.0 as usize, pcwstr(&t));
                }
            }
            let title = if pins.is_empty() {
                "Pinned screenshots".to_string()
            } else {
                format!("Pinned screenshots ({})", pins.len())
            };
            let t = wide(&title);
            let _ = AppendMenuW(menu, MF_POPUP, pins_menu.0 as usize, pcwstr(&t));
        }
        match UPDATE.with(|u| u.borrow().as_ref().map(|r| r.version.clone())) {
            Some(v) => add(menu, CMD_UPDATE, &format!("Install update ({v})…")),
            None => add(menu, CMD_CHECK_UPDATE, "Check for updates"),
        }
        add(menu, CMD_SETTINGS, "Settings…");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(menu, CMD_EXIT, "Exit");
        let _ = SetMenuDefaultItem(menu, CMD_REGION as u32, 0);

        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let hwnd = main_hwnd();
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        match cmd.0 as usize {
            CMD_REGION => capture_after(false, 0, 250),
            CMD_FULL => capture_after(true, 0, 250),
            CMD_DELAY3 => capture_after(false, 3, 0),
            CMD_DELAY5 => capture_after(false, 5, 0),
            CMD_DELAY10 => capture_after(false, 10, 0),
            CMD_FOLDER => {
                let dir = settings::get().save_path();
                let _ = std::fs::create_dir_all(&dir);
                let dir_str = dir.to_string_lossy();
                if is_safe_local_path(&dir_str) && dir.is_dir() {
                    let d = wide(&dir_str);
                    ShellExecuteW(None, w!("open"), pcwstr(&d), None, None, SW_SHOWNORMAL);
                }
            }
            CMD_UNLOCK_ALL => pin::unlock_all(),
            CMD_UNPIN => pin::close_all(),
            CMD_SETTINGS => settings::show(),
            CMD_CHECK_UPDATE => update::check(hwnd, WM_UPDATE, true),
            CMD_UPDATE => offer_update(),
            CMD_EXIT => {
                let _ = DestroyWindow(hwnd);
            }
            id if id >= CMD_PIN_BASE => {
                let idx = (id - CMD_PIN_BASE) / 4;
                let act = (id - CMD_PIN_BASE) % 4;
                if let Some(p) = pins.get(idx) {
                    match act {
                        0 => pin::set_click_through(p.hwnd, !p.click_through),
                        1 => pin::bring_to_front(p.hwnd),
                        2 => pin::reset_view(p.hwnd),
                        3 => pin::close_one(p.hwnd),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY | WM_HOOKED => {
            capture_after(false, 0, 0);
            LRESULT(0)
        }
        WM_TRAY => {
            match (lp.0 & 0xffff) as u32 {
                // Wait for the tray overflow flyout, if the icon lives there, to close.
                WM_LBUTTONUP => capture_after(false, 0, 250),
                WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(),
                NIN_BALLOONUSERCLICK => {
                    if UPDATE_BALLOON.with(|u| u.replace(false)) {
                        offer_update();
                    }
                    // A "Screenshot copied" notification: open it in the editor again.
                    else if COPY_BALLOON.with(|c| c.replace(false)) {
                        LAST_SAVED.with(|s| s.borrow_mut().take());
                        edit_last_copy();
                    }
                    // A "Screenshot saved" notification: show the file in its folder.
                    else if let Some(path) = LAST_SAVED.with(|s| s.borrow_mut().take()) {
                        show_in_folder(&path);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_CAPTURE => {
            let _ = KillTimer(Some(hwnd), TIMER_CAPTURE);
            capture_now(PENDING_FULL.with(|p| p.get()), true);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_STANDBY => {
            let _ = KillTimer(Some(hwnd), TIMER_STANDBY);
            STANDBY_PENDING.with(|p| p.set(false));
            start_standby();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_UPDATE => {
            if settings::get().check_updates {
                update::check(hwnd, WM_UPDATE, false);
            }
            // Then once a day, for a tray app that stays running for weeks.
            SetTimer(Some(hwnd), TIMER_UPDATE, 24 * 60 * 60 * 1000, None);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_INSTALL => {
            install_when_free();
            LRESULT(0)
        }
        WM_UPDATE => {
            for done in update::take() {
                update_done(done);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_TRAY => {
            let tries = TRAY_TRIES.with(|t| {
                t.set(t.get() + 1);
                t.get()
            });
            if add_tray() || tries >= 30 {
                let _ = KillTimer(Some(hwnd), TIMER_TRAY);
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            // Empty data (a copy that wasn't saved) can arrive with no buffer or zero length.
            let bytes: &[u8] = if cds.lpData.is_null() || cds.cbData == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
            };
            let text = || {
                let words: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
                String::from_utf16_lossy(&words)
            };
            match cds.dwData {
                COPYDATA_ARGS => {
                    let args = parse_args(text().split('\n').filter(|s| !s.is_empty()).map(String::from));
                    if args.tray_only && !args.settings {
                        tray_balloon("Screenshot is already running", "It lives in the tray, by the clock.");
                    } else {
                        run_args(&args);
                    }
                }
                COPYDATA_SAVED => {
                    let path = text();
                    if is_safe_local_path(&path) {
                        saved_balloon("Screenshot saved", path);
                    }
                }
                COPYDATA_COPIED if bytes.is_empty() => {
                    tray_balloon("Screenshot copied", "Paste it anywhere with Ctrl+V.\nClick here to edit or save it.");
                    COPY_BALLOON.with(|c| c.set(true));
                }
                COPYDATA_COPIED => {
                    let path = text();
                    let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    tray_balloon("Screenshot copied and saved", &format!("Saved as {name}.\nClick here to edit it."));
                    COPY_BALLOON.with(|c| c.set(true));
                }
                COPYDATA_COLOR => tray_balloon(&format!("Copied {}", text()), "Paste the colour code anywhere with Ctrl+V."),
                COPYDATA_PIN => match read_pin(bytes) {
                    Some((img, x, y)) => pin::open(img, x, y),
                    None => return LRESULT(0),
                },
                COPYDATA_REPIN => {
                    let id = bytes.get(..8).map(|b| i64::from_le_bytes(b.try_into().unwrap()) as isize);
                    match (id, read_pin(bytes.get(8..).unwrap_or_default())) {
                        (Some(id), Some((img, x, y))) => pin::replace(id, img, x, y),
                        _ => return LRESULT(0),
                    }
                }
                COPYDATA_UNLOCK_PIN => {
                    let Some(b) = bytes.get(..8) else { return LRESULT(0) };
                    let id = i64::from_le_bytes(b.try_into().unwrap()) as isize;
                    pin::set_click_through(HWND(id as *mut _), false);
                }
                _ => {}
            }
            LRESULT(1)
        }
        WM_DESTROY => {
            remove_tray();
            // Don't leave the last copied screenshot lying in the temp folder.
            let _ = std::fs::remove_file(capture::last_copy_path());
            PostQuitMessage(0);
            LRESULT(0)
        }
        m if m == TASKBAR_CREATED.with(|t| t.get()) && m != 0 => {
            // Explorer restarted; put the icon back.
            add_tray_retrying();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// If another copy is already running, hand it our arguments and return true.
fn forward_to_running(raw_args: &[String]) -> bool {
    unsafe {
        let mutex = CreateMutexW(None, false, INSTANCE_NAME);
        if GetLastError() != ERROR_ALREADY_EXISTS {
            // Keep the handle open for the life of the process.
            if let Ok(m) = mutex {
                INSTANCE.store(m.0 as isize, Ordering::Relaxed);
            }
            return false;
        }
    }
    // The running copy may have only just started and not made its window yet.
    for _ in 0..20 {
        if unsafe { FindWindowW(MAIN_CLASS, None) }.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if send_to_tray(COPYDATA_ARGS, &raw_args.join("\n")) {
        return true;
    }
    // Hung, or running as administrator, which Windows doesn't let this copy talk to.
    error_box(HWND::default(), "Screenshot is already running but isn't responding.\n\nIf it was started as administrator, start this one the same way, or close it from the tray first.");
    true
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let args = parse_args(raw_args.clone());
    if args.capture || args.standby.is_some() {
        match args.standby {
            Some((pid, ref tok)) => standby_main(pid, tok),
            None => capture_main(args.full, args.edit, args.edit_pin),
        }
        // Everything is saved by now. Exiting normally runs the Direct2D and Direct3D teardown,
        // which faults (0x87A) once the windows are gone, and Windows then spends seconds on a
        // crash report while holding on to the memory. Ending the process outright skips that.
        unsafe {
            let _ = TerminateProcess(GetCurrentProcess(), 0);
        }
    }
    if args.quit {
        quit_running();
        return;
    }
    if forward_to_running(&raw_args) {
        return;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_HOTKEY_CLASS | ICC_LINK_CLASS | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);
    }
    let first_run = !settings::load();

    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(main_proc),
            hInstance: hinstance(),
            lpszClassName: MAIN_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // A real (hidden) top-level window, not message-only, so it hears TaskbarCreated.
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            MAIN_CLASS,
            w!("Screenshot"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance()),
            None,
        ) else {
            return;
        };
        MAIN.store(hwnd.0 as isize, Ordering::Relaxed);
        TASKBAR_CREATED.with(|t| t.set(RegisterWindowMessageW(w!("TaskbarCreated"))));
    }

    add_tray_retrying();
    apply_hotkeys();
    settings::prefer_power_saving_gpu();
    // Skip pre-warming standby if this launch is about to start an immediate capture,
    // avoiding a simultaneous double-D3D11 startup; capture_now schedules standby afterwards.
    let immediate_capture = !args.tray_only && !args.settings && args.delay == 0;
    if !immediate_capture {
        start_standby();
    }
    // Off this thread: the temp folder can hold thousands of files.
    std::thread::spawn(update::clean_up);
    // The first update check waits a minute, to stay out of the way while Windows starts up.
    unsafe {
        SetTimer(Some(main_hwnd()), TIMER_UPDATE, 60 * 1000, None);
    }

    if first_run {
        let _ = settings::update(|_| {});
        let keys = shortcut_text();
        tray_balloon(
            "Screenshot is in your tray",
            &format!("Press {keys} to capture. Right-click the tray icon for settings."),
        );
    }
    run_args(&args);

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if let Some(dlg) = settings::window() {
                if settings::page_key(&msg) || IsDialogMessageW(dlg, &msg).as_bool() {
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Args {
        parse_args(s.split_whitespace().map(String::from))
    }

    #[test]
    fn parses_arguments() {
        let a = args("--full --delay 5");
        assert!(a.full && !a.capture && !a.quit && a.delay == 5);
        assert_eq!(args("--delay").delay, 3, "a bare --delay falls back to 3 seconds");
        assert_eq!(args("--delay soon").delay, 3);
        let a = args("--delay --full");
        assert!(a.full && a.delay == 3, "--delay doesn't swallow the next option");
        assert!(args("--tray --settings").settings);
        assert!(args("--quit").quit);
        assert!(args("--capture --full").capture);
        let none = args("--unknown");
        assert!(!none.full && !none.tray_only && none.delay == 0);
    }

    #[test]
    fn validates_local_paths_and_pin_payloads() {
        assert!(is_safe_local_path(r"C:\Users\Tim\Pictures\shot.png"));
        assert!(!is_safe_local_path(r"\\attacker\share\shot.png"));
        assert!(!is_safe_local_path(r"\/attacker\share\shot.png"));
        assert!(!is_safe_local_path(r"/\attacker\share\shot.png"));
        assert!(!is_safe_local_path("relative\\shot.png"));

        let mut payload = Vec::new();
        for v in [10i32, 20, 2, 1] {
            payload.extend_from_slice(&v.to_le_bytes());
        }
        payload.extend_from_slice(&[255u8; 8]);
        let (img, x, y) = read_pin(&payload).unwrap();
        assert_eq!((img.w, img.h, x, y), (2, 1, 10, 20));
        assert!(read_pin(&payload[..15]).is_none());
        assert!(read_pin(&payload[..20]).is_none());
    }
}
