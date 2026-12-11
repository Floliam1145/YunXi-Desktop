//! 快手视频 / 图集解析（Rust 移植自 Kotlin 版 `KuaishouParser.kt`）。
//!
//! 数据来源与 Kotlin 版一致：请求移动端作品页 SSR，从 HTML 里抠出 `window.INIT_STATE`。
//! 它是一张「作品 id → 作品数据」的映射，作品对象在 `entry.photo` 下：
//! - 视频：`photo.mainMvUrls[].url`（mp4 单文件直链）；
//! - 图集：`photo.ext_params.atlas`，由 CDN 域名（`cdnList[0].cdn`）+ 路由（`list[]`）拼出；
//! - 标题/文案：`caption`；作者：`userName`（先剥掉昵称里常见的 U+3164 占位空白）。
//!
//! 已知差异（相对 Kotlin 版）：
//! - 没有 `DiagnosticLog` 日志、时间戳 / 头像 / 文件名（Rust 通用层 `VideoInfo` 不承载这些字段）；
//! - 没有任何直链时会直接报错（Kotlin 版会返回一个空 `medias` 的「成功」结果）；
//! - `window.INIT_STATE` 是 JSON 对象，serde_json（默认 feature）用 BTreeMap 存 key，
//!   遍历顺序是字典序而不是插入序；因此优先按链接里的作品 id 精确命中 photo，找不到才退化为
//!   「第一个带 photo 的 entry」（Kotlin 版依赖 org.json 的插入顺序）。

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use reqwest::header::LOCATION;
use reqwest::Client;
use serde_json::Value;

use crate::video::{VideoInfo, VideoPlatform, VideoStream};

