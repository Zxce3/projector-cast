//! Minimal AirPlay (v1 video) sender session.
//!
//! Recipe verified against the Gimbal 5 projector (see spike/FINDINGS.md):
//! keep an event channel (`POST /reverse`) open, `POST /play` on a second connection
//! with the same session id, then keep both connections alive for the whole playback.

use anyhow::{Context, Result, bail};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::timeout;

pub const PORT: u16 = 7000;
const IO_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PlaybackInfo {
    pub duration: f64,
    pub position: f64,
    pub rate: f64,
    pub ready: bool,
}

pub struct Session {
    sid: String,
    ctl: Mutex<TcpStream>,
    alive: Arc<AtomicBool>,
    ev_task: tokio::task::JoinHandle<()>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.ev_task.abort();
    }
}

fn new_sid() -> String {
    let mut b = [0u8; 16];
    // /dev/urandom is always present on Linux; fall back to time if not
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut b);
    } else {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        b.copy_from_slice(&t.to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: Vec<String> = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        h[0..4].concat(),
        h[4..6].concat(),
        h[6..8].concat(),
        h[8..10].concat(),
        h[10..16].concat()
    )
}

async fn read_head(s: &mut TcpStream) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        if let Some(p) = find(&buf, b"\r\n\r\n") {
            let rest = buf.split_off(p + 4);
            return Ok((buf, rest));
        }
        let n = s.read(&mut tmp).await?;
        if n == 0 {
            bail!("connection closed by receiver");
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 1 << 20 {
            bail!("header too large");
        }
    }
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

fn content_length(head: &str) -> usize {
    head.lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse().ok()
            } else {
                None
            }
        })
        .unwrap_or(0)
}

