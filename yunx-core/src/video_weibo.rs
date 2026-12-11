//! 微博内容解析：状态页（手机站 JSON 接口）、视频组件（fid）、tv 链接（mid→id）。
//!
//! 移植自 Kotlin 版 `core/src/main/kotlin/com/yunx/app/data/network/video/WeiboParser.kt`
//! （YunX 云析，AGPL-3.0），三条入参路径与 Kotlin 一一对应：
//! - `weibo.cn/status|statuses|detail/<id>`、`weibo.com/<uid>/<bid>` → 手机站 JSON 接口
//!   `m.weibo.cn/statuses/show`（伪装 XHR + **不跟随重定向**，跟随会被 302 到登录/验证页）；
//! - `video.weibo.com/show?fid=<fid>`、`weibo.com/tv/show/<fid>` → 视频组件接口
//!   `h5.video.weibo.com/api/component`（POST 表单，`data={"Component_Play_Playinfo":{"oid":"<fid>"}}`）；
//! - `weibo.com/tv/show/...?mid=<mid>` → 先按参考实现 `_mid2id` 把 mid 转成 id，再走状态页接口。
//!
//! 产物：
//! - 视频 → `streams`（mp4 直链；若接口只给 m3u8 则 `kind = "hls"`，交给 HLS 下载路径）；
//! - 九宫格/图集 → `images`（`pics[].large.url` 原图）。
//!
//! 已知差异（相对 Kotlin）：
//! - Rust 侧 `VideoInfo` 没有正文/时间戳/头像/文件名/notice 字段，这些信息只用于 Kotlin 界面，
//!   本模块不再解析（`created_at` / `real_date` 的日期解析随之省去）；
//! - `VideoInfo.images` 只有 URL，无法像 Kotlin `VideoMedia.headers` 那样逐张携带 Referer/Cookie，
//!   图集下载需要的请求头通过 [`image_headers`] 暴露给调用方（详见该函数注释）；
//! - Kotlin 的「转发微博只降级一层」逻辑保留（外层没媒体时才用被转发内容）；Live Photo
//!   （`pics[].videoSrc`）在 Rust 侧没有动态照片概念，这里只取静图；
//! - 视频流从「Kotlin 只取一条」改成「按清晰度返回多条」（1080P > 720P > 高清 > 标清，mp4 优先于
//!   m3u8），前端可以逐个选择下载；这是唯一一处主动扩展，解析口径本身不变。

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::video::{VideoInfo, VideoPlatform, VideoStream};

/// 桌面 Chrome UA：微博分享页/接口用桌面 UA 返回的数据最完整（对齐 Kotlin `VideoHttp.UA_CHROME`）。
const UA_CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 媒体直链（视频 CDN / 图床）要求的 Referer（对齐 Kotlin `WeiboParser.REFERER`）。
const REFERER: &str = "https://weibo.com/";

/// 视频组件接口的页面地址（fid 形态）。
const COMPONENT_API: &str = "https://h5.video.weibo.com/api/component";

// ---------------------------------------------------------------------------
// 公开入口
// ---------------------------------------------------------------------------

/// 解析一条微博链接，返回视频流与图集。
///
/// `url` 可以是纯链接，也可以是从微博 App 复制出来的整段分享文案（内部会取出第一个 http(s) 链接）；
/// `cookie` 是微博账号的完整 Cookie 头，未登录传空串（匿名也能解析公开微博，仅风控更严）。
pub async fn parse(url: &str, cookie: &str) -> Result<VideoInfo> {
    let cookie = cookie.trim();
    match parse_target(url)? {
        WeiboTarget::Status(id) => parse_status(&id, cookie).await,
        WeiboTarget::Fid(fid) => parse_fid(&fid, cookie).await,
        WeiboTarget::TvMid(mid) => {
            if !mid.bytes().all(|b| b.is_ascii_digit()) {
                bail!("微博 tv 链接里的 mid 不是纯数字：{mid}");
            }
            let id = mid2id(&mid);
            if id.is_empty() {
                bail!("无法把微博 mid 转成 id：{mid}");
            }
            parse_status(&id, cookie).await
        }
    }
}

