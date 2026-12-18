//! Turn a still image into a long, tiny, looping video the projector can play,
//! with tracing helpers (flip, rotate, edges, threshold, grid, zoom).

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::process::Command;

fn d_contrast() -> f32 {
    1.0
}
fn d_zoom() -> f32 {
    1.0
}
fn d_w() -> u32 {
    1920
}
fn d_h() -> u32 {
    1080
}
fn d_dur() -> u32 {
    1200
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageSettings {
    pub src: String,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
    /// 0, 90, 180 or 270
    #[serde(default)]
    pub rotate: u32,
    #[serde(default)]
    pub gray: bool,
    #[serde(default)]
    pub invert: bool,
    #[serde(default = "d_contrast")]
    pub contrast: f32,
    #[serde(default)]
    pub brightness: f32,
    /// 0..255, black/white cut-off
    #[serde(default)]
    pub threshold: Option<u8>,
    /// outline only (white lines on black: best for projecting onto a canvas)
    #[serde(default)]
    pub edges: bool,
    /// grid spacing in output pixels
    #[serde(default)]
    pub grid: Option<u32>,
    #[serde(default = "d_zoom")]
    pub zoom: f32,
    /// -1..1
    #[serde(default)]
    pub pan_x: f32,
    #[serde(default)]
    pub pan_y: f32,
    /// fill the frame (crop) instead of fitting it (letterbox)
    #[serde(default)]
    pub fill: bool,
    #[serde(default)]
    pub white_bg: bool,
    #[serde(default = "d_w")]
    pub width: u32,
    #[serde(default = "d_h")]
    pub height: u32,
    /// seconds of video to render; playback is restarted automatically at the end
    #[serde(default = "d_dur")]
    pub duration: u32,
}

impl Default for ImageSettings {
    fn default() -> Self {
        serde_json::from_str("{\"src\":\"\"}").unwrap()
    }
}

pub fn filter_chain(s: &ImageSettings) -> String {
    let (w, h) = (s.width, s.height);
    // flatten transparency onto the background colour first: video has no alpha channel
    let bg = if s.white_bg { "white" } else { "black" };
    let mut f: Vec<String> = vec![format!(
        "format=rgba,split[fg][bg];[bg]drawbox=x=0:y=0:w=iw:h=ih:c={bg}:t=fill[bgc];[bgc][fg]overlay=format=auto,format=rgb24"
    )];
    match s.rotate % 360 {
        90 => f.push("transpose=1".into()),
        180 => {
            f.push("hflip".into());
            f.push("vflip".into());
        }
        270 => f.push("transpose=2".into()),
        _ => {}
    }
    if s.flip_h {
        f.push("hflip".into());
    }
    if s.flip_v {
        f.push("vflip".into());
    }
    if s.gray || s.threshold.is_some() || s.edges {
        f.push("format=gray".into());
    }
    if (s.contrast - 1.0).abs() > 0.001 || s.brightness.abs() > 0.001 {
        f.push(format!("eq=contrast={}:brightness={}", s.contrast, s.brightness));
    }
    if let Some(t) = s.threshold {
        f.push(format!("lutyuv=y='if(gte(val,{t}),255,0)'"));
    }
    if s.edges {
        f.push("edgedetect=low=0.06:high=0.2".into());
    }
    if s.invert {
        f.push("negate".into());
    }
    f.push("format=rgb24".into());
    if s.fill {
        f.push(format!(
            "scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}"
        ));
    } else {
        let col = if s.white_bg { "white" } else { "black" };
        f.push(format!(
            "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color={col}"
        ));
    }
    if s.zoom > 1.001 {
        let z = s.zoom;
        f.push(format!("scale=iw*{z}:ih*{z}"));
        f.push(format!(
            "crop={w}:{h}:'(in_w-{w})/2*(1+({px}))':'(in_h-{h})/2*(1+({py}))'",
            px = s.pan_x.clamp(-1.0, 1.0),
            py = s.pan_y.clamp(-1.0, 1.0)
        ));
    }
    if let Some(g) = s.grid.filter(|g| *g >= 8) {
        f.push(format!("drawgrid=w={g}:h={g}:t=1:c=red@0.7"));
    }
    f.push("setsar=1".into());
    f.push("format=yuv420p".into());
    f.join(",")
}

/// Animated formats are played as video (once through, then looped); everything else is a still.
pub fn is_animated(src: &str) -> bool {
    matches!(
        Path::new(src)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("gif" | "apng" | "webp")
    )
}

async fn clip_seconds(path: &Path) -> Result<f64> {
    let o = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .await
        .context("could not run ffprobe")?;
    String::from_utf8_lossy(&o.stdout)
        .trim()
        .parse::<f64>()
        .context("could not read the clip length")
}

/// Render the image to `out` (an .mp4). Returns when ffmpeg finished.
pub async fn render(s: &ImageSettings, out: &Path) -> Result<()> {
    if !Path::new(&s.src).is_file() {
        bail!("image not found: {}", s.src);
    }
    let animated = is_animated(&s.src);
    let vf = if animated {
        format!("fps=25,{}", filter_chain(s))
    } else {
        filter_chain(s)
    };
    // 1. encode a short clip (10 one-second frames, or one pass of an animation)...
    let short = out.with_extension("short.mp4");
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
    if !animated {
        cmd.args(["-loop", "1", "-framerate", "1"]);
    }
    cmd.arg("-i").arg(&s.src).args(["-vf", &vf]);
    if animated {
        cmd.args(["-r", "25", "-t", "300"]);
    } else {
        cmd.args(["-frames:v", "10", "-r", "1"]);
    }
    let st = cmd
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-profile:v",
            "high",
            "-an",
            "-movflags",
            "+faststart",
        ])
        .arg(&short)
        .output()
        .await
        .context("could not run ffmpeg")?;
    if !st.status.success() {
        bail!("ffmpeg failed: {}", String::from_utf8_lossy(&st.stderr).trim());
    }
    // 2. ...then repeat it without re-encoding up to the requested length
    let clip = if animated {
        clip_seconds(&short).await?.max(0.1)
    } else {
        10.0
    };
    let loops = ((f64::from(s.duration) / clip).ceil() as u64).max(1) - 1;
    let st = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-stream_loop",
            &loops.to_string(),
            "-i",
        ])
        .arg(&short)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(out)
        .output()
        .await
        .context("could not run ffmpeg")?;
    let _ = std::fs::remove_file(&short);
    if !st.status.success() {
        bail!("ffmpeg loop failed: {}", String::from_utf8_lossy(&st.stderr).trim());
    }
    Ok(())
}

