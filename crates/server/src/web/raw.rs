//! 把一份文件原样交给浏览器：支持只要一段（视频拖进度），大的分块流着传。内容都是不可信的。

use std::io;
use std::ops::Range;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use muliao_protocol::{Bytes, FileChunk, Limit};

use crate::workspace::browse::{BrowseError, Tree};

/// 一块多大：每块从客户端取一次，太大了开头要等，太小了来回多。
const CHUNK: u64 = 1 << 20;

/// 内容从哪里来。
pub enum Source {
    /// 在客户端机器上
    Remote { tree: Tree, path: String },
    /// 已经在手里
    Held(Vec<u8>),
}

impl Source {
    async fn read(&self, offset: u64, length: u64) -> Result<FileChunk, BrowseError> {
        match self {
            Self::Remote { tree, path } => {
                let limit = Limit::try_from(length as usize).unwrap_or(Limit::MAX);
                tree.read(path, offset, limit).await
            }
            Self::Held(content) => {
                let at = |n: u64| (n as usize).min(content.len());
                let part = content[at(offset)..at(offset.saturating_add(length))].to_vec();
                Ok(FileChunk { content: Bytes(part), size: content.len() as u64 })
            }
        }
    }
}

/// 浏览器要哪一段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wanted {
    All,
    /// 从哪到哪（不含）；没有就到末尾
    From(u64, Option<u64>),
    /// 最后这么多
    Last(u64),
}

impl Wanted {
    /// 看不懂的、一次要几段的，都可以不理，给全部。
    fn of(headers: &HeaderMap) -> Self {
        let text = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("bytes="));
        let Some((first, last)) = text.and_then(|t| t.split_once('-')) else { return Self::All };
        match (first.trim().parse::<u64>(), last.trim()) {
            (Ok(first), "") => Self::From(first, None),
            (Ok(first), last) => match last.parse::<u64>() {
                Ok(last) if last >= first => Self::From(first, Some(last.saturating_add(1))),
                Ok(_) | Err(_) => Self::All,
            },
            (Err(_), last) if first.trim().is_empty() => last.parse().map_or(Self::All, Self::Last),
            (Err(_), _) => Self::All,
        }
    }

    /// 在这么大的文件里是哪一段；一个字节都没有就是 None。
    fn within(self, size: u64) -> Option<Range<u64>> {
        let range = match self {
            Self::All => return Some(0..size),
            Self::From(first, end) => first..end.unwrap_or(size).min(size),
            Self::Last(n) => size.saturating_sub(n)..size,
        };
        (range.start < range.end).then_some(range)
    }
}

/// `about`：类型等说明它是什么的头。
pub async fn send(source: Source, asked: &HeaderMap, about: HeaderMap) -> Result<Response, BrowseError> {
    let wanted = Wanted::of(asked);
    // 大小和第一块一起取，多数文件就这一次
    let (start, length) = match wanted {
        Wanted::All => (0, CHUNK),
        Wanted::From(first, end) => (first, end.map_or(CHUNK, |end| (end - first).min(CHUNK))),
        // 先得知道多大
        Wanted::Last(_) => (0, 0),
    };
    let FileChunk { content: Bytes(first), size } = source.read(start, length).await?;
    let Some(range) = wanted.within(size) else {
        let all = [(header::CONTENT_RANGE, format!("bytes */{size}"))];
        return Ok((StatusCode::RANGE_NOT_SATISFIABLE, all).into_response());
    };
    let mut headers = about;
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_LENGTH, (range.end - range.start).into());
    let status = match wanted {
        Wanted::All => StatusCode::OK,
        Wanted::From(..) | Wanted::Last(_) => {
            let part = format!("bytes {}-{}/{size}", range.start, range.end - 1);
            headers.insert(header::CONTENT_RANGE, part.parse().expect("digits make a header"));
            StatusCode::PARTIAL_CONTENT
        }
    };
    let ready = (start == range.start && !first.is_empty()).then_some(first);
    let rest = stream::try_unfold((source, range.start, ready), move |(source, at, ready)| async move {
        if at >= range.end {
            return Ok(None);
        }
        let part = match ready {
            Some(part) => part,
            None => {
                let chunk = source.read(at, (range.end - at).min(CHUNK)).await.map_err(io::Error::other)?;
                // 长度已经说出去了，传到一半变了就只能断开
                if chunk.size != size || chunk.content.0.is_empty() {
                    return Err(io::Error::other("the file changed while it was being sent"));
                }
                chunk.content.0
            }
        };
        let next = at + part.len() as u64;
        Ok(Some((part, (source, next, None))))
    });
    Ok((status, headers, Body::from_stream(rest)).into_response())
}

