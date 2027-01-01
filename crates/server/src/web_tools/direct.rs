//! 服务端直连抓网页。
//!
//! 地址是模型给的，可能来自不可信的内容，而服务端在内网里。所以每一跳都只连公网地址：地址里直接写的 IP 当场核对，
//! 域名在解析时核对，连的就是核对过的那个 IP，解析结果中途变了也没用。不经代理，经了就管不到它连哪里。

use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::Result;
use dom_smoothie::{Config, Readability, TextMode};
use encoding_rs::{Encoding, UTF_8};
use futures_util::StreamExt;
use ipnet::{IpNet, Ipv6Net};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{CONTENT_TYPE, LOCATION};
use reqwest::{Url, redirect};

use super::Page;

/// 从连接到读完。
const TIMEOUT: Duration = Duration::from_secs(20);
/// 读到这么多就停。
const MAX_BYTES: usize = 2 << 20;
const MAX_REDIRECTS: usize = 5;

/// 哪些地址可以连。
type Policy = fn(IpAddr) -> bool;

#[derive(Clone)]
pub struct Direct {
    http: reqwest::Client,
    allowed: Policy,
}

struct Resolver(Policy);

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        let allowed = self.0;
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let public: Vec<SocketAddr> = found.filter(|a| allowed(a.ip())).collect();
            if public.is_empty() {
                return Err(format!("{} 不在公网上，只能抓公网的网页", name.as_str()).into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// 能抓的地址长什么样。
pub fn page_url(text: &str) -> Result<Url, String> {
    let url: Url = text.trim().parse().map_err(|e| format!("地址不对（{e}）：{text}"))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(format!("只能抓 http 和 https 的地址，不能是 {other}")),
    }
}

/// 是不是公网上的地址。
pub fn is_public(ip: IpAddr) -> bool {
    /// 各种内部和保留用途（IANA 的特殊用途登记表）
    static RESERVED: LazyLock<Vec<IpNet>> = LazyLock::new(|| {
        let v4 = "0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16 172.16.0.0/12 192.0.0.0/24 192.0.2.0/24 \
                  192.88.99.0/24 192.168.0.0/16 198.18.0.0/15 198.51.100.0/24 203.0.113.0/24 224.0.0.0/4 240.0.0.0/4";
        // 6to4 和 Teredo 里面包着一个 IPv4 地址
        let v6 = "2001::/23 2001:db8::/32 2002::/16 3fff::/20";
        v4.split_whitespace().chain(v6.split_whitespace()).map(|n| n.parse().expect("a valid network")).collect()
    });
    /// 现在分给公网的只有这一段，其余（回环、链路本地、内网、包着 IPv4 的）都不是
    static GLOBAL: LazyLock<Ipv6Net> =
        LazyLock::new(|| Ipv6Net::new(Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3).expect("a valid network"));
    let ip = ip.to_canonical();
    let global = match ip {
        IpAddr::V4(_) => true,
        IpAddr::V6(ip) => GLOBAL.contains(&ip),
    };
    global && !RESERVED.iter().any(|n| n.contains(&ip))
}

enum Hop {
    Follow(Url),
    Got { media: String, encoding: &'static Encoding, body: Vec<u8>, cut: bool },
}

impl Direct {
    pub fn new(allowed: Policy) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .dns_resolver(std::sync::Arc::new(Resolver(allowed)))
            // 不带它有的网站直接拒绝
            .user_agent("Mozilla/5.0 (compatible; web-fetch)")
            .build()?;
        Ok(Self { http, allowed })
    }

    /// 没拿到就说为什么。
    pub async fn fetch(&self, url: Url) -> Result<Page, String> {
        let late = |_| format!("{} 秒内没有完成", TIMEOUT.as_secs());
        let (url, media, encoding, body, cut) =
            tokio::time::timeout(TIMEOUT, self.follow(url)).await.map_err(late)??;
        let (text, ..) = encoding.decode(&body);
        let text = text.into_owned();
        let cut = if cut { format!("，太大了，只读了前 {} MB", MAX_BYTES >> 20) } else { String::new() };
        let note = Some(format!("抓取服务没有拿到，这是服务端直连 {url} 得到的，类型 {media}{cut}。"));
        if !is_html(&media) {
            return Ok(Page { title: String::new(), content: text, note });
        }
        // 解析大页面要一会儿，不占着别的任务
        let read = tokio::task::spawn_blocking(move || article(&text, &url)).await;
        let (title, content) = read.map_err(|_| "解析 HTML 时出错".to_string())??;
        Ok(Page { title, content, note })
    }

    async fn follow(&self, mut url: Url) -> Result<(Url, String, &'static Encoding, Vec<u8>, bool), String> {
        for _ in 0..=MAX_REDIRECTS {
            match self.hop(&url).await? {
                Hop::Follow(next) => url = next,
                Hop::Got { media, encoding, body, cut } => return Ok((url, media, encoding, body, cut)),
            }
        }
        Err(format!("重定向超过 {MAX_REDIRECTS} 次"))
    }

    async fn hop(&self, url: &Url) -> Result<Hop, String> {
        // 直接写着 IP 的不经过域名解析
        let literal = url.host_str().and_then(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().ok());
        if literal.is_some_and(|ip| !(self.allowed)(ip)) {
            return Err(format!("{url} 不在公网上，只能抓公网的网页"));
        }
        let broken = |e: reqwest::Error| format!("{:#}", anyhow::Error::new(e));
        let response = self.http.get(url.clone()).send().await.map_err(broken)?;
        let status = response.status();
        let header = |name| response.headers().get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
        if status.is_redirection() {
            let Some(next) = header(LOCATION) else { return Err(format!("HTTP {status}，却没说转到哪里")) };
            let next = url.join(&next).map_err(|e| format!("要转去的地址不对（{e}）：{next}"))?;
            return page_url(next.as_str()).map(Hop::Follow);
        }
        if !status.is_success() {
            return Err(format!("HTTP {status}"));
        }
        let kind = header(CONTENT_TYPE).unwrap_or_default();
        let media = kind.split(';').next().unwrap_or_default().trim().to_lowercase();
        if !is_readable(&media) {
            let kind = if kind.is_empty() { "（没写）" } else { &kind };
            return Err(format!("它的类型是 {kind}，不是文字，读不了；要下载就用 run_shell 加 curl"));
        }
        let (mut stream, mut body, mut cut) = (response.bytes_stream(), Vec::new(), false);
        while let Some(chunk) = stream.next().await {
            body.extend_from_slice(&chunk.map_err(broken)?);
            if body.len() > MAX_BYTES {
                body.truncate(MAX_BYTES);
                cut = true;
                break;
            }
        }
        Ok(Hop::Got { encoding: encoding(&kind, &body), media, body, cut })
    }
}

fn is_html(media: &str) -> bool {
    matches!(media, "text/html" | "application/xhtml+xml")
}

fn is_readable(media: &str) -> bool {
    const TEXT: [&str; 7] = ["json", "xml", "javascript", "yaml", "x-yaml", "toml", "x-ndjson"];
    is_html(media)
        || media.starts_with("text/")
        || media.strip_prefix("application/").is_some_and(|kind| TEXT.contains(&kind))
        || media.ends_with("+json")
        || media.ends_with("+xml")
}

/// 响应头里写的，没写就看开头的 `<meta charset>`，都不认识就当 UTF-8。
fn encoding(kind: &str, body: &[u8]) -> &'static Encoding {
    let named = |text: &str| {
        let text = text.to_lowercase();
        let (_, name) = text.split_once("charset=")?;
        let name = name.trim_start_matches(['"', '\'', ' ']);
        let end = name.find(|c: char| !c.is_ascii_alphanumeric() && !"-_:.".contains(c)).unwrap_or(name.len());
        Encoding::for_label(&name.as_bytes()[..end])
    };
    let start = String::from_utf8_lossy(&body[..body.len().min(1024)]);
    named(kind).or_else(|| named(&start)).unwrap_or(UTF_8)
}

