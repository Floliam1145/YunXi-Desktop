//! AcFun 视频解析。
//!
//! 移植自 Kotlin 版 `core/src/main/kotlin/com/yunx/app/data/network/video/AcFunParser.kt`。
//!
//! 作品页加 `quickViewId=videoInfo_new&ajaxpipe=1` 后，返回文本里会内嵌
//! `window.videoInfo = {…}`（一段被再转义一层的 JSON）。从 `currentVideoInfo.ksPlayJson`
//! （一段 **再嵌一层** 的 JSON 字符串）里取 `adaptationSet[0].representation`，
//! 就是各清晰度的 m3u8 直链数组。
//!
//! 产出 `kind = "hls"` 的流：m3u8 分片合并交给 [`crate::hls`] 的 HLS 下载路径，
//! 与 Kotlin 版「isHls=true 交给 HLS 下载器」的设计一致。

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, COOKIE, REFERER, USER_AGENT};
use serde_json::Value;

use crate::video::{VideoInfo, VideoPlatform, VideoStream};

/// 桌面 Chrome UA（与 Kotlin 版 `VideoHttp.UA_CHROME` 一致）
const UA_CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// AcFun 页面/直链请求头：Referer 必须是 acfun.cn
const REFERER_ACFUN: &str = "https://www.acfun.cn/";
/// Kotlin 版固定取 m3u8 数组第 4 档（≈720P）时的兜底文案
const DEFAULT_QUALITY: &str = "720P";

/// 解析一条 AcFun 视频链接，返回统一的 [`VideoInfo`]。
///
/// - `url`：`acfun.cn/v/ac…`、`acfun.cn/…?ac=…` 等形态；
/// - `cookie`：AcFun Cookie，匿名解析传空串（非空时页面请求与 m3u8 直链都会带上）。
pub async fn parse(url: &str, cookie: &str) -> Result<VideoInfo> {
    let cookie = cookie.trim();
    let ac_id = extract_ac_id(url)
        .ok_or_else(|| anyhow!("无法从链接中识别 AcFun 视频号（/v/ac…）：{url}"))?;

    // 与 Kotlin 版完全相同的作品页请求：ajaxpipe 让服务端把 videoInfo 直接内嵌进返回文本
    let page_url =
        format!("https://www.acfun.cn/v/ac{ac_id}?quickViewId=videoInfo_new&ajaxpipe=1");
    let client = build_client()?;
    let html = get_text(&client, &page_url, cookie, "AcFun 视频").await?;

    let raw = extract_inline_json(&html, "window.videoInfo").ok_or_else(|| {
        anyhow!("AcFun 视频信息解析失败（页面里没有 videoInfo，可能已删除）")
    })?;
    // 这段内嵌 JSON 被转义了两层：先还原 `\\"` → `\"`，再把 `\"` → `"`
    // （与 Kotlin 版 `VideoHttp.unescapeQuotes(raw.replace(…))` 的两次替换顺序一致）
    let restored = raw.replace("\\\\\"", "\\\"");
    let json_text = unescape_quotes(&restored);
    let candidate = leading_json_object(&json_text).unwrap_or(json_text.as_str());
    let info: Value = serde_json::from_str(candidate).with_context(|| {
        format!(
            "AcFun 视频信息解析失败：{}",
            preview(&json_text, 160)
        )
    })?;

    let title = json_str(info.get("title"));
    let author = json_str(info.pointer("/user/name"));
    // 封面统一升到 https（Kotlin 版原样透传，协议相对地址在 WebView 里无法解析）
    let cover = secure_url(&json_str(info.get("coverUrl")));
    let (stream_url, quality) =
        pick_stream(&info).ok_or_else(|| anyhow!("AcFun 未取到视频流地址"))?;

    Ok(VideoInfo {
        platform: VideoPlatform::AcFun.name().to_string(),
        platform_label: VideoPlatform::AcFun.label().to_string(),
        title,
        author,
        cover,
        streams: vec![VideoStream {
            label: quality,
            url: stream_url,
            kind: "hls".to_string(),
            headers: media_headers(cookie),
        }],
        images: Vec::new(),
        image_headers: Vec::new(),
    })
}

