//! Checking GitHub for a newer release, and installing it when asked.
//!
//! This uses the plain releases page rather than GitHub's API, which only allows 60 requests an
//! hour per IP address and so often fails for everyone behind the same network.

use std::sync::Mutex;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::util::{from_wide, pcwstr, wide};

/// The public half of the key releases are signed with, made by tools/make-signing-key.ps1:
/// the P-256 point's X and Y, as hex.
const SIGNING_KEY: &str = include_str!("../assets/update-key.pub");

/// Redirects to the newest published release, `…/releases/tag/v1.2.3`.
pub const PAGE: &str = "https://github.com/TimWJT/screenshot/releases/latest";

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// "1.2.3"
    pub version: String,
}

impl Release {
    /// The installer the release workflow attaches to every release.
    fn setup_url(&self) -> String {
        let v = &self.version;
        format!("https://github.com/TimWJT/screenshot/releases/download/v{v}/Screenshot_{v}_x64-setup.exe")
    }
}

pub enum Done {
    /// A check finished: the latest release, or why it couldn't be found.
    Checked { manual: bool, result: Result<Release, String> },
    /// An installer finished downloading to this path (with its verified signature), or failed to.
    Downloaded(Result<(std::path::PathBuf, Vec<u8>), String>),
}

static DONE: Mutex<Vec<Done>> = Mutex::new(Vec::new());

/// Results come back to `hwnd` as `msg`; collect them with `take`.
fn finish(hwnd: isize, msg: u32, done: Done) {
    DONE.lock().unwrap().push(done);
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0));
    }
}

pub fn take() -> Vec<Done> {
    std::mem::take(&mut *DONE.lock().unwrap())
}

pub fn check(hwnd: HWND, msg: u32, manual: bool) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = get(PAGE, false).and_then(|r| match r.location.as_deref().and_then(release_from_url) {
            Some(rel) => Ok(rel),
            // GitHub sends /releases/latest to the releases list when there are none.
            None if (300..400).contains(&r.status) => Err("There are no releases yet.".to_string()),
            // Not GitHub's answer at all: most likely a hotel or café network's sign-in page.
            None => Err(format!("GitHub gave an unexpected answer (HTTP {}). If this network has a sign-in page, sign in first.", r.status)),
        });
        finish(h, msg, Done::Checked { manual, result });
    });
}

pub fn download(hwnd: HWND, msg: u32, rel: Release) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || finish(h, msg, Done::Downloaded(fetch_installer(&rel))));
}

/// Download `rel`'s installer to the temp folder.
fn fetch_installer(rel: &Release) -> Result<(std::path::PathBuf, Vec<u8>), String> {
    let r = get(&rel.setup_url(), true)?;
    if r.status != 200 {
        return Err(format!("GitHub has no installer for {} (HTTP {}).", rel.version, r.status));
    }
    // The release workflow signs the installer with a key that never leaves it. An installer
    // without a matching signature (cut short, changed on the way, or put on GitHub by someone
    // else) is never run.
    let sig = get(&format!("{}.sig", rel.setup_url()), true)?;
    if sig.status != 200 {
        return Err(format!("GitHub has no signature for the {} installer (HTTP {}), so it can't be checked.", rel.version, sig.status));
    }
    if !signed(SIGNING_KEY, &r.body, &sig.body) {
        return Err("The downloaded installer isn't signed by Screenshot's release key, so it wasn't run. Try again later.".into());
    }
    let path = std::env::temp_dir().join(format!("Screenshot_{}_x64-setup.exe", rel.version));
    std::fs::write(&path, r.body).map_err(|e| format!("Could not save the installer: {e}"))?;
    Ok((path, sig.body))
}

/// Re-verify an installer file on disk against its ECDSA P-256 signature before executing it.
pub fn verify_file(path: &std::path::Path, sig: &[u8]) -> bool {
    std::fs::read(path).ok().is_some_and(|data| signed(SIGNING_KEY, &data, sig))
}

