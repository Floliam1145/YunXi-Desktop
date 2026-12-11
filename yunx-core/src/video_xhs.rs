//! 小红书笔记解析：视频笔记 → `streams`，图文笔记 → `images`（去水印原图）。
//!
//! 移植自 Kotlin 版 `core/src/main/kotlin/com/yunx/app/data/network/video/XhsParser.kt`
//! （YunX 云析，AGPL-3.0）。不走私有 API，直接 GET 分享页，从 HTML 内嵌的
//! `window.__INITIAL_STATE__` 里取数据，两条路径与 Kotlin 一致：
//! - `/explore/<id>?<原查询串>`：桌面 UA，数据在 `note.noteDetailMap[<id>].note`；
//! - `/discovery/item/<id>?<原查询串>`：iPhone UA + XHR 头，数据在 `noteData.data.noteData`。
//!   先 explore、失败再 discovery；任一命中就返回。
//!
//! 关键点（都来自 Kotlin 的实测结论）：
//! - 分享链接里的 `xsec_token` **必须原样带上**，缺了/过期会被登录墙拦下；
//! - 未登录时会被 302 到 `/login`、`/website-login/captcha`，页面里没有 `__INITIAL_STATE__`，
//!   这里按最终地址识别成「请先登录」而不是「内容已删除」；
//! - 内嵌 JSON 混有裸 `undefined`，先整体替换成 `null` 再解析；
//! - 图集原图要拿图片 ID 换 CDN 域名（`sns-img-bd.xhscdn.com/<id>`）去水印，并对换算后的地址
//!   HEAD 探测：404/410 时回退平台原始地址（宁可带水印也要能下载）。
//!
//! 已知差异（相对 Kotlin）：
//! - Rust 侧 `VideoInfo` 没有正文/时间戳/头像/notice 字段：笔记正文不返回；「N 张图片没有可用的
//!   去水印原图，已改用平台地址」这条降级提示没有地方放，调用方只能看到最终 URL；
//! - `VideoInfo.images` 只有 URL，无法像 Kotlin `VideoMedia.headers` 那样逐张携带 Referer/Cookie，
//!   图集下载需要的请求头通过 [`image_headers`] 暴露；
//! - 图片直链统一升级为 https（Kotlin `VideoHttp.secureUrl` 的同款处理；小红书 SSR 里会出现
//!   `http://sns-webpic-qc.xhscdn.com/...` 的明文地址）；
//! - discovery 路径也补上了「是视频笔记却没取到直链就报错、不退回封面图」的保护（Kotlin 只在
//!   explore 路径做了这个判断）。

use anyhow::{bail, Context, Result};
use futures_util::future::join_all;
use serde_json::Value;
use std::time::Duration;

use crate::video::{VideoInfo, VideoPlatform, VideoStream};

/// 桌面 Chrome UA：小红书分享页用桌面 UA 才下发完整 SSR。
const UA_CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// iPhone UA：discovery 路径与参考实现一致，用 iOS UA 拿到的 SSR 结构最稳。
const UA_IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) \
     AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";

/// 分享页请求的 accept（对齐 Kotlin XhsParser.ACCEPT）。
const ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,\
     image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7";

/// 小红书网页主域。
const XHS_HOME: &str = "https://www.xiaohongshu.com";

/// 去水印原图 CDN：`sns-img-bd.xhscdn.com/<图片ID>` 直接返回原始图（不带网页处理规格）。
const XHS_IMAGE_CDN: &str = "https://sns-img-bd.xhscdn.com";

/// 分享页 Referer（媒体 CDN 也按它校验）。
const REFERER: &str = "https://www.xiaohongshu.com/";

/// 最终地址命中这些片段 = 被登录墙/风控拦下（不是作品被删）。
const LOGIN_WALL_MARKERS: [&str; 3] = ["/login", "website-login", "captcha"];

/// 探测去水印原图时视为「图已不存在」的状态码（实测该 CDN 对无效 ID 返回 404）。
const MISSING_IMAGE_STATUS: [u16; 2] = [404, 410];

/// 清晰度优先级：h265 无水印、h264 有水印（与参考实现取值顺序一致）。
const STREAM_ORDER: [(&str, &str); 4] = [
    ("h265", "H.265"),
    ("h264", "H.264"),
    ("av1", "AV1"),
    ("h266", "H.266"),
];

