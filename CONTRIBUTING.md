# Contributing

## Build and test

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test

Runtime needs `ffmpeg`, `gst-launch-1.0` (with `pipewiresrc`, `x264enc`, `hlssink2`) and, for `--audio`, `pactl`.

## Commits

Follow the kernel style:

- Subject: `area: imperative summary`, lower case after the colon, 72 characters at most, no trailing period.
- Blank line, then a body wrapped at 72 columns that explains what and why, not how.
- Sign every commit off with `git commit -s` (Developer Certificate of Origin).
- One logical change per commit.

Example:

    airplay: keep the event channel open during playback

    The projector stops playing about a second after /play when the
    connection that carried it closes. Hold both connections open and
    poll /playback-info instead.

    Signed-off-by: Your Name <you@example.org>

## Releases

Maintainers tag `vX.Y.Z` on `main`. The release workflow builds Linux binaries and opens a draft GitHub release.
