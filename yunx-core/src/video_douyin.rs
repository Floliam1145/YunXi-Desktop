//! 抖音视频 / 图文解析（Rust 移植自 Kotlin 版 `DouyinParser.kt`）。
//!
//! 数据来源与 Kotlin 版一致：
//! 1. **分享页 SSR**：`https://www.iesdouyin.com/share/{video|note}/{id}/` 页面里的
//!    `window._ROUTER_DATA`，作品对象在
//!    `loaderData["video_(id)/page"].videoInfoRes.item_list[0]`（图文作品在 `note_(id)/page`）；
//! 2. **详情页兜底**：`https://www.douyin.com/{video|note}/{id}` 里 URL 编码的
//!    `<script id="RENDER_DATA">`，作品对象在 `app.videoDetail`。Kotlin 版这一步走隐藏 WebView
//!    （要跑完 `byted_acrawler` 挑战再取数），Rust 侧没有 WebView，只能直接抓静态 HTML，
//!    因此未登录 / 被风控时大概率拿不到数据（与 Kotlin 类注释里「实测分享页 HTTP 走不通」一致）；
//! 3. **无水印直链**：优先用 `aweme/v1/play` 端点按 1080p / 720p / 540p / 360p 逐个探测
//!    （`Range: bytes=0-1` 只取 1 字节，从 `Content-Range` / `Content-Length` 拿总体积），
//!    取体积最大的一路；探测失败再回退 `play_addr` 直链，并把 `playwm` 换成 `play` 去水印。
//!
//! 与 Kotlin 版的已知差异（详见各函数注释）：
//! - 没有 WebView 路线，改为直接解析详情页 SSR 的 `RENDER_DATA`；
//! - 没有 `DiagnosticLog` / 文件名 / 大小字段（Rust 通用层 `VideoInfo` 不承载这些）；
//! - 定时页面解析失败时会返回一条信息量更大的错误（附两条路线的失败原因）。

use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use reqwest::header::{HeaderMap, CONTENT_LENGTH, CONTENT_RANGE, LOCATION, SET_COOKIE};
use reqwest::Client;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::video::{VideoInfo, VideoPlatform, VideoStream};

