//! Shared application state: which receiver, what is playing, and the watchdog that
//! keeps playback going (loop, restart on stall, reconnect after a dropped session).

use crate::airplay::{self, Session};
use crate::discover::{self, Device};
use crate::imagefx::{self, ImageSettings};
use crate::screen::{self, ScreenHandle, ScreenSettings};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    pub device_host: Option<String>,
    pub device_name: Option<String>,
    pub restore_token: Option<String>,
}

impl Config {
    fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("pcast")
            .join("config.json")
    }
    pub fn load() -> Config {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, s);
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub device: Option<String>,
    /// idle | video | image | screen
    pub mode: String,
    /// idle | starting | playing | paused | buffering | ended | error
    pub state: String,
    pub position: f64,
    pub duration: f64,
    pub message: String,
    pub url: Option<String>,
}

impl Default for Status {
    fn default() -> Self {
        Status {
            device: None,
            mode: "idle".into(),
            state: "idle".into(),
            position: 0.0,
            duration: 0.0,
            message: String::new(),
            url: None,
        }
    }
}

#[derive(Default)]
struct Inner {
    session: Option<Arc<Session>>,
    screen: Option<ScreenHandle>,
    expect_playing: bool,
    paused: bool,
    looping: bool,
    live: bool,
    url: Option<String>,
    started: Option<Instant>,
    last_image: Option<ImageSettings>,
    last_screen: Option<ScreenSettings>,
}

pub struct App {
    pub workdir: PathBuf,
    pub media_port: u16,
    cfg: StdMutex<Config>,
    inner: Mutex<Inner>,
    status: StdMutex<Status>,
}

pub fn local_ip_for(host: &str) -> Result<String> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0")?;
    s.connect((host, airplay::PORT))?;
    Ok(s.local_addr()?.ip().to_string())
}

fn short_hash(s: &str) -> String {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    format!("{:08x}", h.finish() as u32)
}

impl App {
    pub fn new(media_port: u16) -> Result<Arc<App>> {
        let workdir = dirs::cache_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join("pcast");
        for sub in ["www/vid", "www/img", "www/live"] {
            std::fs::create_dir_all(workdir.join(sub))?;
        }
        let cfg = Config::load();
        let app = Arc::new(App {
            workdir,
            media_port,
            status: StdMutex::new(Status {
                device: cfg.device_name.clone().or(cfg.device_host.clone()),
                ..Default::default()
            }),
            cfg: StdMutex::new(cfg),
            inner: Mutex::new(Inner::default()),
        });
        let a = app.clone();
        tokio::spawn(async move { a.watchdog().await });
        Ok(app)
    }

    pub fn www(&self) -> PathBuf {
        self.workdir.join("www")
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    fn set_status(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap());
    }

    pub fn device_host(&self) -> Option<String> {
        self.cfg.lock().unwrap().device_host.clone()
    }

    pub async fn set_device(&self, d: &Device) {
        {
            let mut c = self.cfg.lock().unwrap();
            c.device_host = Some(d.host.clone());
            c.device_name = Some(d.name.clone());
            c.save();
        }
        self.inner.lock().await.session = None;
        self.set_status(|s| s.device = Some(d.name.clone()));
    }

    pub async fn pick_device(&self, spec: Option<&str>) -> Result<()> {
        if spec.is_none() && self.device_host().is_some() {
            return Ok(());
        }
        let d = discover::resolve(spec).await?;
        self.set_device(&d).await;
        Ok(())
    }

    async fn session(&self) -> Result<Arc<Session>> {
        let mut inner = self.inner.lock().await;
        if let Some(s) = &inner.session
            && s.alive()
        {
            return Ok(s.clone());
        }
        let host = self
            .device_host()
            .context("no receiver selected: run `pcast discover` and pass --device <ip>")?;
        let s = Session::connect(&host).await?;
        inner.session = Some(s.clone());
        Ok(s)
    }

    fn media_url(&self, rel: &str) -> Result<String> {
        let host = self.device_host().context("no receiver selected")?;
        let ip = local_ip_for(&host)?;
        Ok(format!("http://{ip}:{}/media/{rel}", self.media_port))
    }

    async fn begin(&self, rel: &str, mode: &str, looping: bool, live: bool) -> Result<()> {
        let url = self.media_url(rel)?;
        let sess = self.session().await?;
        sess.play(&url, 0.0).await?;
        {
            let mut i = self.inner.lock().await;
            i.expect_playing = true;
            i.paused = false;
            i.looping = looping;
            i.live = live;
            i.url = Some(url.clone());
            i.started = Some(Instant::now());
        }
        self.set_status(|s| {
            s.mode = mode.into();
            s.state = "starting".into();
            s.position = 0.0;
            s.duration = 0.0;
            s.message.clear();
            s.url = Some(url);
        });
        Ok(())
    }

