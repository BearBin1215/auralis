//! 基于 HTTP Range 的流式读取器。
//!
//! 解码库（symphonia / rodio::Decoder）需要一个 `Read + Seek` 的数据源，
//! 而在线歌曲只有一个 URL。这里用后台线程按 Range 请求持续把数据灌进内存窗口，
//! 前台按字节游标顺序读；`seek` 只是移动游标并让后台重新定位。
//!
//! 窗口策略：最多缓存 6 MiB，读过的部分只保留最近 2 MiB（够解码器回退几个包）。

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::header::RANGE;

/// 单次 Range 请求拉取的字节数。
const CHUNK: usize = 32 * 1024;
/// 内存窗口上限。
const WINDOW_MAX: usize = 6 * 1024 * 1024;
/// 游标之后保留的历史字节数。
const WINDOW_KEEP: usize = 2 * 1024 * 1024;
/// 读线程等待数据的切片时长。
const WAIT_SLICE: Duration = Duration::from_millis(50);

struct Shared {
    inner: Mutex<Buffer>,
    cv: Condvar,
}

struct Buffer {
    /// `data[0]` 对应的绝对字节偏移。
    start: u64,
    data: Vec<u8>,
    /// 文件总长度（服务器给了 Content-Range / Content-Length 时才有）。
    total: Option<u64>,
    eof: bool,
    /// 读线程要求后台跳到新位置（Some 时后台清空窗口并重下）。
    reposition: Option<u64>,
    stop: bool,
    error: Option<String>,
}

/// 顺序读取 + 可 seek 的 HTTP 数据源。
pub struct HttpReader {
    shared: Arc<Shared>,
    pos: u64,
    total: Option<u64>,
}

impl HttpReader {
    pub fn open(url: &str) -> io::Result<Self> {
        let client = build_client()?;
        let total = probe_total(&client, url)?;
        let shared = Arc::new(Shared {
            inner: Mutex::new(Buffer {
                start: 0,
                data: Vec::new(),
                total,
                eof: false,
                reposition: None,
                stop: false,
                error: None,
            }),
            cv: Condvar::new(),
        });
        spawn_downloader(client, url.to_string(), &shared);
        Ok(Self {
            shared,
            pos: 0,
            total,
        })
    }
}

impl Drop for HttpReader {
    fn drop(&mut self) {
        if let Ok(mut g) = self.shared.inner.lock() {
            g.stop = true;
            self.shared.cv.notify_all();
        }
    }
}

impl Read for HttpReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut g = self
            .shared
            .inner
            .lock()
            .map_err(|_| io::Error::other("流缓冲锁损坏"))?;
        loop {
            if g.stop {
                return Ok(0);
            }
            let end = g.start + g.data.len() as u64;
            if self.pos >= g.start && self.pos < end {
                let off = (self.pos - g.start) as usize;
                let n = out.len().min(g.data.len() - off);
                out[..n].copy_from_slice(&g.data[off..off + n]);
                self.pos += n as u64;

                // 丢掉已经离游标很远的历史数据，避免窗口无限增长。
                let consumed = (self.pos - g.start) as usize;
                if consumed > WINDOW_KEEP {
                    let drop_n = consumed.min(g.data.len());
                    g.data.drain(..drop_n);
                    g.start += drop_n as u64;
                }
                return Ok(n);
            }
            if let Some(err) = &g.error {
                return Err(io::Error::other(err.clone()));
            }
            if g.eof && self.pos >= end {
                return Ok(0);
            }
            if self.pos < g.start || self.pos > end {
                g.reposition = Some(self.pos);
                self.shared.cv.notify_all();
            }
            let (guard, _) = self
                .shared
                .cv
                .wait_timeout(g, WAIT_SLICE)
                .map_err(|_| io::Error::other("等待流数据失败"))?;
            g = guard;
        }
    }
}

impl Seek for HttpReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target: i64 = match from {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::Current(n) => self.pos as i64 + n,
            SeekFrom::End(n) => match self.total {
                Some(total) => total as i64 + n,
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "服务器未给出文件长度，无法从末尾定位",
                    ))
                }
            },
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek 目标位置为负数",
            ));
        }
        self.pos = target as u64;
        if let Ok(mut g) = self.shared.inner.lock() {
            let end = g.start + g.data.len() as u64;
            if self.pos < g.start || self.pos > end {
                g.reposition = Some(self.pos);
                self.shared.cv.notify_all();
            }
        }
        Ok(self.pos)
    }
}

fn build_client() -> io::Result<Client> {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| io::Error::other(format!("HTTP 客户端初始化失败: {e}")))
}

