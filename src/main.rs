mod airplay;
mod app;
mod discover;
mod imagefx;
mod screen;
mod web;

use anyhow::{Result, bail};
use app::App;
use clap::{Parser, Subcommand};
use imagefx::ImageSettings;
use screen::ScreenSettings;
use std::time::Duration;

/// Cast video, images and your live screen to an AirPlay projector.
#[derive(Parser)]
#[command(name = "pcast", version)]
struct Cli {
    /// receiver IP address or part of its name (remembered for next time)
    #[arg(short, long, global = true)]
    device: Option<String>,
    /// port of the local control API / web remote (media is served on port+1)
    #[arg(long, global = true, default_value_t = 8780)]
    port: u16,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// list AirPlay receivers on the network
    Discover,
    /// run the web remote and wait for commands
    Serve,
    /// play a video file or URL
    Play {
        src: String,
        /// start again when it ends
        #[arg(long = "loop")]
        looping: bool,
        /// send the file as is, even if the projector may not support it
        #[arg(long)]
        no_transcode: bool,
    },
    /// show an image, with tracing helpers
    Image {
        src: String,
        #[arg(long)]
        flip_h: bool,
        #[arg(long)]
        flip_v: bool,
        /// 0, 90, 180 or 270
        #[arg(long, default_value_t = 0)]
        rotate: u32,
        #[arg(long)]
        gray: bool,
        #[arg(long)]
        invert: bool,
        #[arg(long, default_value_t = 1.0)]
        contrast: f32,
        #[arg(long, default_value_t = 0.0)]
        brightness: f32,
        /// black/white cut-off 1..254
        #[arg(long)]
        threshold: Option<u8>,
        /// outline only (white lines on black)
        #[arg(long)]
        edges: bool,
        /// grid spacing in pixels
        #[arg(long)]
        grid: Option<u32>,
        #[arg(long, default_value_t = 1.0)]
        zoom: f32,
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        pan_x: f32,
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        pan_y: f32,
        /// fill the whole frame (crop) instead of letterboxing
        #[arg(long)]
        fill: bool,
        #[arg(long)]
        white_bg: bool,
        /// shortcut: gray + outline + contrast 1.2
        #[arg(long)]
        trace: bool,
    },
    /// mirror your screen live (your desktop asks what to share)
    Screen {
        #[arg(long, default_value = "1280x720")]
        size: String,
        #[arg(long, default_value_t = 30)]
        fps: u32,
        /// kbit/s
        #[arg(long, default_value_t = 3500)]
        bitrate: u32,
        /// also send system sound
        #[arg(long)]
        audio: bool,
        /// hardware (VA-API) H.264 encoding
        #[arg(long)]
        vaapi: bool,
        /// HLS segment length in seconds; shorter means less delay
        #[arg(long, default_value_t = 0.5)]
        segment: f32,
        /// ignore the saved share and choose what to share again
        #[arg(long)]
        pick: bool,
    },
    Pause,
    Resume,
    Stop,
    /// jump to a position in seconds
    Seek {
        seconds: f64,
    },
    /// show what is playing
    Status,
}

