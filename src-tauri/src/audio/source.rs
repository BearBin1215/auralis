//! 音频数据源：把「在线 HTTP 流」与「本地文件」统一成解码器可用的 `Read + Seek` 源。
//!
//! 为什么需要这一层：rodio / symphonia 的解码器只认 `Read + Seek`，而渲染层传进来的
//! 地址有两种来源——在线歌曲是 http(s) 流，本地曲库与已下载歌曲是本地路径
//! （渲染层拼成 `local:///<绝对路径>` 或 `file:///…`，也可能是裸 Windows 路径）。
//! 这里把「地址形态识别」写成纯函数（方便单测穷举各种 URL 写法），再用枚举把两种
//! 数据源包起来，上层的解码/EQ/速率链路完全不用区分来源。
//!
//! HTTP 流的行为不在这里改动：仍然是原来的 `HttpReader`（Range 窗口 + 后台线程）。

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rodio::Decoder;
use tauri::AppHandle;

use super::http_stream::HttpReader;
use crate::media::cache;

/// 本地文件的读缓冲大小。symphonia 按「包」读取，64 KiB 能把系统调用次数压得很低，
/// 又不会像整文件读入那样占内存（无损曲目动辄几十上百 MiB）。
const FILE_BUFFER: usize = 64 * 1024;

/// 识别出来的数据源种类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceSpec {
    /// http(s) 地址，原样交给 `HttpReader`。
    Http(String),
    /// 本地文件。
    ///
    /// `path` 是 URL 百分号解码后的路径（渲染层可能把空格/中文编码成 `%20` 这类形态），
    /// `raw` 是解码前的原样路径：真实文件名里就带 `%` 时解码结果会指向不存在的文件，
    /// 打开时再用 `raw` 兜底，两种写法都不会误伤。
    Local { path: PathBuf, raw: PathBuf },
}

/// 判断地址属于哪一类数据源；不支持的协议返回错误字符串（渲染层会把它显示出来）。
///
/// 这里只做「形态识别」，不检查文件是否存在——存在性属于打开阶段的职责，
/// 这样单测可以不碰文件系统就覆盖全部 URL 形态。
pub fn classify_source(raw_address: &str) -> Result<SourceSpec, String> {
    // 地址前后的空白不算内容（Windows 文件名本身也不会以空格结尾）。
    let input = raw_address.trim();
    if input.is_empty() {
        return Err("音频地址为空".into());
    }

    // 在线流：交给 HttpReader 的仍是去空白后的原始地址，scheme 大小写不影响 reqwest。
    if strip_prefix_ic(input, "http://").is_some() || strip_prefix_ic(input, "https://").is_some() {
        return Ok(SourceSpec::Http(input.to_string()));
    }

    if let Some(tail) = strip_prefix_ic(input, "local://") {
        let (path, raw) = url_tail_to_local(tail)?;
        return Ok(SourceSpec::Local { path, raw });
    }
    if let Some(tail) = strip_prefix_ic(input, "file://") {
        let (path, raw) = url_tail_to_local(tail)?;
        return Ok(SourceSpec::Local { path, raw });
    }

    // 盘符路径必须在「协议名」判断之前：否则 `C:\x.mp3` 里的 `C:` 会被当成 scheme。
    // 单字母 + 冒号只可能是盘符，真实协议名都至少两个字符。
    if is_windows_drive_path(input) || input.starts_with("\\\\") {
        return Ok(SourceSpec::Local {
            path: PathBuf::from(input),
            raw: PathBuf::from(input),
        });
    }

    // 其余带 `xxx:` 头的形状一律视为不认识的协议，明确报错而不是去当文件找
    //（`data:` 音频、`blob:`、`ftp:` 等都不在支持范围内）。
    if looks_like_scheme(input) {
        let scheme = input.split_once(':').map(|(head, _)| head).unwrap_or(input);
        return Err(format!("不支持的音频地址类型: {scheme}:"));
    }

    // 没有协议头：按（相对或绝对）本地路径处理，裸 Windows 路径走到这里之前的盘符分支。
    Ok(SourceSpec::Local {
        path: PathBuf::from(input),
        raw: PathBuf::from(input),
    })
}

