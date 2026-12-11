//! 哔哩哔哩（Bilibili）视频解析。
//!
//! 移植自 Kotlin 版 `core/src/main/kotlin/com/yunx/app/data/network/video/BilibiliParser.kt`。
//!
//! 数据来源（均为公开的 web 接口，未登录也能用）：
//! 1. `x/web-interface/view` 取 bvid/aid/cid/标题/作者/封面；
//! 2. `x/player/playurl?fnval=1&platform=html5&high_quality=1` 取 **单文件** `durl` 直链。
//!
//! ★ 为什么用 `fnval=1` 而不是默认的 DASH：DASH 是音视频 **分离** 的两路流，需要 ffmpeg 或
//!   MediaMuxer 之类的能力合轨才能得到一个可播放文件。Rust 通用层的 [`crate::video::VideoStream`]
//!   只有一条 URL、没有音轨字段，所以这里沿用 Kotlin 版的「单文件」路径：能直接下载播放，
//!   代价是清晰度偏低。Kotlin 登录后优先走的 DASH 分轨未移植（详见交付说明里的「已知差异」）。
//!
//! ★ Kotlin 版没有实现 WBI 签名（playurl 走的是无需签名的 html5 单文件接口），这里保持一致，
//!   不额外引入签名逻辑（实测匿名请求也能拿到 720P 的 durl）。

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, COOKIE, LOCATION, REFERER, USER_AGENT};
use serde_json::Value;

use crate::video::{VideoInfo, VideoPlatform, VideoStream};

/// 视频信息接口（取 bvid/aid/cid/标题/作者/封面）
const VIEW_URL: &str = "https://api.bilibili.com/x/web-interface/view";
/// 取流接口（fnval=1 → 单文件 durl）
const PLAY_URL: &str = "https://api.bilibili.com/x/player/playurl";
/// 桌面 Chrome UA：多数站点的分享页用桌面 UA 返回完整 SSR（与 Kotlin 版一致）
const UA_CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// 页面/接口请求头：Referer 必须是 bilibili.com，否则会被风控挡
const REFERER_BILI: &str = "https://www.bilibili.com/";
/// B 站短链域名（`b23.tv` 与新的 `bili2233.cn`）
const SHORT_LINK_HOSTS: [&str; 2] = ["b23.tv", "bili2233.cn"];