async fn read_body(s: &mut TcpStream, head: &str, mut body: Vec<u8>) -> Result<Vec<u8>> {
    let want = content_length(head);
    let mut tmp = [0u8; 4096];
    while body.len() < want {
        let n = s.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(want);
    Ok(body)
}

impl Session {
    pub async fn connect(host: &str) -> Result<Arc<Session>> {
        let sid = new_sid();
        let addr = format!("{host}:{PORT}");

        // 1. event channel
        let mut ev = timeout(IO_TIMEOUT, TcpStream::connect(&addr))
            .await
            .context("timed out connecting to receiver")?
            .with_context(|| format!("cannot connect to {addr}"))?;
        ev.set_nodelay(true).ok();
        let req = format!(
            "POST /reverse HTTP/1.1\r\nUpgrade: PTTH/1.0\r\nConnection: Upgrade\r\nX-Apple-Purpose: event\r\nContent-Length: 0\r\nUser-Agent: MediaControl/1.0\r\nX-Apple-Session-ID: {sid}\r\n\r\n"
        );
        ev.write_all(req.as_bytes()).await?;
        let (head, _rest) = timeout(IO_TIMEOUT, read_head(&mut ev)).await??;
        let head = String::from_utf8_lossy(&head).to_string();
        if !head.starts_with("HTTP/1.1 101") {
            bail!(
                "receiver refused the event channel: {}",
                head.lines().next().unwrap_or("")
            );
        }

        // 2. control connection
        let ctl = timeout(IO_TIMEOUT, TcpStream::connect(&addr)).await??;
        ctl.set_nodelay(true).ok();

        let alive = Arc::new(AtomicBool::new(true));
        let alive2 = alive.clone();
        let ev_task = tokio::spawn(async move {
            let mut ev = ev;
            loop {
                match read_head(&mut ev).await {
                    Ok((head, rest)) => {
                        let head = String::from_utf8_lossy(&head).to_string();
                        let body = read_body(&mut ev, &head, rest).await.unwrap_or_default();
                        if let Ok(v) = plist::Value::from_reader(std::io::Cursor::new(&body)) {
                            tracing::debug!("event body: {v:?}");
                        }
                        tracing::debug!("event: {}", head.lines().next().unwrap_or(""));
                        // acknowledge so the receiver keeps the channel healthy
                        if ev
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        tracing::debug!("event channel closed: {e}");
                        break;
                    }
                }
            }
            alive2.store(false, Ordering::SeqCst);
        });

        Ok(Arc::new(Session {
            sid,
            ctl: Mutex::new(ctl),
            alive,
            ev_task,
        }))
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn req(&self, method: &str, path: &str, ctype: Option<&str>, body: &[u8]) -> Result<(u16, Vec<u8>)> {
        let mut s = self.ctl.lock().await;
        let mut r = format!(
            "{method} {path} HTTP/1.1\r\nUser-Agent: MediaControl/1.0\r\nX-Apple-Session-ID: {}\r\nContent-Length: {}\r\n",
            self.sid,
            body.len()
        );
        if let Some(c) = ctype {
            r.push_str(&format!("Content-Type: {c}\r\n"));
        }
        r.push_str("\r\n");
        let io = async {
            s.write_all(r.as_bytes()).await?;
            s.write_all(body).await?;
            let (head, rest) = read_head(&mut s).await?;
            let head = String::from_utf8_lossy(&head).to_string();
            let code: u16 = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
            let body = read_body(&mut s, &head, rest).await?;
            Ok::<_, anyhow::Error>((code, body))
        };
        match timeout(IO_TIMEOUT, io).await {
            Ok(r) => r,
            Err(_) => {
                self.alive.store(false, Ordering::SeqCst);
                bail!("receiver did not answer {method} {path}")
            }
        }
    }

    /// Start playing a URL. `start` is a fraction 0.0..1.0 as AirPlay defines it.
    pub async fn play(&self, url: &str, start: f64) -> Result<()> {
        let body = format!("Content-Location: {url}\r\nStart-Position: {start}\r\n");
        let (code, _) = self
            .req("POST", "/play", Some("text/parameters"), body.as_bytes())
            .await?;
        if code != 200 {
            bail!("receiver rejected /play with HTTP {code}");
        }
        Ok(())
    }

    pub async fn set_rate(&self, rate: f64) -> Result<()> {
        let (code, _) = self.req("POST", &format!("/rate?value={rate:.6}"), None, b"").await?;
        if code != 200 {
            bail!("rate rejected with HTTP {code}");
        }
        Ok(())
    }

    pub async fn scrub(&self, seconds: f64) -> Result<()> {
        let (code, _) = self
            .req("POST", &format!("/scrub?position={seconds:.3}"), None, b"")
            .await?;
        if code != 200 {
            bail!("scrub rejected with HTTP {code}");
        }
        Ok(())
    }

    pub async fn playback_info(&self) -> Result<PlaybackInfo> {
        let (code, body) = self.req("GET", "/playback-info", None, b"").await?;
        if code != 200 {
            bail!("playback-info HTTP {code}");
        }
        let v = plist::Value::from_reader(std::io::Cursor::new(&body)).context("bad playback-info plist")?;
        let d = v.as_dictionary().context("playback-info is not a dictionary")?;
        let num = |k: &str| -> f64 {
            d.get(k)
                .and_then(|x| x.as_real().or_else(|| x.as_signed_integer().map(|i| i as f64)))
                .unwrap_or(0.0)
        };
        Ok(PlaybackInfo {
            duration: num("duration"),
            position: num("position"),
            rate: num("rate"),
            ready: d.get("readyToPlay").and_then(|x| x.as_boolean()).unwrap_or(false),
        })
    }

    pub async fn stop(&self) -> Result<()> {
        let _ = self.req("POST", "/stop", None, b"").await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_looks_like_uuid_v4() {
        let id = new_sid();
        assert_eq!(id.len(), 36);
        let p: Vec<&str> = id.split('-').collect();
        assert_eq!(p.iter().map(|x| x.len()).collect::<Vec<_>>(), vec![8, 4, 4, 4, 12]);
        assert!(p[2].starts_with('4'));
        assert!("89ab".contains(p[3].chars().next().unwrap()));
    }

    #[test]
    fn content_length_is_case_insensitive() {
        assert_eq!(content_length("HTTP/1.1 200 OK\r\ncontent-LENGTH: 42\r\n"), 42);
        assert_eq!(content_length("HTTP/1.1 200 OK\r\n"), 0);
    }

    #[test]
    fn find_locates_header_end() {
        assert_eq!(find(b"abc\r\n\r\nxyz", b"\r\n\r\n"), Some(3));
        assert_eq!(find(b"abc", b"\r\n\r\n"), None);
    }
}