// ---------------------------------------------------------------------------
// 公开入口
// ---------------------------------------------------------------------------

/// 解析一条小红书笔记链接，返回视频流或图集。
///
/// `url` 可以是纯链接，也可以是整段分享文案（内部取第一个 http(s) 链接；`xhslink.com` 短链会先展开）。
/// `cookie` 是小红书账号的完整 Cookie 头；未登录也能尝试，但大概率会被登录墙拦下并给出明确提示。
pub async fn parse(url: &str, cookie: &str) -> Result<VideoInfo> {
    let cookie = cookie.trim();
    let long_url = resolve_input(url).await?;
    let link = parse_link(&long_url)?;

    let client = http_client().context("创建小红书 HTTP 客户端失败")?;

    // 先 explore、失败再 discovery（两条路径风控策略不同）；「要求登录」是同一道门，不重试第二条
    let explore_error = match parse_explore(&client, &link, cookie).await {
        Ok(info) => return Ok(info),
        Err(error) => {
            if error.kind == ErrKind::Unsupported {
                return Err(error.into_anyhow());
            }
            error
        }
    };
    match parse_discovery(&client, &link, cookie).await {
        Ok(info) => Ok(info),
        Err(error) => {
            if error.kind == ErrKind::Unsupported {
                return Err(error.into_anyhow());
            }
            // 与 Kotlin 一致：优先报 discovery 的错误（explore 的信息通常更含糊）
            let _ = explore_error;
            Err(error.into_anyhow())
        }
    }
}

/// 图集直链需要的请求头。
///
/// `VideoInfo.images` 只有 URL，没有 `VideoStream.headers` 那样的逐项请求头位置；下载图集时请把这些
/// 头一并交给下载器（小红书 CDN 主要认 Referer，带上 Cookie 更稳）。
pub fn image_headers(cookie: &str) -> Vec<(String, String)> {
    media_headers(cookie.trim())
}

// ---------------------------------------------------------------------------
// 内部错误：区分「登录墙/风控/不存在」以便决定是否重试另一条路径
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrKind {
    Blocked,
    NotFound,
    Network,
    Unsupported,
    Unknown,
}

#[derive(Debug)]
struct XhsError {
    kind: ErrKind,
    message: String,
}

impl XhsError {
    fn new(kind: ErrKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    fn blocked(message: impl Into<String>) -> Self {
        Self::new(ErrKind::Blocked, message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrKind::NotFound, message)
    }

    fn network(message: impl Into<String>) -> Self {
        Self::new(ErrKind::Network, message)
    }

    fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrKind::Unsupported, message)
    }

    fn unknown(message: impl Into<String>) -> Self {
        Self::new(ErrKind::Unknown, message)
    }

    fn into_anyhow(self) -> anyhow::Error {
        anyhow::anyhow!("{}", self.message)
    }
}

type XhsResult<T> = std::result::Result<T, XhsError>;

// ---------------------------------------------------------------------------
// 链接识别 / 短链展开
// ---------------------------------------------------------------------------

/// 一条笔记链接：id + 原始查询串（必须保留 `xsec_token`）。
#[derive(Debug, PartialEq, Eq)]
struct XhsLink {
    id: String,
    /// 含前导 `?`，没有查询串时为空串。
    query: String,
}

/// 从（可能带分享文案的）入参里识别笔记 id 与查询串。
fn parse_link(input: &str) -> Result<XhsLink> {
    let url = extract_url(input);
    if find_ignore_ascii_case(&url, "xiaohongshu.com").is_none() {
        bail!("不是小红书链接：{url}");
    }
    for marker in ["/explore/", "/discovery/item/", "/discovery/"] {
        let Some(pos) = find_ignore_ascii_case(&url, marker) else {
            continue;
        };
        let rest = &url[pos + marker.len()..];
        let id = rest
            .split(|c| matches!(c, '?' | '&' | '#' | '/'))
            .next()
            .unwrap_or("");
        // 对齐 Kotlin 正则 `([0-9a-zA-Z]{10,})`
        if id.len() >= 10 && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Ok(XhsLink {
                id: id.to_string(),
                query: query_of(&url),
            });
        }
    }
    bail!("不支持的小红书链接形态（需要 /explore/<id> 或 /discovery/item/<id>）：{url}")
}

