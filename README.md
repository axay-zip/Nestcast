# NestCast

NestCast is a Windows desktop app that finds Google Cast and AirPlay speakers on the local network. It can list those devices today. Capturing computer audio or video and sending it to a speaker is not implemented yet.

Audio and discovery stay on the local network. NestCast does not upload media.

## Features

- Finds Google Cast devices with mDNS
- Finds AirPlay devices, including speakers that answer unicast mDNS only
- Shows online and offline speakers in a desktop window
- Saves theme, startup, and default-speaker settings locally
- Lives in the system tray when the window is closed

Playback controls are present in the UI and stay disabled until streaming is built.

## Requirements

- Windows 10 or Windows 11
- Node.js 20 or newer
- npm, included with Node.js
- Rust stable with the MSVC toolchain
- Visual Studio Build Tools with the C++ workload
- Microsoft Edge WebView2 Runtime

## Installation

```powershell
git clone https://github.com/axay-zip/Nestcast.git
cd Nestcast
npm install
```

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

Copy `.env.example` to `.env` only if you want to set that optional value. Do not commit `.env`.

App settings are stored in the local NestCast config directory as `settings.json`. They are not environment variables.

Windows Firewall must allow NestCast on private networks. Discovery uses UDP port 5353.

## Usage

1. Start NestCast.
2. Wait for speakers on the same network to appear.
3. Select a speaker to save it as the default.
4. Use Refresh if a speaker does not appear.

Selecting a speaker does not start playback. The play button stays disabled until audio sending is implemented.

Close the window to hide NestCast in the tray. Use the tray menu **Quit** to exit.

## Project layout

| Path | Role |
| --- | --- |
| `src/` | React interface |
| `src-tauri/src/` | Tauri backend, discovery, and settings |
| `src-tauri/icons/` | Application icons |
| `licenses/` | Third-party license texts that were present in published packages |
| `THIRD-PARTY-NOTICES.md` | Dependency and asset license inventory |

## License

NestCast's own code is under the MIT License. See `LICENSE`.

Third-party packages keep their own licenses. See `THIRD-PARTY-NOTICES.md`. Some development and Tauri style dependencies are MPL-2.0. A future AirPlay sender may introduce a GPL dependency; that is not part of this tree yet.

## Acknowledgements

NestCast is built with these open source projects:

- [Tauri](https://tauri.app) for the Windows desktop shell
- [React](https://react.dev) for the interface
- [Vite](https://vite.dev) for the frontend toolchain
- [TypeScript](https://www.typescriptlang.org) for typed frontend code
- [mdns-sd](https://github.com/keepsimple1/mdns-sd) for multicast DNS discovery
- [if-addrs](https://github.com/messense/if-addrs) for local network addresses
- [Serde](https://serde.rs) for settings serialization

The full dependency list is in `THIRD-PARTY-NOTICES.md`.