/// 图集直链需要的请求头。
///
/// `VideoInfo.images` 只有 URL，没有 `VideoStream.headers` 那样的逐项请求头位置；桌面前端下载图集时
/// 请把这些头一并交给下载器。微博图床（`*.sinaimg.cn`）对 Referer 的校验比 Pixiv 宽松，但带上更稳。
pub fn image_headers(cookie: &str) -> Vec<(String, String)> {
    media_headers(cookie.trim())
}

// ---------------------------------------------------------------------------
// 链接识别
// ---------------------------------------------------------------------------

/// 微博三种入参形态（对齐 Kotlin `DetectedVideoLink.kind`：status / tv / fid）。
#[derive(Debug, PartialEq, Eq)]
enum WeiboTarget {
    /// 已有状态 id（bid 或数字 id），直接请求手机站 JSON。
    Status(String),
    /// 视频组件 fid，形如 `1034:5145615399845897`。
    Fid(String),
    /// tv 链接里的 mid（纯数字），需要先 mid→id。
    TvMid(String),
}

/// 识别入参属于哪条解析路径。
fn parse_target(input: &str) -> Result<WeiboTarget> {
    let url = extract_url(input);

    // 1) 视频组件：video.weibo.com/show?fid=1034:xxxx（对齐 Kotlin "fid" 规则）
    if find_ignore_ascii_case(&url, "video.weibo.com").is_some() {
        if let Some(fid) = query_param(&url, "fid") {
            let fid = fid.trim();
            if !fid.is_empty() {
                return Ok(WeiboTarget::Fid(fid.to_string()));
            }
        }
    }

    // 2) tv/show：带 mid 时走「mid → id → 状态页」；不带 mid 时路径里的 `1034:xxx` 本身就是 fid
    if let Some(pos) = find_ignore_ascii_case(&url, "/tv/show/") {
        let rest = &url[pos + "/tv/show/".len()..];
        let path_fid = rest
            .split(|c| matches!(c, '?' | '&' | '#' | '/'))
            .next()
            .unwrap_or("")
            .trim();
        if let Some(mid) = query_param(&url, "mid") {
            let mid = mid.trim();
            if !mid.is_empty() {
                return Ok(WeiboTarget::TvMid(mid.to_string()));
            }
        }
        if path_fid.contains(':') {
            return Ok(WeiboTarget::Fid(path_fid.to_string()));
        }
    }

    // 3) 手机站状态页：weibo.cn/status|statuses|detail/<id>
    if find_ignore_ascii_case(&url, "weibo.cn").is_some() {
        for marker in ["/statuses/", "/status/", "/detail/"] {
            if let Some(pos) = find_ignore_ascii_case(&url, marker) {
                let rest = &url[pos + marker.len()..];
                let id = rest
                    .split(|c| matches!(c, '?' | '&' | '#' | '/'))
                    .next()
                    .unwrap_or("");
                if is_status_id(id) {
                    return Ok(WeiboTarget::Status(id.to_string()));
                }
            }
        }
    }

    // 4) 网页版：weibo.com/<uid>/<bid>
    if find_ignore_ascii_case(&url, "weibo.com").is_some() {
        if let Some(bid) = weibo_status_bid(&url) {
            return Ok(WeiboTarget::Status(bid));
        }
    }

    bail!("不支持的微博链接形态：{url}")
}

/// 从 `weibo.com/<uid>/<bid>` 这种网页地址里取出 bid。
fn weibo_status_bid(url: &str) -> Option<String> {
    let pos = find_ignore_ascii_case(url, "weibo.com")?;
    let rest = url[pos + "weibo.com".len()..].trim_start_matches('/');
    let mut parts = rest.split('/');
    let uid = parts.next().unwrap_or("");
    let segment = parts.next().unwrap_or("");
    let bid = segment
        .split(|c| matches!(c, '?' | '&' | '#' | '/'))
        .next()
        .unwrap_or("");
    let valid = !uid.is_empty()
        && uid.bytes().all(|b| b.is_ascii_digit())
        && bid.len() >= 6
        && bid.bytes().all(|b| b.is_ascii_alphanumeric());
    if valid {
        Some(bid.to_string())
    } else {
        None
    }
}