/// 原链接的查询串（含 `xsec_token`，含前导 `?`）；没有则空串。
fn query_of(url: &str) -> String {
    let Some(pos) = url.find('?') else {
        return String::new();
    };
    let query = &url[pos..];
    let query = query.split('#').next().unwrap_or(query);
    query.to_string()
}

/// `xhslink.com` / `xhslink.cn` 短链先展开成真实笔记地址（等价 Kotlin `VideoHttp.expandRedirect`）。
async fn resolve_input(input: &str) -> Result<String> {
    let url = extract_url(input);
    let is_short = find_ignore_ascii_case(&url, "xhslink.com").is_some()
        || find_ignore_ascii_case(&url, "xhslink.cn").is_some();
    if !is_short {
        return Ok(url);
    }

    let client = no_redirect_client()?;
    let response = client
        .get(&url)
        .header(reqwest::header::USER_AGENT, UA_CHROME)
        .send()
        .await
        .with_context(|| format!("请求小红书短链失败：{url}"))?;
    let status = response.status().as_u16();
    if (300..=399).contains(&status) {
        if let Some(location) = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
        {
            if !location.trim().is_empty() {
                return Ok(join_location(&url, location));
            }
        }
    }
    bail!("小红书短链展开失败，请直接粘贴完整笔记链接：{url}")
}

/// 把重定向 `Location` 补成绝对地址（支持相对路径与协议相对地址）。
fn join_location(base: &str, location: &str) -> String {
    if location.starts_with("http://") || location.starts_with("https://") {
        location.to_string()
    } else if let Some(rest) = location.strip_prefix("//") {
        format!("https:{rest}")
    } else {
        // 相对地址按短链所在的 xhslink 域拼不出目标，统一按主域补全（跨域跳转本身是 Location 给全的）
        let _ = base;
        if location.starts_with('/') {
            format!("{XHS_HOME}{location}")
        } else {
            format!("{XHS_HOME}/{location}")
        }
    }
}

// ---------------------------------------------------------------------------
// 两条解析路径
// ---------------------------------------------------------------------------

/// explore 路径：重建 `/explore/<id>?<原查询串>`（桌面 UA）。
async fn parse_explore(
    client: &reqwest::Client,
    link: &XhsLink,
    cookie: &str,
) -> XhsResult<VideoInfo> {
    let url = format!("{XHS_HOME}/explore/{}{}", link.id, link.query);
    let html = fetch_page(client, &url, &explore_headers(cookie)).await?;
    let state = extract_initial_state(&html)?;

    let note = node_path(&state, &["note", "noteDetailMap"])
        .and_then(|map| map.get(link.id.as_str()))
        .and_then(|entry| entry.get("note"))
        .filter(|note| note.is_object())
        .ok_or_else(|| XhsError::not_found("小红书页面里没有该笔记数据"))?;
    build_from_explore(client, note, cookie).await
}

/// discovery 路径：重建 `/discovery/item/<id>?<原查询串>`（iPhone UA + XHR 头）。
async fn parse_discovery(
    client: &reqwest::Client,
    link: &XhsLink,
    cookie: &str,
) -> XhsResult<VideoInfo> {
    let url = format!("{XHS_HOME}/discovery/item/{}{}", link.id, link.query);
    let html = fetch_page(client, &url, &discovery_headers(cookie)).await?;
    let state = extract_initial_state(&html)?;
    build_from_discovery(client, &state, cookie).await
}

/// 取分享页，并把「被登录墙拦住」识别出来（按最终地址判断，而不是把页面内容报成「已删除」）。
async fn fetch_page(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
) -> XhsResult<String> {
    let response = apply(client.get(url), headers)
        .send()
        .await
        .map_err(|error| XhsError::network(format!("请求小红书页面失败：{error}")))?;
    let status = response.status().as_u16();
    if !(200..=299).contains(&status) {
        return Err(xhs_http_error(status));
    }
    let final_url = response.url().to_string();
    if LOGIN_WALL_MARKERS
        .iter()
        .any(|marker| final_url.contains(marker))
    {
        return Err(XhsError::unsupported(
            "小红书要求登录后才能查看笔记内容，请先到「账号」页登录小红书",
        ));
    }
    response
        .text()
        .await
        .map_err(|error| XhsError::network(format!("读取小红书页面失败：{error}")))
}

