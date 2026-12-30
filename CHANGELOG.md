# Changelog

All notable changes are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.2.1]

### Fixed
- When the projector no longer answers at its saved address (for example after DHCP gave it a new one), `pcast` now
  looks it up by name, connects to the new address and remembers it.

## [0.2.0]

### Changed
- Transparent pixels in images are now flattened onto the background (black, or white with `--white-bg`) instead of
  coming out as whatever colour was hidden behind them.

### Added
- Video upload in the web remote: drop or choose a file, it is streamed to disk (no size limit) and starts playing.
- YouTube links in `pcast play` and the web remote. `yt-dlp` finds the stream, ffmpeg copies it into HLS without
  re-encoding and playback starts after a few seconds; if that fails the video is downloaded (H.264/AAC, up to 1080p)
  and played from the cache. Needs `yt-dlp` on the PATH; `node` is used when present so every format is listed.
- Animated GIF, APNG and WebP in `pcast image` and the web remote: played once through and looped as video.
- `pcast screen --pick` ignores the saved share and asks again what to share.

## [0.1.1]

### Changed
- Screen mirroring delay drops from about 6 s to about 2 s (2.5 s with sound): half second HLS segments cut by
  ffmpeg, output no longer synced to the pipeline clock. New `--segment` option and a Delay setting in the web remote.

### Fixed
- Mirroring with sound no longer fails to start while nothing is playing.
- Mirroring no longer stalls or fails to start on an idle desktop.

## [0.1.0]

### Added
- AirPlay video sender: `/reverse` event channel, `/play`, `/rate`, `/scrub`, `/stop`, `/playback-info`.
- `pcast discover` finds receivers over mDNS.
- `pcast play` for files and URLs, with `--loop` and automatic H.264/AAC conversion.
- `pcast image` with flip, rotate, gray, invert, contrast, threshold, outline, grid, zoom and pan for tracing.
- `pcast screen`: live mirroring through the ScreenCast portal, PipeWire and GStreamer HLS, with optional sound.
- Web remote on `http://127.0.0.1:8780/` with live image preview.
- Watchdog that loops, restarts stalled playback and reconnects dropped sessions.