/// 状态 id 的合法字符（对齐 Kotlin 正则 `[0-9a-zA-Z]+`）。
fn is_status_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

// ---------------------------------------------------------------------------
// 状态页（m.weibo.cn JSON）
// ---------------------------------------------------------------------------

/// 拉手机站 JSON 并组装结果（对齐 Kotlin `parseWeiboStatus` + `buildWeiboData`）。
async fn parse_status(weibo_id: &str, cookie: &str) -> Result<VideoInfo> {
    // 时间戳参数：减少被缓存 / 风控规则命中的概率（Kotlin 同款）
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let url = format!("https://m.weibo.cn/statuses/show?id={weibo_id}&_={timestamp}");

    let mut headers: Vec<(String, String)> = vec![
        (
            "accept".to_string(),
            "application/json, text/plain, */*".to_string(),
        ),
        (
            "referer".to_string(),
            format!("https://m.weibo.cn/detail/{weibo_id}"),
        ),
        ("origin".to_string(), "https://m.weibo.cn".to_string()),
        ("x-requested-with".to_string(), "XMLHttpRequest".to_string()),
        ("mweibo-pwa".to_string(), "1".to_string()),
        ("sec-fetch-site".to_string(), "same-origin".to_string()),
        ("sec-fetch-mode".to_string(), "cors".to_string()),
        ("sec-fetch-dest".to_string(), "empty".to_string()),
    ];
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }

    // ★ 不跟随重定向：跟随会被 302 到登录/验证页，既拿不到 JSON 也会把 Cookie 发给二跳域名
    let client = no_redirect_client()?;
    let response = apply(client.get(&url), &headers)
        .send()
        .await
        .with_context(|| format!("请求微博接口失败：{url}"))?;

    let status = response.status().as_u16();
    if status != 200 {
        bail!("{}", weibo_http_error(status));
    }

    // 状态 200 但 content-type 不是 JSON，说明被风控换成了验证页/网关页
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !content_type.contains("application/json") {
        bail!("微博接口返回的不是 JSON（content-type: {content_type}），多半被风控拦截");
    }

    let text = response.text().await.context("读取微博接口响应失败")?;
    let json: Value = serde_json::from_str(&text).context("微博返回数据解析失败")?;
    let data = json
        .get("data")
        .filter(|v| v.is_object())
        .ok_or_else(|| anyhow::anyhow!("微博内容不存在或已删除"))?;
    build_from_status(data, cookie, true)
}

/// 按参考实现 `build_weibo_data` 组装：page_info 视频 + pics 九宫格；外层没媒体时降级一层转发。
fn build_from_status(data: &Value, cookie: &str, allow_retweet: bool) -> Result<VideoInfo> {
    let media_headers = media_headers(cookie);
    let page_info = get_obj(data, "page_info");

    let title = page_info.map(|p| as_str(p, "title")).unwrap_or_default();
    let streams = page_info
        .and_then(|p| get_obj(p, "urls"))
        .map(|urls| streams_from_urls(urls, &media_headers))
        .unwrap_or_default();
    let images = collect_pic_images(data.get("pics"));

    // 转发微博：本项目没有嵌套结构，退化成「外层没有任何媒体时，直接用一层被转发内容」
    if streams.is_empty() && images.is_empty() && allow_retweet {
        if let Some(retweeted) = get_obj(data, "retweeted_status") {
            return build_from_status(retweeted, cookie, false);
        }
    }

    let user = get_obj(data, "user");
    let author = user.map(|u| as_str(u, "screen_name")).unwrap_or_default();
    let cover = page_info
        .and_then(|p| get_obj(p, "page_pic"))
        .map(|pic| https_url(&as_str(pic, "url")))
        .unwrap_or_default();

    Ok(VideoInfo {
        platform: VideoPlatform::Weibo.name().to_string(),
        platform_label: VideoPlatform::Weibo.label().to_string(),
        title,
        author,
        cover,
        streams,
        images,
        image_headers: Vec::new(),
    })
}