/// 统一 HTTP 客户端：超时 30s，跟随重定向（作品页可能被跳到 m 站等）
fn build_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("创建 AcFun HTTP 客户端失败")
}

/// 页面请求头：UA + Referer + 可选 Cookie
fn api_headers(cookie: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(UA_CHROME));
    headers.insert(REFERER, HeaderValue::from_static(REFERER_ACFUN));
    if !cookie.is_empty() {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            headers.insert(COOKIE, value);
        }
    }
    headers
}

/// m3u8 直链的请求头（随 [`VideoStream`] 交给 HLS 下载器）
fn media_headers(cookie: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("User-Agent".to_string(), UA_CHROME.to_string()),
        ("Referer".to_string(), REFERER_ACFUN.to_string()),
    ];
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    headers
}

/// GET 文本并断言 HTTP 成功；状态码分类与 Kotlin `VideoHttp.requireSuccess` 一致
async fn get_text(
    client: &reqwest::Client,
    url: &str,
    cookie: &str,
    what: &str,
) -> Result<String> {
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
    response
        .text()
        .await
        .with_context(|| format!("{what}读取响应失败"))
}

/// 错误日志用的响应体预览：截断并压成一行
fn preview(text: &str, max_chars: usize) -> String {
    let mut preview: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        preview.push('…');
    }
    preview.replace(['\r', '\n'], " ")
}

// ---------------------------------------------------------------------------
// 视频号识别 / 内嵌 JSON 提取
// ---------------------------------------------------------------------------

/// 从链接里提取 AcFun 作品号。
///
/// 支持形态（Kotlin 版识别规则 `acfun\.cn/.*(?:ac=|/ac)(\d+)` 的等价实现）：
/// - `https://www.acfun.cn/v/ac49043305`
/// - `https://www.acfun.cn/a/ac123456?foo=1`
/// - `https://m.acfun.cn/v/?ac=123456`
/// - 裸标识 `ac49043305`
fn extract_ac_id(input: &str) -> Option<String> {
    let input = input.trim();
    let lower = input.to_ascii_lowercase();

    // 裸标识：ac123456
    if let Some(rest) = lower.strip_prefix("ac") {
        let digits = take_digits(rest);
        if !digits.is_empty() {
            return Some(digits);
        }
    }

    // 只认 AcFun 域名，避免把别的链接里的 "ac123" 误判成作品号
    let host_position = lower.find("acfun.cn")?;
    let rest = &input[host_position..];
    let lower_rest = &lower[host_position..];
    // 形态 1：/ac123456（`/v/ac…`、`/a/ac…` 等）
    if let Some(position) = lower_rest.find("/ac") {
        let digits = take_digits(&rest[position + "/ac".len()..]);
        if !digits.is_empty() {
            return Some(digits);
        }
    }
    // 形态 2：查询参数 ?ac=123456
    if let Some(position) = lower_rest.find("ac=") {
        let digits = take_digits(&rest[position + "ac=".len()..]);
        if !digits.is_empty() {
            return Some(digits);
        }
    }
    None
}

/// 取字符串开头连续的 ASCII 数字
fn take_digits(text: &str) -> String {
    text.chars().take_while(|c| c.is_ascii_digit()).collect()
}

/// 从页面文本里抠出 `key = <json>` 的内嵌 JSON（对应 Kotlin `VideoHttp.extractInlineJson`）。
///
/// 只取到第一个 `</script>` 为止（与 Kotlin 正则 `key\s*=\s*(.*?)</script>` 非贪婪语义一致）；
/// 末尾偶尔跟着 `;`，JSON 解析器不认，这里顺手去掉。
fn extract_inline_json(text: &str, key: &str) -> Option<String> {
    let key_position = text.find(key)?;
    let after_key = text[key_position + key.len()..].trim_start();
    // Kotlin 正则是 `\s*=\s*`：key 与等号之间只允许空白
    let after_equals = after_key.strip_prefix('=')?.trim_start();
    let end_position = after_equals.find("</script>")?;
    let raw = after_equals[..end_position].trim();
    let raw = raw.strip_suffix(';').unwrap_or(raw).trim_end();
    Some(raw.to_string())
}

