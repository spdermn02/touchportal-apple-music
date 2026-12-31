# touchportal-apple-music

A [Touch Portal](https://www.touch-portal.com/) plugin for the Apple Music app on Windows. It shows what is playing, controls playback and volume, starts playlists, switches shuffle and repeat, and serves a now-playing overlay for OBS.

The plugin is one native executable. It needs no Python, runtime or installer, and it talks only to Touch Portal and to your own browser sources on this computer.

Not affiliated with or endorsed by Apple or Touch Portal.

## Requirements

- Windows 10 or 11
- The Apple Music app from the Microsoft Store
- A Touch Portal version that supports plugin API 12

## Install

1. Download `AppleMusicTP-Windows.tpp` from the [releases page](https://github.com/spdermn02/touchportal-apple-music/releases), or build it (see [Build](#build)).
2. In Touch Portal, choose **Import plug-in** and select the file.
3. Restart Touch Portal and trust the plugin when asked.

## What it provides

**Actions**

- Play / pause, play, pause, next track, previous track
- Set volume, change volume by a step, toggle mute (only Apple Music's own audio session is touched)
- Refresh playlists, play a chosen playlist
- Shuffle on or toggle; repeat off, all, one or cycle; reset both to normal
- Show, hide or toggle the OBS overlay
- Save a UI diagnostic

**States**

- Song title, artist, album, combined now-playing text
- Playback status, is playing, session connected
- Elapsed time, remaining time, duration, progress (%)
- Volume (%), muted
- Playback mode, shuffle active, repeat mode
- Album artwork and play/pause, mode, repeat and shuffle icons as PNG
- Visible playlist count, OBS overlay URL, last action error

**Connectors**

- Volume as a slider or dial
- Track position as a slider or dial

## Settings

**Save album artwork to artwork.png** (off by default). When on, the plugin keeps `artwork.png` in the plugin folder up to date with the current cover as a 256×256 PNG. When turned off, the file is deleted. Find it under Touch Portal > Settings > Plug-ins > Apple Music for Windows.

`config.json` in the plugin folder holds the Touch Portal port, the overlay port and two polling intervals. Restart Touch Portal after changing it.

## OBS overlay

Add a Browser Source, 720 × 160:

| Theme | URL |
| --- | --- |
| Default | `http://127.0.0.1:18765/overlay` |
| Bronze | `http://127.0.0.1:18765/overlay?theme=bronze` |
| Nebula | `http://127.0.0.1:18765/overlay?theme=nebula` |
| Minimal | `http://127.0.0.1:18765/overlay?theme=minimal` |

Add `hidePaused=1` to hide the overlay while paused. Edit `overlay.html` in the plugin folder to restyle it.

## How it works

| Feature | Windows API |
| --- | --- |
| Now playing, timeline, transport | Global System Media Transport Controls |
| Volume and mute | Core Audio per-application sessions |
| Playlists, shuffle, repeat | UI Automation against the Apple Music window |

Playlist, shuffle and repeat control drive the Apple Music window through accessibility, because the app exposes no API for them. They depend on the app's layout and language and can break when Apple updates the app. Expand **Playlists** in the Apple Music sidebar before refreshing the playlist list.

## Privacy and security

- The plugin connects to Touch Portal on `127.0.0.1` only. A non-loopback `tp_host` in `config.json` is ignored.
- The overlay server listens on `127.0.0.1` only, answers `GET` only, and rejects requests whose `Host` header is not `127.0.0.1` or `localhost` on its port.
- It makes no other network connections.
- Logs and diagnostics stay in the plugin folder. `playlist-locators.json` and `uia-diagnostic.json` contain your playlist names, and `audio-diagnostic.json` lists other applications with audio sessions. Review them before sharing.

## Troubleshooting

Files are in `%APPDATA%\TouchPortal\plugins\AppleMusicTP`.

- `plugin.log` and `uia-worker.log` are the first places to look. `startup-error.txt` appears if `config.json` cannot be read.
- A failed shuffle, repeat or playlist action writes `mode-diagnostic.json` or `playlist-play-diagnostic.json`.
- `Diagnostic.cmd` saves the Apple Music accessibility tree, and `Audio Diagnostic.cmd` lists the audio sessions the plugin matched.
- If port 18765 is taken, change `overlay_port` in `config.json`.

## macOS (experimental)

The `macos-support` branch adds a macOS backend. It has been type-checked for Apple silicon and Intel but **not yet run on a Mac**, so treat it as untested.

On macOS the plugin talks to the Music app through its AppleScript interface, using the system `osascript`. No accessibility scripting of the Music window is involved, so playlists, shuffle and repeat do not depend on what is visible in the sidebar.

| Feature | macOS mechanism |
|---|---|
| Now playing, timeline, transport, seek | Music AppleScript (`player state`, `player position`, `current track`) |
| Volume and mute | Music's own `sound volume` and `mute`, not the system volume |
| Playlists | `user playlists`, started with `play` |
| Shuffle and repeat | `shuffle enabled`, `song repeat` |
| Artwork | `raw data of artwork`, converted to a 256×256 PNG with `sips` |

Things to expect:

- Install from `AppleMusicTP-macOS.tpp`, which holds only the macOS binary and its start script.
- The first time it runs, macOS asks whether to allow control of Music. If that was declined, allow it under System Settings > Privacy & Security > Automation.
- Streamed tracks that are not in your library often expose no artwork to AppleScript; the placeholder cover is shown for those.
- The plugin never launches Music. Open it first.

Build and package on a Mac (packaging needs [PowerShell](https://learn.microsoft.com/powershell/scripting/install/installing-powershell-on-macos)), or let the release workflow do it:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release --locked --target aarch64-apple-darwin
cargo build --release --locked --target x86_64-apple-darwin
lipo -create -output AppleMusicTP-mac target/aarch64-apple-darwin/release/AppleMusicTP target/x86_64-apple-darwin/release/AppleMusicTP
```

```sh
pwsh scripts/package.ps1 -MacBinary AppleMusicTP-mac
```

That writes `dist/AppleMusicTP-macOS.tpp`.

For a quick test without packaging, copy `AppleMusicTP-mac` and the contents of `plugin/` into `~/Documents/TouchPortal/plugins/AppleMusicTP/` and restart Touch Portal.

## Build

Needs the [Rust toolchain](https://rustup.rs/) (MSVC target) and the Visual Studio C++ build tools.

```
cargo test --locked
cargo build --release --locked
pwsh scripts/package.ps1
```

The last step writes `dist\AppleMusicTP\` (the plugin folder) and `dist\AppleMusicTP-Windows.tpp`, which holds only the Windows files.

## Release

Set `version` in `Cargo.toml` (and `plugin/entry.tp`, which uses a whole number), commit, then push a matching tag:

```
git tag v0.2.0
git push origin v0.2.0
```

The [release workflow](.github/workflows/release.yml) tests, builds and packages the plugin on a Windows runner and a macOS runner, each producing only its own package, and publishes a GitHub release with `AppleMusicTP-Windows.tpp`, `AppleMusicTP-macOS.tpp` and their SHA-256 checksums attached. It fails if the tag does not match the `Cargo.toml` version. Running the workflow manually from the Actions tab does the same builds without publishing, and keeps the packages as workflow artifacts.

Dependencies are the Microsoft `windows` crates and `serde_json`, pinned to exact versions, with checksums in `Cargo.lock`.

## Layout

| Path | Contents |
| --- | --- |
| `src/` | Rust source; `mac.rs` is the macOS backend, `media.rs`, `audio.rs` and `uia.rs` the Windows one |
| `plugin/` | Files shipped beside the executable: `entry.tp`, `config.json`, `overlay.html`, diagnostic scripts |
| `scripts/package.ps1` | Assembles the plugin folder and `.tpp` from a release build |
| `build.rs` | Embeds the icon, version information and manifest in the executable |
| `assets/AppleMusicTP.ico` | Executable icon, regenerated with `scripts/make-icon.ps1` |
| `.github/workflows/release.yml` | Builds and publishes a release when a version tag is pushed |

## License

[MIT](LICENSE)

## References

- [Touch Portal plugin API](https://www.touch-portal.com/api/)
- [Windows.Media.Control](https://learn.microsoft.com/en-us/uwp/api/windows.media.control)
- [windows-apple-music-remote](https://github.com/ahmetberber/windows-apple-music-remote) (MIT), used as a reference for Apple Music's UI Automation identifiers. This is an independent implementation, not a copy.