    async fn halt_sources(&self) {
        let screen = {
            let mut i = self.inner.lock().await;
            i.expect_playing = false;
            i.screen.take()
        };
        if let Some(s) = screen {
            s.stop().await;
        }
    }

    // ---------------------------------------------------------------- video files / URLs

    pub async fn play(&self, src: &str, looping: bool, transcode: bool) -> Result<()> {
        if src.starts_with("http://") || src.starts_with("https://") {
            self.halt_sources().await;
            let sess = self.session().await?;
            sess.play(src, 0.0).await?;
            let mut i = self.inner.lock().await;
            i.expect_playing = true;
            i.paused = false;
            i.looping = looping;
            i.live = false;
            i.url = Some(src.to_string());
            i.started = Some(Instant::now());
            drop(i);
            self.set_status(|s| {
                s.mode = "video".into();
                s.state = "starting".into();
                s.url = Some(src.to_string());
            });
            return Ok(());
        }
        let path = std::fs::canonicalize(src).with_context(|| format!("file not found: {src}"))?;
        self.halt_sources().await;
        self.set_status(|s| {
            s.state = "starting".into();
            s.message = "preparing video".into();
        });
        let rel = self.prepare_video(&path, transcode).await?;
        self.begin(&rel, "video", looping, false).await
    }

    /// Link (or transcode) a local file into the served directory. Returns the path under /media.
    async fn prepare_video(&self, path: &Path, transcode: bool) -> Result<String> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        let hash = short_hash(&path.to_string_lossy());
        let probe = |sel: &str| {
            let path = path.to_path_buf();
            let sel = sel.to_string();
            async move {
                Command::new("ffprobe")
                    .args([
                        "-v",
                        "error",
                        "-select_streams",
                        &sel,
                        "-show_entries",
                        "stream=codec_name",
                        "-of",
                        "csv=p=0",
                    ])
                    .arg(&path)
                    .output()
                    .await
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_default()
            }
        };
        let v = probe("v:0").await;
        let a = probe("a:0").await;
        let compatible = (ext == "mp4" || ext == "m4v") && v == "h264" && (a.is_empty() || a == "aac");
        if compatible || !transcode {
            let name = format!("{hash}.{}", if ext.is_empty() { "mp4" } else { &ext });
            let link = self.www().join("vid").join(&name);
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(path, &link)?;
            return Ok(format!("vid/{name}"));
        }
        let name = format!("{hash}.mp4");
        let out = self.www().join("vid").join(&name);
        if !out.exists() {
            self.set_status(|s| s.message = "converting video to H.264/AAC".into());
            let r = Command::new("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
                .arg(path)
                .args([
                    "-vf",
                    "scale='min(1920,iw)':-2,format=yuv420p",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-crf",
                    "22",
                    "-profile:v",
                    "high",
                    "-level",
                    "4.1",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "160k",
                    "-movflags",
                    "+faststart",
                ])
                .arg(&out)
                .output()
                .await
                .context("could not run ffmpeg")?;
            if !r.status.success() {
                let _ = std::fs::remove_file(&out);
                bail!("conversion failed: {}", String::from_utf8_lossy(&r.stderr).trim());
            }
        }
        Ok(format!("vid/{name}"))
    }

    // ---------------------------------------------------------------- stills

    pub async fn show_image(&self, st: ImageSettings) -> Result<()> {
        let src = std::fs::canonicalize(&st.src).with_context(|| format!("image not found: {}", st.src))?;
        let mut st = st;
        st.src = src.to_string_lossy().to_string();
        self.halt_sources().await;
        self.set_status(|s| {
            s.state = "starting".into();
            s.message = "rendering image".into();
        });
        let name = format!("{}.mp4", short_hash(&format!("{:?}", st)));
        let out = self.www().join("img").join(&name);
        if !out.exists() {
            imagefx::render(&st, &out).await?;
        }
        self.inner.lock().await.last_image = Some(st);
        self.begin(&format!("img/{name}"), "image", true, false).await
    }

    pub async fn last_image(&self) -> Option<ImageSettings> {
        self.inner.lock().await.last_image.clone()
    }

    // ---------------------------------------------------------------- live screen

