//! Shared application state: which receiver, what is playing, and the watchdog that
//! keeps playback going (loop, restart on stall, reconnect after a dropped session).

use crate::airplay::{self, Session};
use crate::discover::{self, Device};
use crate::imagefx::{self, ImageSettings};
use crate::screen::{self, ScreenHandle, ScreenSettings};
use anyhow::{Context, Result, anyhow, bail};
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
    /// ffmpeg that is cutting a YouTube stream into HLS, and the folder it writes to
    yt_stream: Option<(tokio::process::Child, PathBuf)>,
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
        let s = match Session::connect(&host).await {
            Ok(s) => s,
            Err(e) => match self.find_moved(&host).await {
                Some(d) => {
                    tracing::info!("{} moved from {host} to {}", d.name, d.host);
                    let s = Session::connect(&d.host).await?;
                    self.save_moved(&host, &d.host);
                    s
                }
                None => return Err(e),
            },
        };
        inner.session = Some(s.clone());
        Ok(s)
    }

    /// Look the saved receiver up by name; DHCP may have given it a new address.
    async fn find_moved(&self, old_host: &str) -> Option<Device> {
        let name = self.cfg.lock().unwrap().device_name.clone()?;
        // picked by address only: there is no name to look for
        if name == old_host {
            return None;
        }
        tracing::info!("{name} does not answer at {old_host}, looking for it on the network");
        match discover::discover(Duration::from_secs(4)).await {
            Ok(devs) => discover::moved(devs, &name, old_host),
            Err(e) => {
                tracing::warn!("discovery failed: {e:#}");
                None
            }
        }
    }

    /// Remember the new address, unless another receiver was picked in the meantime.
    /// Unlike `set_device` this is safe to call while `inner` is locked.
    fn save_moved(&self, old_host: &str, new_host: &str) {
        let mut c = self.cfg.lock().unwrap();
        if c.device_host.as_deref() == Some(old_host) {
            c.device_host = Some(new_host.to_string());
            c.save();
        }
    }

    fn media_url(&self, rel: &str) -> Result<String> {
        let host = self.device_host().context("no receiver selected")?;
        let ip = local_ip_for(&host)?;
        Ok(format!("http://{ip}:{}/media/{rel}", self.media_port))
    }

    async fn begin(&self, rel: &str, mode: &str, looping: bool, live: bool) -> Result<()> {
        // connect first: it may correct the receiver address that media_url depends on
        let sess = self.session().await?;
        let url = self.media_url(rel)?;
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
        let (screen, yt) = {
            let mut i = self.inner.lock().await;
            i.expect_playing = false;
            (i.screen.take(), i.yt_stream.take())
        };
        if let Some(s) = screen {
            s.stop().await;
        }
        if let Some((mut child, dir)) = yt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    // ---------------------------------------------------------------- video files / URLs

    pub async fn play(&self, src: &str, looping: bool, transcode: bool) -> Result<()> {
        if is_youtube(src) {
            self.halt_sources().await;
            self.set_status(|s| {
                s.mode = "video".into();
                s.state = "starting".into();
                s.message = "downloading from YouTube".into();
            });
            match self.stream_youtube(src).await {
                Ok(rel) => return self.begin(&rel, "video", looping, false).await,
                Err(e) => tracing::warn!("YouTube streaming failed ({e:#}), downloading instead"),
            }
            self.halt_sources().await;
            self.set_status(|s| s.message = "downloading from YouTube".into());
            let file = match self.fetch_youtube(src).await {
                Ok(f) => f,
                Err(e) => {
                    self.set_status(|s| {
                        s.state = "error".into();
                        s.message = e.to_string();
                    });
                    return Err(e);
                }
            };
            let rel = self.prepare_video(&file, transcode).await?;
            return self.begin(&rel, "video", looping, false).await;
        }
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

    /// Stream a YouTube video: yt-dlp finds the stream addresses, ffmpeg copies them into HLS segments
    /// (no re-encoding, much faster than playing time), and playback starts after a few seconds.
    async fn stream_youtube(&self, url: &str) -> Result<String> {
        self.set_status(|s| s.message = "opening YouTube stream".into());
        let mut cmd = Command::new("yt-dlp");
        cmd.args([
            "--no-playlist",
            "--no-warnings",
            "-f",
            "bv*[vcodec^=avc1][height<=1080]+ba[ext=m4a]/b[ext=mp4][vcodec^=avc1]",
            "--print",
            "id",
            "--print",
            "urls",
        ]);
        if Command::new("node")
            .arg("--version")
            .output()
            .await
            .is_ok_and(|o| o.status.success())
        {
            cmd.args(["--js-runtimes", "node"]);
        }
        let o = cmd.arg(url).output().await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("yt-dlp is not installed: YouTube links need it (https://github.com/yt-dlp/yt-dlp)")
            } else {
                anyhow!("could not run yt-dlp: {e}")
            }
        })?;
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            bail!(
                "yt-dlp failed: {}",
                err.lines().last().unwrap_or("unknown error").trim()
            );
        }
        let out = String::from_utf8_lossy(&o.stdout);
        let mut lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
        let id = lines.next().context("yt-dlp printed no video id")?;
        if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            bail!("unexpected video id from yt-dlp");
        }
        let urls: Vec<&str> = lines.collect();
        if urls.is_empty() || urls.len() > 2 {
            bail!("yt-dlp gave {} stream addresses", urls.len());
        }

        let rel = format!("yt/{id}");
        let dir = self.www().join(&rel);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let mut ff = Command::new("ffmpeg");
        ff.args(["-hide_banner", "-loglevel", "error", "-y"]);
        for u in &urls {
            ff.args(["-i", u]);
        }
        if urls.len() == 2 {
            ff.args(["-map", "0:v:0", "-map", "1:a:0"]);
        }
        ff.args([
            "-c",
            "copy",
            "-f",
            "hls",
            "-hls_time",
            "4",
            "-hls_list_size",
            "0",
            "-hls_playlist_type",
            "event",
            "-hls_flags",
            "independent_segments",
            "-hls_segment_filename",
        ])
        .arg(dir.join("seg%05d.ts"))
        .arg(dir.join("index.m3u8"))
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
        let mut child = ff.spawn().context("could not run ffmpeg")?;

        // wait for the first few segments before telling the projector to start
        let playlist = dir.join("index.m3u8");
        let started = Instant::now();
        loop {
            let ready = std::fs::read_to_string(&playlist)
                .map(|t| t.matches("#EXTINF").count() >= 2)
                .unwrap_or(false);
            if ready {
                break;
            }
            if let Ok(Some(st)) = child.try_wait() {
                // a very short video can finish before two segments exist
                if st.success() && playlist.exists() {
                    break;
                }
                bail!("ffmpeg could not read the YouTube stream");
            }
            if started.elapsed() > Duration::from_secs(40) {
                let _ = child.start_kill();
                bail!("the YouTube stream did not start within 40 s");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        {
            let mut i = self.inner.lock().await;
            i.yt_stream = Some((child, dir));
        }
        Ok(format!("{rel}/index.m3u8"))
    }

    /// Download a YouTube video with yt-dlp (H.264 + AAC up to 1080p) and return the cached file.
    async fn fetch_youtube(&self, url: &str) -> Result<PathBuf> {
        let dir = self.www().join("yt");
        std::fs::create_dir_all(&dir)?;
        let mut cmd = Command::new("yt-dlp");
        cmd.args([
            "--no-playlist",
            "--no-warnings",
            "-f",
            "bv*[vcodec^=avc1][height<=1080]+ba[ext=m4a]/b[ext=mp4]/bv*[height<=1080]+ba/b",
            "--merge-output-format",
            "mp4",
            "-o",
            "%(id)s.%(ext)s",
            "--print",
            "after_move:filepath",
            "--no-simulate",
        ]);
        // YouTube needs a JavaScript runtime to list every format; use node when there is one
        if Command::new("node")
            .arg("--version")
            .output()
            .await
            .is_ok_and(|o| o.status.success())
        {
            cmd.args(["--js-runtimes", "node"]);
        }
        let o = cmd.arg(url).current_dir(&dir).output().await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("yt-dlp is not installed: YouTube links need it (https://github.com/yt-dlp/yt-dlp)")
            } else {
                anyhow!("could not run yt-dlp: {e}")
            }
        })?;
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            bail!(
                "yt-dlp failed: {}",
                err.lines().last().unwrap_or("unknown error").trim()
            );
        }
        let out = String::from_utf8_lossy(&o.stdout);
        let path = out
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .context("yt-dlp printed no file name")?;
        Ok(PathBuf::from(path.trim()))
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

/// True for youtube.com, youtu.be and their subdomains (watch, shorts, music, live links).
fn is_youtube(src: &str) -> bool {
    let Some(rest) = src.strip_prefix("https://").or_else(|| src.strip_prefix("http://")) else {
        return false;
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    host == "youtu.be" || host == "youtube.com" || host.ends_with(".youtube.com")
}

#[cfg(test)]
mod tests {
    use super::is_youtube;

    #[test]
    fn recognises_youtube_links() {
        assert!(is_youtube("https://www.youtube.com/watch?v=jNQXAC9IVRw"));
        assert!(is_youtube("https://youtu.be/jNQXAC9IVRw"));
        assert!(is_youtube("https://music.youtube.com/watch?v=x"));
        assert!(is_youtube("http://youtube.com/shorts/abc"));
    }

    #[test]
    fn ignores_other_links() {
        assert!(!is_youtube("https://example.com/video.mp4"));
        assert!(!is_youtube("https://notyoutube.com/watch"));
        assert!(!is_youtube("https://example.com/?u=youtube.com"));
        assert!(!is_youtube("/home/me/youtube.com.mp4"));
    }
}