/// 网页的标题和正文。相对链接按网页的地址补全。
fn article(html: &str, url: &Url) -> Result<(String, String), String> {
    let config = Config { text_mode: TextMode::Markdown, ..Config::default() };
    let read = Readability::new(html, Some(url.as_str()), Some(config)).and_then(|mut r| r.parse());
    match read {
        Ok(article) if !article.text_content.trim().is_empty() => {
            Ok((article.title, article.text_content.trim().to_string()))
        }
        Ok(_) | Err(_) => Err("页面里提取不出正文，多半要靠 JavaScript 显示：改用浏览器打开".into()),
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::HeaderName;
    use axum::routing::get;

    use super::*;

    #[test]
    fn only_public_addresses_count_as_public() {
        for ip in ["1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "10.96.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "::1",
            "::",
            "::ffff:10.0.0.1",
            "fe80::1",
            "fd00::1",
            "64:ff9b::a00:1",
            "2002:a00:1::",
            "ff02::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    async fn site() -> Url {
        let page = "<html><head><meta charset='gbk'><title>标题</title></head><body><article><p>";
        let more = "这一段正文要够长，不然提取不出来。".repeat(30);
        let page = format!("{page}{more}<a href='/other'>别处</a></p></article></body></html>");
        let page = encoding_rs::GBK.encode(&page).0.into_owned();
        let to = |place: &'static str| get(async move || (axum::http::StatusCode::FOUND, [(LOCATION, place)]));
        let kind = |kind: &'static str| -> [(HeaderName, &'static str); 1] { [(CONTENT_TYPE, kind)] };
        let router = Router::new()
            .route("/page", get(async move || (kind("text/html"), page)))
            .route("/moved", to("/page"))
            .route("/inside", to("http://127.0.0.2/"))
            .route("/file", to("file:///etc/passwd"))
            .route("/loop", to("/loop"))
            .route("/image", get(async move || (kind("image/png"), "x")))
            .route("/big", get(async move || (kind("text/plain"), "x".repeat(MAX_BYTES + 1))))
            .route("/empty", get(async move || (kind("text/html"), "<script>draw()</script>")));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        url
    }

    #[tokio::test]
    async fn reads_a_page_and_checks_every_hop() {
        let site = site().await;
        // 只有 127.0.0.1 算公网，域名一律不算
        let direct = Direct::new(|ip| ip == IpAddr::from([127, 0, 0, 1])).unwrap();
        let fetch = async |path: &str| direct.fetch(site.join(path).unwrap()).await;

        let page = fetch("moved").await.unwrap();
        assert_eq!(page.title, "标题");
        let link = format!("]({site}other)");
        assert!(page.content.starts_with("这一段正文") && page.content.contains(&link), "{}", page.content);
        assert!(page.note.unwrap().contains(&format!("{site}page")));
        let big = fetch("big").await.unwrap();
        assert!(big.content.len() == MAX_BYTES && big.note.unwrap().contains("只读了前 2 MB"));

        for (path, why) in [
            ("inside", "不在公网上"),
            ("file", "http 和 https"),
            ("loop", "重定向超过"),
            ("image", "image/png"),
            ("empty", "JavaScript"),
            ("none", "404"),
        ] {
            let refused = fetch(path).await.err().unwrap();
            assert!(refused.contains(why), "{path}: {refused}");
        }
        let strict = Direct::new(is_public).unwrap();
        for url in [site.as_str(), "http://localhost:1/", "http://[::ffff:127.0.0.1]/", "http://2130706433/"] {
            let refused = strict.fetch(url.parse().unwrap()).await.err().unwrap();
            assert!(refused.contains("不在公网上"), "{url}: {refused}");
        }
        let named = Direct::new(|_| false).unwrap().fetch("http://localhost/".parse().unwrap()).await.err().unwrap();
        assert!(named.contains("不在公网上"), "{named}");
    }
}
