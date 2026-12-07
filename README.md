# larp phone & TV mods

Two mods for **[larp](https://github.com/gamingwithhomie/larp)** (GTA VI, game build 1.0.2.1):

| Mod | File | What it does |
|---|---|---|
| **Phone web apps** | `larp_phone_web.dll` | Adds **YouTube** and a **web browser** (DuckDuckGo) to the in-game phone. The real mobile sites show on the phone's 3D screen. |
| **Live TV** | `larp_tv.dll` | Puts **live TV channels** on the in-game TVs, with their sound, and turns the game's own TV sound down. |

> **The phone mod is ReVIctory's work.** YouTube and the browser on the phone come from the `phone_yt` module of **[ReVIctory](https://github.com/ReTerryDavis/ReVIctory)** (by zeex64, SovietBearz0r and the ReVIctory contributors), ported here to run as a larp mod. All credit for the original feature goes to them.

Both are independent: install one, the other or both. They work with any larp install, and the **[LARP Launcher](https://github.com/aaddrruuss/larp-launcher)** can turn them on and off from its **Mods** tab.

> **Not affiliated with** Rockstar Games, Take-Two, Microsoft, Google / YouTube, DuckDuckGo, any TV broadcaster, the larp project or the ReVIctory project. No game files are included. The mods open public websites in Microsoft Edge WebView2, exactly as a browser would, and include no TV channels: you add your own.

---

## Requirements

- larp for game build **1.0.2.1**. On another build the mods detect the mismatch and stay off: they do not patch anything that does not match.
- larp **v1.1.x** or **v1.2.4+** ([LarpCity](https://github.com/larpcity/larp)). Since v1.2.4 larp delay-loads `d3d12.dll`; mods **v1.0.1** and later handle it (v1.0.0 draws nothing on the phone and TV screens with it).
- **Microsoft Edge WebView2 Runtime** (already on Windows 11; on Windows 10 install it from Microsoft if missing).
- An internet connection, to load the sites and channels.

## Install

1. Download the zip from the [Releases](https://github.com/aaddrruuss/larp-phone-mod/releases) page.
2. Extract it into your `Larp\` folder (the one with `series-x.cmd`). The DLLs go to `Larp\mods\`:

   ```
   Larp\
     mods\
       larp_phone_web.dll
       larp_tv.dll
   ```

3. **Phone mod only:** start larp with `LARP_PHONE_WEB=1` (and `LARP_TRAINER=1`, which larp's stock `bin\launch.ps1` already sets).
   - With **LARP Launcher**: nothing to do, it sets both.
   - With `series-x.cmd` / `series-s.cmd`: add this line to `bin\launch.ps1`, after the other `$env:LARP_...` lines:

     ```powershell
     $env:LARP_PHONE_WEB = '1'
     ```

   The TV mod needs nothing: it is on as soon as its DLL is in `mods\`.

To remove a mod, delete its DLL (or turn it off in the launcher's Mods tab).

## Phone: YouTube and browser

Open the phone in game: two new apps appear on its home screen, **YouTube** and **DuckDuckGo**. You can also open YouTube directly with **F11**.

| Action | Controller | Mouse & keyboard |
|---|---|---|
| Move the cursor | Left stick | Mouse |
| Click | A | Left click |
| Back | B | — |
| Scroll | Right stick, D-pad up/down, LB / RB | Mouse wheel |
| Next / previous Short | Right stick or D-pad up/down | Up / down arrows |
| Arrow keys (seek in a video) | D-pad left/right | Arrow keys |
| Search | X | Click the search box and type |
| Play / pause | Y | Click the video |
| Close the app | View | Esc |

Everything typed goes to the page, as in a normal browser.

- The cursor turns into a hand over things you can click.
- While an app is open, the game does not see your keys or buttons.
- You stay signed in between sessions (the browser profile is kept in larp's `cache\` folder).
- The key can be changed with `LARP_PHONE_WEB_KEY=F1`…`F12` (F11 by default; avoid F7, larp's first person, and F12, the TV).

## TV: live channels

| Action | Key / button |
|---|---|
| Next channel (off → channel 1 → channel 2 → … → off) | **F12** |
| Volume up / down (near a TV with a channel on) | **D-pad up / down**, or **+ / −** |

- The picture shows on every in-game TV, and the sound plays **only near a TV**.
- The first time you turn a channel on near a TV, the mod turns the game's own TV sound down, so only the channel is heard.
- A volume bar shows on the TV for two seconds when you change it. The volume is kept in `tv-volume.txt` (0–10).

### Channels

**The mod comes with no channels.** You add the ones you want in `tv-channels.txt`, in your `Larp\` folder. The file is created on the first start with only instructions:

```
; Channels for the in-game TV (larp_tv.dll). F12 in game: off, then each in turn.
; Add your own, one per line:  Name = address of a web page with the live player
; Lines starting with ; are ignored. Example (remove the ; to use it):
; My channel = https://example.com/live/
```

Add one line per channel, `Name = URL`, where the URL is a web page that plays the channel live (for example, a broadcaster's own "watch live" page). The order of the lines is the order F12 goes through. Restart the game after editing the file. With LARP Launcher, the Mods tab's settings button opens it.

The mod accepts the cookie banner, starts the player and shows the video full screen. Until a channel is listed, F12 does nothing.

> **Your channels are your responsibility.** Only add pages you are allowed to watch: the broadcaster's own free live streams, in your country. Do not add pirated streams. Some channels are only available in their country.

## Settings (environment variables)

| Variable | Values | Default | What it does |
|---|---|---|---|
| `LARP_PHONE_WEB` | `0`, `1` | `0` | Turns the phone mod on. Required. |
| `LARP_TRAINER` | `0`, `1` | `1` in `launch.ps1` | larp's controller page, which the phone mod needs for the pad. |
| `LARP_PHONE_WEB_KEY` | `F1` … `F12` | `F11` | Key that opens and closes YouTube. |
| `LARP_PHONE_RT` | `WxH` | auto | Size of the phone screen texture, if detection fails. |
| `LARP_TV` | `0` | on | `0` turns the TV mod off without removing it. |
| `LARP_TV_RT` | `WxH` | `1920x1088` | Size of the TV screen texture. |

With LARP Launcher, add them in *Settings → Engine & Memory → LAUNCH OVERRIDES*.

## Files

Everything stays in the `Larp\` folder (portable, nothing in `%LOCALAPPDATA%`):

| File | What |
|---|---|
| `mods\larp_phone_web.dll`, `mods\larp_tv.dll` | The mods. |
| `tv-channels.txt`, `tv-volume.txt` | TV channels and volume. |
| `cache\larp-phone-youtube-profile\`, `cache\larp-tv-profile\` | Browser profiles (sign-ins, cookies). Delete to sign out. |
| `logs\larp-phone-web.log`, `logs\larp-tv.log` | Logs, for bug reports. |

## How it works

The mods do not change larp or the game files. Loaded by larp from `mods\`, they:

- hook larp's `D3D12CreateDevice` import (ordinary or delay-loaded) to patch the command lists' barriers. When the game finishes drawing the phone or TV screen, the mod copies its own picture into that texture;
- show the sites in an off-screen Microsoft Edge WebView2 window and capture it about 30 times a second;
- hook the phone's UI functions in the game image (phone mod only), checking every function's bytes first: on any mismatch they hook nothing;
- read the keyboard, mouse and controller, and hold them back from the game while a phone app is open.

## Building

Requires Rust (edition 2024) on Windows (x64, MSVC). One source builds both mods:

```
cargo build --release --no-default-features --features phone
copy target\release\larp_phone_web.dll larp_phone_web.dll

cargo build --release --no-default-features --features tv
copy target\release\larp_phone_web.dll larp_tv.dll
```

Both builds produce `larp_phone_web.dll`: copy each one out (renaming the TV one to `larp_tv.dll`) before the next build.

Tests (render on WARP, Windows' software D3D12, no GPU or game needed):

```
cargo test --release
```

## Credits

- **[ReVIctory](https://github.com/ReTerryDavis/ReVIctory)** by ReTerryDavis and contributors: the phone mod is a port of its `phone_yt` module ([`apps/victory/src/phone_yt`](https://github.com/ReTerryDavis/ReVIctory/tree/main/apps/victory/src/phone_yt)), written by **zeex64** and **SovietBearz0r**: YouTube on the phone, the WebView2 host and the phone hooks. The TV mod reuses that WebView2 host. GPL-3.0.
- **[larp](https://github.com/gamingwithhomie/larp)** by gamingwithhomie and contributors: the runner these mods are made for. GPL-3.0.

## License

GPL-3.0 (see [LICENSE](LICENSE)), as ReVIctory's code it is based on.
