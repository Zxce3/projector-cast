# Changelog

All notable changes are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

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