/// iPhone UA：抖音分享页走 iOS UA（与 Kotlin `VideoHttp.UA_IPHONE` / 参考实现一致）。
const UA_IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 \
     (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";

/// 桌面 Chrome UA：`www.douyin.com` 详情页是 PC 版页面，用桌面 UA（与 Kotlin WebView 路线一致）。
const UA_CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 抖音分享页固定使用的 Referer（与 Kotlin `IESDOUYIN_REFERER` 一致）。
const IESDOUYIN_REFERER: &str = "https://www.iesdouyin.com/";

/// 匿名 ttwid 注册接口（与 Kotlin `TTWID_REGISTER_URL` 一致）。
const TTWID_REGISTER_URL: &str = "https://ttwid.bytedance.com/ttwid/union/register/";

/// 探测无水印直链时依次尝试的清晰度（顺序与 Kotlin 版一致，最终取体积最大的一路）。
const PLAY_RATIOS: [&str; 4] = ["1080p", "720p", "540p", "360p"];

/// 单次 HTTP 请求超时。
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// 抖音解析入口：链接 / 分享文本 + 可选登录 Cookie → 统一的 `VideoInfo`。
///
/// 流程对齐 Kotlin `DouyinParser.parse`：短链展开 → 取作品 id → 分享页 SSR 路线（失败自动重注册
/// 一次 ttwid）→ 详情页 SSR 兜底路线。注意 Kotlin 版「有登录态先走 HTTP」的分支在 Rust 里就是
/// 下面这条 HTTP 路线本身（没有 WebView 可选）。
pub async fn parse(url: &str, cookie: &str) -> Result<VideoInfo> {
    // 1. 从输入里提取 URL（上层可能直接把整段分享文案传进来），补全 scheme
    let raw = extract_url_from_text(url);
    let mut target = ensure_http_scheme(&raw);

    let no_redirect = build_client(false)?;
    let client = build_client(true)?;

    // 2. 短链（v.douyin.com/xxx）先跟随重定向拿到作品页；已经是作品页链接就不用多跑一次请求
    if extract_aweme_id(&target).is_none() {
        target = expand_short_link(
            &no_redirect,
            &target,
            &[("User-Agent", UA_IPHONE), ("Referer", IESDOUYIN_REFERER)],
        )
        .await;
    }

    // 3. 识别作品 id 与分享页类型（video / note）
    let aweme_id = extract_aweme_id(&target)
        .ok_or_else(|| anyhow!("无法从抖音链接里识别作品 ID（短链跳转后为 {target}）"))?;
    let path_type = detect_path_type(&target);
    let share_url = format!("https://www.iesdouyin.com/share/{path_type}/{aweme_id}/");

    // 4. 路线一：iesdouyin 分享页 SSR（带匿名 ttwid；有登录 Cookie 时一起带上）
    match fetch_share_item(&client, &share_url, &aweme_id, cookie).await {
        Ok(item) => build_from_item(&client, &item, &share_url).await,
        Err(share_err) => {
            // 5. 路线二：www.douyin.com 详情页 SSR 的 RENDER_DATA（Kotlin 版 WebView 路线的静态近似）
            let detail_url = format!("https://www.douyin.com/{path_type}/{aweme_id}");
            match fetch_render_item(&client, &detail_url, cookie).await {
                Ok(item) => build_from_item(&client, &item, "https://www.douyin.com/").await,
                Err(detail_err) => Err(anyhow!(
                    "抖音没有返回作品数据：分享页路线：{share_err}；详情页路线：{detail_err}\
                     （未登录时抖音通常不返回作品数据，请在账号页登录抖音后重试；作品也可能已删除或不可见）"
                )),
            }
        }
    }
}

// ----------------------------------------------------------------------------- 创作客户端 / 短链

/// 创建 HTTP 客户端；`follow_redirects = false` 用于短链展开与 ttwid 回调（只读第一跳 Location）。
fn build_client(follow_redirects: bool) -> Result<Client> {
    let mut builder = Client::builder().timeout(HTTP_TIMEOUT);
    if !follow_redirects {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    builder
        .build()
        .map_err(|e| anyhow!("创建抖音 HTTP 客户端失败：{e}"))
}

/// 给请求批量设置请求头（`(名称, 值)` 列表）。
fn apply_headers(
    mut request: reqwest::RequestBuilder,
    headers: &[(&str, &str)],
) -> reqwest::RequestBuilder {
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    request
}

/// 从用户输入里提取第一个 http(s) URL。
///
/// 抖音分享文案形如「7.94 abc:/ 复制打开抖音，看看【xxx】的作品 https://v.douyin.com/xxx/ 复制此链接」，
/// 直接 `trim()` 会把整段文案当成 URL；这里按 Kotlin 版识别层的做法把其中的链接抠出来。
/// 链接后若紧跟中文（无空格），会在第一个非 ASCII 字符处截断。
fn extract_url_from_text(text: &str) -> String {
    let trimmed = text.trim();
    let start = match (trimmed.find("https://"), trimmed.find("http://")) {
        (Some(https), Some(http)) => Some(https.min(http)),
        (Some(pos), None) | (None, Some(pos)) => Some(pos),
        (None, None) => None,
    };
    let Some(start) = start else {
        // 没有 http(s) 前缀时原样返回，由后面的 ensure_http_scheme 补 scheme
        return trimmed.to_string();
    };
    let rest = &trimmed[start..];
    let candidate: String = rest
        .chars()
        .take_while(|c| c.is_ascii() && !c.is_whitespace())
        .collect();
    candidate
        .trim_end_matches(|c: char| {
            matches!(
                c,
                ',' | '.' | ';' | '!' | '?' | ')' | '(' | '"' | '\'' | '>' | '<'
            )
        })
        .to_string()
}

/// 没有 scheme 时补 `https://`（`v.douyin.com/xxx` 这类裸域名也能处理）。
fn ensure_http_scheme(input: &str) -> String {
    let input = input.trim();
    if input.starts_with("http://") || input.starts_with("https://") {
        input.to_string()
    } else if let Some(rest) = input.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        format!("https://{input}")
    }
}

/// 解析重定向的 `Location`（绝对地址直接用，相对地址按 RFC 3986 相对 `base` 解析）。
fn resolve_location(base: &str, location: &str) -> String {
    let location = location.trim();
    if location.is_empty() {
        return String::new();
    }
    match reqwest::Url::parse(base).and_then(|url| url.join(location)) {
        Ok(url) => url.to_string(),
        Err(_) => location.to_string(),
    }
}

/// 手动跟随重定向（最多 5 跳），返回最终地址；网络失败时退回当前地址。
///
/// 用「不自动跟随」的客户端只读 `Location`，避免为了展开短链把整个作品页 body 拉下来。
async fn expand_short_link(client: &Client, url: &str, headers: &[(&str, &str)]) -> String {
    let mut current = ensure_http_scheme(url);
    for _ in 0..5 {
        let request = apply_headers(client.get(&current), headers);
        let response = match request.send().await {
            Ok(response) => response,
            Err(_) => break,
        };
        if !response.status().is_redirection() {
            break;
        }
        let Some(location) = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
        else {
            break;
        };
        let next = resolve_location(&current, location);
        if next.is_empty() || next == current {
            break;
        }
        current = next;
    }
    current
}

// ----------------------------------------------------------------------------- ttwid

/// 进程内缓存的匿名 ttwid（对应 Kotlin `DouyinParser.cachedTtwid`）。
///
/// 用 `tokio::Mutex` 而不是 `std::Mutex`：注册发生在 async 里，持锁期间要 await。
fn ttwid_cache() -> &'static Mutex<Option<String>> {
    static CACHE: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// 拿缓存的 ttwid，没有就注册一枚。
async fn ensure_ttwid(client: &Client) -> Result<String> {
    let mut guard = ttwid_cache().lock().await;
    if let Some(cached) = guard.as_ref() {
        return Ok(cached.clone());
    }
    let ttwid = register_ttwid(client).await?;
    *guard = Some(ttwid.clone());
    Ok(ttwid)
}

/// 丢掉缓存并重新注册一枚（缓存的那枚可能已被风控标记，对应 Kotlin `renewTtwid`）。
async fn renew_ttwid(client: &Client) -> Result<String> {
    let mut guard = ttwid_cache().lock().await;
    *guard = None;
    let ttwid = register_ttwid(client).await?;
    *guard = Some(ttwid.clone());
    Ok(ttwid)
}

/// 注册匿名 ttwid：POST 注册接口，从 `Set-Cookie` 里取 `ttwid`；
/// 顺手跟随响应里的 `redirect_url` 再收一次 `Set-Cookie`（对应 Kotlin `callbackTtwid`）。
async fn register_ttwid(client: &Client) -> Result<String> {
    // 请求体与 Kotlin 版逐字段一致；`aid=1768` 是抖音网页端
    let body = serde_json::json!({
        "region": "cn",
        "aid": 1768,
        "needFid": false,
        "service": "www.iesdouyin.com",
        "union": true,
        "fid": ""
    });
    let response = client
        .post(TTWID_REGISTER_URL)
        .header("User-Agent", UA_IPHONE)
        .header("Referer", IESDOUYIN_REFERER)
        .json(&body)
        .send()
        .await
        .map_err(|e| anyhow!("ttwid 注册请求失败：{e}"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("ttwid 注册失败（HTTP {}）", status.as_u16());
    }
    // Set-Cookie 可能有多条，同名时取第一条（reqwest 的 HeaderMap 保留了全部 Set-Cookie）
    let registered = cookie_value(response.headers(), "ttwid");
    let text = response.text().await.unwrap_or_default();
    let redirect_url = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| {
            value
                .get("redirect_url")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let from_callback = if redirect_url.is_empty() {
        None
    } else {
        callback_ttwid(&redirect_url).await.ok().flatten()
    };
    from_callback
        .or(registered)
        .ok_or_else(|| anyhow!("ttwid 注册未返回可用 Cookie"))
}

/// 跟随注册接口返回的 `redirect_url` 再收一次 `Set-Cookie`（不自动跟随重定向，只读第一跳）。
async fn callback_ttwid(url: &str) -> Result<Option<String>> {
    let client = build_client(false)?;
    let response = client
        .get(url)
        .header("User-Agent", UA_IPHONE)
        .header("Referer", IESDOUYIN_REFERER)
        .send()
        .await
        .map_err(|e| anyhow!("ttwid 回调请求失败：{e}"))?;
    Ok(cookie_value(response.headers(), "ttwid"))
}

/// 从 `Set-Cookie` 响应头里取指定 Cookie 的值。
fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|set_cookie| extract_cookie(set_cookie, name))
}

/// 从单条 `Set-Cookie` 文本里抠出 `name=value`（截止到 `;`）。
fn extract_cookie(set_cookie: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let start = set_cookie.find(&needle)? + needle.len();
    let end = set_cookie[start..]
        .find(';')
        .map(|offset| start + offset)
        .unwrap_or(set_cookie.len());
    let value = set_cookie[start..end].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

// ----------------------------------------------------------------------------- 分享页 SSR

/// 拉分享页并取作品对象；第一次失败会丢缓存、重新注册一枚 ttwid 再试一次（对应 Kotlin `fetchWorkData`）。
///
/// 重试的意义与 Kotlin 注释一致：抖音按匿名 Cookie 决定要不要在 SSR 里塞作品数据，缓存那枚被风控
/// 标记后每次只会返回「有页面、没有 `videoInfoRes`」的 HTML。网络类失败不重试（再试也是白搭）。
async fn fetch_share_item(
    client: &Client,
    share_url: &str,
    aweme_id: &str,
    cookie: &str,
) -> Result<Value> {
    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 0..2u8 {
        let ttwid = if attempt == 0 {
            ensure_ttwid(client).await
        } else {
            renew_ttwid(client).await
        };
        let ttwid = match ttwid {
            Ok(ttwid) => ttwid,
            Err(err) => {
                last_err = Some(err);
                break;
            }
        };
        // 与 Kotlin 一致：匿名 Cookie 在前，上层传入的登录 Cookie 拼在后面
        let user_cookie = cookie.trim();
        let cookie_header = if user_cookie.is_empty() {
            ttwid
        } else {
            format!("{ttwid}; {user_cookie}")
        };
        let response = match client
            .get(share_url)
            .header("User-Agent", UA_IPHONE)
            .header("Referer", IESDOUYIN_REFERER)
            .header("Cookie", cookie_header)
            .send()
            .await
        {
            Ok(response) => response,
            Err(err) => {
                // 网络失败换 ttwid 也没用，直接结束（避免白白多等一轮超时）
                last_err = Some(anyhow!("抖音分享页请求失败：{err}"));
                break;
            }
        };
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            last_err = Some(status_error("抖音分享页", status));
            continue;
        }
        let html = match response.text().await {
            Ok(html) => html,
            Err(err) => {
                last_err = Some(anyhow!("抖音分享页读取失败：{err}"));
                break;
            }
        };
        let Some(router_json) = extract_inline_json(&html, "window._ROUTER_DATA", "</script>")
        else {
            last_err = Some(anyhow!(
                "抖音分享页里没有 window._ROUTER_DATA（作品可能已删除或页面改版；响应 {} 字节）",
                html.len()
            ));
            continue;
        };
        let router: Value = match serde_json::from_str(&router_json) {
            Ok(router) => router,
            Err(err) => {
                last_err = Some(anyhow!("window._ROUTER_DATA 不是合法 JSON：{err}"));
                continue;
            }
        };
        // ★ 关键：`videoInfoRes.item_list` 缺失同样是「服务端没给作品数据」的典型表现
        //   （缓存 ttwid 被风控标记，Kotlin 版就是靠这一步触发重注册），必须继续下一轮而不是直接返回。
        match extract_router_item(&router, aweme_id) {
            Ok(item) => return Ok(item),
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("抖音分享页解析失败")))
}

/// 从 `window._ROUTER_DATA` 里取出作品对象（对应 Kotlin `extractVideoData`）。
///
/// 字段名按参考实现的 msgspec 结构走：显式 `name=` 过的键是 camelCase（`videoInfoRes`、
/// `video_(id)/page`），其余字段用 snake_case（`item_list`）。为容忍端点差异，叶子键用
/// `*_any` 做候选匹配；此外额外扫描一遍 `loaderData` 的 value，防止抖音改页键名。
fn extract_router_item(router: &Value, expected_id: &str) -> Result<Value> {
    let loader = router
        .get("loaderData")
        .ok_or_else(|| anyhow!("window._ROUTER_DATA 里没有 loaderData"))?;
    let page = loader
        .get("video_(id)/page")
        .or_else(|| loader.get("note_(id)/page"))
        .or_else(|| loader.get("slides_(id)/page"))
        // 兜底：loaderData 下任意一个能抠出 item_list 的 page（抖音改版时键名可能变化）
        .or_else(|| {
            loader
                .as_object()
                .and_then(|map| map.values().find(|value| find_item_list(value).is_some()))
        })
        .ok_or_else(|| {
            anyhow!("window._ROUTER_DATA 里既没有 video_(id)/page 也没有 note_(id)/page")
        })?;

    if let Some(item) = find_item_list(page) {
        return Ok(item);
    }

    // 走到这里说明服务端没给作品数据（页面本身 HTTP 200，只是没有 videoInfoRes）。
    // 把实测到的事实带进报错里，与 Kotlin 版的诊断文案保持一致，便于定位是哪一层缺了数据。
    let video_info_res = get_object_any(page, &["videoInfoRes", "video_info_res"]);
    let item_list = video_info_res.and_then(|res| get_array_any(res, &["item_list", "itemList"]));
    let echoed_id = opt_string_any(page, &["itemId", "item_id"])
        .filter(|id| !id.is_empty())
        .or_else(|| {
            video_info_res.and_then(|res| opt_string_any(res, &["itemId", "item_id"]))
        })
        .unwrap_or_default();
    let is_spider = page
        .get("isSpider")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    bail!(
        "抖音没有返回该作品的数据（作品可能已删除或不可见，也可能被风控拦截）\
         [videoInfoRes={}, item_list={}, itemId={}, 请求id={}, isSpider={}]",
        if video_info_res.is_some() {
            "存在"
        } else {
            "缺失"
        },
        match item_list {
            Some(list) => format!("长度 {}", list.len()),
            None => "缺失".to_string(),
        },
        if echoed_id.is_empty() {
            "缺失"
        } else {
            echoed_id.as_str()
        },
        expected_id,
        is_spider
    )
}

/// 从 page 对象里取第一件作品（`videoInfoRes.item_list[0]`，camelCase / snake_case 都认）。
fn find_item_list(page: &Value) -> Option<Value> {
    let video_info_res = get_object_any(page, &["videoInfoRes", "video_info_res"])?;
    let item_list = get_array_any(video_info_res, &["item_list", "itemList"])?;
    item_list.first().cloned()
}

// ----------------------------------------------------------------------------- 详情页 SSR

/// 抓 `www.douyin.com` 详情页，从静态 HTML 的 `<script id="RENDER_DATA">` 取作品对象。
///
/// 这是 Kotlin 版隐藏 WebView 路线的静态近似：真实浏览器跑完 acrawler 挑战后服务端会直出
/// `RENDER_DATA`；纯 HTTP 请求拿到的可能仍是挑战页，此时返回信息量足够的错误。
async fn fetch_render_item(client: &Client, detail_url: &str, cookie: &str) -> Result<Value> {
    let mut request = client
        .get(detail_url)
        .header("User-Agent", UA_CHROME)
        .header("Referer", "https://www.douyin.com/");
    let user_cookie = cookie.trim();
    if !user_cookie.is_empty() {
        request = request.header("Cookie", user_cookie);
    }
    let response = request
        .send()
        .await
        .map_err(|e| anyhow!("抖音作品页请求失败：{e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(status_error("抖音作品页", status.as_u16()));
    }
    let html = response
        .text()
        .await
        .map_err(|e| anyhow!("抖音作品页读取失败：{e}"))?;
    extract_render_data_item(&html).ok_or_else(|| {
        anyhow!(
            "抖音作品页里没有可用的 RENDER_DATA（可能需要登录，或被 acrawler 挑战页拦截；响应 {} 字节）",
            html.len()
        )
    })
}

/// 从 HTML 里解出 `<script id="RENDER_DATA">`（URL 编码 JSON）中的 `app.videoDetail`。
fn extract_render_data_item(html: &str) -> Option<Value> {
    let marker = html
        .find("id=\"RENDER_DATA\"")
        .or_else(|| html.find("id='RENDER_DATA'"))
        .or_else(|| html.find("RENDER_DATA"))?;
    let tag_end = html[marker..].find('>').map(|offset| marker + offset + 1)?;
    let body_end = html[tag_end..]
        .find("</script>")
        .map(|offset| tag_end + offset)?;
    let encoded = html[tag_end..body_end].trim();
    if encoded.is_empty() {
        return None;
    }
    let decoded = urlencoding::decode(encoded).ok()?.into_owned();
    let root: Value = serde_json::from_str(&decoded).ok()?;
    root.get("app")
        .and_then(|app| {
            app.get("videoDetail")
                .or_else(|| app.get("video_detail"))
        })
        .cloned()
}

// ----------------------------------------------------------------------------- 结果组装

/// 把作品对象拼成统一的 `VideoInfo`（对应 Kotlin `buildFromHttpData` / `buildFromWebView` 的并集）。
///
/// 图文优先：`images` 非空就是图文作品，不再解析视频流；否则解析视频 → 单条 mp4 流。
/// `referer` 是媒体直链请求头里的 Referer（分享页路线用分享页地址，详情页路线用 `www.douyin.com/`，
/// 与 Kotlin 版保持一致）。
async fn build_from_item(client: &Client, item: &Value, referer: &str) -> Result<VideoInfo> {
    let title = opt_string_any(item, &["desc"]).unwrap_or_default();

    // 作者：详情页是 author.nickname / unique_id，部分接口回 authorInfo
    let mut author = item
        .get("author")
        .and_then(|author| opt_string_any(author, &["nickname", "unique_id"]))
        .unwrap_or_default();
    if author.is_empty() {
        author = item
            .get("authorInfo")
            .and_then(|author| opt_string_any(author, &["nickname", "nickName"]))
            .unwrap_or_default();
    }

    // 媒体直链请求头：与 Kotlin `buildMediaHeaders` 一致，只带 iOS UA + Referer（CDN 静态文件不需要 Cookie）
    let media_headers = vec![
        ("User-Agent".to_string(), UA_IPHONE.to_string()),
        ("Referer".to_string(), referer.to_string()),
    ];

    // 图文作品：images[].url_list 第一张（与 Kotlin 版「固定取第一条、保证结果可复现」一致）
    let mut images: Vec<String> = Vec::new();
    if let Some(list) = get_array_any(item, &["images"]).or_else(|| {
        get_object_any(item, &["image_post_info"])
            .and_then(|image_post| get_array_any(image_post, &["images"]))
    }) {
        for image in list {
            let url = first_url(image)
                .or_else(|| image.get("display_image").and_then(first_url))
                .or_else(|| image.get("owner_watermark_image").and_then(first_url));
            if let Some(url) = url {
                if !url.is_empty() {
                    images.push(url);
                }
            }
        }
    }

    let mut streams: Vec<VideoStream> = Vec::new();
    let mut cover = String::new();
    if images.is_empty() {
        if let Some(video) = get_object_any(item, &["video"]) {
            // 封面：参考实现优先 cover，退化到 origin_cover
            cover = url_from_child(video, &["cover"])
                .or_else(|| url_from_child(video, &["origin_cover"]))
                .unwrap_or_default();
            streams = resolve_streams(client, video, &media_headers).await;
        }
    }
    // 图文没有单独的封面字段时用首图当封面（与 Kotlin `buildFromHttpData` 一致）
    if cover.is_empty() {
        cover = images.first().cloned().unwrap_or_default();
    }

    if streams.is_empty() && images.is_empty() {
        bail!("抖音作品里没有可用的视频/图片直链");
    }

    Ok(VideoInfo {
        platform: VideoPlatform::Douyin.name().to_string(),
        platform_label: VideoPlatform::Douyin.label().to_string(),
        title,
        author,
        cover,
        streams,
        images,
        image_headers: Vec::new(),
    })
}

/// 解析视频流：优先 `play` 端点探测（取体积最大 / 最清晰一路），失败回退播放地址直链。
///
/// 回退时做参考实现的关键一步：把 `playwm`（带水印）替换成 `play`（无水印）。
async fn resolve_streams(
    client: &Client,
    video: &Value,
    media_headers: &[(String, String)],
) -> Vec<VideoStream> {
    let play_addr = get_object_any(video, &["play_addr", "playAddr"]);
    if let Some(play_addr) = play_addr {
        // 优先走 play 端点：能同时拿到无水印直链与真实文件大小
        if let Some(video_id) = extract_play_token(play_addr) {
            if let Some(stream) = probe_play(client, &video_id, media_headers).await {
                return vec![stream];
            }
        }
        // 回退：直接用 play_addr 直链，playwm → play 去水印
        if let Some(url) = first_url(play_addr) {
            return vec![make_stream(
                "原画",
                &url.replace("playwm", "play"),
                media_headers,
            )];
        }
    }

    // 详情接口 / RENDER_DATA 里的兼容字段：play_addr_h264、bit_rate[].play_addr
    if let Some(url) = first_url_from_keys(video, &["play_addr_h264", "playAddrH264"]) {
        return vec![make_stream(
            "原画",
            &url.replace("playwm", "play"),
            media_headers,
        )];
    }
    if let Some(bit_rates) = get_array_any(video, &["bit_rate", "bitRate"]) {
        for bit_rate in bit_rates {
            if let Some(url) = first_url_from_keys(bit_rate, &["play_addr", "playAddr"]) {
                return vec![make_stream(
                    "原画",
                    &url.replace("playwm", "play"),
                    media_headers,
                )];
            }
        }
    }
    Vec::new()
}

/// 逐个清晰度探测 `aweme/v1/play` 端点，返回总文件体积最大的一路（对应 Kotlin `probePlay`）。
///
/// 用 `Range: bytes=0-1` 只取 1 字节，从 `Content-Range` / `Content-Length` 拿总长度；
/// 单路失败（超时 / 被拒）不影响其它清晰度。
async fn probe_play(
    client: &Client,
    video_id: &str,
    media_headers: &[(String, String)],
) -> Option<VideoStream> {
    let mut best: Option<(u64, String, &'static str)> = None;
    for ratio in PLAY_RATIOS {
        let url = format!(
            "https://aweme.snssdk.com/aweme/v1/play/?video_id={}&ratio={}",
            urlencoding::encode(video_id),
            ratio
        );
        let mut request = client.get(&url).header("Range", "bytes=0-1");
        for (key, value) in media_headers {
            request = request.header(key.as_str(), value.as_str());
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(_) => continue,
        };
        if !response.status().is_success() {
            continue;
        }
        let size = response_total_size(response.headers());
        if size == 0 {
            continue;
        }
        // 直链经 302 落到 CDN，用响应最终地址（reqwest 默认已跟随重定向）
        let final_url = response.url().to_string();
        if best.as_ref().is_none_or(|(best_size, _, _)| size > *best_size) {
            best = Some((size, final_url, ratio));
        }
    }
    best.map(|(_, url, ratio)| make_stream(&ratio.to_uppercase(), &url, media_headers))
}

/// 有 `uri` 用 `uri`，否则遍历 `url_list` 从 `video_id` 查询参数里取（对应 Kotlin `extractPlayToken`）。
fn extract_play_token(play_addr: &Value) -> Option<String> {
    if let Some(uri) = opt_string_any(play_addr, &["uri"]) {
        if !uri.is_empty() {
            return Some(uri);
        }
    }
    let url_list = get_array_any(play_addr, &["url_list", "urlList"])?;
    for node in url_list {
        let Some(url) = node.as_str() else { continue };
        if let Some(video_id) = video_id_from_url(url) {
            return Some(video_id);
        }
    }
    None
}

/// 从形如 `...?video_id=xxx&ratio=1080p` 的直链里反查 `video_id`（对应 Kotlin `VIDEO_ID_REGEX`）。
fn video_id_from_url(url: &str) -> Option<String> {
    let marker = "video_id=";
    let start = url.find(marker)? + marker.len();
    let rest = &url[start..];
    let end = rest.find(['&', '#']).unwrap_or(rest.len());
    let video_id = rest[..end].trim();
    if video_id.is_empty() {
        None
    } else {
        Some(video_id.to_string())
    }
}

/// 从响应头里取媒体总大小：优先 `Content-Range` 的 `bytes 0-1/总长`，其次 `Content-Length`。
fn response_total_size(headers: &HeaderMap) -> u64 {
    if let Some(content_range) = headers
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
    {
        if let Some(total) = content_range
            .rsplit('/')
            .next()
            .map(str::trim)
            .and_then(|total| total.parse::<u64>().ok())
        {
            return total;
        }
    }
    headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|length| length.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// 组装一条 `VideoStream`：按地址后缀判断 mp4 / hls。
fn make_stream(label: &str, url: &str, headers: &[(String, String)]) -> VideoStream {
    VideoStream {
        label: label.to_string(),
        url: url.to_string(),
        kind: if url.contains(".m3u8") {
            "hls".to_string()
        } else {
            "mp4".to_string()
        },
        headers: headers.to_vec(),
    }
}

// ----------------------------------------------------------------------------- 链接识别

/// 从链接里识别抖音作品 id。
///
/// 支持 `/video/{id}`、`/note/{id}`、`/slides/{id}`、`/share/{type}/{id}` 以及弹层链接的
/// `?modal_id={id}`（识别层把 video/note/slides 都压成了 kind=video，这里按链接还原）。
fn extract_aweme_id(url: &str) -> Option<String> {
    for marker in ["/video/", "/note/", "/slides/"] {
        let mut search_from = 0;
        while let Some(offset) = url[search_from..].find(marker) {
            let start = search_from + offset + marker.len();
            let digits: String = url[start..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                return Some(digits);
            }
            search_from = start;
        }
    }
    if let Some(start) = url.find("modal_id=") {
        let digits: String = url[start + "modal_id=".len()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() {
            return Some(digits);
        }
    }
    None
}

/// 从原始链接里还原分享页类型。抖音会自己 302 到真正的作品页（图文落到 `/note/{id}`），
/// 这里只区分 `note`（图文）与 `video`（视频 / 动图 / slides），与 Kotlin `pathType` 一致。
fn detect_path_type(url: &str) -> &'static str {
    if url.contains("/note/") {
        "note"
    } else {
        "video"
    }
}

// ----------------------------------------------------------------------------- JSON / 文本工具

/// 从 HTML 里抠出形如 `window.XXX = {...}</script>` 的内嵌 JSON 文本（对应 Kotlin `VideoHttp.extractInlineJson`）。
fn extract_inline_json(html: &str, key: &str, stop_at: &str) -> Option<String> {
    let key_pos = html.find(key)?;
    let after_key = &html[key_pos + key.len()..];
    let eq_offset = after_key.find('=')?;
    // `key` 与 `=` 之间只能是空白（与 Kotlin 正则 `key\s*=\s*` 对齐）
    if !after_key[..eq_offset].trim().is_empty() {
        return None;
    }
    let after_eq = &after_key[eq_offset + 1..];
    let end = after_eq.find(stop_at)?;
    let json = after_eq[..end].trim().trim_end_matches(';').trim();
    if json.is_empty() {
        None
    } else {
        Some(json.to_string())
    }
}

/// 取指定键里第一个对象（camelCase / snake_case 候选）。
fn get_object_any<'a>(node: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .find_map(|key| node.get(*key).filter(|value| value.is_object()))
}

/// 取指定键里第一个数组（camelCase / snake_case 候选）。
fn get_array_any<'a>(node: &'a Value, keys: &[&str]) -> Option<&'a Vec<Value>> {
    keys.iter()
        .find_map(|key| node.get(*key).and_then(Value::as_array))
}

/// 取第一个非空字符串值（camelCase / snake_case 候选），数字转字符串。
fn opt_string_any(node: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| match node.get(*key) {
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => None,
    })
}

