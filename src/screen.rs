//! Live screen capture: Wayland ScreenCast portal -> PipeWire -> GStreamer -> HLS files.
//! The projector then plays the HLS playlist over HTTP like any other video.

use anyhow::{Context, Result, bail};
use ashpd::desktop::{
    PersistMode,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

fn d_size() -> String {
    "1280x720".into()
}
fn d_fps() -> u32 {
    30
}
fn d_seg() -> f32 {
    0.5
}
fn d_br() -> u32 {
    3500
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenSettings {
    #[serde(default = "d_size")]
    pub size: String,
    #[serde(default = "d_fps")]
    pub fps: u32,
    /// kbit/s
    #[serde(default = "d_br")]
    pub bitrate: u32,
    /// also send system audio
    #[serde(default)]
    pub audio: bool,
    /// use VA-API hardware H.264 encoding
    #[serde(default)]
    pub vaapi: bool,
    /// HLS segment length in seconds; shorter means less delay (0.5 is a good value)
    #[serde(default = "d_seg")]
    pub segment: f32,
    /// ignore the saved share and ask what to share again
    #[serde(default)]
    pub pick: bool,
}

impl Default for ScreenSettings {
    fn default() -> Self {
        ScreenSettings {
            size: d_size(),
            fps: d_fps(),
            bitrate: d_br(),
            audio: false,
            vaapi: false,
            segment: d_seg(),
            pick: false,
        }
    }
}

pub struct ScreenHandle {
    child: Child,
    segmenter: Child,
    _portal: Box<dyn Any + Send>,
    pub dir: PathBuf,
}

impl ScreenHandle {
    pub async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = self.segmenter.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await;
        let _ = tokio::time::timeout(Duration::from_secs(3), self.segmenter.wait()).await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None)) && matches!(self.segmenter.try_wait(), Ok(None))
    }
}

struct Portal {
    node: u32,
    fd: OwnedFd,
    keep: Box<dyn Any + Send>,
    token: Option<String>,
}

async fn open_portal(restore: Option<String>) -> Result<Portal> {
    let proxy = Screencast::new().await.context("screencast portal unavailable")?;
    let session = proxy.create_session(Default::default()).await?;
    proxy
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::EMBEDDED)
                .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                .set_multiple(false)
                .set_restore_token(restore.as_deref())
                .set_persist_mode(PersistMode::ExplicitlyRevoked),
        )
        .await?;
    let resp = proxy
        .start(&session, None, Default::default())
        .await?
        .response()
        .context("screen sharing was cancelled")?;
    let node = resp
        .streams()
        .first()
        .context("portal returned no stream")?
        .pipe_wire_node_id();
    let token = resp.restore_token().map(str::to_string);
    let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await?;
    Ok(Portal {
        node,
        fd,
        keep: Box::new((proxy, session)),
        token,
    })
}

async fn default_monitor() -> Option<String> {
    let o = Command::new("pactl").arg("get-default-sink").output().await.ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(format!("{s}.monitor"))
    }
}

fn parse_size(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s.split_once('x').context("size must look like 1280x720")?;
    Ok((w.parse()?, h.parse()?))
}