/// 抠出 `window.__INITIAL_STATE__` 并解析（先把裸 `undefined` 换成 `null`）。
fn extract_initial_state(html: &str) -> XhsResult<Value> {
    const KEY: &str = "window.__INITIAL_STATE__";
    let start = html
        .find(KEY)
        .ok_or_else(|| XhsError::unknown("小红书页面里没有笔记数据（可能被风控拦截或页面改版）"))?;
    let after_key = &html[start + KEY.len()..];
    let eq = after_key
        .find('=')
        .ok_or_else(|| XhsError::unknown("小红书页面数据格式异常（缺少初始化赋值）"))?;
    let after_eq = &after_key[eq + 1..];
    let end = after_eq
        .find("</script>")
        .ok_or_else(|| XhsError::unknown("小红书页面数据格式异常（缺少结束标记）"))?;
    let raw = after_eq[..end].trim().trim_end_matches(';').trim();
    // JS 字面量 undefined 不是合法 JSON，参考实现也是整体替换成 null
    let json_text = raw.replace("undefined", "null");
    serde_json::from_str(&json_text)
        .map_err(|error| XhsError::unknown(format!("小红书页面数据解析失败：{error}")))
}

/// explore 形态的组装：视频优先，否则图集（去水印原图）。
async fn build_from_explore(
    client: &reqwest::Client,
    note: &Value,
    cookie: &str,
) -> XhsResult<VideoInfo> {
    let media_headers = media_headers(cookie);
    let title = as_str(note, "title");
    let raw_images = collect_image_urls(note.get("imageList"), raw_image_url_of);

    let mut streams = Vec::new();
    let mut images = Vec::new();
    let mut cover = String::new();

    if let Some((video_url, quality)) = pick_video(note) {
        // 参考实现用首图当视频封面；封面只是展示用，不逐张探测可用性
        cover = raw_images
            .first()
            .map(|raw| watermark_free_or_raw(raw))
            .unwrap_or_default();
        streams.push(VideoStream {
            label: quality.to_string(),
            kind: stream_kind(&video_url).to_string(),
            url: secure_url(&video_url),
            headers: media_headers.clone(),
        });
    } else if is_video_note(note) {
        // 是视频笔记却没取到直链：明确报错，不要退回封面图（比报错更误导用户）
        return Err(XhsError::unknown(
            "小红书视频笔记没有取到视频直链（笔记里有 video 字段，但 media.stream 里没有可用地址）",
        ));
    } else {
        let (urls, _fallback_count) = resolve_images(client, &raw_images, &media_headers).await;
        images = urls;
    }

    Ok(VideoInfo {
        platform: VideoPlatform::Xhs.name().to_string(),
        platform_label: VideoPlatform::Xhs.label().to_string(),
        title,
        author: get_obj(note, "user")
            .map(|user| as_str(user, "nickname"))
            .unwrap_or_default(),
        cover,
        streams,
        images,
        image_headers: Vec::new(),
    })
}

