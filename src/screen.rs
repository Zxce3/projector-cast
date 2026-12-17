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
}

impl Default for ScreenSettings {
    fn default() -> Self {
        ScreenSettings {
            size: d_size(),
            fps: d_fps(),
            bitrate: d_br(),
            audio: false,
            vaapi: false,
        }
    }
}

pub struct ScreenHandle {
    child: Child,
    _portal: Box<dyn Any + Send>,
    pub dir: PathBuf,
}

impl ScreenHandle {
    pub async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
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
    let portal = open_portal(restore).await?;
    let raw = portal.fd.as_raw_fd();

    let fps = st.fps.max(5);
    let mut a: Vec<String> = vec!["-e".into(), "-q".into()];
    let sp = |s: &str| s.to_string();
    // sink first so the chains below can link to it by name
    a.extend([
        sp("hlssink2"),
        sp("name=hls"),
        format!("location={}/seg%05d.ts", dir.display()),
        format!("playlist-location={}/live.m3u8", dir.display()),
        sp("target-duration=1"),
        sp("playlist-length=6"),
        sp("max-files=12"),
    ]);
    a.extend([
        sp("pipewiresrc"),
        format!("fd={raw}"),
        format!("path={}", portal.node),
        sp("do-timestamp=true"),
        sp("keepalive-time=1000"),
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
        sp("videorate"),
        sp("!"),
        format!("video/x-raw,width={w},height={h},framerate={fps}/1"),
        sp("!"),
    ]);
    if st.vaapi {
        a.extend([
            sp("vaapih264enc"),
            format!("bitrate={}", st.bitrate),
            format!("keyframe-period={fps}"),
            sp("max-bframes=0"),
        ]);
    } else {
        a.extend([
            sp("x264enc"),
            sp("tune=zerolatency"),
            sp("speed-preset=ultrafast"),
            format!("bitrate={}", st.bitrate),
            format!("key-int-max={fps}"),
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
        sp("hls.video"),
    ]);
    if st.audio {
        match default_monitor().await {
            Some(mon) => a.extend([
                sp("pulsesrc"),
                format!("device={mon}"),
                sp("!"),
                sp("queue"),
                sp("!"),
                sp("audioconvert"),
                sp("!"),
                sp("audioresample"),
                sp("!"),
                sp("audio/x-raw,rate=48000,channels=2"),
                sp("!"),
                sp("avenc_aac"),
                sp("bitrate=128000"),
                sp("!"),
                sp("aacparse"),
                sp("!"),
                sp("queue"),
                sp("!"),
                sp("hls.audio"),
            ]),
            None => tracing::warn!("no default audio sink found, streaming video only"),
        }
    }

    let log = std::fs::File::create(dir.join("gst.log"))?;
    let mut cmd = Command::new("gst-launch-1.0");
    cmd.args(&a)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .kill_on_drop(true);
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
    let child = cmd.spawn().context("could not start gst-launch-1.0")?;
    let token = portal.token.clone();
    let mut handle = ScreenHandle {
        child,
        _portal: Box::new((portal.keep, portal.fd)),
        dir: dir.to_path_buf(),
    };

    // wait until the playlist holds a few segments so the projector can start straight away
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if !handle.running() {
            let log = std::fs::read_to_string(dir.join("gst.log")).unwrap_or_default();
            bail!("capture pipeline exited: {}", log.lines().last().unwrap_or("no output"));
        }
        if let Ok(p) = std::fs::read_to_string(dir.join("live.m3u8"))
            && p.matches(".ts").count() >= 3
        {
            return Ok((handle, token));
        }
    }
    handle.stop().await;
    bail!("capture produced no video within 20 s (check that screen sharing was allowed)")
}