/// 从 `url_list` / `urlList` 里取第一条非空地址。
fn first_url(node: &Value) -> Option<String> {
    let url_list = get_array_any(node, &["url_list", "urlList"])?;
    url_list.iter().find_map(|item| {
        item.as_str()
            .filter(|url| !url.trim().is_empty())
            .map(str::to_string)
    })
}

/// 从对象的若干候选子对象里各取一次 `first_url`，返回第一个命中的地址。
fn url_from_child(node: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        node.get(*key).and_then(|child| first_url(child))
    })
}

/// 从对象的若干候选子对象里取第一个可用直链（等价于对每个 key 调 `first_url`）。
fn first_url_from_keys(node: &Value, keys: &[&str]) -> Option<String> {
    url_from_child(node, keys)
}

/// 按 HTTP 状态码给出与 Kotlin `VideoHttp.requireSuccess` 对齐的错误文案。
fn status_error(what: &str, status: u16) -> anyhow::Error {
    match status {
        403 | 418 | 429 => anyhow!("{what}被风控拦截（HTTP {status}）"),
        404 | 410 => anyhow!("{what}不存在（HTTP {status}）"),
        _ => anyhow!("{what}请求失败（HTTP {status}）"),
    }
}

// ----------------------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extract_url_from_share_text() {
        // 抖音复制分享文案：URL 前后都有中文
        let text = "7.94 abc:/ 复制打开抖音，看看【某人的作品】 https://v.douyin.com/iAbCdEf/ 复制此链接，打开Dou音搜索";
        assert_eq!(
            extract_url_from_text(text),
            "https://v.douyin.com/iAbCdEf/"
        );
        // URL 后面紧跟中文标点（没有空格）时也要截断
        assert_eq!(
            extract_url_from_text("看看这个：https://v.douyin.com/xyz/，快打开"),
            "https://v.douyin.com/xyz/"
        );
        // 纯 URL 原样返回
        assert_eq!(
            extract_url_from_text("https://www.douyin.com/video/7300000000000000001"),
            "https://www.douyin.com/video/7300000000000000001"
        );
    }

    #[test]
    fn aweme_id_from_links() {
        assert_eq!(
            extract_aweme_id("https://www.douyin.com/video/7300000000000000001").as_deref(),
            Some("7300000000000000001")
        );
        assert_eq!(
            extract_aweme_id("https://www.iesdouyin.com/share/note/7300000000000000002/")
                .as_deref(),
            Some("7300000000000000002")
        );
        assert_eq!(
            extract_aweme_id("https://www.douyin.com/slides/7300000000000000003").as_deref(),
            Some("7300000000000000003")
        );
        // 弹层链接没有路径段，id 在 modal_id 查询参数里
        assert_eq!(
            extract_aweme_id("https://www.douyin.com/user/abc?modal_id=7300000000000000004")
                .as_deref(),
            Some("7300000000000000004")
        );
        // 短链本身没有 id，必须先展开
        assert_eq!(extract_aweme_id("https://v.douyin.com/iAbCdEf/"), None);
    }

    #[test]
    fn detect_share_path_type() {
        assert_eq!(
            detect_path_type("https://www.iesdouyin.com/share/note/123/"),
            "note"
        );
        assert_eq!(
            detect_path_type("https://www.iesdouyin.com/share/video/123/"),
            "video"
        );
        // slides（幻灯片）Kotlin 版也按 video 页请求
        assert_eq!(detect_path_type("https://www.douyin.com/slides/123"), "video");
    }

    #[test]
    fn router_data_extracts_item() {
        let html = r#"<html><head></head><body><script>window._ROUTER_DATA = {"loaderData":{"video_(id)/page":{"videoInfoRes":{"item_list":[{"desc":"测试标题","author":{"nickname":"测试作者"},"video":{"play_addr":{"uri":"v0300fg10000abcd"}}}]}}}}</script></body></html>"#;
        let router_json =
            extract_inline_json(html, "window._ROUTER_DATA", "</script>").expect("应能抠出内联 JSON");
        let router: Value = serde_json::from_str(&router_json).expect("应是合法 JSON");
        let item = extract_router_item(&router, "7300000000000000000").expect("应能取到作品");
        assert_eq!(
            item.get("desc").and_then(Value::as_str),
            Some("测试标题")
        );
        assert_eq!(
            item.get("author")
                .and_then(|author| author.get("nickname"))
                .and_then(Value::as_str),
            Some("测试作者")
        );
    }

    #[test]
    fn router_data_without_item_list_reports_detail() {
        let router: Value = json!({
            "loaderData": {
                "video_(id)/page": {
                    "videoInfoRes": Value::Null,
                    "itemId": "7300000000000000999",
                    "isSpider": true
                }
            }
        });
        let err = extract_router_item(&router, "7300000000000000000")
            .expect_err("没有 item_list 时应报错")
            .to_string();
        assert!(err.contains("videoInfoRes=缺失"), "实际错误：{err}");
        assert!(err.contains("itemId=7300000000000000999"), "实际错误：{err}");
        assert!(err.contains("isSpider=true"), "实际错误：{err}");
    }

    #[test]
    fn render_data_item_from_encoded_script() {
        let detail = json!({
            "app": {
                "videoDetail": {
                    "desc": "图文标题",
                    "images": [{"url_list": ["https://p.douyinpic.com/a.webp"]}]
                }
            }
        });
        let detail_text = detail.to_string();
        let encoded = urlencoding::encode(&detail_text);
        let html = format!(
            r#"<html><head><script id="RENDER_DATA" type="application/json">{encoded}</script></head></html>"#
        );
        let item = extract_render_data_item(&html).expect("应能解出 app.videoDetail");
        assert_eq!(item.get("desc").and_then(Value::as_str), Some("图文标题"));
    }

    #[test]
    fn play_token_and_video_id() {
        // 有 uri 时直接用 uri
        let with_uri = json!({"uri": "v0300fg10000abcd"});
        assert_eq!(
            extract_play_token(&with_uri).as_deref(),
            Some("v0300fg10000abcd")
        );
        // 没有 uri 时从 url_list 的 video_id 查询参数里反查
        let without_uri = json!({
            "url_list": [
                "https://aweme.snssdk.com/aweme/v1/playwm/?video_id=v0300fg10000efgh&ratio=720p"
            ]
        });
        assert_eq!(
            extract_play_token(&without_uri).as_deref(),
            Some("v0300fg10000efgh")
        );
        assert_eq!(
            video_id_from_url("https://x/play/?video_id=abc123&ratio=1080p").as_deref(),
            Some("abc123")
        );
        assert_eq!(video_id_from_url("https://x/play/?ratio=1080p"), None);
    }

    #[test]
    fn inflight_json_extract_stops_at_script_end() {
        let html = "<script>window._ROUTER_DATA = {\"a\":1};</script>";
        assert_eq!(
            extract_inline_json(html, "window._ROUTER_DATA", "</script>").as_deref(),
            Some("{\"a\":1}")
        );
        // 变量名没被赋值时返回 None（对应 Kotlin 正则不匹配）
        assert_eq!(
            extract_inline_json("<script>window._ROUTER_DATA;</script>", "window._ROUTER_DATA", "</script>"),
            None
        );
    }

    #[test]
    fn redirect_location_resolution() {
        assert_eq!(
            resolve_location("https://v.douyin.com/abc/", "/share/video/123/"),
            "https://v.douyin.com/share/video/123/"
        );
        assert_eq!(
            resolve_location(
                "https://v.douyin.com/abc",
                "https://www.iesdouyin.com/share/video/123/"
            ),
            "https://www.iesdouyin.com/share/video/123/"
        );
        assert_eq!(
            resolve_location("https://v.douyin.com/abc/def", "share/video/123"),
            "https://v.douyin.com/abc/share/video/123"
        );
    }

    #[test]
    fn response_size_from_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_RANGE, "bytes 0-1/123456".parse().unwrap());
        headers.insert(CONTENT_LENGTH, "2".parse().unwrap());
        assert_eq!(response_total_size(&headers), 123456);

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_LENGTH, "789".parse().unwrap());
        assert_eq!(response_total_size(&headers), 789);
    }

    #[test]
    fn ensure_scheme_for_bare_domain() {
        assert_eq!(
            ensure_http_scheme("v.douyin.com/abc/"),
            "https://v.douyin.com/abc/"
        );
        assert_eq!(
            ensure_http_scheme("https://v.douyin.com/abc/"),
            "https://v.douyin.com/abc/"
        );
    }
}
