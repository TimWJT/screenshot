Screenshot privacy policy

Screenshot does not collect or send your screenshots, settings or any other personal
information. Everything you capture stays on your PC unless you copy, save or share it yourself.

What it keeps on your PC: your settings in `%APPDATA%\Screenshot\settings.ini`, a Windows
graphics preference that asks for the power-saving GPU (under
`HKEY_CURRENT_USER\Software\Microsoft\DirectX\UserGpuPreferences`), a temporary copy of your
most recently copied screenshot in `%TEMP%\Screenshot_last_copy.bin` (so clicking the "copied"
notification can reopen it, removed when Screenshot exits), a brief temporary file in
`%TEMP%\Screenshot_pin_<id>.bin` while opening a pinned screenshot to draw on (removed as soon
as the editor reads it or closes), and, only if you turn on
"Start with Windows", an entry in the current user's Run key. To catch the Print Screen key it
watches key presses while running, but it only acts on its own shortcuts and records nothing.

The only thing it sends over the internet is the update check (through your system proxy, if you
have one). Shortly after it starts and then once a
day, it asks GitHub (github.com) for the number of the newest release. If you choose to install
an update, it downloads the installer from GitHub as well. These requests carry no information
about you or your PC beyond what any web request does: GitHub sees your IP address and that the
request came from Screenshot and which version. GitHub's privacy statement covers what GitHub does
with that: https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement

To turn the update check off, untick "Tell me when there's a new version" in Settings. You can
still check by hand from the tray menu.

Links in the app, such as the GitHub page, only open in your browser when you click them.