/// 预检一次文件总长度；顺带验证 URL 是否可用。
fn probe_total(client: &Client, url: &str) -> io::Result<Option<u64>> {
    let resp = client
        .get(url)
        .header(RANGE, "bytes=0-0")
        .send()
        .map_err(|e| io::Error::other(format!("请求音频地址失败: {e}")))?;
    let status = resp.status();
    if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        return Ok(Some(0));
    }
    if !status.is_success() {
        return Err(io::Error::other(format!("音频地址返回 HTTP {status}")));
    }
    Ok(total_from_response(&resp))
}

fn total_from_response(resp: &Response) -> Option<u64> {
    if let Some(range) = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
    {
        if let Some((_, total)) = range.rsplit_once('/') {
            if let Ok(n) = total.trim().parse::<u64>() {
                return Some(n);
            }
        }
    }
    resp.content_length()
}

/// 后台下载线程：持续把数据追加到窗口，直到读端关闭。
fn spawn_downloader(client: Client, url: String, shared: &Arc<Shared>) {
    let weak = Arc::downgrade(shared);
    let spawned = thread::Builder::new()
        .name("amp-http-stream".into())
        .spawn(move || loop {
            let Some(shared) = weak.upgrade() else {
                return;
            };

            let mut g = match shared.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if g.stop {
                return;
            }
            if let Some(target) = g.reposition.take() {
                g.data.clear();
                g.start = target;
                g.eof = false;
                g.error = None;
                shared.cv.notify_all();
                continue;
            }
            if g.eof || g.data.len() >= WINDOW_MAX {
                // 窗口满了或已到末尾：等读端消费 / 新的定位请求，再转一圈看状态。
                let _ = shared.cv.wait_timeout(g, Duration::from_millis(200));
                continue;
            }
            let fetch_at = g.start + g.data.len() as u64;
            drop(g);

            match fetch_range(&client, &url, fetch_at, CHUNK) {
                Ok((bytes, total, eof)) => {
                    let Ok(mut g) = shared.inner.lock() else {
                        return;
                    };
                    if g.stop || g.reposition.is_some() || g.start + g.data.len() as u64 != fetch_at
                    {
                        // 期间被要求重定位，这批数据丢弃。
                        continue;
                    }
                    g.data.extend_from_slice(&bytes);
                    if g.total.is_none() {
                        g.total = total;
                    }
                    if eof {
                        g.eof = true;
                    }
                    shared.cv.notify_all();
                }
                Err(err) => {
                    if let Ok(mut g) = shared.inner.lock() {
                        g.error = Some(err.to_string());
                        g.eof = true;
                    }
                    shared.cv.notify_all();
                    return;
                }
            }
        });

    if let Err(err) = spawned {
        // 线程起不来时把错误塞进窗口，读端会立刻拿到。
        if let Ok(mut g) = shared.inner.lock() {
            g.error = Some(format!("下载线程启动失败: {err}"));
            g.eof = true;
        }
        shared.cv.notify_all();
    }
}

/// 拉取 `[start, start + want)` 区间的数据；返回 (数据, 总长度, 是否读到末尾)。
fn fetch_range(
    client: &Client,
    url: &str,
    start: u64,
    want: usize,
) -> io::Result<(Vec<u8>, Option<u64>, bool)> {
    let end = start.saturating_add(want as u64).saturating_sub(1);
    let mut resp = client
        .get(url)
        .header(RANGE, format!("bytes={start}-{end}"))
        .send()
        .map_err(|e| io::Error::other(format!("拉取音频数据失败: {e}")))?;

    let status = resp.status();
    if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        return Ok((Vec::new(), None, true));
    }
    if !status.is_success() {
        return Err(io::Error::other(format!("拉取音频数据返回 HTTP {status}")));
    }

    let partial = status == reqwest::StatusCode::PARTIAL_CONTENT;
    let total = total_from_response(&resp);

    // 服务器忽略了 Range（200）：先把游标之前的字节丢掉。
    if !partial && start > 0 {
        let mut skip = start;
        let mut scratch = vec![0u8; 64 * 1024];
        while skip > 0 {
            let want_n = scratch.len().min(skip as usize);
            let n = read_some(&mut resp, &mut scratch[..want_n])?;
            if n == 0 {
                return Ok((Vec::new(), total, true));
            }
            skip -= n as u64;
        }
    }

    let mut buf = vec![0u8; want];
    let mut filled = 0;
    while filled < want {
        let n = read_some(&mut resp, &mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    let eof = filled < want;
    Ok((buf, total, eof))
}

fn read_some(resp: &mut Response, out: &mut [u8]) -> io::Result<usize> {
    loop {
        match resp.read(out) {
            Ok(n) => return Ok(n),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(io::Error::other(format!("读取音频数据失败: {err}"))),
        }
    }
}
