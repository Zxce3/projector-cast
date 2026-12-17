# Mirroring delay on the Gimbal 5

Measured by filming a clock on the wall and comparing it with the wall clock of the laptop (camera and encoder
included, so figures are about +-0.3 s). The projector plays the stream as ordinary HLS, so delay is dominated by
how many segments it keeps in front of the live edge.

| Setup | Delay |
|---|---|
| Desktop mirror, GStreamer `hlssink2`, 1 s segments (first version) | about 6 s |
| ffmpeg only, 1 s segments | about 4 s |
| ffmpeg only, 0.5 s segments | about 1.7 s |
| ffmpeg only, 0.25 s segments | about 2.1 s (more requests, no gain) |
| GStreamer -> mpegts -> ffmpeg HLS, 0.5 s, sink synced to the clock | about 3.0 s |
| same, `fdsink sync=false` (current) | about 1.9 s |
| same, with a compositor feeding frames on an idle screen | about 1.9 s |
| same, with sound (`--audio`) | about 2.5 s |

Things that made no difference: a shorter playlist, an `EXT-X-START` hint (the projector ignores it), a smaller
x264 VBV buffer, forcing `EXT-X-TARGETDURATION` to 0 or 1.

## Findings

- Segment length matters most. 0.5 s is the sweet spot; 0.25 s costs more in requests than it saves.
- `fdsink` must not sync to the pipeline clock, otherwise it holds every buffer back by the pipeline latency
  (about a second).
- ffmpeg writes `EXT-X-TARGETDURATION:0` for half second segments. pcast rewrites it to 1 when serving the playlist.
- GNOME sends a frame only when the screen changes. A live black background in a `compositor` keeps frames
  flowing, so mirroring starts and the stream never stalls on an idle desktop.
- With sound enabled, an idle sink delivers no data and would stall the muxer, so a live silent track is mixed in.

## Measuring

`PCAST_TESTSRC=1 pcast serve` replaces the desktop with a running-time overlay, so delay can be measured
without the screen share dialog. Film the wall and subtract the overlay time from the time elapsed since the start.