/// 解析一条 B 站视频链接，返回统一的 [`VideoInfo`]。
///
/// - `url`：视频页链接（`bilibili.com/video/BV…`、`/video/av…`），或 `b23.tv` / `bili2233.cn` 短链；
/// - `cookie`：B 站 Cookie，匿名解析传空串。非空时接口与下载直链都会带上（登录能拿到更高清晰度）。
pub async fn parse(url: &str, cookie: &str) -> Result<VideoInfo> {
    let cookie = cookie.trim();
    let client = build_client()?;

    // 0) 短链先展开（Kotlin 版由 VideoParseRepository 统一展开，Rust 这层接口直接收到原始 URL）
    let raw_input = url.trim();
    let target = if is_short_link(raw_input) {
        // 粘贴的链接可能没有 scheme（`b23.tv/xxx`），补成 https 才能发请求
        resolve_short_link(&client, &with_scheme(raw_input), cookie).await?
    } else {
        raw_input.to_string()
    };
    let id = extract_video_id(&target)
        .ok_or_else(|| anyhow!("无法从链接中识别 B 站视频号（BV/av）：{url}"))?;

    // 1) 视频信息：bvid/aid → 标题、作者、封面、cid
    let view_url = format!("{VIEW_URL}?{}", id.api_query());
    let view = get_json(&client, &view_url, cookie, "B站视频信息").await?;
    let code = view.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        let message = view.get("message").and_then(Value::as_str).unwrap_or("");
        bail!("B站视频信息接口返回 code={code} msg={message}");
    }
    let data = view
        .get("data")
        .filter(|data| data.is_object())
        .ok_or_else(|| anyhow!("B站视频信息缺少 data 字段"))?;

    let bvid = data.get("bvid").and_then(Value::as_str).unwrap_or("").to_string();
    // 多 P 视频取第一个分 P 的 cid；单 P 时 pages[0].cid 与 data.cid 相同
    let cid = data
        .get("pages")
        .and_then(Value::as_array)
        .and_then(|pages| pages.first())
        .and_then(|page| page.get("cid"))
        .and_then(Value::as_i64)
        .or_else(|| data.get("cid").and_then(Value::as_i64))
        .unwrap_or(0);
    if bvid.is_empty() || cid <= 0 {
        bail!("B站视频信息缺少 bvid/cid");
    }

    let title = data.get("title").and_then(Value::as_str).unwrap_or("").to_string();
    let author = data
        .pointer("/owner/name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // 封面统一升到 https（Kotlin 版仅补全 `//` 协议相对地址，http 封面在 WebView 里会被拦）
    let cover = secure_url(data.get("pic").and_then(Value::as_str).unwrap_or(""));

    // 2) 取单文件直链：qn=80 是 Kotlin 版的策略（未登录实际会被降到 360P/480P 等低档）
    let play_url = format!(
        "{PLAY_URL}?bvid={}&cid={cid}&qn=80&fnval=1&fnver=0&fourk=1&platform=html5&high_quality=1",
        urlencoding::encode(&bvid)
    );
    let play = get_json(&client, &play_url, cookie, "B站取直链").await?;
    let play_code = play.get("code").and_then(Value::as_i64).unwrap_or(0);
    let play_message = play.get("message").and_then(Value::as_str).unwrap_or("");
    let play_data = play
        .get("data")
        .filter(|data| data.is_object())
        .ok_or_else(|| anyhow!("B站取直链返回异常（code={play_code} msg={play_message}）"))?;
    let durl = play_data
        .get("durl")
        .and_then(Value::as_array)
        .filter(|parts| !parts.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "B站未返回单文件直链（code={play_code} msg={play_message}）：\
                 该视频可能是番剧/付费内容，或需要登录"
            )
        })?;

    let quality = quality_label(play_data.get("quality").and_then(Value::as_i64).unwrap_or(0));
    let streams = build_streams(durl, &quality, cookie)?;

    Ok(VideoInfo {
        platform: VideoPlatform::Bilibili.name().to_string(),
        platform_label: VideoPlatform::Bilibili.label().to_string(),
        title,
        author,
        cover,
        streams,
        images: Vec::new(),
        image_headers: Vec::new(),
    })
}

/// 统一 HTTP 客户端：超时 30s；**不自动跟随重定向**（短链要自己读 Location 逐跳展开）。
fn build_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("创建 B 站 HTTP 客户端失败")
}

/// 接口请求头：UA + Referer + 可选 Cookie
fn api_headers(cookie: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(UA_CHROME));
    headers.insert(REFERER, HeaderValue::from_static(REFERER_BILI));
    if !cookie.is_empty() {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            headers.insert(COOKIE, value);
        }
    }
    headers
}

/// 下载直链的请求头（随 [`VideoStream`] 一起交给下载器）。
///
/// ★ 必须带 `Referer`：B 站 CDN（upos-*.bilivideo.com）会校验来源，缺了直接 403；
///   带 Cookie 则是为了让登录用户拿到更高清晰度。
fn media_headers(cookie: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("User-Agent".to_string(), UA_CHROME.to_string()),
        ("Referer".to_string(), REFERER_BILI.to_string()),
    ];
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    headers
}

