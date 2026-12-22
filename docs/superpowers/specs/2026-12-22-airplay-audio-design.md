# NestCast AirPlay system audio

Date: 2026-12-22

## Goal

Capture the Windows system audio mix, encode it, and send it to the selected AirPlay device. The first devices are a HomePod and an Apple TV on the local network.

Success means Windows audio is heard on Office, then on BedroomTV after pairing, and Stop returns NestCast to idle.

## Out of scope

- Screen or video capture
- AirPlay mirroring
- Google Cast sending
- Per-app capture
- Multi-room and stereo pairs
- Volume, latency, and local-mute controls

Those stay listed in `tracking.md`.

## Approach

NestCast captures audio itself with WASAPI loopback. It sends AirPlay 2 realtime audio with `cidermill-airplay` 0.9. The session uses encrypted control and sealed audio packets. NestCast does not fall back to cleartext AirPlay 1 for these Apple devices.

`cidermill-airplay` is GPL-3.0-or-later. A NestCast build that links it and is distributed has to follow that license.

## Architecture

Five units, each with one job:

| Unit | File | Job |
| --- | --- | --- |
| Capture | `src-tauri/src/capture.rs` | Read the default Windows output mix and produce 44.1 kHz 16-bit stereo PCM frames |
| Session | `src-tauri/src/airplay.rs` | Pair, open a realtime AirPlay session, and send PCM as ALAC |
| Credentials | `src-tauri/src/credentials.rs` | Load and save pairing records with Windows DPAPI |
| Stream control | `src-tauri/src/stream.rs` | Start, stop, and publish playback state |
| UI | `src/App.tsx` and related frontend files | Play, stop, PIN entry, and status |

`src-tauri/src/lib.rs` registers the new commands and starts stream state. Discovery stays in `discovery.rs` and `unicast.rs`. The selected device record already has `id`, `name`, `ip`, `port`, `model`, and `protocol`.

## Data flow

1. The user selects an online AirPlay device and presses Play.
2. Stream control rejects Cast devices and offline devices with a visible error.
3. Capture starts on a dedicated thread and pushes PCM frames into a bounded queue.
4. The session authenticates, starts a realtime stream, pulls frames from the queue, and sends them.
5. Stop tears down the session, stops capture, and clears the queue.
6. The UI listens for `playback-status` and shows idle, pairing, streaming, or error.

The capture format is the device mix converted to 44.1 kHz, 16-bit, stereo. The AirPlay format is `ALAC_44100_16_STEREO`. The crate's ALAC encoder writes verbatim frames, so NestCast does not add a second compressed encode.

## Pairing

Office and BedroomTV use different pairing paths.

- If a stored credential exists for the device id, authenticate with that credential.
- Office, and any HomePod whose model starts with `AudioAccessory`, pairs transiently with the iPhone request shape. Nothing is stored for a transient session.
- BedroomTV refuses pair-setup on the AirPlay port. `cidermill-airplay` can verify a Companion credential, and it does not ship a Companion TCP client. NestCast discovers `_companion-link._tcp.local.`, opens that Companion connection, asks the Apple TV to show a PIN, completes HAP pair-setup over Companion, and stores the credential. The later AirPlay session authenticates with that stored credential.
- If Companion pairing is unavailable, NestCast tries legacy PIN pairing on the AirPlay port and stores that credential only if the Apple TV accepts it.
- A wrong PIN, a refused pairing, or a missing Companion service stops the start attempt and shows the reason. NestCast does not retry a PIN in a loop.

The PIN dialog appears only when the receiver needs one. The PIN is used for that pairing attempt and is not written to disk or logs.

## Speed

- Capture and send run off the UI thread.
- The capture thread uses the Windows audio priority class.
- The PCM queue holds at most 200 ms of audio. If the sender falls behind, the oldest frames are dropped so latency does not grow.
- The realtime sender adds no extra latency beyond the receiver's own buffer.
- Start should reach streaming within a few seconds on this LAN, not after a long buffered setup.

## Security

- AirPlay 2 pairing and encrypted session traffic only.
- Pairing credentials are stored in the app config directory, protected with Windows DPAPI, and keyed by device id.
- Logs and UI errors may include the device name and a short reason. They must not include a PIN, key, proof, or credential string.
- Audio stays on the local network. NestCast opens no cloud connection for playback.
- The existing content security policy stays in place. The PIN field is local UI state.
- Windows Firewall must allow NestCast, including inbound UDP used for AirPlay timing. NestCast does not turn the firewall off.

## Commands and events

Commands:

- `start_playback` with the selected device id
- `stop_playback`
- `submit_airplay_pin` with the PIN
- `playback_status`

Event:

- `playback-status` with `state` (`idle`, `pairing`, `streaming`, `error`), `deviceId`, and `error`

Tray Start and Stop call the same start and stop path. The play button is enabled when an online AirPlay device is selected and playback is idle. It becomes Stop while streaming.

## Error handling

Start fails visibly when:

- No device is selected
- The device is offline
- The device is Cast
- Capture cannot open the Windows output device
- Pairing is refused or the PIN is wrong
- The AirPlay session times out, including when inbound UDP is blocked
- The device disappears while streaming

A failure stops capture and sets the state to `error` with the reason shown. A second Play after an error is allowed.

## Testing

Automated:

- PCM conversion produces 44.1 kHz stereo frames from a known input buffer
- The queue drops the oldest frames after 200 ms
- Credential storage round-trips through DPAPI and never writes plaintext credentials
- Start rejects a Cast device id and an offline device
- Existing discovery and settings tests still pass

Live, on this network:

- Play system audio to Office and hear it on the HomePod
- Play to BedroomTV, enter the PIN shown on the TV, and hear the audio
- Stop ends playback on the device
- Restart NestCast and play to BedroomTV again without a new PIN

## Files

Create:

- `src-tauri/src/capture.rs`
- `src-tauri/src/airplay.rs`
- `src-tauri/src/credentials.rs`
- `src-tauri/src/stream.rs`

Modify:

- `src-tauri/src/lib.rs`
- `src-tauri/Cargo.toml`
- `src/App.tsx`
- `src/types.ts`
- `src/styles.css`
- `README.md`
- `tracking.md`

## License and firewall notes for the README

The README will say that AirPlay audio uses `cidermill-airplay` under GPL-3.0-or-later, and that Windows Firewall must allow NestCast on private networks.
