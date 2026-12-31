# NestCast

NestCast is a Windows desktop app that finds Google Cast and AirPlay devices on the local network, classifies speakers and TVs, sends this computer's system audio to a selected AirPlay speaker, and mirrors the primary display to a selected Apple TV.

Audio and discovery stay on the local network. NestCast does not upload media.

## Features

- Finds Google Cast devices with mDNS
- Finds AirPlay speakers, TVs, and smart displays, including devices that answer unicast mDNS only
- Leaves laptops and computers out of the device list
- Captures the Windows output mix and streams it to a selected AirPlay speaker such as a HomePod
- Lets you keep hearing audio on this PC, or mute this PC while a speaker plays
- Mirrors this computer's primary display and system audio to a selected Apple TV
- Treats Android TV and Nest Hub as video devices. Cast video is not available yet
- Pairs a HomePod transiently
- Shows online and offline devices in a desktop window
- Saves theme, startup, local playback, and default-device settings locally
- Lives in the system tray when the window is closed

Apple TV audio-only playback and Google Cast sending are not implemented yet.

## Requirements

- Windows 10 or Windows 11
- Node.js 20 or newer
- npm, included with Node.js
- Rust stable with the MSVC toolchain
- Visual Studio Build Tools with the C++ workload
- Microsoft Edge WebView2 Runtime
- `doubletake` 0.7.0 for Apple TV screen mirroring

## Installation

```powershell
git clone https://github.com/axay-zip/Nestcast.git
cd Nestcast
npm install
```

Download the Windows mirror helper and check its hash:

```powershell
New-Item -ItemType Directory -Force -Path tools\doubletake | Out-Null
Invoke-WebRequest -Uri "https://github.com/omarroth/doubletake/releases/download/v0.7.0/doubletake-v0.7.0-windows-x86_64.zip" -OutFile "tools\doubletake\doubletake-v0.7.0-windows-x86_64.zip"
Get-FileHash -Algorithm SHA256 "tools\doubletake\doubletake-v0.7.0-windows-x86_64.zip"
Expand-Archive -Force -Path "tools\doubletake\doubletake-v0.7.0-windows-x86_64.zip" -DestinationPath "tools\doubletake"
```

The SHA-256 hash must be `3d0e239117eac30b69c08020fb90c7e27530e390ca01f90a4b51e19040745cff`. NestCast looks for `doubletake.exe` beside the app, then `tools\doubletake\doubletake.exe` beside the app, then `PATH`. Development builds also use the repository's `tools\doubletake` folder. `NESTCAST_DOUBLETAKE` can point at another copy.

## How to run

Development:

```powershell
npm run tauri dev
```

Release build:

```powershell
npm run tauri build
```

The release installer and executable are written under `src-tauri/target/release`.

## Configuration

NestCast does not require environment variables or API keys.

| Name | Required | Purpose |
| --- | --- | --- |
| `TAURI_DEV_HOST` | No | Optional Vite dev-server host used by `tauri dev` |
| `NESTCAST_DOUBLETAKE` | No | Optional path to `doubletake.exe` for Apple TV screen mirroring |

Copy `.env.example` to `.env` only if you want to set that optional value. Do not commit `.env`.

App settings are stored in the local NestCast config directory as `settings.json`. They are not environment variables.

Windows Firewall must allow NestCast and `doubletake` on private networks. Discovery uses UDP port 5353. AirPlay audio and mirroring also need inbound UDP for timing and retransmission. NestCast does not change firewall settings.

## Usage

1. Start NestCast.
2. Wait for speakers and TVs on the same network to appear.
3. Select a HomePod, other AirPlay speaker, or Apple TV to save it as the default.
4. Choose **This PC and speaker** or **Speaker only**.
5. Press Play to send audio to a speaker, or Mirror to show this computer's screen on an Apple TV.
6. If the Apple TV shows a PIN, enter it in NestCast.
7. Press Stop to end playback. NestCast restores this PC's previous mute state.
8. Use Refresh if a device does not appear.

A HomePod can pair without a PIN. An Apple TV usually shows a PIN the first time it is mirrored. Android TV and Nest Hub are listed as video devices. Cast video is not available yet.

If a speaker says it only allows people sharing its Home, open the Home app, allow AirPlay from anyone on the same network, then press Play again.

Close the window to hide NestCast in the tray. Use the tray menu **Quit** to exit.

## Project layout

| Path | Role |
| --- | --- |
| `src/` | React interface |
| `src-tauri/src/` | Tauri backend, discovery, capture, AirPlay audio, screen mirroring, and settings |
| `tools/doubletake/` | Local copy of the Apple TV mirror helper. The executable is downloaded, not stored in git |
| `src-tauri/icons/` | Application icons |
| `licenses/` | Third-party license texts that were present in published packages |
| `THIRD-PARTY-NOTICES.md` | Dependency and asset license inventory |

## License

NestCast's own code is under the MIT License. See `LICENSE`.

AirPlay audio uses `cidermill-airplay` 0.9.0, which is GPL-3.0-or-later. Apple TV screen mirroring uses `doubletake` 0.7.0, which is LGPL-3.0-or-later. A distributed NestCast build that includes those components has to follow their licenses.

Third-party packages keep their own licenses. See `THIRD-PARTY-NOTICES.md`. Some development and Tauri style dependencies are MPL-2.0.

## Acknowledgements

NestCast is built with these open source projects:

- [Tauri](https://tauri.app) for the Windows desktop shell
- [React](https://react.dev) for the interface
- [Vite](https://vite.dev) for the frontend toolchain
- [TypeScript](https://www.typescriptlang.org) for typed frontend code
- [mdns-sd](https://github.com/keepsimple1/mdns-sd) for multicast DNS discovery
- [if-addrs](https://github.com/messense/if-addrs) for local network addresses
- [cidermill-airplay](https://gitlab.com/timrs2998/cidermill-airplay) for AirPlay 2 pairing and realtime audio
- [doubletake](https://github.com/omarroth/doubletake) for Apple TV screen mirroring
- [windows](https://github.com/microsoft/windows-rs) for WASAPI capture and DPAPI credential storage
- [Serde](https://serde.rs) for settings serialization

The full dependency list is in `THIRD-PARTY-NOTICES.md`.