/// Start capturing. Returns the handle and the new restore token (if the portal gave one).
pub async fn start(st: &ScreenSettings, dir: &Path, restore: Option<String>) -> Result<(ScreenHandle, Option<String>)> {
    let (w, h) = parse_size(&st.size)?;
    std::fs::create_dir_all(dir)?;
    for e in std::fs::read_dir(dir)? {
        let _ = std::fs::remove_file(e?.path());
    }
    // keep the log outside the live dir, which is wiped when capture stops
    let log_path = dir.parent().unwrap_or(dir).join("gst.log");
    // PCAST_TESTSRC=1 swaps the desktop for a timestamped test picture (for measuring delay without the portal)
    let testsrc = std::env::var("PCAST_TESTSRC").is_ok();
    let portal = if testsrc {
        None
    } else {
        Some(open_portal(restore).await?)
    };
    let raw = portal.as_ref().map(|p| p.fd.as_raw_fd()).unwrap_or(-1);

    let fps = st.fps.max(5);
    let seg = st.segment.clamp(0.25, 4.0);
    // one keyframe per segment so ffmpeg can cut exactly there
    let gop = ((fps as f32 * seg).round() as u32).max(1);
    let mut a: Vec<String> = vec!["-q".into(), "-e".into()];
    let sp = |s: &str| s.to_string();
    // the muxer comes first so the chains below can link to it by name
    a.extend([
        sp("mpegtsmux"),
        sp("name=mux"),
        sp("!"),
        sp("fdsink"),
        sp("fd=1"),
        sp("sync=false"),
    ]);
    // Compositor: a live black background keeps frames flowing when the desktop is idle (GNOME only sends
    // a frame when something changes, so an idle screen would otherwise never start or would stall).
    a.extend([
        sp("compositor"),
        sp("name=comp"),
        sp("background=black"),
        sp("!"),
        format!("video/x-raw,width={w},height={h},framerate={fps}/1"),
        sp("!"),
        sp("videoconvert"),
        sp("!"),
    ]);
    if st.vaapi {
        a.extend([
            sp("vaapih264enc"),
            format!("bitrate={}", st.bitrate),
            format!("keyframe-period={gop}"),
            sp("max-bframes=0"),
        ]);
    } else {
        a.extend([
            sp("x264enc"),
            sp("tune=zerolatency"),
            sp("speed-preset=ultrafast"),
            format!("bitrate={}", st.bitrate),
            format!("key-int-max={gop}"),
            sp("bframes=0"),
        ]);
    }
    a.extend([
        sp("!"),
        sp("video/x-h264,profile=main"),
        sp("!"),
        sp("h264parse"),
        sp("config-interval=-1"),
        sp("!"),
        sp("queue"),
        sp("!"),
        sp("mux."),
        // background track
        sp("videotestsrc"),
        sp("is-live=true"),
        sp("pattern=black"),
        sp("!"),
        format!("video/x-raw,width={w},height={h},framerate={fps}/1"),
        sp("!"),
        sp("comp."),
    ]);
    match &portal {
        Some(p) => a.extend([
            sp("pipewiresrc"),
            format!("fd={raw}"),
            format!("path={}", p.node),
            sp("do-timestamp=true"),
        ]),
        None => a.extend([
            sp("videotestsrc"),
            sp("is-live=true"),
            sp("pattern=black"),
            sp("!"),
            sp("timeoverlay"),
            sp("font-desc=Sans Bold 60"),
            sp("halignment=center"),
            sp("valignment=center"),
        ]),
    }
    a.extend([
        sp("!"),
        sp("queue"),
        sp("max-size-buffers=3"),
        sp("leaky=downstream"),
        sp("!"),
        sp("videoconvert"),
        sp("!"),
        sp("videoscale"),
        sp("add-borders=true"),
        sp("!"),
        format!("video/x-raw,width={w},height={h}"),
        sp("!"),
        sp("comp."),
    ]);
    if st.audio {
        match default_monitor().await {
            // An idle sink delivers no data, which would stall the muxer, so mix in a live silent track.
            Some(mon) => a.extend(
                [
                    "audiomixer name=amix ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 \
                     ! avenc_aac bitrate=128000 ! aacparse ! queue ! mux.",
                    "audiotestsrc wave=silence is-live=true ! audio/x-raw,rate=48000,channels=2 ! amix.",
                ]
                .iter()
                .flat_map(|c| c.split_whitespace().map(str::to_string))
                .chain(
                    format!(
                        "pulsesrc device={mon} ! queue ! audioconvert ! audioresample \
                         ! audio/x-raw,rate=48000,channels=2 ! amix."
                    )
                    .split_whitespace()
                    .map(str::to_string)
                    .collect::<Vec<_>>(),
                ),
            ),
            None => tracing::warn!("no default audio sink found, streaming video only"),
        }
    }

    let log = std::fs::File::create(&log_path)?;
    let mut cmd = Command::new("gst-launch-1.0");
    cmd.env("GST_DEBUG", std::env::var("GST_DEBUG").unwrap_or_else(|_| "2".into()));
    cmd.args(&a)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log))
        .kill_on_drop(true);
    if raw >= 0 {
        // SAFETY: the closure only calls async-signal-safe functions (dup2/fcntl) between fork and exec.
        unsafe {
            // pass the PipeWire remote fd on to gst-launch under its own number (dup2 clears CLOEXEC)
            cmd.pre_exec(move || {
                if libc::dup2(raw, raw) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // dup2(fd, fd) is a no-op and keeps CLOEXEC, so clear it explicitly
                let flags = libc::fcntl(raw, libc::F_GETFD);
                if flags < 0 || libc::fcntl(raw, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = cmd.spawn().context("could not start gst-launch-1.0")?;
    let ts: Stdio = child.stdout.take().context("no capture output")?.try_into()?;
    let list_size = ((4.0 / seg).ceil() as u32).max(4);
    let segmenter = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-fflags",
            "+nobuffer",
            "-probesize",
            "200000",
        ])
        .args([
            "-analyzeduration",
            "500000",
            "-f",
            "mpegts",
            "-i",
            "pipe:0",
            "-c",
            "copy",
            "-f",
            "hls",
        ])
        .args(["-hls_time", &seg.to_string(), "-hls_list_size", &list_size.to_string()])
        .args(["-hls_flags", "delete_segments+independent_segments+omit_endlist"])
        .arg("-hls_segment_filename")
        .arg(dir.join("seg%05d.ts"))
        .arg(dir.join("live.m3u8"))
        .stdin(ts)
        .stdout(Stdio::null())
        .stderr(Stdio::from(std::fs::OpenOptions::new().append(true).open(&log_path)?))
        .kill_on_drop(true)
        .spawn()
        .context("could not start ffmpeg")?;
    let token = portal.as_ref().and_then(|p| p.token.clone());
    let mut handle = ScreenHandle {
        child,
        segmenter,
        _portal: Box::new(portal.map(|p| (p.keep, p.fd))),
        dir: dir.to_path_buf(),
    };

    // wait until the playlist holds a few segments so the projector can start straight away
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if !handle.running() {
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            bail!("capture pipeline exited: {}", log.lines().last().unwrap_or("no output"));
        }
        if let Ok(p) = std::fs::read_to_string(dir.join("live.m3u8"))
            && p.matches(".ts").count() >= 2
        {
            return Ok((handle, token));
        }
    }
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    handle.stop().await;
    bail!(
        "capture produced no video within 20 s (was screen sharing allowed?) {}",
        log.lines().last().unwrap_or("")
    )
}