/// GET 并断言 HTTP 成功，把响应体解析成 JSON。
///
/// HTTP 状态码分类与 Kotlin `VideoHttp.requireSuccess` 一致：403/418/429 是风控、
/// 404/410 是内容不存在，其余归为请求失败。
async fn get_json(
    client: &reqwest::Client,
    url: &str,
    cookie: &str,
    what: &str,
) -> Result<Value> {
    let response = client
        .get(url)
        .headers(api_headers(cookie))
        .send()
        .await
        .with_context(|| format!("{what}请求失败：{url}"))?;
    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        let reason = match code {
            403 | 418 | 429 => format!("{what}被风控拦截（HTTP {code}）"),
            404 | 410 => format!("{what}不存在（HTTP {code}）"),
            _ => format!("{what}请求失败（HTTP {code}）"),
        };
        bail!(reason);
    }
    let text = response
        .text()
        .await
        .with_context(|| format!("{what}读取响应失败"))?;
    serde_json::from_str(&text)
        .with_context(|| format!("{what}返回的不是合法 JSON：{}", preview(&text, 160)))
}

/// 错误日志用的响应体预览：截断并压成一行，避免把整页 HTML 打进日志
fn preview(text: &str, max_chars: usize) -> String {
    let mut preview: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        preview.push('…');
    }
    preview.replace(['\r', '\n'], " ")
}

// ---------------------------------------------------------------------------
// 视频号识别
// ---------------------------------------------------------------------------

/// 解析出来的视频标识：BV 号或 av 号
#[derive(Debug, Clone, PartialEq, Eq)]
enum VideoId {
    Bvid(String),
    Aid(i64),
}

impl VideoId {
    fn api_query(&self) -> String {
        match self {
            VideoId::Bvid(bvid) => format!("bvid={}", urlencoding::encode(bvid)),
            VideoId::Aid(aid) => format!("aid={aid}"),
        }
    }
}