    pub async fn start_screen(&self, st: ScreenSettings) -> Result<()> {
        self.halt_sources().await;
        // stop whatever the projector is playing so the picker dialog isn't racing it
        if let Ok(s) = self.session().await {
            let _ = s.stop().await;
        }
        self.set_status(|s| {
            s.mode = "screen".into();
            s.state = "starting".into();
            s.message = "choose what to share in the dialog on your laptop".into();
        });
        let dir = self.www().join("live");
        let token = if st.pick {
            None
        } else {
            self.cfg.lock().unwrap().restore_token.clone()
        };
        let (handle, new_token) = match screen::start(&st, &dir, token).await {
            Ok(r) => r,
            Err(e) => {
                self.set_status(|s| {
                    s.state = "error".into();
                    s.message = e.to_string();
                });
                return Err(e);
            }
        };
        if new_token.is_some() {
            let mut c = self.cfg.lock().unwrap();
            c.restore_token = new_token;
            c.save();
        }
        {
            let mut i = self.inner.lock().await;
            i.screen = Some(handle);
            // a restart by the watchdog must reuse the new share, not ask again
            i.last_screen = Some(ScreenSettings { pick: false, ..st });
        }
        self.begin("live/live.m3u8", "screen", false, true).await
    }

    // ---------------------------------------------------------------- transport

    pub async fn pause(&self) -> Result<()> {
        let s = self.session().await?;
        s.set_rate(0.0).await?;
        self.inner.lock().await.paused = true;
        self.set_status(|s| s.state = "paused".into());
        Ok(())
    }

    pub async fn resume(&self) -> Result<()> {
        let s = self.session().await?;
        s.set_rate(1.0).await?;
        self.inner.lock().await.paused = false;
        self.set_status(|s| s.state = "playing".into());
        Ok(())
    }

    pub async fn seek(&self, seconds: f64) -> Result<()> {
        let s = self.session().await?;
        s.scrub(seconds).await
    }

    pub async fn stop(&self) -> Result<()> {
        self.halt_sources().await;
        let sess = self.inner.lock().await.session.clone();
        if let Some(s) = sess {
            let _ = s.stop().await;
        }
        self.set_status(|s| {
            s.mode = "idle".into();
            s.state = "idle".into();
            s.position = 0.0;
            s.duration = 0.0;
            s.message.clear();
            s.url = None;
        });
        Ok(())
    }

    // ---------------------------------------------------------------- watchdog

    async fn replay(&self, why: &str) {
        let (url, sess) = {
            let i = self.inner.lock().await;
            (i.url.clone(), i.session.clone())
        };
        let Some(url) = url else { return };
        tracing::info!("restarting playback ({why})");
        let sess = match sess {
            Some(s) if s.alive() => s,
            _ => match self.session().await {
                Ok(s) => s,
                Err(e) => {
                    self.set_status(|s| {
                        s.state = "error".into();
                        s.message = format!("cannot reach projector: {e}");
                    });
                    return;
                }
            },
        };
        match sess.play(&url, 0.0).await {
            Ok(()) => {
                let mut i = self.inner.lock().await;
                i.started = Some(Instant::now());
                i.paused = false;
            }
            Err(e) => self.set_status(|s| {
                s.state = "error".into();
                s.message = format!("restart failed: {e}");
            }),
        }
    }

    async fn watchdog(self: Arc<Self>) {
        let mut stall = 0u32;
        let mut fails = 0u32;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (sess, expect, paused, looping, live, since) = {
                let mut i = self.inner.lock().await;
                // capture process died: restart it
                let dead = i.screen.as_mut().map(|s| !s.running()).unwrap_or(false);
                if dead && i.expect_playing {
                    tracing::warn!("screen capture process exited");
                    drop(i);
                    self.set_status(|s| {
                        s.state = "error".into();
                        s.message = "screen capture stopped; press Screen to start again".into();
                    });
                    self.halt_sources().await;
                    continue;
                }
                (
                    i.session.clone(),
                    i.expect_playing,
                    i.paused,
                    i.looping,
                    i.live,
                    i.started.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0),
                )
            };
            let Some(sess) = sess else { continue };
            if !expect {
                continue;
            }
            match sess.playback_info().await {
                Ok(info) => {
                    fails = 0;
                    let state = if paused {
                        "paused"
                    } else if info.rate > 0.0 {
                        "playing"
                    } else {
                        "buffering"
                    };
                    self.set_status(|s| {
                        s.state = state.into();
                        s.position = info.position;
                        s.duration = info.duration;
                    });
                    if !paused && info.rate == 0.0 && since > 12.0 {
                        stall += 1;
                    } else {
                        stall = 0;
                    }
                    let ended = !live && info.duration > 1.0 && info.position >= info.duration - 0.6;
                    if (ended && looping) || stall >= 6 {
                        stall = 0;
                        self.replay(if ended { "loop" } else { "stalled" }).await;
                    } else if ended {
                        self.inner.lock().await.expect_playing = false;
                        self.set_status(|s| s.state = "ended".into());
                    }
                }
                Err(_) => {
                    fails += 1;
                    if fails >= 3 {
                        fails = 0;
                        self.inner.lock().await.session = None;
                        self.replay("session lost").await;
                    }
                }
            }
        }
    }

    pub async fn shutdown(&self) {
        let _ = self.stop().await;
    }
}