/// 忽略 ASCII 大小写地剥掉前缀。
fn strip_prefix_ic<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let head = input.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        input.get(prefix.len()..)
    } else {
        None
    }
}

/// 是否是 Windows 盘符路径（`C:` / `C:\` / `C:/`）。单字母加冒号不可能是协议名。
fn is_windows_drive_path(input: &str) -> bool {
    let bytes = input.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// 是否长得像「协议名:」开头（协议名规则：字母开头，后续字母/数字/`+`/`-`/`.`）。
fn looks_like_scheme(input: &str) -> bool {
    let Some((scheme, _)) = input.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// 把 `local://` / `file://` 后面的尾巴转成本地路径（优先解码后的版本 + 原样兜底）。
fn url_tail_to_local(tail: &str) -> Result<(PathBuf, PathBuf), String> {
    let mut rest = tail;
    // 标准写法 `file:///C:/x.mp3` 里的主机段为空、路径以 `/` 开头；这个 `/` 表示
    // 「根」，不是 Windows 路径的一部分。只有紧跟盘符时才剥掉，Posix 绝对路径保留。
    // 盘符被百分号编码（`D%3A...`，encodeURIComponent 会把冒号也编码）时同样要剥，
    // 否则前导 `/` 会留在路径里，文件必然打不开。
    let without_slashes = rest.trim_start_matches('/');
    if is_windows_drive_path(without_slashes) || is_encoded_drive_path(without_slashes) {
        rest = without_slashes;
    }

    if rest.is_empty() || rest.chars().all(|c| c == '/' || c == '\\') {
        return Err("本地音频地址缺少文件路径".into());
    }

    let raw = PathBuf::from(rest);
    // 渲染层实际传的是 `local:///` + 原始文件路径（未编码），也可能按标准 URL 编码。
    // 解码失败说明路径里本来就有 `%` 之类字符，按原样使用。
    let path = match urlencoding::decode(rest) {
        Ok(decoded) => PathBuf::from(decoded.into_owned()),
        Err(_) => raw.clone(),
    };
    Ok((path, raw))
}

/// 盘符被百分号编码的 Windows 路径（`D%3A...`）。
fn is_encoded_drive_path(input: &str) -> bool {
    let bytes = input.as_bytes();
    bytes.len() >= 4
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b'%'
        && bytes[2] == b'3'
        && (bytes[3] == b'A' || bytes[3] == b'a')
}

/// 打开后的数据源：HTTP 流或本地文件。
///
/// 两者都不是 `Send` 也没关系——它们只活在 `auralis-audio` 线程里，和原来的 HttpReader 一样。
pub enum SourceReader {
    Http(HttpReader),
    /// 本地文件；`len` 是文件字节数，构造解码器时要用（见 `into_decoder`）。
    File {
        reader: BufReader<File>,
        len: u64,
    },
}

impl SourceReader {
    /// 按地址形态打开对应的数据源。
    ///
    /// 返回的错误都是给渲染层看的字符串：本地文件会区分「不存在」和「不是文件」，
    /// 避免用户看到一句笼统的「播放失败」。
    pub fn open(raw_address: &str) -> Result<Self, String> {
        match classify_source(raw_address)? {
            SourceSpec::Http(url) => HttpReader::open(&url)
                .map(SourceReader::Http)
                // 保持与原实现完全一致的错误文本，不改动 HTTP 分支的表现。
                .map_err(|e| e.to_string()),
            SourceSpec::Local { path, raw } => {
                let chosen = pick_local_file(&path, &raw)?;
                Self::open_local_file(&chosen)
            }
        }
    }

    /// 播放用的打开方式：先查磁盘缓存，命中直接开本地文件，未命中才走网络并边读边写缓存。
    ///
    /// 本地地址（`local://` / `file://` / 裸路径）本来就在盘上，不需要缓存，行为与
    /// `open` 完全一致；只有 http(s) 才有缓存这层。
    pub fn open_cached(app: &AppHandle, raw_address: &str) -> Result<Self, String> {
        Self::open_with_disk_cache(app, raw_address, true)
    }

    /// 探测用的打开方式：命中缓存就直接读本地文件（探测更快，也不用建连接），
    /// 未命中走普通 HTTP 流——探测不写缓存，避免只为拿时长就把整首歌下到盘上。
    pub fn open_if_cached(app: &AppHandle, raw_address: &str) -> Result<Self, String> {
        Self::open_with_disk_cache(app, raw_address, false)
    }

    fn open_with_disk_cache(
        app: &AppHandle,
        raw_address: &str,
        allow_write: bool,
    ) -> Result<Self, String> {
        let url = match classify_source(raw_address)? {
            SourceSpec::Http(url) => url,
            SourceSpec::Local { path, raw } => {
                let chosen = pick_local_file(&path, &raw)?;
                crate::media::permissions::ensure(app, &chosen).or_else(|error| {
                    crate::media::download::recorded_download_file(app, &chosen.to_string_lossy())
                        .ok_or(error)
                })?;
                return Self::open_local_file(&chosen);
            }
        };
        let key = cache::cache_key_for(&url);

        // 命中：索引里有、文件在、大小一致（由 lookup 校验），直接开本地文件。
        // 注意打不开时不能把播放卡死，回退到网络即可。
        if let Some(path) = cache::lookup(app, &key) {
            let local_address = path.to_string_lossy().to_string();
            match Self::open(&local_address) {
                Ok(reader) => {
                    println!("[cache] 命中本地缓存 key={key} path={local_address}");
                    return Ok(reader);
                }
                Err(err) => {
                    eprintln!("[cache] 缓存文件打不开，回退网络 key={key}: {err}");
                    cache::forget(app, &key);
                }
            }
        }

        if allow_write {
            HttpReader::open_with_cache(&url, app, &key)
                .map(SourceReader::Http)
                .map_err(|e| e.to_string())
        } else {
            HttpReader::open(&url)
                .map(SourceReader::Http)
                .map_err(|e| e.to_string())
        }
    }

    /// 打开一个确定的本地文件，顺带取出字节数（解码器 seek 要用）。
    fn open_local_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|e| format!("打开本地音频文件失败: {}: {e}", path.display()))?;
        let len = file
            .metadata()
            .map_err(|e| format!("读取本地音频文件信息失败: {}: {e}", path.display()))?
            .len();
        Ok(SourceReader::File {
            reader: BufReader::with_capacity(FILE_BUFFER, file),
            len,
        })
    }

    /// 构造解码器。
    ///
    /// 文件大小或 HTTP 探测到的总长度必须交给 rodio，否则 symphonia 会拒绝随机定位，
    /// 输出设备重建后就无法从原进度续播。长度未知的在线源允许流式顺序播放。
    pub fn into_decoder(self) -> Result<Decoder<Self>, rodio::decoder::DecoderError> {
        match self.byte_len() {
            Some(len) => Decoder::<Self>::builder()
                .with_data(self)
                .with_byte_len(len)
                .with_seekable(true)
                .build(),
            None => Decoder::new(self),
        }
    }

    fn byte_len(&self) -> Option<u64> {
        match self {
            SourceReader::File { len, .. } => Some(*len),
            SourceReader::Http(reader) => reader.byte_len(),
        }
    }
}

