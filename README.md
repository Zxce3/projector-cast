<p align="center"><img src="assets/logo.svg" width="112" alt="pcast logo"></p>
<h1 align="center">pcast</h1>
<p align="center">Cast video, images and your live screen to an AirPlay projector.<br>
CLI and web remote, written in Rust.</p>

---

Built because the projector's own mirroring app would not pair with Linux. `pcast` talks to it the one way it
reliably accepts: AirPlay video playback. Everything (files, still images, a live screen) is sent as video.
Tested with a Gimbal 5 projector; see [docs/research/airplay-gimbal5.md](docs/research/airplay-gimbal5.md).

## Features

- **Video:** files or URLs, pause, resume, seek, loop. Unsupported formats are converted automatically.
- **Images for tracing:** flip, rotate, gray, invert, contrast, threshold, outline, grid, zoom and pan, with a
  live preview in the web remote.
- **Screen mirroring:** ScreenCast portal, PipeWire, GStreamer, HLS. Optional system sound.
- **Web remote** at `http://127.0.0.1:8780/` and a scriptable CLI.
- **Self-healing:** loops, restarts stalled streams and reconnects dropped sessions.

## Install

Download a tarball from the releases page, or build it:

    cargo build --release        # binary at target/release/pcast

Runtime needs `ffmpeg`, GStreamer (`gst-launch-1.0` with `pipewiresrc`, `x264enc`, `hlssink2`) and `pactl` for sound.
On Debian/Ubuntu: `sudo apt install ffmpeg gstreamer1.0-tools gstreamer1.0-plugins-{base,good,bad,ugly} gstreamer1.0-pipewire`.

## Use

    pcast discover                                # list receivers
    pcast play movie.mkv --loop
    pcast play "https://www.youtube.com/watch?v=jNQXAC9IVRw"    # needs yt-dlp
    pcast image drawing.png --trace --grid 100    # outline + grid for tracing
    pcast image photo.jpg --flip-h --rotate 90 --zoom 1.5 --threshold 120 --white-bg
    pcast screen --audio --size 1920x1080         # your desktop asks what to share (choose the whole screen)
    pcast pause | resume | seek 120 | stop | status
    pcast serve                                   # just the web remote

`--device <ip|name>` picks the receiver and is remembered in `~/.config/pcast/config.json`. The first command
starts `pcast`; later ones are handed to the running instance. Ctrl+C stops playback.

The laptop and the projector only need to reach each other, so wired laptop plus Wi-Fi projector works.

## How it works

1. `POST /reverse` opens the AirPlay event channel. `POST /play` on a second connection starts a media URL.
2. Both connections stay open; `/playback-info` is polled every second.
3. Media is served from `~/.cache/pcast/www` on port 8781 with HTTP Range support.
4. Mirroring pipes the portal's PipeWire stream through GStreamer into HLS segments and plays the playlist.

Mirroring is HLS with half second segments, so expect about 2 seconds of delay (2.5 with sound); see
[docs/research/latency.md](docs/research/latency.md). `--segment 1` trades delay for stability. Images are rendered as a 20 minute looping video and restarted
automatically.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md). Licensed under the [MIT License](LICENSE).