/// 从 URL / 裸标识里提取视频号。
///
/// 兼容形态（Kotlin 版由 `VideoLinkParser` 先识别再传 id，Rust 这层直接收到原始 URL）：
/// - `https://www.bilibili.com/video/BV1GJ411x7h7?spm_id_from=…`
/// - `https://m.bilibili.com/video/BV17x411w7KC`
/// - `https://www.bilibili.com/video/av170001`
/// - `https://www.bilibili.com/list/watchlater?bvid=BV…`
/// - 裸标识 `BV1GJ411x7h7` / `av170001`
fn extract_video_id(input: &str) -> Option<VideoId> {
    let input = input.trim();
    if let Some(id) = parse_bare_id(input) {
        return Some(id);
    }
    let lower = input.to_ascii_lowercase();
    // 视频页路径：/video/<BV 或 av 号>
    if let Some(position) = lower.find("/video/") {
        if let Some(id) = parse_bare_id(&input[position + "/video/".len()..]) {
            return Some(id);
        }
    }
    // 播放列表/收藏夹等页面用查询参数携带作品号
    if let Some(position) = lower.find("bvid=") {
        if let Some(id) = parse_bare_id(&input[position + "bvid=".len()..]) {
            return Some(id);
        }
    }
    if let Some(position) = lower.find("aid=") {
        let digits: String = input[position + "aid=".len()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(aid) = digits.parse::<i64>() {
            if aid > 0 {
                return Some(VideoId::Aid(aid));
            }
        }
    }
    // 兜底：文本里直接出现的 BV 号（短链落地页等）
    find_bv_in_text(input).map(VideoId::Bvid)
}

/// 从字符串开头解析 `BV…` / `av…` 裸标识
fn parse_bare_id(rest: &str) -> Option<VideoId> {
    let rest = rest.trim_start();
    // BV 号：BV + 10 位 base58（大小写敏感，前缀固定大写 BV）
    if let Some(prefix) = rest.get(..2) {
        if prefix.eq_ignore_ascii_case("bv") {
            let tail: String = rest[2..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .take(10)
                .collect();
            if tail.len() == 10 {
                return Some(VideoId::Bvid(format!("BV{tail}")));
            }
            return None;
        }
        // av 号：av + 纯数字（Kotlin 版是 `id.removePrefix("av")`，这里等价）
        if prefix.eq_ignore_ascii_case("av") {
            let digits: String = rest[2..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(aid) = digits.parse::<i64>() {
                if aid > 0 {
                    return Some(VideoId::Aid(aid));
                }
            }
        }
    }
    None
}

/// 在任意文本里找第一个形如 `BV` + 10 位字母数字的 BV 号（前后不能紧邻字母数字）
fn find_bv_in_text(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut search_from = 0;
    while let Some(offset) = text[search_from..].find("BV") {
        let position = search_from + offset;
        let before_ok = position == 0 || !bytes[position - 1].is_ascii_alphanumeric();
        let candidate: String = text[position..].chars().take(12).collect();
        let tail_ok = candidate.len() == 12
            && candidate[2..].chars().all(|c| c.is_ascii_alphanumeric());
        if before_ok && tail_ok {
            return Some(candidate);
        }
        search_from = position + "BV".len();
    }
    None
}

// ---------------------------------------------------------------------------
// 短链展开
// ---------------------------------------------------------------------------

/// 是否是 B 站短链（需要先跟随重定向）
fn is_short_link(url: &str) -> bool {
    let lower = url.to_lowercase();
    SHORT_LINK_HOSTS.iter().any(|host| lower.contains(host))
}

/// 补全缺失的 scheme（`b23.tv/xxx` → `https://b23.tv/xxx`）
fn with_scheme(url: &str) -> String {
    let url = url.trim();
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("https://{url}")
    }
}

/// 逐跳展开 `b23.tv` / `bili2233.cn` 短链，返回最终地址。
///
/// 与 Kotlin 版一样只认 `Location` 头：短链服务器回 302 → 读 Location 再判；
/// 少数短链会 200 直接返回一个带目标地址的 HTML 页面，此时在正文里找视频页地址。
async fn resolve_short_link(
    client: &reqwest::Client,
    url: &str,
    cookie: &str,
) -> Result<String> {
    let mut current = url.trim().to_string();
    if !is_short_link(&current) {
        return Ok(current);
    }
    for _ in 0..5 {
        let response = client
            .get(&current)
            .headers(api_headers(cookie))
            .send()
            .await
            .with_context(|| format!("B站短链展开失败：{current}"))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|location| !location.is_empty())
                .ok_or_else(|| anyhow!("B站短链跳转缺少 Location：{current}"))?;
            current = absolute_location(&current, location);
            if !is_short_link(&current) {
                return Ok(current);
            }
            continue;
        }
        if !status.is_success() {
            bail!("B站短链展开失败（HTTP {}）：{current}", status.as_u16());
        }
        // 短链直接返回页面：从正文里找目标视频页
        let body = response.text().await.unwrap_or_default();
        if let Some(target) = find_target_in_page(&body) {
            return Ok(target);
        }
        bail!("B站短链没有跳转到视频页：{url}");
    }
    bail!("B站短链跳转次数过多：{url}")
}

/// 把 `Location` 头（可能是绝对/协议相对/相对路径）拼成绝对地址
fn absolute_location(base: &str, location: &str) -> String {
    if location.starts_with("https://") || location.starts_with("http://") {
        location.to_string()
    } else if let Some(rest) = location.strip_prefix("//") {
        format!("https://{rest}")
    } else if location.starts_with('/') {
        // `scheme://host` 部分
        match base.find("://") {
            Some(scheme_end) => {
                let origin_end = base[scheme_end + 3..]
                    .find('/')
                    .map(|position| scheme_end + 3 + position)
                    .unwrap_or(base.len());
                format!("{}{}", &base[..origin_end], location)
            }
            None => format!("{base}{location}"),
        }
    } else {
        format!("{}/{}", base.trim_end_matches('/'), location)
    }
}