/// 九宫格原图：`pics[].large.url`（Kotlin 同字段）。
fn collect_pic_images(pics: Option<&Value>) -> Vec<String> {
    let Some(array) = pics.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut images = Vec::new();
    for pic in array {
        let url = pic
            .get("large")
            .and_then(|large| large.get("url"))
            .and_then(|url| url.as_str())
            .unwrap_or("");
        if !url.trim().is_empty() {
            images.push(https_url(url));
        }
    }
    images
}

// ---------------------------------------------------------------------------
// 视频组件（fid）
// ---------------------------------------------------------------------------

/// 拉视频组件接口并组装结果（对齐 Kotlin `parseVideoFid`）。
async fn parse_fid(fid: &str, cookie: &str) -> Result<VideoInfo> {
    let url = format!("{COMPONENT_API}?page=/show/{fid}");
    let mut headers: Vec<(String, String)> = vec![(
        "Referer".to_string(),
        format!("https://h5.video.weibo.com/show/{fid}"),
    )];
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }

    // 参考实现把整段 JSON 塞在名为 data 的表单字段里（表单编码由 reqwest 负责）
    let form_data = format!(r#"{{"Component_Play_Playinfo":{{"oid":"{fid}"}}}}"#);
    let form = [("data", form_data.as_str())];

    let client = http_client()?;
    let response = apply(client.post(&url), &headers)
        .form(&form)
        .send()
        .await
        .context("请求微博视频组件接口失败")?;
    let status = response.status().as_u16();
    if !(200..=299).contains(&status) {
        bail!("{}", weibo_http_error(status));
    }
    let text = response.text().await.context("读取微博视频接口响应失败")?;
    let json: Value = serde_json::from_str(&text).context("微博视频接口返回数据解析失败")?;
    let data = json
        .get("data")
        .and_then(|d| get_obj(d, "Component_Play_Playinfo"))
        .ok_or_else(|| anyhow::anyhow!("微博视频数据为空（作品可能已删除）"))?;

    let media_headers = media_headers(cookie);
    let title = as_str(data, "title");
    let cover = https_url(&as_str(data, "cover_image"));
    let author = get_obj(data, "reward")
        .and_then(|reward| get_obj(reward, "user"))
        .map(|user| as_str(user, "name"))
        .unwrap_or_default();

    // urls 是「码率 → 直链」字典；参考实现取第一条（码率最高），这里改成按清晰度排序取出全部
    let mut streams = get_obj(data, "urls")
        .map(|urls| streams_from_urls(urls, &media_headers))
        .unwrap_or_default();
    if streams.is_empty() {
        // stream_url 是最低码率兜底
        let fallback = https_url(&as_str(data, "stream_url"));
        if !fallback.is_empty() {
            streams.push(VideoStream {
                label: "默认".to_string(),
                kind: stream_kind(&fallback).to_string(),
                url: fallback,
                headers: media_headers.clone(),
            });
        }
    }

    Ok(VideoInfo {
        platform: VideoPlatform::Weibo.name().to_string(),
        platform_label: VideoPlatform::Weibo.label().to_string(),
        title,
        author,
        cover,
        streams,
        images: Vec::new(),
        image_headers: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// 共用小工具
// ---------------------------------------------------------------------------

/// 把 `urls`（码率 → 直链）字典转换成按清晰度降序的流列表，同一直链只保留一条。
///
/// Kotlin 只取字典第一条（注释说「第一条码率最高」；但 Rust 的 `serde_json` 默认按 key 排序，
/// 不能依赖插入顺序），因此这里显式按 key 里的清晰度打分排序，语义对齐 Kotlin 的意图。
fn streams_from_urls(urls: &Value, media_headers: &[(String, String)]) -> Vec<VideoStream> {
    let Some(map) = urls.as_object() else {
        return Vec::new();
    };
    let mut candidates: Vec<(u32, String, String, String)> = Vec::new();
    for (key, value) in map {
        let Some(raw) = value.as_str() else {
            continue;
        };
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let url = https_url(raw);
        if candidates.iter().any(|c| c.2 == url) {
            continue;
        }
        let kind = stream_kind(&url).to_string();
        let (mut score, label) = quality_of_key(key);
        // 同清晰度优先直链 mp4：可直接交给分片下载器，m3u8 还要多走一遍播放列表解析
        if kind == "hls" {
            score = score.saturating_sub(5);
        }
        candidates.push((score, label.to_string(), url, kind));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates
        .into_iter()
        .map(|(_, label, url, kind)| VideoStream {
            label,
            url,
            kind,
            headers: media_headers.to_vec(),
        })
        .collect()
}

/// 从码率 key 推断清晰度：`mp4_720p_mp4` → (90, "720P")。
fn quality_of_key(key: &str) -> (u32, &'static str) {
    let key = key.to_ascii_lowercase();
    if key.contains("1080") {
        (100, "1080P")
    } else if key.contains("720") {
        (90, "720P")
    } else if key.contains("hd") {
        (80, "高清")
    } else if key.contains("ld") || key.contains("sd") {
        (70, "标清")
    } else if key.contains("m3u8") || key.contains("hls") {
        (60, "HLS")
    } else if key.contains("mp4") {
        (50, "默认")
    } else {
        (10, "默认")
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

/// 微博直链常写成 `//f.video.weibocdn.com/...`，按参考实现的方式补协议。
fn https_url(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        String::new()
    } else if value.to_ascii_lowercase().starts_with("http") {
        value.to_string()
    } else {
        format!("https:{value}")
    }
}

/// 媒体直链请求头：UA + Referer + （登录时）Cookie（对齐 Kotlin `mediaHeaders`）。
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

/// 把 HTTP 状态码翻译成面向用户的中文错误（对齐 Kotlin `VideoHttp.requireSuccess` / 状态页分支）。
fn weibo_http_error(status: u16) -> String {
    match status {
        403 | 418 | 429 => {
            format!("微博被风控拦截（HTTP {status}），可更换 UA/Referer 或稍后重试")
        }
        404 | 410 => format!("微博内容不存在或已删除（HTTP {status}）"),
        _ => format!("微博数据获取失败（HTTP {status}）"),
    }
}

/// 普通请求客户端（超时对齐 `HttpClients.apiClient` 的移动端口径，取 25 秒）。
fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(UA_CHROME)
        .timeout(Duration::from_secs(25))
        .build()
        .context("创建微博 HTTP 客户端失败")
}

/// 不跟随重定向的客户端：状态页接口必须自己看 302（跟随会被带去登录/验证页）。
fn no_redirect_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(UA_CHROME)
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("创建微博 HTTP 客户端失败")
}

/// 给请求批量加头（header 值都是 String，避免多处重复循环）。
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

/// `JSONObject.optString` 的等价物：显式 null / 空串都归为空串（对齐 Kotlin 的 `str()` 扩展）。
fn as_str(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) if !text.is_empty() && text != "null" => text.clone(),
        _ => String::new(),
    }
}

/// 从整段分享文案里取出第一个 http(s) 链接，并去掉尾部的中文标点（对齐 Kotlin `VideoLinkParser`）。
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
    // 与 Kotlin VideoLinkParser.TRAILING 同一组字符
    while url
        .chars()
        .last()
        .is_some_and(|c| "。，,；;)]}\"'、！？…".contains(c))
    {
        url.pop();
    }
    url
}