/// discovery 形态的组装：数据比 explore 多嵌一层，作者字段是 `nickName`。
async fn build_from_discovery(
    client: &reqwest::Client,
    state: &Value,
    cookie: &str,
) -> XhsResult<VideoInfo> {
    let note_root = get_obj(state, "noteData")
        .ok_or_else(|| XhsError::not_found("小红书分享链接失效或内容已删除"))?;
    let note = get_obj(note_root, "data")
        .and_then(|data| get_obj(data, "noteData"))
        .ok_or_else(|| XhsError::not_found("小红书页面里没有笔记数据（内容可能已删除）"))?;

    let media_headers = media_headers(cookie);
    let title = as_str(note, "title");
    let raw_note_images = collect_image_urls(note.get("imageList"), raw_image_url_of);
    // preload 里的图只有一张、最干净，参考实现只拿它当视频封面
    let preload_images = get_obj(note_root, "normalNotePreloadData")
        .and_then(|preload| preload.get("imagesList"))
        .map(|array| {
            collect_image_urls(Some(array), |item| {
                let large = as_str(item, "urlSizeLarge");
                if large.is_empty() {
                    as_str(item, "url")
                } else {
                    large
                }
            })
        })
        .unwrap_or_default();

    let mut streams = Vec::new();
    let mut images = Vec::new();
    let mut cover = String::new();

    if let Some((video_url, quality)) = pick_video(note) {
        let cover_source = if preload_images.is_empty() {
            raw_note_images.first()
        } else {
            preload_images.first()
        };
        cover = cover_source
            .map(|raw| watermark_free_or_raw(raw))
            .unwrap_or_default();
        streams.push(VideoStream {
            label: quality.to_string(),
            kind: stream_kind(&video_url).to_string(),
            url: secure_url(&video_url),
            headers: media_headers.clone(),
        });
    } else if is_video_note(note) {
        // 与 explore 路径保持一致的防护（Kotlin discovery 分支原本没有这一判断）
        return Err(XhsError::unknown(
            "小红书视频笔记没有取到视频直链（笔记里有 video 字段，但 media.stream 里没有可用地址）",
        ));
    } else {
        let (urls, _fallback_count) =
            resolve_images(client, &raw_note_images, &media_headers).await;
        images = urls;
    }

    Ok(VideoInfo {
        platform: VideoPlatform::Xhs.name().to_string(),
        platform_label: VideoPlatform::Xhs.label().to_string(),
        title,
        author: get_obj(note, "user")
            .map(|user| as_str(user, "nickName"))
            .unwrap_or_default(),
        cover,
        streams,
        images,
        image_headers: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// 视频 / 图片字段提取
// ---------------------------------------------------------------------------

/// 这条笔记是不是视频笔记：判据是「有没有 `video` 对象」，不是 `type == "video"`
/// （`type` 在不同路径/版本下取值不一致，拿它当闸门会静默退化成只解析封面图）。
fn is_video_note(note: &Value) -> bool {
    get_obj(note, "video").is_some()
}

/// 取视频直链：`video.media.stream` 按 h265 → h264 → av1 → h266 取第一条 masterUrl。
fn pick_video(note: &Value) -> Option<(String, &'static str)> {
    let stream = get_obj(note, "video")
        .and_then(|video| get_obj(video, "media"))
        .and_then(|media| get_obj(media, "stream"))?;
    for (key, quality) in STREAM_ORDER {
        let Some(first) = stream
            .get(key)
            .and_then(|value| value.as_array())
            .and_then(|array| array.first())
        else {
            continue;
        };
        // 字段名历史上出现过两种写法，都认
        let mut url = as_str(first, "masterUrl");
        if url.is_empty() {
            url = as_str(first, "master_url");
        }
        if !url.trim().is_empty() {
            return Some((url, quality));
        }
    }
    None
}

/// 图集里一张图的**原始**地址（两个形态字段名不同：explore 是 `urlDefault`、discovery 是 `url`）。
fn raw_image_url_of(item: &Value) -> String {
    let default_url = as_str(item, "urlDefault");
    if default_url.is_empty() {
        as_str(item, "url")
    } else {
        default_url
    }
}

/// 从 JSON 数组里按 `pick` 提取非空 URL 列表（保持原顺序）。
fn collect_image_urls<F>(array: Option<&Value>, pick: F) -> Vec<String>
where
    F: Fn(&Value) -> String,
{
    let Some(array) = array.and_then(|value| value.as_array()) else {
        return Vec::new();
    };
    array
        .iter()
        .map(&pick)
        .filter(|url| !url.trim().is_empty())
        .collect()
}

// ---------------------------------------------------------------------------
// 去水印原图换算 + 探测
// ---------------------------------------------------------------------------

/// 把一批图集原始地址换算成去水印原图并逐张探测可用性（并行 HEAD）。
///
/// 返回 `(最终地址列表, 回退条数)`：换算取不到图片 ID（本来就是原图地址）时无需探测；换算成功但
/// 探测到 404/410 时回退原始地址并计数。探测超时/网络抖动/405 都按「可用」处理，不白白降级。
async fn resolve_images(
    client: &reqwest::Client,
    raw_items: &[String],
    headers: &[(String, String)],
) -> (Vec<String>, usize) {
    if raw_items.is_empty() {
        return (Vec::new(), 0);
    }
    let futures = raw_items.iter().map(|raw| {
        let raw = raw.clone();
        let client = client.clone();
        let headers = headers.to_vec();
        async move {
            let clean = watermark_free_or_raw(&raw);
            if clean == raw {
                // 取不到图片 ID（本来就是原图地址）：没有换算空间，也无需探测
                (secure_url(&raw), false)
            } else if probe_missing(&client, &clean, &headers).await {
                // 去水印原图确实不存在 → 回退原始地址并记一次降级
                (secure_url(&raw), true)
            } else {
                (secure_url(&clean), false)
            }
        }
    });
    let resolved = join_all(futures).await;
    let fallback_count = resolved.iter().filter(|(_, fallback)| *fallback).count();
    (
        resolved.into_iter().map(|(url, _)| url).collect(),
        fallback_count,
    )
}

/// 探测去水印原图是否**已不存在**：只认 404/410（与「不存在」的判据一致）。
async fn probe_missing(client: &reqwest::Client, url: &str, headers: &[(String, String)]) -> bool {
    match apply(client.head(url), headers).send().await {
        Ok(response) => MISSING_IMAGE_STATUS.contains(&response.status().as_u16()),
        Err(_) => false,
    }
}

/// 把带处理规格的图片地址换算成去水印原图；取不到图片 ID 时原样返回。
///
/// `urlDefault` / `url` 是带网页处理规格的图（形如 `...!nd_dft_wlteh_webp_3`），叠不叠水印由服务端
/// 按会话决定。原图要拿**图片 ID** 换域名取：`https://sns-img-bd.xhscdn.com/<图片ID>`（不带处理规格）。
/// 取法照搬 XHS-Downloader 的 `Image.__extract_image_token`：丢掉 scheme/host 之后的前两段路径
/// （时间戳桶 + 散列），再截掉 `!` 起的水印处理规格。
fn watermark_free_or_raw(raw: &str) -> String {
    if raw.trim().is_empty() {
        return raw.to_string();
    }
    // "host/202501011200/0f5e/<图片ID>!<处理规格>" → 丢掉前两段路径，再截掉 "!" 之后
    let after_scheme = raw.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let path = after_scheme
        .split_once('/')
        .map(|(_, rest)| rest)
        .unwrap_or("");
    let image_id = path
        .split('/')
        .skip(2)
        .collect::<Vec<_>>()
        .join("/")
        .split('!')
        .next()
        .unwrap_or("")
        .to_string();
    if image_id.is_empty() {
        raw.to_string()
    } else {
        format!("{XHS_IMAGE_CDN}/{image_id}")
    }
}

// ---------------------------------------------------------------------------
// 请求头 / 公共小工具
// ---------------------------------------------------------------------------

/// explore 路径请求头（桌面 UA，对齐 Kotlin `exploreHeaders`）。
fn explore_headers(cookie: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("User-Agent".to_string(), UA_CHROME.to_string()),
        ("accept".to_string(), ACCEPT.to_string()),
        ("Referer".to_string(), REFERER.to_string()),
    ];
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    headers
}

/// discovery 路径请求头（iPhone UA + origin / XHR / sec-fetch-*）。
fn discovery_headers(cookie: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("User-Agent".to_string(), UA_IPHONE.to_string()),
        ("accept".to_string(), ACCEPT.to_string()),
        ("Referer".to_string(), REFERER.to_string()),
        ("origin".to_string(), XHS_HOME.to_string()),
        ("x-requested-with".to_string(), "XMLHttpRequest".to_string()),
        ("sec-fetch-site".to_string(), "same-origin".to_string()),
        ("sec-fetch-mode".to_string(), "cors".to_string()),
        ("sec-fetch-dest".to_string(), "empty".to_string()),
    ];
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    headers
}

/// 媒体直链请求头（视频 CDN / 图集 CDN 都按 Referer + Cookie 校验）。
fn media_headers(cookie: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("User-Agent".to_string(), UA_CHROME.to_string()),
        ("Referer".to_string(), REFERER.to_string()),
    ];
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    headers
}