/// 在短链落地的 HTML 正文里找视频页地址
fn find_target_in_page(body: &str) -> Option<String> {
    // 常见形态：location.href = "https://www.bilibili.com/video/BV…" / meta refresh 里的完整链接
    for needle in [
        "https://www.bilibili.com/video/",
        "https://m.bilibili.com/video/",
        "//www.bilibili.com/video/",
        "bilibili.com/video/",
    ] {
        let Some(position) = body.find(needle) else { continue };
        let rest = &body[position..];
        let end = rest
            .find(|c: char| c == '"' || c == '\'' || c == '<' || c.is_whitespace())
            .unwrap_or(rest.len());
        let candidate = if rest.starts_with("//") {
            format!("https:{}", &rest[..end])
        } else if rest.starts_with("http") {
            rest[..end].to_string()
        } else {
            format!("https://{}", &rest[..end])
        };
        if extract_video_id(&candidate).is_some() {
            return Some(candidate);
        }
    }
    // 兜底：正文里直接出现的 BV 号
    find_bv_in_text(body).map(|bvid| format!("https://www.bilibili.com/video/{bvid}"))
}

// ---------------------------------------------------------------------------
// 直链/清晰度处理
// ---------------------------------------------------------------------------

/// 把 `durl` 数组转成 [`VideoStream`] 列表。
///
/// 单段（绝大多数视频）→ 一个 mp4 流；多段（老视频/超长视频）→ 按段列出，
/// 文件名语义交给上层（每段一个文件，下载器按 label 区分）。
fn build_streams(durl: &[Value], quality: &str, cookie: &str) -> Result<Vec<VideoStream>> {
    let total = durl.len();
    let mut streams = Vec::with_capacity(total);
    for (index, part) in durl.iter().enumerate() {
        // 主地址为空时退回 backup_url（Kotlin 版只读 url；这里多一层兜底，不影响正常路径）
        let url = part
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.trim().is_empty())
            .or_else(|| {
                part.get("backup_url")
                    .and_then(Value::as_array)
                    .and_then(|backups| {
                        backups
                            .iter()
                            .filter_map(Value::as_str)
                            .find(|url| !url.trim().is_empty())
                    })
            });
        let Some(url) = url else { continue };
        let label = if total <= 1 {
            quality.to_string()
        } else if quality.is_empty() {
            format!("第{}/{}段", index + 1, total)
        } else {
            format!("{quality} 第{}/{}段", index + 1, total)
        };
        streams.push(VideoStream {
            label,
            url: https_url(url),
            kind: "mp4".to_string(),
            headers: media_headers(cookie),
        });
    }
    if streams.is_empty() {
        bail!("B站直链为空（可能需要登录或已被风控）");
    }
    Ok(streams)
}

/// B 站清晰度编号 → 展示文案（与 Kotlin 版 `qualityLabel` 逐档一致）
fn quality_label(qn: i64) -> String {
    match qn {
        6 | 7 => "240P".to_string(),
        16 => "360P".to_string(),
        32 => "480P".to_string(),
        64 => "720P".to_string(),
        74 => "720P60".to_string(),
        80 => "1080P".to_string(),
        112 => "1080P+".to_string(),
        116 => "1080P60".to_string(),
        120 => "4K".to_string(),
        other if other > 0 => format!("画质 {other}"),
        _ => String::new(),
    }
}

/// 接口偶尔给 `//` 开头的协议相对地址（`reqwest` 不认没有 scheme 的 URL）
fn https_url(url: &str) -> String {
    let url = url.trim();
    if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url.to_string()
    }
}

