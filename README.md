# Screenshot

A tiny screenshot tool for Windows. Press a key, drag a box, draw on it, paste it anywhere.

One 550 KB exe with no runtime and no installer required. It sits in the tray and does nothing until you press the shortcut. The tray part uses about 2 MB of memory, plus about 50 MB for a capture process kept ready so the editor opens at once.

## Download

[![Download for Windows (recommended)](assets/download-button.svg)](https://github.com/TimWJT/screenshot/releases/latest)

**Not sure which file to pick? Click the green button**, then click the same green button at the top of the page it opens. Open the file it downloads and follow the steps.

**Other downloads:** on the same page, open **Assets** and pick **one** file:

| You want | Download the file ending in |
|---|---|
| **Install it** (Start menu entry, starts with Windows) | **`_x64-setup.exe`** |
| **No install**, just run it | **`_x64-portable.exe`** |

Needs Windows 10 or 11, 64-bit.

### "Windows protected your PC"?

Releases are code-signed (see the [code signing policy](#code-signing-policy)), so this shouldn't appear. If it does, for an older unsigned version, click **More info** (small text under the message), then **Run anyway**. Older versions don't run at all with Smart App Control turned on.

## How to use it

Press **Alt+F1** or **Print Screen**, or left-click the tray icon. The screen freezes and dims.

- **Drag** to select an area, or **click** to grab the window under the mouse.
- Draw on it with the toolbar that appears under the selection.
- Press **Enter** to copy it and close. Paste it into anything.

Prefer the Snipping Tool way? Turn on **Copy as soon as I select** in Settings: letting go of the mouse copies the area straight away, and clicking the "Screenshot copied" notification opens it to draw on or save. Hold `Ctrl` while letting go to get the editor instead.

Running `screenshot.exe` also starts a capture, and puts the app in the tray if it wasn't there already.

## What it does

| | |
|---|---|
| **Region, window or full screen** | Drag a box, click a window to grab all of it, or press `F` for the whole monitor. `Ctrl`+`A` selects the monitor without the taskbar; press it again to include the taskbar, and again to go back. |
| **Magnifier** | Hold `Shift`, before or after selecting, for a zoomed view of the pixels under the cursor, with coordinates and the colour's hex code. Arrow keys move the cursor one pixel at a time. Settings can keep it on all the time. |
| **Adjust** | Drag the edges or handles to resize the selection, drag inside it to move it, or nudge it with the arrow keys. |
| **Draw** | Rectangle, ellipse, arrow, line, pen, highlighter, text and eyedropper. Eight colours plus a colour picker, three sizes (the mouse wheel fine-tunes), filled or outlined shapes. |
| **Edit** | Move, recolour, resize or delete anything you drew with the select tool. Undo and redo everything. |
| **Copy** | `Enter`, `Ctrl`+`C` or double-click. A notification says it's on the clipboard. |
| **Save** | `Ctrl`+`S` saves a PNG straight to `Pictures\Screenshots` and closes; click the notification to see it in its folder. `Ctrl`+`Shift`+`S` picks a name, folder, or JPEG. Optionally every copied screenshot is also saved there automatically. |
| **Pin** | `Ctrl`+`P` leaves the screenshot floating on top of everything, even when you click into another app (or press `Ctrl`+`V` before selecting to pin an image from the clipboard). Pin as many as you like. Drag it around, scroll to resize (`Shift`+scroll for finer control), `Alt`+scroll for transparency, `Alt`+double-click, middle-click, `Delete` or right-click → *Close* to close (customisable in Settings). Press `Tab` (or right-click → *Click-through*) to let clicks pass through to the app or game underneath (press `Tab` again before clicking off to undo); unlock it from the tray menu or by pressing your capture shortcut and right-clicking the pin. Press `E` (or right-click → *Draw on it*) to draw on it where it is; `Enter` puts it back on the pin, `Esc` leaves it as it was. Manage open pins individually from the tray menu. Pins close when you exit the tray app. |
| **Delay** | Tray menu → *Capture after a delay* gives a 3, 5 or 10 second countdown, for menus and tooltips that close when you press a key. |
| **Pick a colour** | Hold `C` to bring up the magnifier, then click a pixel to copy its hex code. Scroll while holding `C` to average a bigger square of pixels (3×3 up to 15×15), handy for noisy or anti-aliased spots. A "Copied #RRGGBB" label shows by the cursor, and you can click again to pick more. A quick tap of `C` copies whatever is under the cursor; before selecting, a tap also closes the screenshot. |
| **Multi-monitor and high DPI** | Captures every monitor at full resolution. Toolbar and drawing sizes follow each monitor's scale. |
| **What it can't capture** | It copies what's on screen the way Windows lets apps do it, so video players and apps that block screen capture come out black, and on an HDR display bright highlights are toned down to normal (SDR) colours. |

## Keyboard

While selecting:

| Key | Does |
|---|---|
| `Enter` / `Space` | Select the window under the mouse |
| `F` | Select the whole monitor |
| `Ctrl`+`A` | Select the monitor without the taskbar; again to include it |
| `Ctrl`+`V` | Pin the image currently on the clipboard |
| `C` | Copy the colour under the cursor |
| hold `C` + click | Copy the clicked colour; scroll to average more pixels |
| hold `Shift` | Show the magnifier |
| Arrow keys | Move the cursor 1 px (`Shift`: 10 px) |
| `Esc` / right-click | Cancel (or right-click a click-through pin to unlock it) |

Once something is selected:

| Key | Does |
|---|---|
| `V` | Select and move |
| `R` `E` `A` `L` | Rectangle, ellipse, arrow, line |
| `P` `H` | Pen, highlighter |
| `T` `I` | Text, eyedropper (picks colour & copies hex; scroll to average more pixels) |
| `1` `2` `3` / mouse wheel | Size |
| `F` | Filled shapes on/off |
| `Shift` while drawing | Straight lines at 45° steps, squares and circles |
| `Ctrl`+`Z` / `Ctrl`+`Y` | Undo / redo |
| `Delete` | Delete the selected drawing |
| hold `C` + click | Copy the clicked colour (scroll to average more pixels); tap `C` for the one under the cursor |
| Arrow keys | Move the selection or the selected drawing (`Shift`: 10 px) |
| `Enter` / `Ctrl`+`C` | Copy and close (when drawing on a pin, `Enter` puts it back on the pin) |
| `Ctrl`+`S` | Save to the screenshots folder and close |
| `Ctrl`+`Shift`+`S` | Save as… |
| `Ctrl`+`P` | Pin to screen |
| right-click | Start over (if nothing is drawn yet) |
| `Esc` | Deselect the selected drawing, or close without copying |

While typing text, `Enter` makes a new line, `Ctrl`+`V` pastes, and `Ctrl`+`Enter`, `Esc` or clicking elsewhere finishes it.

## Settings

Right-click the tray icon → **Settings…**

- **Capture shortcut**: any key combination with `Ctrl` or `Alt`, or a function key on its own. Defaults to `Alt`+`F1`.
- **Print Screen key also captures**: on by default. This takes the key over from Windows' Snipping Tool while the app is running.
- **Start with Windows**
- **Save folder**: where `Ctrl`+`S` saves. Defaults to `Pictures\Screenshots` (created if missing; if OneDrive backs up your Pictures, that's the OneDrive one).
- **Also save every copied screenshot to this folder**
- **Copied image size**: copies come out at their real pixel size by default; pick 50% to 200% to paste them smaller or larger. Saved files are always the real size.
- **Always show the magnifier**: off by default; hold `Shift` to see it.
- **Copy as soon as I select**: off by default. Picking an area (drag, click a window, or `F`) copies it at once without the editor; click the notification to edit or save it. Hold `Ctrl` while letting go of the mouse to open the editor instead.
- **Tell me when there's a new version**: on by default. Once a day the app checks GitHub for a newer release and shows a notification. Click it (or **Install update** in the tray menu) to download and install it; the app restarts on the new version. The installer is checked against the signature published with the release (ECDSA P-256, made with a key only the developer holds), and waits until any capture you're editing is closed. The portable exe opens the download page instead. Right-click the tray icon → **Check for updates** to check now.
- **Toolbar tab**: choose which drawing tools and action buttons appear on the capture toolbar (Ellipse is off by default).
- **Pins tab**: choose how pinned screenshots close (`Alt`+double-click, middle-click, `Delete`, double-click, `Esc`, plus an optional custom close shortcut).

Settings are stored in `%APPDATA%\Screenshot\settings.ini`.

If another program already owns the shortcut (`Alt`+`F1` is also the NVIDIA overlay's screenshot key), Screenshot catches it with a keyboard hook instead, so it still works.

## Command line

```
screenshot.exe              capture now (and start the tray app if it isn't running)
screenshot.exe --full       capture with the whole monitor already selected
screenshot.exe --delay 5    capture after a 5 second countdown
screenshot.exe --tray       just start in the tray
screenshot.exe --settings   open Settings
screenshot.exe --quit       close the tray app, pinned screenshots and any open capture
```

## Why it's light

- Pure Rust against the Win32 API. Drawing uses Direct2D and DirectWrite, images go through WIC, so everything it needs ships with Windows.
- The tray process only handles the shortcut, the tray icon and settings. Each capture runs in a short-lived second process that exits when you're done. Direct2D and the graphics driver hold on to over 100 MB after drawing a full-screen image and only give it back when the process exits, so this keeps the always-running part at about 2 MB. The next capture process is started ahead of time and waits with the graphics driver already started (about 50 MB more; starting the driver takes up to two seconds on some laptops), so pressing the shortcut only has to wake it. It greys the screen out at once with a see-through window that Windows keeps out of screen captures, so the screenshot taken underneath is unaffected. If it wasn't ready, the first frame is drawn with plain GDI while the graphics driver starts up on another thread, then Direct2D takes over.

## Build from source

Needs [Rust](https://rustup.rs) with the MSVC toolchain (Visual Studio Build Tools).

```bash
cargo build --release
```

The exe lands in `target/release/screenshot.exe`, with the C runtime linked in (see `.cargo/config.toml`), so it needs nothing else installed. `cargo test` (run from the repo root) renders the editor off-screen to `target/scene-*.png`, so the UI can be checked without opening a window.

To build the installer, install [Inno Setup 6](https://jrsoftware.org/isinfo.php) and run:

```bash
iscc /DAppVersion=0.1.0 installer\screenshot.iss
```

The icon is drawn by code: `node tools/make-icon.mjs` regenerates `assets/icon.ico`.

## Project layout

| | |
|---|---|
| `src/main.rs` | Tray icon, shortcuts, keyboard hook, single instance, starting captures |
| `src/overlay.rs` | The capture editor: selection, toolbar, input, painting |
| `src/annot.rs` | Each drawing tool: how it renders and how it is hit-tested |
| `src/capture.rs` | Grabbing the screen, finding windows and monitors |
| `src/gfx.rs` | Direct2D/DirectWrite/WIC setup, PNG/JPEG export, clipboard |
| `src/pin.rs` | Pinned screenshot windows |
| `src/settings.rs` | Settings file, Settings window, start with Windows |
| `src/countdown.rs` | The delayed-capture countdown |
| `src/dialogs.rs` | Save, colour and folder dialogs |
| `src/dim.rs` | Greying the screen the moment a capture starts |
| `src/update.rs` | Checking GitHub for a new version and installing it |
| `src/util.rs` | Small shared helpers: strings, paths, file names |
| `installer/` | Inno Setup script |

## Releasing

Bump the version in `Cargo.toml`, `assets/app.rc` (both `FILEVERSION` lines and the strings) and `assets/app.manifest`, then tag. The release build stops if any of them, or the tag, disagree.

```bash
git tag v0.1.0 && git push origin v0.1.0
```

GitHub Actions builds the installer and the portable exe and attaches them to a **draft** release. Review it and publish it from the Releases page.

Tagged releases are Authenticode signed through SignPath, set up by the `SIGNPATH_ORGANIZATION_ID` repository variable and `SIGNPATH_API_TOKEN` secret; the artifact configurations to paste into SignPath are in `signpath/`. The workflow stops twice for you to approve a signing request on SignPath: once for the app and Inno Setup's uninstaller, once for the finished installer. Without the variable, releases build unsigned.

The installer is also signed with a key held in the `UPDATE_SIGNING_KEY` repository secret, and installed copies only update to an installer signed with it (the public half is `assets/update-key.pub`). `tools/make-signing-key.ps1` made the key; keep the private half backed up, because a new key stops installed copies from updating.

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

Only the installer and the app built by this repository's [release workflow](.github/workflows/release.yml) from its own source are signed, and every signing request is approved by hand.

| Role | Members |
|---|---|
| Authors (commit without review) | [@TimWJT](https://github.com/TimWJT) |
| Reviewers (review every outside change) | [@TimWJT](https://github.com/TimWJT) |
| Approvers (approve every signing request) | [@TimWJT](https://github.com/TimWJT) |

### Privacy

The app sends nothing about you or your screenshots anywhere. Its only network use is checking GitHub for a new version, which you can turn off in Settings. The [privacy policy](PRIVACY.md) has the details and is shown during install.

## License

Copyright (c) 2026 Tim. Licensed under the [GNU General Public License v3.0](LICENSE). You may use, modify, share and sell it, but anything you distribute that is built from it must also be released under the GPL-3.0, with its source code.
