# Projector spike findings (2026-12-17)

Receiver: Gimbal 5 projector (Android 11, 1 GB RAM), 192.168.0.105,
MAC A4:03:AD:17:3D:3B. Advertises AirPlay (port 7000) as AppleTV3,x, server
string AirTunes/220.68, plus tranScreen ports 7889/7890. No Cast, Miracast or
mirroring port (7100) open.

## doubletake v0.7.0 (omarroth, Go, LGPL-3.0)
- Ran unpacked in ./dt (no system install), sha256 verified against SHA256SUMS.
- GET /info returns an empty 200, POST /pair-setup returns an empty 200.
  doubletake fails at pairing: "pair-setup: M1: empty pair-setup response".
- Conclusion: live screen mirroring via doubletake does not work with this receiver.

## Legacy AirPlay probes
- GET /server-info works (plist, features 0x1E527FEFF7, model AppleTV3,1).
- GET /playback-info works (AirPlay video playback state exists).
- POST /fp-setup returns an empty 200 (FairPlay not implemented), mirror port 7100 closed.
- PUT /photo with a JPEG returned 200 OK (see testpattern.jpg). Visual result: see chat.

## Still to test
- Does the picture actually appear, and does it fill the screen?
- Video: POST /play with Content-Location pointing at an HTTP URL served from this laptop.

## Camera-verified results (webcam pointed at the projector wall)
- Projector app on screen offers: Android Wireless, Miracast, AirPlay (selected), Android Wired, Apple Wired.
- AirPlay PUT /photo: HTTP 200 but NOTHING shown (checked twice with the webcam). AirPlay photo is a stub.
- AirPlay POST /play (HTTP mp4 from this laptop): projector fetched testclip.mp4 once, then
  dropped the connection; nothing played. Untested: HLS, other codecs.
- Laptop Wi-Fi (MediaTek) supports P2P-client / P2P-GO / P2P-device, so Miracast (Wi-Fi Direct) is possible.

## RESULT: AirPlay video playback WORKS (camera-verified, 2026-12-17 ~18:07)
- Earlier "plays about 1 second then stops" was caused by our script closing its TCP connection
  right after POST /play. Receiver ends playback when the sender disconnects.
- Working recipe (see keepplay.py + rangeserver.py in this folder):
  1. Open event channel: POST /reverse (Upgrade: PTTH/1.0, X-Apple-Purpose: event) with a session id; keep it open and read the receiver's POST /event messages.
  2. On a second connection with the same X-Apple-Session-ID: POST /play,
     Content-Type text/parameters, body "Content-Location: <http url>\r\nStart-Position: 0.0\r\n".
  3. Keep both connections open; poll GET /playback-info about once a second; POST /stop to end.
- The video URL must be served with HTTP Range support (rangeserver.py). H.264 High + AAC mp4 (faststart) played fine.
- Implication: stills = looping or single-frame mp4; "live screencast" = capture, encode H.264, serve as HLS/fMP4 over HTTP and /play it (several seconds of latency expected, untested).
- Not working: /photo (200 but nothing displayed), mirroring (/fp-setup stub, port 7100 closed), doubletake pairing.