/// Is `sig` (hex) the ECDSA P-256 signature, by `key` (hex X and Y), of `data`'s SHA-256?
fn signed(key: &str, data: &[u8], sig: &[u8]) -> bool {
    let (Some(key), Some(sig)) = (from_hex::<64>(key), from_hex::<64>(&String::from_utf8_lossy(sig))) else { return false };
    let mut hash = [0u8; 32];
    unsafe {
        if BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut hash).is_err() {
            return false;
        }
        let blob: Vec<u8> = [BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes(), 32u32.to_le_bytes()].concat().into_iter().chain(key).collect();
        let mut handle = BCRYPT_KEY_HANDLE::default();
        if BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, None, BCRYPT_ECCPUBLIC_BLOB, &mut handle, &blob, 0).is_err() {
            return false;
        }
        let ok = BCryptVerifySignature(handle, None, &hash, &sig, BCRYPT_FLAGS(0)).is_ok();
        let _ = BCryptDestroyKey(handle);
        ok
    }
}

/// `N` bytes written as 2×`N` hex digits, ignoring whitespace around them.
fn from_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim().as_bytes();
    if s.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (o, pair) in out.iter_mut().zip(s.chunks(2)) {
        *o = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

/// Delete installers that earlier updates downloaded, and any leftover last-copy temp file.
pub fn clean_up() {
    let _ = std::fs::remove_file(crate::capture::last_copy_path());
    let Ok(dir) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("Screenshot_") && name.ends_with("_x64-setup.exe") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Is `latest` ("0.2.0") newer than `current`?
pub fn is_newer(latest: &str, current: &str) -> bool {
    // Trailing zeros don't count, so 1.0.0 and 1.0 are the same version.
    let parse = |v: &str| -> Vec<u64> {
        let mut parts: Vec<u64> = v.split('.').map(|p| p.parse().unwrap_or(0)).collect();
        while parts.last() == Some(&0) {
            parts.pop();
        }
        parts
    };
    parse(latest) > parse(current)
}

/// Installed with the installer (rather than run as the portable exe)?
pub fn installed() -> bool {
    std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("unins000.exe"))).is_some_and(|p| p.exists())
}

/// The release a `…/releases/tag/v1.2.3` URL points at. With no releases, GitHub sends
/// `/releases/latest` to the releases list instead.
fn release_from_url(url: &str) -> Option<Release> {
    let (_, tag) = url.rsplit_once("/releases/tag/")?;
    let version = tag.strip_prefix('v')?;
    let ok = !version.is_empty() && version.chars().all(|c| c.is_ascii_digit() || c == '.');
    ok.then(|| Release { version: version.to_string() })
}

struct Response {
    status: u32,
    location: Option<String>,
    body: Vec<u8>,
}