/// 与 Kotlin `VideoHttp.unescapeQuotes` 完全等价：`\"` → `"`、`\\/` → `/`
fn unescape_quotes(text: &str) -> String {
    text.replace("\\\"", "\"").replace("\\\\/", "/")
}

/// 从文本开头截出配平的 JSON 对象（忽略字符串里的括号），用来丢掉对象后面的残留 JS。
fn leading_json_object(text: &str) -> Option<&str> {
    let text = text.trim_start();
    if !text.starts_with('{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' | '[' => depth += 1,
            '}' | ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[..index + ch.len_utf8()]);
                }
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 取流
// ---------------------------------------------------------------------------

/// 取某一档 m3u8 地址 + 清晰度标签。
///
/// 选流策略与 Kotlin `pickM3u8` 一致：直链数组按画质降序排列，固定取第 4 档（≈720P）；
/// 档位不足 4 个时退回首档（画质最高）。标签取自该档的 `qualityType`（Kotlin 版固定写
/// `720P`，档位不足退回时与实际画质不符，这里按真实档位标注）。
fn pick_stream(info: &Value) -> Option<(String, String)> {
    let current = info.get("currentVideoInfo")?;
    let ks_play = current.get("ksPlayJson")?;
    // ksPlayJson 正常是字符串（要再解析一次），个别版本直接给对象，两种都兜住
    let parsed: Value = match ks_play {
        Value::String(text) => serde_json::from_str(text).ok()?,
        value if value.is_object() => value.clone(),
        _ => return None,
    };
    let representations = parsed
        .get("adaptationSet")?
        .as_array()?
        .first()?
        .get("representation")?
        .as_array()?;
    // 与 Kotlin 一样先过滤掉没有 url 的档位，再按位置取
    let candidates: Vec<&Value> = representations
        .iter()
        .filter(|item| has_url(item))
        .collect();
    let chosen = candidates.get(3).or_else(|| candidates.first())?;
    let url = chosen.get("url").and_then(Value::as_str)?.trim().to_string();
    if url.is_empty() {
        return None;
    }
    let quality = chosen
        .get("qualityType")
        .and_then(Value::as_str)
        .map(|value| value.to_uppercase())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_QUALITY.to_string());
    Some((url, quality))
}