/// 取查询串里的某个参数（`?key=v` / `&key=v`，忽略大小写；值到 `&`/`#` 为止）。
fn query_param(url: &str, key: &str) -> Option<String> {
    let query_start = url.find('?')?;
    let query = &url[query_start + 1..];
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        let (name, value) = match pair.split_once('=') {
            Some((name, value)) => (name, value),
            None => (pair, ""),
        };
        if name.eq_ignore_ascii_case(key) {
            return Some(value.to_string());
        }
    }
    None
}

/// ASCII 大小写不敏感的 `find`（不引入 regex crate；等价于 Kotlin 的 IGNORE_CASE 正则）。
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

// ---------------------------------------------------------------------------
// 微博 mid → id（参考实现 `_mid2id` 原样移植）
// ---------------------------------------------------------------------------

/// base62 编码，字母表与参考实现一致：`0-9 a-z A-Z`。
fn base62_encode(mut number: u64) -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    if number == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while number > 0 {
        digits.push(ALPHABET[(number % 62) as usize]);
        number /= 62;
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
}

/// 微博 mid → id：整体反转 → 每 7 位切一段 → 段内反转 → base62 编码（除最左段外左侧补零到 4 位）
/// → 段序反转后拼接。与参考实现 `_mid2id` 及微博官方 JS `mid2id` 逐字符一致。
fn mid2id(mid: &str) -> String {
    let reversed: Vec<char> = mid.chars().rev().collect();
    if reversed.is_empty() {
        return String::new();
    }
    let size = reversed.len().div_ceil(7);
    let mut chunks: Vec<String> = Vec::with_capacity(size);
    for index in 0..size {
        let start = index * 7;
        let end = ((index + 1) * 7).min(reversed.len());
        let piece: String = reversed[start..end].iter().rev().collect();
        // Kotlin 里是 `piece.toLong()`；mid 正常都是数字，异常输入按 0 处理，避免 panic
        let number: u64 = piece.parse().unwrap_or(0);
        let mut encoded = base62_encode(number);
        if index < size - 1 && encoded.len() < 4 {
            encoded = format!("{}{}", "0".repeat(4 - encoded.len()), encoded);
        }
        chunks.push(encoded);
    }
    chunks.reverse();
    chunks.concat()
}