/// 在「解码后的路径」和「原样路径」里挑一个真实存在的普通文件。
pub(crate) fn pick_local_file(path: &Path, raw: &Path) -> Result<PathBuf, String> {
    for candidate in [path, raw] {
        if candidate.as_os_str().is_empty() {
            continue;
        }
        let Ok(meta) = std::fs::metadata(candidate) else {
            continue;
        };
        if meta.is_file() {
            return Ok(candidate.to_path_buf());
        }
        // 目录、设备文件等：不是能解码的音频文件。
        return Err(format!("本地音频路径不是文件: {}", candidate.display()));
    }
    Err(format!("本地音频文件不存在: {}", path.display()))
}

impl Read for SourceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            SourceReader::Http(reader) => reader.read(buf),
            SourceReader::File { reader, .. } => reader.read(buf),
        }
    }
}

impl Seek for SourceReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            SourceReader::Http(reader) => reader.seek(pos),
            SourceReader::File { reader, .. } => reader.seek(pos),
        }
    }
}

/// 造一个 0.1 秒的 8kHz 单声道静音 WAV（和 media 单测同一做法）。
///
/// 放在模块级是为了让 engine 的探测单测也复用同一份音频，两边测的是同一条路径。
#[cfg(test)]
pub(crate) fn write_test_wav(path: &Path) {
    use std::io::Write;

    let sample_rate: u32 = 8_000;
    let samples: u32 = 800;
    let data_len: u32 = samples * 2;
    let mut file = File::create(path).unwrap();
    file.write_all(b"RIFF").unwrap();
    file.write_all(&(36 + data_len).to_le_bytes()).unwrap();
    file.write_all(b"WAVEfmt ").unwrap();
    file.write_all(&16u32.to_le_bytes()).unwrap();
    file.write_all(&1u16.to_le_bytes()).unwrap();
    file.write_all(&1u16.to_le_bytes()).unwrap();
    file.write_all(&sample_rate.to_le_bytes()).unwrap();
    file.write_all(&(sample_rate * 2).to_le_bytes()).unwrap();
    file.write_all(&2u16.to_le_bytes()).unwrap();
    file.write_all(&16u16.to_le_bytes()).unwrap();
    file.write_all(b"data").unwrap();
    file.write_all(&data_len.to_le_bytes()).unwrap();
    file.write_all(&vec![0u8; data_len as usize]).unwrap();
}

