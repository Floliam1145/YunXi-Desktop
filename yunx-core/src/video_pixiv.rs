//! Pixiv 插画/漫画解析：产出每页的**原图直链**（放进 `VideoInfo.images`）。
//!
//! 移植自 Kotlin 版 `core/src/main/kotlin/com/yunx/app/data/network/video/PixivParser.kt`
//! （YunX 云析，AGPL-3.0），数据来源是两个公开 ajax 接口：
//! 1. `ajax/illust/<id>`：标题 / 作者 / 作品类型（`illustType`）；
//! 2. `ajax/illust/<id>/pages`：每一页 `urls.original`（原图）。
//!
//! 关键点：
//! - **匿名也能解析，但只能拿到一部分作品**：游客身份请求上面两个接口，公开作品的 `body.urls.original`
//!   就是完整原图直链；R18/受限作品必须登录（服务端返回 `error`）。所以解析入口不拦空 Cookie，
//!   只在错误信息里提示去「账号」页粘贴 Cookie；
//! - `i.pximg.net` 有防盗链：下载**必须**带 `Referer: https://www.pixiv.net/`，否则一律 403。
//!   `VideoInfo.images` 只有 URL，无法逐张携带请求头，故通过 [`image_headers`] 提供给下载方；
//! - 动图（ugoira，`illustType == 2`）需要合成 GIF，当前版本明确不支持。
//!
//! 已知差异（相对 Kotlin）：
//! - Rust 侧 `VideoInfo` 没有描述/创建时间/文件名/头像字段，`description`、`createDate` 的解析省去；
//! - 图片下载请求头无法挂进 `VideoInfo.images`（见上），由调用方通过 [`image_headers`] 取用；
//! - 仅支持绘本作品页（`/artworks/<id>`、`member_illust.php?illust_id=<id>` 等）；用户主页
//!   `/users/<id>`（需要分页拉作品列表）不在 Kotlin 版范围内，这里同样不支持。

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::time::Duration;

use crate::video::{VideoInfo, VideoPlatform};

/// 桌面 Chrome UA（Pixiv 网页/接口对桌面 UA 最友好）。
const UA_CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// `i.pximg.net` 防盗链要求的 Referer，也是接口请求的 Referer。
const REFERER: &str = "https://www.pixiv.net/";

/// Pixiv 网页主域。
const PIXIV_HOME: &str = "https://www.pixiv.net";

// ---------------------------------------------------------------------------
// 公开入口
// ---------------------------------------------------------------------------