enum Action {
    None,
    Play(String, bool, bool),
    Image(ImageSettings),
    Screen(ScreenSettings),
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "pcast=info".into()))
        .with_target(false)
        .init();
    let cli = Cli::parse();
    let port = cli.port;
    let dev = cli.device.clone();

    match cli.cmd {
        Cmd::Discover => {
            let devs = discover::discover(Duration::from_secs(4)).await?;
            if devs.is_empty() {
                println!("no AirPlay receivers found");
            }
            for d in devs {
                println!("{:<24} {:<16} {}", d.name, d.host, d.model);
            }
            Ok(())
        }
        Cmd::Serve => run(port, dev, Action::None).await,
        Cmd::Play {
            src,
            looping,
            no_transcode,
        } => run(port, dev, Action::Play(src, looping, !no_transcode)).await,
        Cmd::Image {
            src,
            flip_h,
            flip_v,
            rotate,
            gray,
            invert,
            contrast,
            brightness,
            threshold,
            edges,
            grid,
            zoom,
            pan_x,
            pan_y,
            fill,
            white_bg,
            trace,
        } => {
            let mut s = ImageSettings {
                src,
                flip_h,
                flip_v,
                rotate,
                gray,
                invert,
                contrast,
                brightness,
                threshold,
                edges,
                grid,
                zoom,
                pan_x,
                pan_y,
                fill,
                white_bg,
                ..Default::default()
            };
            if trace {
                s.gray = true;
                s.edges = true;
                if (s.contrast - 1.0).abs() < 0.001 {
                    s.contrast = 1.2;
                }
            }
            run(port, dev, Action::Image(s)).await
        }
        Cmd::Screen {
            size,
            fps,
            bitrate,
            audio,
            vaapi,
            segment,
            pick,
        } => {
            run(
                port,
                dev,
                Action::Screen(ScreenSettings {
                    size,
                    fps,
                    bitrate,
                    audio,
                    vaapi,
                    segment,
                    pick,
                }),
            )
            .await
        }
        Cmd::Pause => simple(port, "pause", "{}").await,
        Cmd::Resume => simple(port, "resume", "{}").await,
        Cmd::Stop => simple(port, "stop", "{}").await,
        Cmd::Seek { seconds } => simple(port, "seek", &format!("{{\"seconds\":{seconds}}}")).await,
        Cmd::Status => {
            let (code, body) = web::ctl(port, "GET", "/api/status", None).await.map_err(|_| {
                anyhow::anyhow!("pcast is not running; start something with `pcast play|image|screen|serve`")
            })?;
            if code != 200 {
                bail!("status failed: {body}");
            }
            println!("{body}");
            Ok(())
        }
    }
}

async fn running(port: u16) -> bool {
    matches!(web::ctl(port, "GET", "/api/health", None).await, Ok((200, b)) if b.trim() == "pcast")
}

async fn simple(port: u16, path: &str, body: &str) -> Result<()> {
    if !running(port).await {
        bail!("pcast is not running on port {port}");
    }
    let (code, b) = web::ctl(port, "POST", &format!("/api/{path}"), Some(body)).await?;
    if code != 200 {
        bail!("{b}");
    }
    println!("ok");
    Ok(())
}

async fn run(port: u16, dev: Option<String>, action: Action) -> Result<()> {
    // already running? hand the action over
    if running(port).await {
        if let Some(d) = &dev {
            let (_c, _b) = web::ctl(
                port,
                "POST",
                "/api/device",
                Some(&serde_json::json!({ "host": d }).to_string()),
            )
            .await?;
        }
        let (path, body) = match &action {
            Action::None => bail!("pcast is already running at http://127.0.0.1:{port}/"),
            Action::Play(s, l, t) => ("play", serde_json::json!({ "src": s, "loop": l, "transcode": t })),
            Action::Image(s) => ("image", serde_json::to_value(s)?),
            Action::Screen(s) => ("screen", serde_json::to_value(s)?),
        };
        let (code, b) = web::ctl(port, "POST", &format!("/api/{path}"), Some(&body.to_string())).await?;
        if code != 200 {
            bail!("{b}");
        }
        println!("sent to the running pcast");
        return Ok(());
    }

    let app = App::new(port + 1)?;
    tokio::spawn({
        let a = app.clone();
        async move {
            if let Err(e) = web::serve_media(a).await {
                eprintln!("media server stopped: {e:#}");
            }
        }
    });
    tokio::spawn({
        let a = app.clone();
        async move {
            if let Err(e) = web::serve_control(a, port).await {
                eprintln!("control server stopped: {e:#}");
            }
        }
    });

    match &dev {
        Some(d) => app.pick_device(Some(d)).await?,
        None => {
            if app.device_host().is_none()
                && let Err(e) = app.pick_device(None).await
            {
                eprintln!("note: {e:#}");
            }
        }
    }
    println!("web remote: http://127.0.0.1:{port}/   (Ctrl+C stops playback and quits)");

    let r = match action {
        Action::None => Ok(()),
        Action::Play(s, l, t) => app.play(&s, l, t).await,
        Action::Image(s) => app.show_image(s).await,
        Action::Screen(s) => app.start_screen(s).await,
    };
    if let Err(e) = r {
        eprintln!("error: {e:#}");
    }

    let mut last = String::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = tick.tick() => {
                let s = app.status();
                let line = format!("{} · {}{}", s.mode, s.state, if s.message.is_empty() { String::new() } else { format!(" · {}", s.message) });
                if line != last { println!("{line}"); last = line; }
            }
        }
    }
    println!("stopping…");
    app.shutdown().await;
    Ok(())
}