/// 把 HTTP 状态码翻译成面向用户的中文错误。
fn xhs_http_error(status: u16) -> XhsError {
    match status {
        403 | 418 | 429 => XhsError::blocked(format!("小红书笔记被风控拦截（HTTP {status}）")),
        404 | 410 => XhsError::not_found(format!("小红书笔记不存在（HTTP {status}）")),
        _ => XhsError::unknown(format!("小红书笔记请求失败（HTTP {status}）")),
    }
}

/// 普通请求客户端（超时 25 秒，跟随重定向——需要看最终地址判断登录墙）。
fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(UA_CHROME)
        .timeout(Duration::from_secs(25))
        .build()
        .context("创建小红书 HTTP 客户端失败")
}

/// 不跟随重定向的客户端：只看短链的 302 Location。
fn no_redirect_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(UA_CHROME)
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("创建小红书 HTTP 客户端失败")
}

/// 给请求批量加头。
fn apply(
    mut request: reqwest::RequestBuilder,
    headers: &[(String, String)],
) -> reqwest::RequestBuilder {
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    request
}

/// `JSONObject.optJSONObject(key)` 的等价物（只有对象才认）。
fn get_obj<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|nested| nested.is_object())
}

/// 按路径逐层取对象节点（`node_path(&state, &["note", "noteDetailMap"])`）。
fn node_path<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