/// 封面等展示用地址：协议相对与明文 http 都升到 https（WebView 里 http 会被混合内容拦）
fn secure_url(url: &str) -> String {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else if let Some(rest) = url.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        url.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_video_id_from_urls() {
        assert_eq!(
            extract_video_id("https://www.bilibili.com/video/BV1GJ411x7h7?spm_id_from=333.999"),
            Some(VideoId::Bvid("BV1GJ411x7h7".to_string()))
        );
        assert_eq!(
            extract_video_id("https://m.bilibili.com/video/BV17x411w7KC?buvid=xyz"),
            Some(VideoId::Bvid("BV17x411w7KC".to_string()))
        );
        assert_eq!(
            extract_video_id("https://www.bilibili.com/video/av170001/"),
            Some(VideoId::Aid(170001))
        );
        assert_eq!(
            extract_video_id("https://www.bilibili.com/list/watchlater?bvid=BV1GJ411x7h7"),
            Some(VideoId::Bvid("BV1GJ411x7h7".to_string()))
        );
        // 裸标识也认（CLI 直接传 BV 号）
        assert_eq!(
            extract_video_id(" BV1GJ411x7h7 "),
            Some(VideoId::Bvid("BV1GJ411x7h7".to_string()))
        );
        assert_eq!(extract_video_id("av170001"), Some(VideoId::Aid(170001)));
        // 非法/不支持的链接
        assert_eq!(extract_video_id("https://www.bilibili.com/video/av0"), None);
        assert_eq!(extract_video_id("https://www.bilibili.com/bangumi/play/ss12345"), None);
        assert_eq!(extract_video_id("https://example.com/foo"), None);
    }

    #[test]
    fn extracts_bvid_from_short_link_landing_text() {
        let page = r#"<script>location.href="https://www.bilibili.com/video/BV1GJ411x7h7?share_source=copy";</script>"#;
        assert_eq!(
            find_target_in_page(page).as_deref(),
            Some("https://www.bilibili.com/video/BV1GJ411x7h7?share_source=copy")
        );
        assert_eq!(find_bv_in_text("乱码 BV1GJ411x7h7 尾巴"), Some("BV1GJ411x7h7".to_string()));
        assert_eq!(find_bv_in_text("没有视频号 https://b23.tv/abc"), None);
    }

    #[test]
    fn recognizes_short_links() {
        assert!(is_short_link("https://b23.tv/BV1GJ411x7h7"));
        assert!(is_short_link("https://bili2233.cn/AbCdEf"));
        assert!(!is_short_link("https://www.bilibili.com/video/BV1GJ411x7h7"));
        assert_eq!(with_scheme("b23.tv/AbCdEf"), "https://b23.tv/AbCdEf");
        assert_eq!(with_scheme("https://b23.tv/AbCdEf"), "https://b23.tv/AbCdEf");
    }

    #[test]
    fn quality_labels_match_kotlin() {
        assert_eq!(quality_label(16), "360P");
        assert_eq!(quality_label(64), "720P");
        assert_eq!(quality_label(80), "1080P");
        assert_eq!(quality_label(120), "4K");
        assert_eq!(quality_label(0), "");
        assert_eq!(quality_label(999), "画质 999");
    }

    #[test]
    fn builds_single_and_multi_part_durl_streams() {
        let single = vec![json!({"order": 1, "url": "//upos-sz.bilivideo.com/a.mp4"})];
        let streams = build_streams(&single, "720P", "").unwrap();
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].kind, "mp4");
        assert_eq!(streams[0].label, "720P");
        assert_eq!(streams[0].url, "https://upos-sz.bilivideo.com/a.mp4");
        assert!(streams[0]
            .headers
            .iter()
            .any(|(key, value)| key == "Referer" && value == REFERER_BILI));

        let multi = vec![
            json!({"url": "https://a/1.mp4"}),
            json!({"url": "https://a/2.mp4"}),
            json!({"url": "", "backup_url": ["https://a/3.mp4"]}),
        ];
        let streams = build_streams(&multi, "1080P", "").unwrap();
        assert_eq!(streams.len(), 3);
        assert_eq!(streams[0].label, "1080P 第1/3段");
        assert_eq!(streams[2].label, "1080P 第3/3段");
        assert_eq!(streams[2].url, "https://a/3.mp4");

        // 全部为空 = 风控/需要登录
        let empty = vec![json!({"url": ""})];
        assert!(build_streams(&empty, "", "").is_err());
    }

    #[test]
    fn upgrades_display_urls_to_https() {
        assert_eq!(https_url("//i0.hdslb.com/a.jpg"), "https://i0.hdslb.com/a.jpg");
        assert_eq!(https_url("https://i0.hdslb.com/a.jpg"), "https://i0.hdslb.com/a.jpg");
        assert_eq!(secure_url("http://i1.hdslb.com/a.jpg"), "https://i1.hdslb.com/a.jpg");
        assert_eq!(secure_url(""), "");
    }
}
