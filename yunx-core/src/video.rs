//! 视频平台解析：链接 → 视频信息（标题/作者/流地址/图集）。
//!
//! 对齐 Kotlin 版 `data/network/video`：各平台解析器 + 统一分发。
//! 视频流下载复用 `hls::download_hls`（m3u8）或分片下载器（mp4）。

use anyhow::Result;

/// 支持的视频平台。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPlatform {
    Bilibili,
    AcFun,
    Douyin,
    Kuaishou,
    Weibo,
    Xhs,
    Pixiv,
}

impl VideoPlatform {
    pub fn name(self) -> &'static str {
        match self {
            VideoPlatform::Bilibili => "bilibili",
            VideoPlatform::AcFun => "acfun",
            VideoPlatform::Douyin => "douyin",
            VideoPlatform::Kuaishou => "kuaishou",
            VideoPlatform::Weibo => "weibo",
            VideoPlatform::Xhs => "xhs",
            VideoPlatform::Pixiv => "pixiv",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VideoPlatform::Bilibili => "哔哩哔哩",
            VideoPlatform::AcFun => "AcFun",
            VideoPlatform::Douyin => "抖音",
            VideoPlatform::Kuaishou => "快手",
            VideoPlatform::Weibo => "微博",
            VideoPlatform::Xhs => "小红书",
            VideoPlatform::Pixiv => "Pixiv",
        }
    }

    /// 该平台是否匿名可解析（否则需要登录 Cookie）
    pub fn anonymous_ok(self) -> bool {
        matches!(self, VideoPlatform::Bilibili | VideoPlatform::AcFun | VideoPlatform::Pixiv)
    }
}

/// 按链接识别视频平台。
pub fn detect(url: &str) -> Option<VideoPlatform> {
    let u = url.trim().to_lowercase();
    if u.contains("bilibili.com") || u.contains("b23.tv") || u.contains("bili2233.cn") {
        Some(VideoPlatform::Bilibili)
    } else if u.contains("acfun.cn") {
        Some(VideoPlatform::AcFun)
    } else if u.contains("douyin.com") || u.contains("iesdouyin.com") {
        Some(VideoPlatform::Douyin)
    } else if u.contains("kuaishou.com") || u.contains("chenzhongtech.com") {
        Some(VideoPlatform::Kuaishou)
    } else if u.contains("weibo.com") || u.contains("weibo.cn") {
        Some(VideoPlatform::Weibo)
    } else if u.contains("xiaohongshu.com") || u.contains("xhslink.com") {
        Some(VideoPlatform::Xhs)
    } else if u.contains("pixiv.net") || u.contains("pixiv.me") {
        Some(VideoPlatform::Pixiv)
    } else {
        None
    }
}

/// 单个可下载流。
#[derive(Debug, Clone, serde::Serialize)]
pub struct VideoStream {
    /// 清晰度标签（如 "1080P" / "720P" / "原画"）
    pub label: String,
    pub url: String,
    /// "hls" | "mp4"
    pub kind: String,
    /// 下载该流需要的额外请求头（Referer/Cookie 等）
    pub headers: Vec<(String, String)>,
}

/// 解析结果。
#[derive(Debug, Clone, serde::Serialize)]
pub struct VideoInfo {
    pub platform: String,
    pub platform_label: String,
    pub title: String,
    pub author: String,
    pub cover: String,
    pub streams: Vec<VideoStream>,
    /// 图集（Pixiv/微博等图片内容）
    pub images: Vec<String>,
    /// 下载图集需要的请求头（Pixiv 必带 Referer 等）
    pub image_headers: Vec<(String, String)>,
}

/// 统一解析入口：按 URL 识别平台并分发。
pub async fn parse(url: &str, cookie: &str) -> Result<VideoInfo> {
    let platform = detect(url).ok_or_else(|| anyhow::anyhow!("不支持的视频平台链接：{url}"))?;
    let mut info = match platform {
        VideoPlatform::Bilibili => crate::video_bilibili::parse(url, cookie).await,
        VideoPlatform::AcFun => crate::video_acfun::parse(url, cookie).await,
        VideoPlatform::Douyin => crate::video_douyin::parse(url, cookie).await,
        VideoPlatform::Kuaishou => crate::video_kuaishou::parse(url, cookie).await,
        VideoPlatform::Weibo => crate::video_weibo::parse(url, cookie).await,
        VideoPlatform::Xhs => crate::video_xhs::parse(url, cookie).await,
        VideoPlatform::Pixiv => crate::video_pixiv::parse(url, cookie).await,
    }?;
    if info.image_headers.is_empty() {
        info.image_headers = default_image_headers(platform, cookie);
    }
    Ok(info)
}

/// 各平台图集下载的默认请求头（防盗链）。
fn default_image_headers(platform: VideoPlatform, cookie: &str) -> Vec<(String, String)> {
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
    let referer = match platform {
        VideoPlatform::Pixiv => "https://www.pixiv.net/",
        VideoPlatform::Weibo => "https://weibo.com/",
        VideoPlatform::Xhs => "https://www.xiaohongshu.com/",
        VideoPlatform::Douyin => "https://www.douyin.com/",
        VideoPlatform::Kuaishou => "https://www.kuaishou.com/",
        VideoPlatform::Bilibili => "https://www.bilibili.com/",
        VideoPlatform::AcFun => "https://www.acfun.cn/",
    };
    let mut h = vec![
        ("User-Agent".to_string(), ua.to_string()),
        ("Referer".to_string(), referer.to_string()),
    ];
    if !cookie.is_empty() {
        h.push(("Cookie".to_string(), cookie.to_string()));
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_platforms() {
        assert_eq!(detect("https://www.bilibili.com/video/BV1xx"), Some(VideoPlatform::Bilibili));
        assert_eq!(detect("https://b23.tv/abc"), Some(VideoPlatform::Bilibili));
        assert_eq!(detect("https://www.acfun.cn/v/ac123"), Some(VideoPlatform::AcFun));
        assert_eq!(detect("https://v.douyin.com/abc/"), Some(VideoPlatform::Douyin));
        assert_eq!(detect("https://www.kuaishou.com/short-video/abc"), Some(VideoPlatform::Kuaishou));
        assert_eq!(detect("https://weibo.com/tv/show/abc"), Some(VideoPlatform::Weibo));
        assert_eq!(detect("https://www.xiaohongshu.com/explore/abc"), Some(VideoPlatform::Xhs));
        assert_eq!(detect("https://www.pixiv.net/artworks/123"), Some(VideoPlatform::Pixiv));
        assert_eq!(detect("https://example.com/x"), None);
    }
}