/// Render a small PNG preview of the settings (about 1/3 of the real frame size).
pub async fn preview(s: &ImageSettings) -> Result<Vec<u8>> {
    if !Path::new(&s.src).is_file() {
        bail!("image not found: {}", s.src);
    }
    let mut p = s.clone();
    p.width = (s.width / 3).max(64) & !1;
    p.height = (s.height / 3).max(36) & !1;
    p.grid = s.grid.map(|g| (g / 3).max(8));
    let vf = filter_chain(&p);
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(&p.src)
        .args([
            "-vf",
            &vf,
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-c:v",
            "png",
            "pipe:1",
        ])
        .output()
        .await
        .context("could not run ffmpeg")?;
    if !out.status.success() || out.stdout.is_empty() {
        bail!("preview failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> ImageSettings {
        ImageSettings {
            src: "x.png".into(),
            ..Default::default()
        }
    }

    #[test]
    fn defaults_fit_with_black_padding() {
        let f = filter_chain(&base());
        assert!(f.contains("pad=1920:1080"));
        assert!(f.contains("color=black"));
        assert!(!f.contains("negate"));
        assert!(f.ends_with("format=yuv420p"));
    }

    #[test]
    fn rotate_and_flip() {
        let mut s = base();
        s.rotate = 90;
        s.flip_h = true;
        let f = filter_chain(&s);
        assert!(f.contains("transpose=1"));
        assert!(f.contains("hflip"));
    }

    #[test]
    fn trace_pipeline_order() {
        let mut s = base();
        s.edges = true;
        s.threshold = Some(100);
        s.invert = true;
        let f = filter_chain(&s);
        let gray = f.find("format=gray").unwrap();
        let thr = f.find("lutyuv").unwrap();
        let edge = f.find("edgedetect").unwrap();
        let neg = f.find("negate").unwrap();
        assert!(gray < thr && thr < edge && edge < neg);
    }

    #[test]
    fn fill_crops_instead_of_padding() {
        let mut s = base();
        s.fill = true;
        let f = filter_chain(&s);
        assert!(f.contains("crop=1920:1080"));
        assert!(!f.contains("pad="));
    }

    #[test]
    fn transparency_is_flattened_first() {
        let mut s = base();
        assert!(filter_chain(&s).starts_with("format=rgba,split"));
        assert!(filter_chain(&s).contains("drawbox=x=0:y=0:w=iw:h=ih:c=black"));
        s.white_bg = true;
        assert!(filter_chain(&s).contains("drawbox=x=0:y=0:w=iw:h=ih:c=white"));
    }

    #[test]
    fn animated_formats_are_detected() {
        assert!(is_animated("/a/b.GIF"));
        assert!(is_animated("x.webp"));
        assert!(!is_animated("x.png"));
        assert!(!is_animated("noext"));
    }

    #[test]
    fn grid_below_minimum_is_ignored() {
        let mut s = base();
        s.grid = Some(3);
        assert!(!filter_chain(&s).contains("drawgrid"));
    }

    fn have_ffmpeg() -> bool {
        std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[tokio::test]
    async fn renders_an_animated_gif_with_transparency() {
        if !have_ffmpeg() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("pcast-gif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gif = dir.join("t.gif");
        let mk = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=64x48:r=10:d=2", "-vf"])
            .arg("format=rgba,colorchannelmixer=aa=0.5,split[a][b];[a]palettegen=reserve_transparent=1[p];[b][p]paletteuse")
            .arg(&gif)
            .status()
            .unwrap();
        assert!(mk.success());
        let s = ImageSettings {
            src: gif.to_string_lossy().into(),
            duration: 20,
            width: 320,
            height: 180,
            ..Default::default()
        };
        let out = dir.join("o.mp4");
        render(&s, &out).await.unwrap();
        let len = clip_seconds(&out).await.unwrap();
        assert!((19.0..=22.0).contains(&len), "length {len}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