/// 该 representation 是否有可用 url
fn has_url(item: &Value) -> bool {
    item.get("url")
        .and_then(Value::as_str)
        .map(|url| !url.trim().is_empty() && url != "null")
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// 字段处理
// ---------------------------------------------------------------------------

/// 读 JSON 字符串字段：显式 `null` / 字面量 `"null"` / 空白都按空串处理。
///
/// Kotlin `JSONObject.optString` 遇到显式 null 会返回字符串 "null"，AcFunParser 的 `str()`
/// 扩展就是专门过滤它的，这里保持同样的语义。
fn json_str(value: Option<&Value>) -> String {
    match value.and_then(Value::as_str) {
        Some(text) => {
            let text = text.trim();
            if text.is_empty() || text == "null" {
                String::new()
            } else {
                text.to_string()
            }
        }
        None => String::new(),
    }
}

/// 协议相对地址补 scheme，明文 http 升 https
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

    #[test]
    fn extracts_ac_id_from_urls() {
        assert_eq!(
            extract_ac_id("https://www.acfun.cn/v/ac49043305").as_deref(),
            Some("49043305")
        );
        assert_eq!(
            extract_ac_id("https://m.acfun.cn/v/?ac=123456").as_deref(),
            Some("123456")
        );
        assert_eq!(
            extract_ac_id("https://www.acfun.cn/a/ac123?foo=1").as_deref(),
            Some("123")
        );
        assert_eq!(extract_ac_id("ac49043305").as_deref(), Some("49043305"));
        assert_eq!(extract_ac_id("https://www.bilibili.com/video/BV1xx411c7mD"), None);
        assert_eq!(extract_ac_id("https://www.acfun.cn/"), None);
    }

    #[test]
    fn extracts_inline_video_info_like_kotlin_regex() {
        let html = r#"<script>window.pageInfo = window.videoInfo ={"title":"测试"};</script><script>next</script>"#;
        assert_eq!(
            extract_inline_json(html, "window.videoInfo").as_deref(),
            Some(r#"{"title":"测试"}"#)
        );
        assert_eq!(extract_inline_json("<html></html>", "window.videoInfo"), None);
    }

    #[test]
    fn restores_double_escaped_inline_json() {
        // 形如 ajaxpipe 返回里被转义两层的 videoInfo：外层引号 `\"`，内层 JSON 字符串内容 `\\\"`
        let raw = r#"{\"title\":\"测试视频\",\"user\":{\"name\":\"UP主\"},\"coverUrl\":\"//tx-free-imgs.acfun.cn/a.jpg\",\"currentVideoInfo\":{\"ksPlayJson\":\"{\\\"adaptationSet\\\":[{\\\"representation\\\":[{\\\"url\\\":\\\"https://cdn.acfun.cn/1.m3u8\\\",\\\"qualityType\\\":\\\"1080p+\\\"},{\\\"url\\\":\\\"https://cdn.acfun.cn/2.m3u8\\\",\\\"qualityType\\\":\\\"1080p\\\"},{\\\"url\\\":\\\"https://cdn.acfun.cn/3.m3u8\\\",\\\"qualityType\\\":\\\"720p\\\"},{\\\"url\\\":\\\"https://cdn.acfun.cn/4.m3u8\\\",\\\"qualityType\\\":\\\"540p\\\"},{\\\"url\\\":\\\"https://cdn.acfun.cn/5.m3u8\\\",\\\"qualityType\\\":\\\"360p\\\"}]}]}\"}}"#;
        let restored = raw.replace("\\\\\"", "\\\"");
        let json_text = unescape_quotes(&restored);
        let candidate = leading_json_object(&json_text).expect("应能截出 JSON 对象");
        let info: Value = serde_json::from_str(candidate).expect("还原后应是合法 JSON");

        assert_eq!(json_str(info.get("title")), "测试视频");
        assert_eq!(json_str(info.pointer("/user/name")), "UP主");
        assert_eq!(
            secure_url(&json_str(info.get("coverUrl"))),
            "https://tx-free-imgs.acfun.cn/a.jpg"
        );

        // Kotlin 版固定取第 4 档（下标 3），这里同样取 540p 那一档；标签按真实 qualityType
        let (url, quality) = pick_stream(&info).expect("应取到 m3u8");
        assert_eq!(url, "https://cdn.acfun.cn/4.m3u8");
        assert_eq!(quality, "540P");
    }

    #[test]
    fn pick_stream_falls_back_to_first_when_too_few() {
        let info = serde_json::json!({
            "currentVideoInfo": {
                "ksPlayJson": {
                    "adaptationSet": [{
                        "representation": [
                            {"url": "https://cdn.acfun.cn/best.m3u8", "qualityType": "1080p"},
                            {"url": "https://cdn.acfun.cn/low.m3u8", "qualityType": "360p"}
                        ]
                    }]
                }
            }
        });
        let (url, quality) = pick_stream(&info).expect("应取到 m3u8");
        assert_eq!(url, "https://cdn.acfun.cn/best.m3u8");
        assert_eq!(quality, "1080P");
        // 没有流地址时返回 None（由调用方抛「未取到视频流地址」）
        assert!(pick_stream(&serde_json::json!({"currentVideoInfo": {}})).is_none());
    }
}