/// 在浏览器里直接显示也不会跑脚本的类型。别的（包括 SVG、HTML）只给下载。
fn harmless(name: &str) -> Option<&'static str> {
    Some(match extension(name).as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

fn extension(name: &str) -> String {
    name.rsplit_once('.').map(|(_, extension)| extension.to_lowercase()).unwrap_or_default()
}

/// 在本站下给一份不可信的文件：不会当成网页执行。`download`：能显示的也下载。
pub fn untrusted(path: &str, download: bool) -> HeaderMap {
    let name = path.rsplit('/').next().unwrap_or(path);
    let (kind, disposition) = match harmless(name).filter(|_| !download) {
        Some(kind) => (kind, "inline"),
        None => ("application/octet-stream", "attachment"),
    };
    let disposition = format!("{disposition}; filename*=UTF-8''{}", escape(name));
    fixed([
        (header::CONTENT_TYPE, kind),
        // 浏览器显示图片、视频时自己生成的页面也受它管
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CACHE_CONTROL, "private, no-cache"),
        (header::CONTENT_DISPOSITION, &disposition),
    ])
}

/// 网址和头里的写法。
pub fn escape(text: &str) -> String {
    let one = |byte: u8| match byte {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' => char::from(byte).into(),
        _ => format!("%{byte:02X}"),
    };
    text.bytes().map(one).collect()
}

/// agent 页面的一个文件：能跑脚本，但在沙箱里以一个谁都不是的来源跑，拿不到界面的 cookie 和存储，调平台接口也会被当成
/// 别的网站。允许跨源读，页面才能用相对地址取自己的脚本和数据；链接里有签名，所以不让它随 Referer 带出去。
pub fn site(path: &str) -> HeaderMap {
    let kind = match extension(path).as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "csv" => "text/csv; charset=utf-8",
        "txt" | "log" | "md" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "wasm" => "application/wasm",
        _ => harmless(path).unwrap_or("application/octet-stream"),
    };
    fixed([
        (header::CONTENT_TYPE, kind),
        (
            header::CONTENT_SECURITY_POLICY,
            "sandbox allow-scripts allow-forms allow-popups allow-modals allow-downloads",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::CACHE_CONTROL, "no-store"),
    ])
}

fn fixed<const N: usize>(headers: [(HeaderName, &str); N]) -> HeaderMap {
    headers.into_iter().map(|(name, value)| (name, value.parse().expect("only visible ASCII"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_read_as_browsers_write_them() {
        let wanted = |text: &str| Wanted::of(&fixed([(header::RANGE, text)]));
        for (text, size, range) in [
            ("bytes=0-", 10, Some(0..10)),
            ("bytes=2-4", 10, Some(2..5)),
            ("bytes=8-99", 10, Some(8..10)),
            ("bytes=10-", 10, None),
            ("bytes=-3", 10, Some(7..10)),
            ("bytes=-30", 10, Some(0..10)),
            ("bytes=-0", 10, None),
            ("bytes=5-2", 10, Some(0..10)),
            ("bytes=0-1,4-5", 10, Some(0..10)),
            ("lines=1-2", 10, Some(0..10)),
            ("bytes=x", 0, Some(0..0)),
        ] {
            assert_eq!(wanted(text).within(size), range, "{text}");
        }
    }

    #[test]
    fn only_harmless_types_are_shown_here() {
        let told = |path, download| {
            let headers = untrusted(path, download);
            let text = |name: HeaderName| headers[name].to_str().unwrap().to_string();
            (text(header::CONTENT_TYPE), text(header::CONTENT_DISPOSITION))
        };
        assert_eq!(told("a/图.PNG", false), ("image/png".into(), "inline; filename*=UTF-8''%E5%9B%BE.PNG".into()));
        assert!(told("a.png", true).1.starts_with("attachment"));
        for path in ["a.svg", "a.html", "a.xhtml", "a.xml", "a.js", "png", "a\r\nb"] {
            let (kind, disposition) = told(path, false);
            assert!(kind == "application/octet-stream" && disposition.starts_with("attachment"), "{path}");
        }
    }
}