#[cfg(test)]
mod tests {
    //! 路径断言按 Windows 语义写（项目只面向 Windows）：`C:/x` 与 `C:\x` 视为同一路径。

    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    use rodio::Source;

    use super::{classify_source, write_test_wav, SourceReader, SourceSpec};

    /// 把路径统一成前斜杠字符串，避免 `/` 与 `\` 的写法差异干扰断言。
    fn norm(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    /// 取出本地路径并归一化；HTTP 等其它形态直接 panic，方便单行断言。
    fn local(spec: SourceSpec) -> (String, String) {
        match spec {
            SourceSpec::Local { path, raw } => (norm(&path), norm(&raw)),
            other => panic!("期望本地路径，实际是 {other:?}"),
        }
    }

    #[test]
    fn http_wav_can_seek_for_output_recovery() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let path = std::env::temp_dir().join("auralis-http-recovery-test.wav");
        write_test_wav(&path);
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(path).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let shutdown = stopped.clone();
        let server = std::thread::spawn(move || {
            while !shutdown.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = [0u8; 4096];
                let Ok(count) = stream.read(&mut request) else {
                    continue;
                };
                let text = String::from_utf8_lossy(&request[..count]).to_lowercase();
                let range = text
                    .lines()
                    .find_map(|line| line.strip_prefix("range: bytes="));
                let (start, end) = range.and_then(|value| value.split_once('-')).unwrap();
                let start: usize = start.parse().unwrap();
                let end = end.parse::<usize>().unwrap().min(bytes.len() - 1);
                if start > end {
                    let _ = stream.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                }
                let header = format!("HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nConnection: close\r\n\r\n", end - start + 1, bytes.len());
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&bytes[start..=end]);
            }
        });
        let result = (|| {
            let reader = SourceReader::open(&format!("http://{address}/test.wav"))?;
            let mut decoder = reader.into_decoder().map_err(|err| err.to_string())?;
            decoder
                .try_seek(Duration::from_millis(50))
                .map_err(|err| err.to_string())
        })();
        stopped.store(true, Ordering::Release);
        server.join().unwrap();
        assert!(
            result.is_ok(),
            "HTTP 音源重建后必须能定位原进度: {result:?}"
        );
    }

    #[test]
    fn classifies_local_scheme_forms() {
        // 渲染层 real 形态：`local:///` + 原始 Windows 路径（可能带反斜杠）。
        assert_eq!(
            local(classify_source("local:///C:/Music/a.mp3").unwrap()),
            ("C:/Music/a.mp3".into(), "C:/Music/a.mp3".into())
        );
        assert_eq!(
            local(classify_source(r"local:///D:\Music\a.mp3").unwrap()),
            ("D:/Music/a.mp3".into(), "D:/Music/a.mp3".into())
        );
        // 少一个斜杠的写法。
        assert_eq!(
            local(classify_source("local://C:/Music/a.mp3").unwrap()),
            ("C:/Music/a.mp3".into(), "C:/Music/a.mp3".into())
        );
    }

    #[test]
    fn classifies_file_scheme_forms() {
        assert_eq!(
            local(classify_source("file:///C:/Music/a.flac").unwrap()),
            ("C:/Music/a.flac".into(), "C:/Music/a.flac".into())
        );
        assert_eq!(
            local(classify_source("file://C:/Music/a.flac").unwrap()),
            ("C:/Music/a.flac".into(), "C:/Music/a.flac".into())
        );
    }

    #[test]
    fn classifies_bare_windows_paths() {
        assert_eq!(
            local(classify_source(r"C:\Music\a.m4a").unwrap()),
            ("C:/Music/a.m4a".into(), "C:/Music/a.m4a".into())
        );
        assert_eq!(
            local(classify_source("C:/Music/a.m4a").unwrap()),
            ("C:/Music/a.m4a".into(), "C:/Music/a.m4a".into())
        );
        // 盘符大小写不影响识别。
        assert_eq!(
            local(classify_source("d:/Music/a.wav").unwrap()),
            ("d:/Music/a.wav".into(), "d:/Music/a.wav".into())
        );
    }

    #[test]
    fn decodes_percent_encoding_and_keeps_raw_fallback() {
        // 空格：解码结果与原始写法都要留下，打开阶段按存在性二选一。
        let (path, raw) = local(classify_source("local:///C:/M/a%20b.mp3").unwrap());
        assert_eq!(path, "C:/M/a b.mp3");
        assert_eq!(raw, "C:/M/a%20b.mp3");

        // 中文（UTF-8 百分号编码）。
        let (path, _) =
            local(classify_source("local:///D:/%E9%9F%B3%E4%B9%90/%E6%AD%8C.flac").unwrap());
        assert_eq!(path, "D:/音乐/歌.flac");

        // 真实文件名带 `%`（不是合法编码）：原样使用，不能把路径解坏。
        let (path, raw) = local(classify_source("local:///C:/M/100%.mp3").unwrap());
        assert_eq!(path, "C:/M/100%.mp3");
        assert_eq!(raw, "C:/M/100%.mp3");
    }

    #[test]
    fn decodes_percent_encoded_drive_colon() {
        // 下载页早期用 `encodeURIComponent(完整路径)` 拼地址，盘符冒号也会被编码成
        // `%3A`。这种形态必须识别成盘符路径并剥掉前导 `/`，否则解出 `/D:\...`
        // 在 Windows 上打不开（前导斜杠被当成「当前盘根目录」）。
        let (path, _) = local(classify_source("local:///D%3A%5CMusic%5Ca.mp3").unwrap());
        assert_eq!(path, "D:/Music/a.mp3");
        let (path, _) = local(classify_source("local:///d%3a%5Cmusic%5Ca.mp3").unwrap());
        assert_eq!(path, "d:/music/a.mp3");
    }

    #[test]
    fn opens_fully_percent_encoded_local_path() {
        let dir = std::env::temp_dir().join("auralis-audio-source-encoded");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auralis source 编码.wav");
        write_test_wav(&path);

        // 模拟 `local:///` + encodeURIComponent(完整路径)：冒号、反斜杠、空格、中文全编码。
        let path_text = path.to_string_lossy().to_string();
        let encoded = urlencoding::encode(&path_text);
        let url = format!("local:///{encoded}");
        let reader = SourceReader::open(&url).expect("编码盘符的本地地址应能打开");
        let decoder = reader.into_decoder().expect("编码盘符的本地地址应能解码");
        assert!(decoder.total_duration().is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn classifies_http_forms_and_preserves_original_text() {
        match classify_source("https://example.com/a.mp3?x=1").unwrap() {
            SourceSpec::Http(url) => assert_eq!(url, "https://example.com/a.mp3?x=1"),
            other => panic!("期望 HTTP，实际是 {other:?}"),
        }
        // scheme 大小写不敏感，但传给 HttpReader 的地址保持原样。
        match classify_source("HTTP://example.com/a.mp3").unwrap() {
            SourceSpec::Http(url) => assert_eq!(url, "HTTP://example.com/a.mp3"),
            other => panic!("期望 HTTP，实际是 {other:?}"),
        }
    }

    #[test]
    fn rejects_unsupported_or_malformed_addresses() {
        // 不支持的协议要给出明确错误，而不是 panic 或拿去当文件名。
        let err = classify_source("data:audio/mpeg;base64,AAAA").unwrap_err();
        assert!(err.contains("不支持的音频地址类型"), "错误文本: {err}");
        assert!(err.contains("data"), "错误文本: {err}");

        assert!(classify_source("blob:http://127.0.0.1/abc").is_err());
        assert!(classify_source("ftp://example.com/a.mp3").is_err());
        assert!(classify_source("").is_err());
        assert!(classify_source("   ").is_err());
        assert!(classify_source("local://").is_err());
        assert!(classify_source("file:///").is_err());
    }

    /// 打开本地地址并取出错误文本（`SourceReader` 没实现 Debug，不能用 unwrap_err）。
    fn open_error(url: &str) -> String {
        match SourceReader::open(url) {
            Ok(_) => panic!("期望打开失败: {url}"),
            Err(err) => err,
        }
    }

    #[test]
    fn reports_missing_local_file_instead_of_panicking() {
        let err = open_error("local:///C:/definitely-not-here/auralis-source-missing.mp3");
        assert!(err.contains("本地音频文件不存在"), "错误文本: {err}");
    }

    #[test]
    fn reports_directory_as_not_a_file() {
        let dir = std::env::temp_dir().join("auralis-audio-source-dir");
        fs::create_dir_all(&dir).unwrap();
        let url = format!("local:///{}", dir.display());
        let err = open_error(&url);
        assert!(err.contains("不是文件"), "错误文本: {err}");
    }

    #[test]
    fn local_wav_reaches_decoder_with_duration_and_seek() {
        let dir = std::env::temp_dir().join("auralis-audio-source-decode");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auralis-source-tone.wav");
        write_test_wav(&path);
        let url = format!("local:///{}", path.display());

        let reader = SourceReader::open(&url).expect("本地 WAV 应能打开");
        // 走生产路径构造解码器（本地文件要带上字节数，否则 seek 会被 symphonia 拒绝）。
        let mut decoder = reader.into_decoder().expect("本地 WAV 应能解码");

        // 时长必须由 symphonia 从文件里读出来（和 HTTP 分支走同一个 Decoder）。
        let duration = decoder.total_duration().expect("WAV 应能给出总时长");
        assert!(
            (duration.as_secs_f64() - 0.1).abs() < 0.05,
            "时长异常: {duration:?}"
        );
        assert_eq!(decoder.sample_rate(), 8_000);
        assert_eq!(decoder.channels(), 1);

        // seek 走本地 File 的 seek；能成功跳转且位置合理即可。
        decoder
            .try_seek(Duration::from_millis(50))
            .expect("本地文件应支持 seek");
    }
}