/// 解析一个 Pixiv 作品页，返回全部原图直链。
///
/// `url` 可以是纯链接，也可以是整段分享文案；`cookie` 为 Pixiv 账号完整 Cookie 头，
/// 未登录传空串（公开作品匿名可解析，R18/受限作品会得到「需要登录」的提示）。
pub async fn parse(url: &str, cookie: &str) -> Result<VideoInfo> {
    let cookie = cookie.trim();
    let artwork_id = parse_artwork_id(url)?;
    let client = http_client()?;

    // 1) 作品信息
    let info = fetch_json(
        &client,
        &format!("{PIXIV_HOME}/ajax/illust/{artwork_id}"),
        cookie,
    )
    .await?;
    if info.get("error").and_then(|value| value.as_bool()) == Some(true) {
        let message = info
            .get("message")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string();
        let lower = message.to_ascii_lowercase();
        // 服务端用同一个 error 字段表达「作品不存在」「登录态失效」「受限作品」，按文案 + 有没有
        // 带 Cookie 粗分，给可操作的提示而不是含糊的解析失败（对齐 Kotlin 分类口径）
        let needs_login = lower.contains("login") || lower.contains("session");
        if lower.contains("not found") {
            bail!("Pixiv 作品不存在或已删除：{message}");
        }
        if needs_login {
            bail!("Pixiv 登录态已失效，请到「账号」页重新粘贴 Cookie");
        }
        if cookie.is_empty() {
            bail!(
                "该作品需要登录后才能解析（多为 R18 或受限作品），请在「账号」页粘贴浏览器里的 Cookie"
            );
        }
        bail!("Pixiv 作品信息返回错误：{message}");
    }

    let body = info
        .get("body")
        .filter(|value| value.is_object())
        .ok_or_else(|| anyhow::anyhow!("Pixiv 作品信息缺少 body"))?;

    // illustType: 0 插画 / 1 漫画 / 2 动图（ugoira，需要合成 GIF，明确不支持）
    if body.get("illustType").and_then(|value| value.as_i64()) == Some(2) {
        bail!("Pixiv 动图（ugoira）需要合成 GIF，当前版本暂不支持");
    }

    // 2) 原图列表
    let pages = fetch_json(
        &client,
        &format!("{PIXIV_HOME}/ajax/illust/{artwork_id}/pages"),
        cookie,
    )
    .await?;
    let mut images: Vec<String> = Vec::new();
    if let Some(array) = pages.get("body").and_then(|value| value.as_array()) {
        for page in array {
            let original = page
                .get("urls")
                .and_then(|urls| urls.get("original"))
                .and_then(|value| value.as_str())
                .unwrap_or("");
            if !original.trim().is_empty() {
                images.push(original.to_string());
            }
        }
    }
    // 兜底：pages 拿不到时用作品信息里的首图（至少能下一张，而不是整条失败）
    if images.is_empty() {
        let original = body
            .get("urls")
            .and_then(|urls| urls.get("original"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if !original.trim().is_empty() {
            images.push(original.to_string());
        }
    }
    if images.is_empty() {
        bail!("Pixiv 未返回任何可下载的原图");
    }

    let title = body
        .get("title")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    let author = body
        .get("userName")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    let cover = images.first().cloned().unwrap_or_default();

    Ok(VideoInfo {
        platform: VideoPlatform::Pixiv.name().to_string(),
        platform_label: VideoPlatform::Pixiv.label().to_string(),
        title,
        author,
        cover,
        streams: Vec::new(),
        images,
        image_headers: Vec::new(),
    })
}

/// 原图直链需要的请求头。
///
/// `i.pximg.net` 的防盗链**必须**带 `Referer: https://www.pixiv.net/`，否则一律 403。
/// `VideoInfo.images` 只有 URL，没有逐项请求头位置；下载图集时请把这些头一并交给下载器。
pub fn image_headers(cookie: &str) -> Vec<(String, String)> {
    let cookie = cookie.trim();
    let mut headers = vec![
        ("User-Agent".to_string(), UA_CHROME.to_string()),
        ("Referer".to_string(), REFERER.to_string()),
    ];
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    headers
}

// ---------------------------------------------------------------------------
// 链接识别
// ---------------------------------------------------------------------------

/// 从作品页 URL 里取出作品 id。
///
/// 支持的形态（与 Kotlin `VideoLinkParser` 的 Pixiv 规则一致，并补了老版 `/i/<id>`）：
/// - `pixiv.net/artworks/<id>`（含 `/en/artworks/<id>`、`/zh/artworks/<id>` 等语言前缀）；
/// - `pixiv.net/member_illust.php?illust_id=<id>`；
/// - `pixiv.net/i/<id>`（老版短地址，会跳转到 artworks）。
fn parse_artwork_id(input: &str) -> Result<String> {
    let url = extract_url(input);
    if find_ignore_ascii_case(&url, "pixiv.net").is_none() {
        bail!("不是 Pixiv 链接：{url}");
    }

    // /artworks/<id>（语言前缀不影响，直接找路径段）
    if let Some(pos) = find_ignore_ascii_case(&url, "/artworks/") {
        let id = take_digits(&url[pos + "/artworks/".len()..]);
        if !id.is_empty() {
            return Ok(id);
        }
    }

    // member_illust.php?illust_id=<id>
    if let Some(pos) = find_ignore_ascii_case(&url, "illust_id=") {
        let id = take_digits(&url[pos + "illust_id=".len()..]);
        if !id.is_empty() {
            return Ok(id);
        }
    }

    // /i/<id>（老版短地址）
    if let Some(pos) = find_ignore_ascii_case(&url, "/i/") {
        let id = take_digits(&url[pos + "/i/".len()..]);
        if !id.is_empty() {
            return Ok(id);
        }
    }

    bail!("不支持的 Pixiv 链接（仅支持 /artworks/<id> 与 member_illust.php?illust_id=<id>）：{url}")
}

/// 取字符串开头连续的数字（Pixiv 作品 id 一定是纯数字）。
fn take_digits(text: &str) -> String {
    text.chars().take_while(|c| c.is_ascii_digit()).collect()
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

/// GET 一个 Pixiv ajax 接口并解析 JSON，失败按状态码给出中文提示。
async fn fetch_json(client: &reqwest::Client, url: &str, cookie: &str) -> Result<Value> {
    let response = apply(client.get(url), &api_headers(cookie))
        .send()
        .await
        .with_context(|| format!("请求 Pixiv 接口失败：{url}"))?;
    let status = response.status().as_u16();
    match status {
        200..=299 => {}
        403 | 418 | 429 => {
            bail!("Pixiv 被风控拦截（HTTP {status}），可稍后重试或更换 Cookie")
        }
        404 | 410 => bail!("Pixiv 接口不存在（HTTP {status}）"),
        _ => bail!("Pixiv 请求失败（HTTP {status}）"),
    }
    let text = response.text().await.context("读取 Pixiv 响应失败")?;
    serde_json::from_str(&text).with_context(|| format!("Pixiv 返回的不是合法 JSON：{url}"))
}

/// 接口请求头：UA + Referer + Accept: application/json +（登录时）Cookie。
fn api_headers(cookie: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("User-Agent".to_string(), UA_CHROME.to_string()),
        ("Referer".to_string(), REFERER.to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    headers
}

/// 普通请求客户端（超时 25 秒；接口地址都是 https，防盗链头在每次请求里显式带上）。
fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(UA_CHROME)
        .timeout(Duration::from_secs(25))
        .build()
        .context("创建 Pixiv HTTP 客户端失败")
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

// ---------------------------------------------------------------------------
// 公共小工具
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// 单测（纯 URL 解析，不联网）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_artwork_url_forms() {
        assert_eq!(
            parse_artwork_id("https://www.pixiv.net/artworks/12345678").unwrap(),
            "12345678"
        );
        // 带语言前缀
        assert_eq!(
            parse_artwork_id("https://www.pixiv.net/en/artworks/98765432").unwrap(),
            "98765432"
        );
        // member_illust.php 老接口
        assert_eq!(
            parse_artwork_id("https://www.pixiv.net/member_illust.php?mode=medium&illust_id=456")
                .unwrap(),
            "456"
        );
        // 老版 /i/<id> 短地址
        assert_eq!(
            parse_artwork_id("https://www.pixiv.net/i/789").unwrap(),
            "789"
        );
        // 不是 Pixiv / 不是作品页
        assert!(parse_artwork_id("https://example.com/artworks/1").is_err());
        assert!(parse_artwork_id("https://www.pixiv.net/users/123").is_err());
    }

    #[test]
    fn parse_artwork_id_from_share_text() {
        let text = "分享一个作品 https://www.pixiv.net/artworks/114514?utm_source=share 。";
        assert_eq!(parse_artwork_id(text).unwrap(), "114514");
        // 查询串里的数字不是作品 id
        assert_eq!(
            parse_artwork_id("https://www.pixiv.net/artworks/123?from=456").unwrap(),
            "123"
        );
    }
}
