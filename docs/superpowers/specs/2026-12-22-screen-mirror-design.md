# NestCast screen mirroring

Date: 2026-12-22

## Goal

Mirror this PC's primary display and system audio to a selected Apple TV. The first device is BedroomTV. The desktop stays visible on this PC so the user can keep working.

Success means Play on BedroomTV shows the Windows desktop on the TV, Stop ends the mirror, and Speaker only still mutes this PC while the TV plays.

## Out of scope

- Google Cast video
- Playing a chosen video file or web address
- Apple TV audio-only playback
- Window or region capture
- 4K, HDR, and multi-TV mirroring

## Approach

The current AirPlay audio library cannot mirror to an Apple TV. NestCast starts `doubletake` 0.7.0 as a helper process. That helper captures the screen, encodes video, completes the Apple TV handshake, and sends the mirror.

NestCast keeps discovery, the device list, Play, Stop, the PIN dialog, and the local playback toggle.

`doubletake` is LGPL-3.0-or-later. NestCast already links GPL-3.0-or-later `cidermill-airplay` for audio. A distributed build that includes either component has to follow those licenses. NestCast's own code stays MIT.

## Architecture

| Unit | File | Job |
| --- | --- | --- |
| Mirror helper | `src-tauri/src/mirror.rs` | Find `doubletake`, start it for one Apple TV, watch for a PIN prompt, stop it |
| Stream control | `src-tauri/src/stream.rs` | Allow AirPlay displays, run audio or mirror sessions, publish status |
| UI | `src/App.tsx` | Play on an online Apple TV, show pairing and mirroring status |

HomePod audio stays on the existing capture and AirPlay path.

## Data flow

1. The user selects an online Apple TV and presses Play.
2. NestCast rejects Cast displays until Cast sending exists.
3. NestCast starts `doubletake` with the TV address, a credentials file in the NestCast config directory, 1920x1080 at 30 fps, and H.264.
4. If the helper asks for a PIN, NestCast shows the existing PIN dialog and writes the PIN to the helper's standard input. The PIN is not placed on the command line or in logs.
5. When the helper stays running, NestCast marks the session as streaming.
6. Stop kills the helper, restores the previous Windows mute state, and returns to idle.

Speaker only mutes this PC's default output for the mirror session, same as audio playback.

## Security

- The helper is started only for a discovered device with a non-empty address.
- The PIN is used for that pairing attempt and is not saved by NestCast. The helper stores its own pairing record in the NestCast config directory.
- Logs and UI errors may include the device name and a short reason. They must not include a PIN or credential contents.
- Screen and audio stay on the local network.

## Testing

- Unit tests allow an online Apple TV and still reject Cast displays, offline devices, and Cast speakers.
- Helper lookup and PIN-prompt detection have unit tests.
- A live BedroomTV check confirms the desktop appears, Stop works, and Speaker only mutes this PC.
