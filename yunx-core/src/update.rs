//! 更新检测：查询本仓库（Floliam1145/YunXi-Desktop）最新 Release。
//! 对齐 Kotlin 版 UpdateChecker：发现新版本 → 打开发布页/下载安装包，不擅自杀换自身。

use anyhow::{bail, Result};
use serde::Deserialize;

const LATEST_URL: &str = "https://api.github.com/repos/Floliam1145/YunXi-Desktop/releases/latest";
const RELEASES_URL: &str =
    "https://api.github.com/repos/Floliam1145/YunXi-Desktop/releases?per_page=15";
/// 国内直连 GitHub 慢/失败时的兜底镜像前缀（与上游同款）
pub const MIRROR_PREFIX: &str = "https://cdn.gh-proxy.org/";

#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    #[serde(default)]
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub body: String,
    pub assets: Vec<ReleaseAsset>,
    pub published_at: String,
    pub html_url: String,
}

/// 拼接镜像地址；prefix 为空时用内置 MIRROR_PREFIX，并归一掉双斜杠。
pub fn mirror_url(url: &str, prefix: Option<&str>) -> String {
    let raw = prefix.map(|s| s.trim()).unwrap_or("").trim();
    let raw = if raw.is_empty() { MIRROR_PREFIX } else { raw };
    let prefix = if raw.ends_with('/') {
        raw.to_string()
    } else {
        format!("{raw}/")
    };
    format!("{prefix}{}", url.trim_start_matches('/'))
}

/// 版本号比较：>0 表示 a 比 b 新。忽略前缀 v，逐段按数字比，段数不同按 0 补齐。
pub fn compare_versions(a: &str, b: &str) -> i32 {
    let trim = |s: &str| {
        s.trim()
            .trim_start_matches(['v', 'V'])
            .split('.')
            .map(|seg| {
                seg.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<i32>()
                    .unwrap_or(0)
            })
            .collect::<Vec<i32>>()
    };
    let pa = trim(a);
    let pb = trim(b);
    for i in 0..pa.len().max(pb.len()) {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        if x != y {
            return x - y;
        }
    }
    0
}

/// 从 Release 正文里取 `[网盘下载](url)` 兜底链接。
pub fn netdisk_url(body: &str) -> Option<String> {
    let marker = "[网盘下载]";
    let start = body.find(marker)?;
    let rest = &body[start + marker.len()..];
    let open = rest.find('(')?;
    let rest = &rest[open + 1..];
    let close = rest.find(')')?;
    let url = rest[..close].trim();
    let url = url.trim_start_matches('<').trim_end_matches('>');
    if url.starts_with("http") {
        Some(url.to_string())
    } else {
        None
    }
}

/// 安装包附件（Windows installer / portable exe）。
pub fn installer_asset(release: &ReleaseInfo) -> Option<&ReleaseAsset> {
    release
        .assets
        .iter()
        .find(|a| a.name.to_lowercase().ends_with(".exe"))
        .or_else(|| {
            release
                .assets
                .iter()
                .find(|a| a.name.to_lowercase().contains("installer"))
        })
}

/// 查询最新 Release。include_prerelease=true 走列表接口取第一个非 draft。
pub async fn fetch_latest(include_prerelease: bool) -> Result<ReleaseInfo> {
    fetch_latest_with_token(include_prerelease, None).await
}

/// 同 [`fetch_latest`]，可带 GitHub Token（提高匿名限流额度）。
pub async fn fetch_latest_with_token(
    include_prerelease: bool,
    token: Option<&str>,
) -> Result<ReleaseInfo> {
    let client = reqwest::Client::builder()
        .user_agent("YunX-Desktop-UpdateCheck")
        .build()?;
    let mut req = client
        .get(if include_prerelease { RELEASES_URL } else { LATEST_URL })
        .header("Accept", "application/vnd.github+json");
    if let Some(t) = token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
    let resp = req.send().await?;
    let status = resp.status();
    if !status.is_success() {
        let reason = match status.as_u16() {
            403 | 429 => format!("GitHub 接口限流（HTTP {}），请稍后再试", status.as_u16()),
            404 => "尚未发布任何正式版本".to_string(),
            _ => format!("获取最新版本失败（HTTP {}）", status.as_u16()),
        };
        bail!("{reason}");
    }
    let v: serde_json::Value = resp.json().await?;
    let obj = if include_prerelease {
        v.as_array()
            .and_then(|arr| arr.iter().find(|o| o.get("draft").and_then(|d| d.as_bool()) != Some(true)))
            .ok_or_else(|| anyhow::anyhow!("尚未发布任何版本"))?
            .clone()
    } else {
        v
    };
    let assets: Vec<ReleaseAsset> = obj
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| serde_json::from_value::<ReleaseAsset>(a.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    Ok(ReleaseInfo {
        tag_name: obj.get("tag_name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        body: obj.get("body").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        assets,
        published_at: obj
            .get("published_at")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        html_url: obj.get("html_url").and_then(|x| x.as_str()).unwrap_or("").to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert!(compare_versions("0.6.9", "0.6.8") > 0);
        assert_eq!(compare_versions("v1.0", "1.0.0"), 0);
        assert!(compare_versions("1.10.0", "1.9.9") > 0);
    }

    #[test]
    fn mirror_join() {
        assert_eq!(mirror_url("https://a/b", None), "https://cdn.gh-proxy.org/https://a/b");
        assert_eq!(mirror_url("https://a/b", Some("https://m/")), "https://m/https://a/b");
    }

    #[test]
    fn netdisk_link() {
        assert_eq!(
            netdisk_url("说明\n[网盘下载](https://pan.quark.cn/s/abc)"),
            Some("https://pan.quark.cn/s/abc".to_string())
        );
        assert_eq!(netdisk_url("无链接"), None);
    }
}