/// `JSONObject.optString` 的等价物：显式 null / 空串都归为空串。
fn as_str(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) if !text.is_empty() && text != "null" => text.clone(),
        _ => String::new(),
    }
}

/// 从整段分享文案里取出第一个 http(s) 链接，并去掉尾部标点。
fn extract_url(input: &str) -> String {
    let trimmed = input.trim();
    let start = match trimmed.find("http://") {
        Some(pos) => pos,
        None => match trimmed.find("https://") {
            Some(pos) => pos,
            None => return trimmed.to_string(),
        },
    };
    let rest = &trimmed[start..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let mut url = rest[..end].to_string();
    while url
        .chars()
        .last()
        .is_some_and(|c| "。，,；;)]}\"'、！？…".contains(c))
    {
        url.pop();
    }
    url
}

/// ASCII 大小写不敏感的 `find`（不引入 regex crate）。
fn find_ignore_ascii_case(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let haystack_bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    if needle_bytes.len() > haystack_bytes.len() {
        return None;
    }
    (0..=haystack_bytes.len() - needle_bytes.len()).find(|&index| {
        haystack.is_char_boundary(index)
            && haystack_bytes[index..index + needle_bytes.len()].eq_ignore_ascii_case(needle_bytes)
    })
}

/// 直链协议归一化：协议相对地址补 https，明文 http 升级成 https（对齐 Kotlin `VideoHttp.secureUrl`）。
fn secure_url(url: &str) -> String {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("//") {
        format!("https:{rest}")
    } else if let Some(rest) = url.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        url.to_string()
    }
}

/// 直链对应的媒体类型（m3u8 → hls，其余按 mp4）。
fn stream_kind(url: &str) -> &'static str {
    if url.to_ascii_lowercase().contains("m3u8") {
        "hls"
    } else {
        "mp4"
    }
}

// ---------------------------------------------------------------------------
// 单测（纯 URL / 字段解析，不联网）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_explore_link_keeps_xsec_token() {
        let link = parse_link(
            "https://www.xiaohongshu.com/explore/65f0a1b2c3d4e5f6a7b8c9d0?xsec_token=AB123&xsec_source=pc_feed",
        )
        .unwrap();
        assert_eq!(link.id, "65f0a1b2c3d4e5f6a7b8c9d0");
        assert_eq!(link.query, "?xsec_token=AB123&xsec_source=pc_feed");
    }

    #[test]
    fn parse_discovery_link_from_share_text() {
        let text = "复制后打开小红书 https://www.xiaohongshu.com/discovery/item/65f0a1b2c3d4e5f6a7b8c9d0?xsec_token=CD456。";
        let link = parse_link(text).unwrap();
        assert_eq!(link.id, "65f0a1b2c3d4e5f6a7b8c9d0");
        assert_eq!(link.query, "?xsec_token=CD456");
        // 不带查询串 / 不支持的形态
        let link =
            parse_link("https://www.xiaohongshu.com/explore/65f0a1b2c3d4e5f6a7b8c9d0").unwrap();
        assert!(link.query.is_empty());
        assert!(parse_link("https://www.xiaohongshu.com/user/profile/abc").is_err());
    }

    #[test]
    fn watermark_free_url_extracts_image_id() {
        // 时间戳桶 + 散列 + 图片 ID + 网页处理规格 → CDN 原图
        let raw =
            "http://sns-webpic-qc.xhscdn.com/202501011200/0f5e/1040g2sg31abc!nd_dft_wlteh_webp_3";
        assert_eq!(
            watermark_free_or_raw(raw),
            "https://sns-img-bd.xhscdn.com/1040g2sg31abc"
        );
        // 本来就是原图地址（没有可换算的图片 ID）时原样返回
        let plain = "https://sns-img-bd.xhscdn.com/1040g2sg31abc";
        assert_eq!(watermark_free_or_raw(plain), plain);
    }
}