// ---------------------------------------------------------------------------
// 单测（纯 URL / mid 解析，不联网）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_target_covers_three_paths() {
        // fid：视频组件直链
        assert_eq!(
            parse_target("https://video.weibo.com/show?fid=1034:5145615399845897").unwrap(),
            WeiboTarget::Fid("1034:5145615399845897".to_string())
        );
        // tv：带 mid 时先 mid→id
        assert_eq!(
            parse_target("https://weibo.com/tv/show/1034:5145615399845897?mid=5145615399845897")
                .unwrap(),
            WeiboTarget::TvMid("5145615399845897".to_string())
        );
        // tv：不带 mid 时路径里的 fid 直接走视频组件
        assert_eq!(
            parse_target("https://weibo.com/tv/show/1034:5145615399845897").unwrap(),
            WeiboTarget::Fid("1034:5145615399845897".to_string())
        );
        // 手机站状态页（bid）
        assert_eq!(
            parse_target("https://m.weibo.cn/status/P5kWdcfDe").unwrap(),
            WeiboTarget::Status("P5kWdcfDe".to_string())
        );
        // 网页版状态页（uid + bid）
        assert_eq!(
            parse_target("https://weibo.com/1642634100/N123abc").unwrap(),
            WeiboTarget::Status("N123abc".to_string())
        );
        // 不认识的域名
        assert!(parse_target("https://example.com/status/123").is_err());
    }

    #[test]
    fn extract_url_from_share_text() {
        let text = "看看这条微博 https://weibo.com/1642634100/N123abc。";
        assert_eq!(extract_url(text), "https://weibo.com/1642634100/N123abc");
        // 已经是纯链接时原样返回
        assert_eq!(
            extract_url("  https://m.weibo.cn/status/P5kWdcfDe  "),
            "https://m.weibo.cn/status/P5kWdcfDe"
        );
    }

    #[test]
    fn mid2id_matches_reference_algorithm() {
        // 期望值用微博官方 JS mid2id 算法独立算出的向量（16 位 mid → 9 位 id）
        assert_eq!(mid2id("4543268562971972"), "Ji9C0ct92");
        assert_eq!(mid2id("1000000000000000"), "a00000000");
        // 不足一段的 mid 直接 base62 编码
        assert_eq!(mid2id("1234567"), "5ban");
        assert_eq!(mid2id(""), "");
    }
}
