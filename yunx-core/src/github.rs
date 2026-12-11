//! GitHub 直链解析：与 Kotlin 版 GitHubLinkParser 对齐的最小实现。

use anyhow::{bail, Result};

pub struct GitHubFile {
    pub url: String,
    pub file_name: String,
}

pub fn parse(input: &str) -> Result<GitHubFile> {
    let url = input.trim();
    if !url.starts_with("https://github.com/") && !url.starts_with("https://raw.githubusercontent.com/") {
        bail!("不是 GitHub 链接");
    }

    if let Some(rest) = url.strip_prefix("https://raw.githubusercontent.com/") {
        let name = rest.rsplit('/').next().unwrap_or("").to_string();
        if name.is_empty() { bail!("无法从链接里取出文件名"); }
        return Ok(GitHubFile { url: url.to_string(), file_name: name });
    }

    let path = url.trim_start_matches("https://github.com/");
    if path.contains("/releases/download/") {
        let name = path.rsplit('/').next().unwrap_or("").to_string();
        if name.is_empty() { bail!("无法从链接里取出文件名"); }
        return Ok(GitHubFile { url: url.to_string(), file_name: name });
    }

    if let Some(idx) = path.find("/blob/") {
        let owner_repo = &path[..idx];
        let tail = path[idx + "/blob/".len()..].to_string();
        let mut parts = tail.splitn(2, '/');
        let reference = parts.next().unwrap_or("");
        let file = parts.next().unwrap_or("");
        if !reference.is_empty() && !file.is_empty() {
            let name = file.rsplit('/').next().unwrap_or("").to_string();
            return Ok(GitHubFile {
                url: format!("https://raw.githubusercontent.com/{}/{}/{}", owner_repo, reference, file),
                file_name: name,
            });
        }
    }

    bail!("这是仓库或主页链接，请粘贴具体文件（releases/download/… 或 raw/…）")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_release_asset() {
        let f = parse("https://github.com/hmjz100/LinkSwift/releases/download/v1.0.0/app-win64.zip").unwrap();
        assert_eq!(f.file_name, "app-win64.zip");
        assert!(f.url.ends_with("app-win64.zip"));
    }

    #[test]
    fn parse_blob_converts_to_raw() {
        let f = parse("https://github.com/owner/repo/blob/main/path/to/readme.md").unwrap();
        assert_eq!(f.file_name, "readme.md");
        assert_eq!(f.url, "https://raw.githubusercontent.com/owner/repo/main/path/to/readme.md");
    }

    #[test]
    fn parse_raw_passthrough() {
        let f = parse("https://raw.githubusercontent.com/owner/repo/main/a.txt").unwrap();
        assert_eq!(f.file_name, "a.txt");
        assert!(f.url.ends_with("a.txt"));
    }

    #[test]
    fn parse_rejects_repo_home() {
        assert!(parse("https://github.com/owner/repo").is_err());
        assert!(parse("https://example.com/x.zip").is_err());
    }
}