/// iPhone UA：快手移动端作品页只有用 iOS UA 才返回带 `window.INIT_STATE` 的 SSR 页面
/// （与 Kotlin `VideoHttp.UA_IPHONE` / 参考实现一致）。
const UA_IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 \
     (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";

/// 固定 Referer（与 Kotlin `DEFAULT_REFERER` 一致）。
const KUAISHOU_REFERER: &str = "https://v.kuaishou.com/";

/// 单次 HTTP 请求超时。
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// 快手解析入口：链接 / 分享文本 + 可选登录 Cookie → 统一的 `VideoInfo`。
///
/// 流程对齐 Kotlin `KuaishouParser.parse`：短链跳转一次拿真实作品页 → 长视频页改按 `/fw/photo/`
/// 请求 → 用移动端 UA + Referer + Cookie 请求 SSR → 抠 `window.INIT_STATE` → 取 `photo` 拼结果。
pub async fn parse(url: &str, cookie: &str) -> Result<VideoInfo> {
    // 1. 分享文案里提取 URL 并补 scheme
    let raw = extract_url_from_text(url);
    let target = ensure_http_scheme(&raw);

    let no_redirect = build_client(false)?;
    let client = build_client(true)?;
    let page_headers = build_page_headers(cookie);

    // 2. 短链展开：`v.kuaishou.com/<码>`、`www.kuaishou.com/short-video|<f>/<码>` 都是入口页，
    //    真正的作品页在移动端域名（`v.m.chenzhongtech.com/fw/photo/...`）。
    //    Kotlin 只跟随一次 Location，这里循环跟随最多 5 跳，拿不到 Location 就退回原地址。
    let mut short_headers: Vec<(&str, &str)> = vec![
        ("User-Agent", UA_IPHONE),
        ("Referer", KUAISHOU_REFERER),
    ];
    let user_cookie = cookie.trim();
    if !user_cookie.is_empty() {
        short_headers.push(("Cookie", user_cookie));
    }
    let expanded = expand_short_link(&no_redirect, &target, &short_headers).await;
    // 长视频页（/fw/long-video/）返回结构不同，参考实现统一改按 /fw/photo/ 请求
    let page_url = expanded.replace("/fw/long-video/", "/fw/photo/");

    // 3. 请求真实作品页（跟随重定向；UA / Referer / Cookie 缺一不可）
    let mut request = client.get(&page_url);
    for (key, value) in &page_headers {
        request = request.header(key.as_str(), value.as_str());
    }
    let response = request
        .send()
        .await
        .map_err(|e| anyhow!("快手作品页请求失败：{e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(status_error("快手作品页", status.as_u16()));
    }
    let final_url = response.url().to_string();
    let html = response
        .text()
        .await
        .map_err(|e| anyhow!("快手作品页读取失败：{e}"))?;

    // 4. 抠 SSR 数据；失败时带上真实请求地址与响应长度，便于定位「被重定向到了非作品页」
    let Some(init_json) = extract_inline_json(&html, "window.INIT_STATE", "</script>") else {
        bail!(
            "快手页面里没有 window.INIT_STATE（作品可能已删除或页面改版；请求地址 {final_url}，响应 {} 字节）",
            html.len()
        );
    };
    // 5. 取作品对象：优先按链接里的 id 精确命中，找不到再取第一个带 photo 的 entry
    let expected_id =
        photo_id_from_url(&final_url).or_else(|| photo_id_from_url(&page_url));
    let photo = find_photo(&init_json, expected_id.as_deref())?;
    build_info(&photo, &page_headers)
}

// ----------------------------------------------------------------------------- 客户端 / 短链

/// 创建 HTTP 客户端；`follow_redirects = false` 用于短链展开（只读第一跳 Location，不拉 body）。
fn build_client(follow_redirects: bool) -> Result<Client> {
    let mut builder = Client::builder().timeout(HTTP_TIMEOUT);
    if !follow_redirects {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    builder
        .build()
        .map_err(|e| anyhow!("创建快手 HTTP 客户端失败：{e}"))
}

/// 作品页请求头：iOS UA + v.kuaishou.com Referer，有 Cookie 时一并带上（与 Kotlin 一致）。
///
/// 这份头同时会挂到媒体直链上（Kotlin 版把同一个 `headers` 传给了 `VideoMedia`），
/// 快手 CDN 校验 Referer/UA，缺了容易 403。
fn build_page_headers(cookie: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("User-Agent".to_string(), UA_IPHONE.to_string()),
        ("Referer".to_string(), KUAISHOU_REFERER.to_string()),
    ];
    let cookie = cookie.trim();
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    headers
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

/// 从用户输入里提取第一个 http(s) URL（快手分享文案前后都夹着中文）。
fn extract_url_from_text(text: &str) -> String {
    let trimmed = text.trim();
    let start = match (trimmed.find("https://"), trimmed.find("http://")) {
        (Some(https), Some(http)) => Some(https.min(http)),
        (Some(pos), None) | (None, Some(pos)) => Some(pos),
        (None, None) => None,
    };
    let Some(start) = start else {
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

/// 没有 scheme 时补 `https://`（`v.kuaishou.com/xxx` 这类裸域名也能处理）。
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
/// 对应 Kotlin `VideoHttp.expandRedirect`，但多跟几跳：短链可能先跳入口页再跳作品页。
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

// ----------------------------------------------------------------------------- INIT_STATE

/// 从 `window.INIT_STATE` 里取出作品对象（对应 Kotlin `findPhoto`）。
///
/// 优先用链接里的作品 id 精确命中（`init_state[id].photo`），命中不了再遍历所有 entry 取第一个
/// `photo` 非空对象。真实链接里虽然有 id，但 value 的 key 并不总是那个 id。
fn find_photo(init_json: &str, expected_id: Option<&str>) -> Result<Value> {
    let root: Value = serde_json::from_str(init_json)
        .map_err(|e| anyhow!("window.INIT_STATE 不是合法 JSON：{e}"))?;
    let entries = root
        .as_object()
        .ok_or_else(|| anyhow!("window.INIT_STATE 不是 JSON 对象"))?;
    if let Some(expected_id) = expected_id {
        if let Some(photo) = entries
            .get(expected_id)
            .and_then(|entry| entry.get("photo"))
            .filter(|photo| photo.is_object())
        {
            return Ok(photo.clone());
        }
    }
    for entry in entries.values() {
        if let Some(photo) = entry.get("photo").filter(|photo| photo.is_object()) {
            return Ok(photo.clone());
        }
    }
    bail!("window.INIT_STATE 里没有作品数据")
}

/// 从作品页链接里取作品 id：`/short-video/{id}`、`/fw/photo/{id}`、`/fw/long-video/{id}`。
///
/// 短链一路跳过来时链接里可能没有 id，返回 None 由 `find_photo` 退化为「第一个 photo」。
fn photo_id_from_url(url: &str) -> Option<String> {
    for marker in ["/short-video/", "/fw/photo/", "/fw/long-video/"] {
        let Some(offset) = url.find(marker) else {
            continue;
        };
        let start = offset + marker.len();
        let id: String = url[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        if !id.is_empty() {
            return Some(id);
        }
    }
    None
}

// ----------------------------------------------------------------------------- 结果组装

/// 把 `photo` 对象拼成统一的 `VideoInfo`（对应 Kotlin `KuaishouParser.parse` 的后半段）。
///
/// 与 Kotlin 一致：视频流与图集**可以同时存在**（先放视频，再按顺序放图集）。
fn build_info(photo: &Value, headers: &[(String, String)]) -> Result<VideoInfo> {
    // 快手的「文案」就是 caption，标题也取它
    let title = json_string(photo, "caption");
    let video_url = first_cdn_url(photo.get("mainMvUrls"));
    let cover = first_cdn_url(photo.get("coverUrls")).unwrap_or_default();
    let images = atlas_image_urls(photo.pointer("/ext_params/atlas"));

    let mut streams: Vec<VideoStream> = Vec::new();
    if let Some(url) = video_url {
        // 快手给的是 mp4 单文件直链（Kotlin 版注释亦如此）；保险起见仍按后缀判断 hls
        streams.push(VideoStream {
            label: "原画".to_string(),
            kind: stream_kind(&url),
            url,
            headers: headers.to_vec(),
        });
    }

    if streams.is_empty() && images.is_empty() {
        bail!("快手作品里没有可用的视频/图集直链");
    }

    // 昵称里常见的 U+3164 是占位空白字符，参考实现也会先剥掉
    let author = json_string(photo, "userName")
        .replace('\u{3164}', "")
        .trim()
        .to_string();

    Ok(VideoInfo {
        platform: VideoPlatform::Kuaishou.name().to_string(),
        platform_label: VideoPlatform::Kuaishou.label().to_string(),
        title,
        author,
        cover,
        streams,
        images,
        image_headers: Vec::new(),
    })
}

/// 图集直链：`https://{cdnList[0].cdn}/{routes[]}`（对应 Kotlin `atlasImageUrls`）。
///
/// 参考实现对 `cdnList` 随机取一条，这里固定取第一条以保证结果可复现。
fn atlas_image_urls(atlas: Option<&Value>) -> Vec<String> {
    let Some(atlas) = atlas.filter(|atlas| atlas.is_object()) else {
        return Vec::new();
    };
    let cdn = atlas
        .get("cdnList")
        .and_then(Value::as_array)
        .and_then(|cdn_list| cdn_list.first())
        .and_then(|cdn| json_string_opt(cdn, "cdn"))
        .unwrap_or_default();
    let Some(routes) = atlas.get("list").and_then(Value::as_array) else {
        return Vec::new();
    };
    if cdn.trim().is_empty() {
        return Vec::new();
    }
    routes
        .iter()
        .filter_map(Value::as_str)
        .filter(|route| !route.trim().is_empty())
        .map(|route| format!("https://{cdn}/{route}"))
        .collect()
}

/// 从 CdnUrl 数组（`[{"url": "..."}]`）里取第一条有 url 的（参考实现随机取一条，这里固定第一条）。
fn first_cdn_url(nodes: Option<&Value>) -> Option<String> {
    let nodes = nodes?.as_array()?;
    for node in nodes {
        if let Some(url) = json_string_opt(node, "url") {
            if !url.trim().is_empty() {
                return Some(url);
            }
        }
    }
    None
}

/// 与参考实现的 Optional 字段对齐：缺失或 JSON `null` 一律当成空串。
fn json_string(node: &Value, key: &str) -> String {
    json_string_opt(node, key).unwrap_or_default()
}

/// 取字符串字段（非字符串 / null / 缺失都返回 None）。
fn json_string_opt(node: &Value, key: &str) -> Option<String> {
    node.get(key).and_then(Value::as_str).map(str::to_string)
}

/// 按地址后缀判断流类型：m3u8 → hls，其余按 mp4。
fn stream_kind(url: &str) -> String {
    if url.contains(".m3u8") {
        "hls".to_string()
    } else {
        "mp4".to_string()
    }
}

/// 从 HTML 里抠出形如 `window.XXX = {...}</script>` 的内嵌 JSON 文本
/// （对应 Kotlin `VideoHttp.extractInlineJson`）。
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

    fn sample_headers() -> Vec<(String, String)> {
        vec![
            ("User-Agent".to_string(), UA_IPHONE.to_string()),
            ("Referer".to_string(), KUAISHOU_REFERER.to_string()),
        ]
    }

    #[test]
    fn extract_url_from_share_text() {
        // 快手复制分享文案：URL 前后都是中文
        let text = "快手，拥抱每一种生活。看看这个作品 https://v.kuaishou.com/iAbCdEf 复制此消息";
        assert_eq!(
            extract_url_from_text(text),
            "https://v.kuaishou.com/iAbCdEf"
        );
        // URL 后面紧跟中文标点（没有空格）
        assert_eq!(
            extract_url_from_text("作品链接：https://v.kuaishou.com/xyz，快打开"),
            "https://v.kuaishou.com/xyz"
        );
        // 纯 URL 原样返回
        assert_eq!(
            extract_url_from_text("https://www.kuaishou.com/short-video/3xabc"),
            "https://www.kuaishou.com/short-video/3xabc"
        );
    }

    #[test]
    fn init_state_extracts_first_photo() {
        let html = r#"<html><body><script>window.INIT_STATE = {"photoA":{"photo":{"caption":"第一件作品","mainMvUrls":[{"url":"https://cdn.example.com/v.mp4"}]}},"photoB":{"photo":{"caption":"第二件作品"}}};</script></body></html>"#;
        let init_json =
            extract_inline_json(html, "window.INIT_STATE", "</script>").expect("应能抠出 INIT_STATE");
        let photo = find_photo(&init_json, None).expect("应能取到作品对象");
        assert_eq!(json_string(&photo, "caption"), "第一件作品");
    }

    #[test]
    fn find_photo_prefers_expected_id() {
        let init_json = r#"{"aaa":{"photo":{"caption":"别的作品"}},"bbb":{"photo":{"caption":"目标作品"}}}"#;
        let photo = find_photo(init_json, Some("bbb")).expect("按 id 应能命中");
        assert_eq!(json_string(&photo, "caption"), "目标作品");
        // 指定的 id 不在 INIT_STATE 里时退化为「第一个带 photo 的 entry」
        let photo = find_photo(init_json, Some("ccc")).expect("退化后仍能取到");
        assert_eq!(json_string(&photo, "caption"), "别的作品");
    }

    #[test]
    fn build_info_maps_video_and_atlas() {
        let photo: Value = serde_json::from_str(
            r#"{
                "caption": "快手测试标题",
                "userName": "作者\u3164",
                "mainMvUrls": [{"url": "https://cdn.example.com/v.mp4"}],
                "coverUrls": [{"url": "https://cdn.example.com/cover.jpg"}],
                "ext_params": {"atlas": {"cdnList": [{"cdn": "cdn.example.com"}], "list": ["a.jpg", "b.jpg"]}},
                "timestamp": 1700000000000
            }"#,
        )
        .unwrap();
        let info = build_info(&photo, &sample_headers()).expect("应能完成组装");
        assert_eq!(info.platform, "kuaishou");
        assert_eq!(info.platform_label, "快手");
        assert_eq!(info.title, "快手测试标题");
        // U+3164 占位空白被剥掉
        assert_eq!(info.author, "作者");
        assert_eq!(info.cover, "https://cdn.example.com/cover.jpg");
        assert_eq!(info.streams.len(), 1);
        assert_eq!(info.streams[0].url, "https://cdn.example.com/v.mp4");
        assert_eq!(info.streams[0].kind, "mp4");
        assert_eq!(info.streams[0].label, "原画");
        assert_eq!(
            info.images,
            vec![
                "https://cdn.example.com/a.jpg".to_string(),
                "https://cdn.example.com/b.jpg".to_string()
            ]
        );
        // 媒体直链要带上作品页请求头（快手 CDN 校验 Referer/UA）
        assert!(info.streams[0]
            .headers
            .iter()
            .any(|(key, value)| key == "Referer" && value == KUAISHOU_REFERER));
    }

    #[test]
    fn photo_id_and_atlas_helpers() {
        assert_eq!(
            photo_id_from_url("https://www.kuaishou.com/short-video/3xabc123?fid=1")
                .as_deref(),
            Some("3xabc123")
        );
        assert_eq!(
            photo_id_from_url("https://v.m.chenzhongtech.com/fw/photo/3xabc123").as_deref(),
            Some("3xabc123")
        );
        assert_eq!(photo_id_from_url("https://v.kuaishou.com/abcdef"), None);

        let atlas = json!({
            "cdnList": [{"cdn": "cdn.example.com"}],
            "list": ["upic/a.jpg", "", "upic/b.jpg"]
        });
        assert_eq!(
            atlas_image_urls(Some(&atlas)),
            vec![
                "https://cdn.example.com/upic/a.jpg".to_string(),
                "https://cdn.example.com/upic/b.jpg".to_string()
            ]
        );
        // 没有 cdn 时拼不出直链
        let broken = json!({"list": ["a.jpg"]});
        assert!(atlas_image_urls(Some(&broken)).is_empty());
    }

    #[test]
    fn redirect_location_resolution() {
        assert_eq!(
            resolve_location(
                "https://v.kuaishou.com/abc/",
                "https://v.m.chenzhongtech.com/fw/photo/3xabc123"
            ),
            "https://v.m.chenzhongtech.com/fw/photo/3xabc123"
        );
        assert_eq!(
            resolve_location("https://v.kuaishou.com/abc/", "/fw/photo/3xabc123"),
            "https://v.kuaishou.com/fw/photo/3xabc123"
        );
    }

    #[test]
    fn ensure_scheme_for_bare_domain() {
        assert_eq!(
            ensure_http_scheme("v.kuaishou.com/abc"),
            "https://v.kuaishou.com/abc"
        );
        assert_eq!(
            ensure_http_scheme("https://v.kuaishou.com/abc"),
            "https://v.kuaishou.com/abc"
        );
    }
}