struct Handle(*mut std::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// Far more than the installer needs; anything bigger isn't it.
const MAX_BODY: usize = 64 << 20;

/// HTTPS GET. The error is a message ready to show.
fn get(url: &str, follow_redirects: bool) -> Result<Response, String> {
    let fail = |what: &str| format!("Could not reach GitHub ({what}). Check your internet connection.");
    let rest = url.strip_prefix("https://").ok_or_else(|| fail("bad address"))?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let agent = wide(&format!("Screenshot/{}", env!("CARGO_PKG_VERSION")));
    let (host, path) = (wide(host), wide(path));
    unsafe {
        let session = Handle(WinHttpOpen(pcwstr(&agent), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(fail("no session"));
        }
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
        let conn = Handle(WinHttpConnect(session.0, pcwstr(&host), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if conn.0.is_null() {
            return Err(fail("no connection"));
        }
        let req = Handle(WinHttpOpenRequest(conn.0, w!("GET"), pcwstr(&path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err(fail("no request"));
        }
        if !follow_redirects {
            let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
            let _ = WinHttpSetOption(Some(req.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&never));
        }
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(|_| fail("send failed"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|_| fail("no response"))?;
        let mut status = 0u32;
        let mut len = 4u32;
        let flags = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        WinHttpQueryHeaders(req.0, flags, PCWSTR::null(), Some(&mut status as *mut _ as *mut _), &mut len, std::ptr::null_mut())
            .map_err(|_| fail("no status"))?;
        let mut loc = [0u16; 1024];
        let mut len = (loc.len() * 2) as u32;
        let location = WinHttpQueryHeaders(req.0, WINHTTP_QUERY_LOCATION, PCWSTR::null(), Some(loc.as_mut_ptr() as *mut _), &mut len, std::ptr::null_mut())
            .ok()
            .map(|_| from_wide(&loc[..len as usize / 2]));
        // A 404 is an answer (no release, or no installer attached yet), not a network problem;
        // the callers say what's missing.
        if status >= 400 && status != 404 {
            return Err(fail(&format!("HTTP {status}")));
        }
        let mut body = Vec::new();
        if follow_redirects {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let mut n = 0u32;
                WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut n).map_err(|_| fail("download cut off"))?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&buf[..n as usize]);
                if body.len() > MAX_BODY {
                    return Err("The download is far bigger than an installer should be, so it was stopped.".into());
                }
            }
        }
        Ok(Response { status, location, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("1.0.0", "1.0"));
        assert!(!is_newer("1.0", "1.0.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
    }

    #[test]
    fn checks_signatures() {
        // A throwaway key, and its signature of "abc", made with .NET's ECDsa as the release does.
        let key = "8dd650ebbd6abe6e8d7bf463f075cb43e19ddc4485a1626bd476e05c050819d7835b0ce4c29f08e213588333480c8d0029266d71c407ea610619c04176dad8de";
        let sig = "3aba341eab8169e757d193290af36a60c5832af0c440e3a270cbacad43728457f579042761dfa4228cf9e2783203f72d282d5e4f1673107cad560503a5457aef";
        assert!(signed(key, b"abc", sig.as_bytes()));
        assert!(signed(key, b"abc", format!("{}\n", sig.to_uppercase()).as_bytes()), "either case, trailing newline");
        assert!(!signed(key, b"abd", sig.as_bytes()), "different file");
        assert!(!signed(SIGNING_KEY, b"abc", sig.as_bytes()), "signed with a different key");
        assert!(!signed(key, b"abc", b""), "no signature is no match");
        assert!(!signed(key, b"abc", &sig.as_bytes()[..126]));
        // Bytes 1 to 200, signed by tools/sign-release.ps1 with the real key: the built-in key is
        // the one releases are signed with.
        let real = "32a270983ad9ad9a4d20df1a345be95db37b06e3388c04c22a05378381f22b1ca4b23592b87ecca38eb11b889fb4ec29890d22190d2b5ae74cc1619da37392d6";
        assert!(signed(SIGNING_KEY, &(1..=200u8).collect::<Vec<_>>(), real.as_bytes()));
    }

    #[test]
    fn reads_release_redirect() {
        let r = release_from_url("https://github.com/TimWJT/screenshot/releases/tag/v0.2.0").unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.setup_url(), "https://github.com/TimWJT/screenshot/releases/download/v0.2.0/Screenshot_0.2.0_x64-setup.exe");
        assert_eq!(release_from_url("https://github.com/TimWJT/screenshot/releases"), None);
        assert_eq!(release_from_url("https://github.com/TimWJT/screenshot/releases/tag/v1.0/../x"), None);
        assert_eq!(release_from_url(""), None);
    }

    /// Talks to GitHub: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn finds_latest_release_and_installer() {
        let r = get(PAGE, false).expect("request");
        let rel = release_from_url(&r.location.expect("redirect")).expect("tag");
        println!("latest: {rel:?}");
        let setup = get(&rel.setup_url(), true).expect("installer");
        assert_eq!(setup.status, 200);
        assert!(setup.body.starts_with(b"MZ"), "not an exe");
        println!("installer: {} bytes", setup.body.len());
        // Releases from before signatures were published must be refused, not run unchecked.
        match fetch_installer(&rel) {
            Ok((path, sig)) => {
                assert!(verify_file(&path, &sig));
                assert!(std::fs::read(&path).unwrap().starts_with(b"MZ"));
                let _ = std::fs::remove_file(path);
                println!("signature matched");
            }
            Err(e) => {
                assert!(e.contains("no signature"), "{e}");
                println!("refused: {e}");
            }
        }
    }
}
