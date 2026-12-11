//! 天翼云盘（189）：ssoH5 换 accessToken → 分享信息 → 列目录 → 签名取直链。
//!
//! 协议来源（对齐 Kotlin 版 Pan189Api，交叉核对 LinkSwift / cloudpan189-interface）：
//! - ssoH5 302 链的最终地址 query 里带 accessToken；
//! - 接口返回 res_code / res_message；
//! - 取直链签名 = md5("AccessToken=&Timestamp=[&dt=1]&fileId=[&shareId=]")，
//!   请求头附带 Sign-Type: 1 / AccessToken / Timestamp / Signature。

use anyhow::{bail, Result};
use md5::Digest;
use serde::Deserialize;

const BASE: &str = "https://api.cloud.189.cn";
const SSO_URL: &str = "https://api.cloud.189.cn/open/oauth2/ssoH5.action";
const SHARE_INFO_URL: &str = "https://api.cloud.189.cn/open/share/getShareInfoByCodeV2.action";
const SHARE_LIST_URL: &str = "https://api.cloud.189.cn/open/share/listShareDir.action";
const DOWNLOAD_URL: &str = "https://api.cloud.189.cn/open/file/getFileDownloadUrl.action";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub struct ShareRef {
    pub pwd_id: String,
    pub passcode: String,
}

#[derive(Debug, Clone)]
pub struct ShareToken {
    pub stoken: String,
    pub title: String,
    pub first_fid: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ShareFile {
    pub fid: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub isdir: bool,
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().build()?)
}

fn md5_hex(s: &str) -> String {
    let digest = md5::Md5::digest(s.as_bytes());
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).to_string()
}

/// 从 189 分享链接取分享码与提取码：cloud.189.cn/t/<code>?accessCode=xxx / /web/share?code=xxx
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let url = input.trim();
    if !url.contains("cloud.189.cn") && !url.contains("189.cn") {
        bail!("不是天翼云盘分享链接");
    }
    let mut pwd_id = String::new();
    let mut passcode = String::new();
    if let Some(rest) = url.split("/t/").nth(1) {
        pwd_id = rest.split(['?', '&', '/', '#']).next().unwrap_or("").to_string();
    }
    for part in url.split(['?', '&']) {
        if let Some(v) = part.strip_prefix("code=") {
            pwd_id = v.to_string();
        } else if let Some(v) = part.strip_prefix("accessCode=") {
            passcode = v.to_string();
        } else if let Some(v) = part.strip_prefix("pwd=") {
            passcode = v.to_string();
        }
    }
    if pwd_id.is_empty() {
        bail!("链接里没有分享码（/t/<code>）");
    }
    Ok(ShareRef { pwd_id, passcode })
}

/// 用网页登录 Cookie 换 accessToken（ssoH5 302 链的最终地址 query 里带）。
pub async fn fetch_access_token(cookie: &str) -> Result<String> {
    let mut url = SSO_URL.to_string();
    for _ in 0..6 {
        let resp = client()?
            .get(&url)
            .header("Cookie", cookie)
            .header("User-Agent", WEB_UA)
            .header("Accept", "text/html,application/xhtml+xml")
            .send()
            .await?;
        if let Some(location) = resp.headers().get("location") {
            let loc = location.to_str().unwrap_or("");
            // 相对地址用 reqwest 解析
            let next = resp
                .url()
                .join(loc)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| loc.to_string());
            if let Some(tok) = token_of(&next) {
                return Ok(tok);
            }
            url = next;
            continue;
        }
        let final_url = resp.url().to_string();
        if let Some(tok) = token_of(&final_url) {
            return Ok(tok);
        }
        let body = resp.text().await.unwrap_or_default();
        if let Some(tok) = token_of(&body) {
            return Ok(tok);
        }
        break;
    }
    bail!("ssoH5 重定向超过 6 跳仍未拿到 accessToken（登录态可能已失效）")
}

fn token_of(text: &str) -> Option<String> {
    // accessToken=([A-Za-z0-9]+)
    let idx = text.find("accessToken=")?;
    let rest = &text[idx + "accessToken=".len()..];
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(rest.len());
    let tok = &rest[..end];
    if tok.is_empty() { None } else { Some(tok.to_string()) }
}

/// shareCode + accessCode → shareId / shareName。
pub async fn get_share_info(
    share: &ShareRef,
    token: &str,
) -> Result<(i64, String, String)> {
    let mut url = format!("{SHARE_INFO_URL}?shareCode={}", enc(&share.pwd_id));
    if !share.passcode.is_empty() {
        url.push_str(&format!("&accessCode={}", enc(&share.passcode)));
    }
    let json: serde_json::Value = client()?
        .get(&url)
        .header("Accept", "application/json;charset=UTF-8")
        .header("AccessToken", token)
        .header("User-Agent", WEB_UA)
        .send()
        .await?
        .json()
        .await?;
    let res_code = json.get("res_code").and_then(|x| x.as_i64()).unwrap_or(-1);
    if res_code != 0 {
        bail!("{}", share_error(res_code, json.get("res_message").and_then(|x| x.as_str()).unwrap_or("")));
    }
    let share_id = json.get("shareId").and_then(|x| x.as_i64()).unwrap_or(0);
    if share_id <= 0 {
        bail!("天翼没有返回 shareId");
    }
    let name = json
        .get("fileName")
        .and_then(|x| x.as_str())
        .or_else(|| json.get("shareName").and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string();
    Ok((share_id, name, share.passcode.clone()))
}

/// 分享信息 + 目录列表（统一接口的 token 版本）。
pub async fn share_token(share: &ShareRef, cookie: &str) -> Result<ShareToken> {
    let token = fetch_access_token(cookie).await?;
    let (share_id, name, _) = get_share_info(share, &token).await?;
    Ok(ShareToken {
        stoken: format!("{}:{}", share_id, token),
        title: name,
        first_fid: String::new(),
    })
}

/// 列分享目录（天翼返回 fileListAO.fileList + folderList）。
pub async fn list_share_with_token(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let token = fetch_access_token(cookie).await?;
    let (share_id, name, access_code) = get_share_info(share, &token).await?;
    let mut url = format!(
        "{SHARE_LIST_URL}?shareId={share_id}&fileId={}&shareDirFileId={}&isFolder={}",
        enc(pdir_fid),
        enc(pdir_fid),
        if pdir_fid.is_empty() { "false" } else { "true" }
    );
    if !access_code.is_empty() {
        url.push_str(&format!("&accessCode={}", enc(&access_code)));
    }
    url.push_str("&pageNum=1&pageSize=60");
    let json: serde_json::Value = client()?
        .get(&url)
        .header("Accept", "application/json;charset=UTF-8")
        .header("AccessToken", &token)
        .header("User-Agent", WEB_UA)
        .send()
        .await?
        .json()
        .await?;
    let res_code = json.get("res_code").and_then(|x| x.as_i64()).unwrap_or(0);
    if res_code != 0 {
        bail!("{}", share_error(res_code, json.get("res_message").and_then(|x| x.as_str()).unwrap_or("")));
    }
    let mut out = Vec::new();
    let ao = json.get("fileListAO");
    for key in ["folderList", "fileList"] {
        if let Some(arr) = ao.and_then(|a| a.get(key)).and_then(|x| x.as_array()) {
            for o in arr {
                let id = o
                    .get("id")
                    .and_then(|x| x.as_str())
                    .or_else(|| o.get("fileId").and_then(|x| x.as_str()))
                    .unwrap_or("");
                if id.is_empty() {
                    continue;
                }
                out.push(ShareFile {
                    fid: id.to_string(),
                    name: o.get("name").and_then(|x| x.as_str()).unwrap_or("未命名").to_string(),
                    size: o.get("size").and_then(|x| x.as_u64()).unwrap_or(0),
                    isdir: key == "folderList",
                });
            }
        }
    }
    Ok((
        ShareToken {
            stoken: format!("{share_id}:{token}"),
            title: name,
            first_fid: String::new(),
        },
        out,
    ))
}

pub async fn list_share(share: &ShareRef, cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
}

/// 分享文件取直链（带签名）。
pub async fn share_download_link(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<String> {
    // ShareToken.stoken 是 "shareId:accessToken"
    let parts: Vec<&str> = token.stoken.splitn(2, ':').collect();
    let access_token = parts.get(1).copied().unwrap_or("");
    let share_id: i64 = parts
        .first()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let _ = share;
    let _ = cookie;
    get_download_url(&file.fid, Some(share_id), access_token).await
}

/// 取直链：签名 md5("AccessToken=&Timestamp=[&dt=1]&fileId=[&shareId=]")。
pub async fn get_download_url(file_id: &str, share_id: Option<i64>, token: &str) -> Result<String> {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut sign_src = format!("AccessToken={token}&Timestamp={time}");
    if let Some(sid) = share_id {
        if sid > 0 {
            sign_src.push_str("&dt=1");
        }
    }
    sign_src.push_str(&format!("&fileId={file_id}"));
    if let Some(sid) = share_id {
        if sid > 0 {
            sign_src.push_str(&format!("&shareId={sid}"));
        }
    }
    let signature = md5_hex(&sign_src);
    let mut url = format!("{DOWNLOAD_URL}?fileId={}", enc(file_id));
    if let Some(sid) = share_id {
        if sid > 0 {
            url.push_str(&format!("&dt=1&shareId={sid}"));
        }
    }
    let json: serde_json::Value = client()?
        .get(&url)
        .header("Accept", "application/json;charset=UTF-8")
        .header("Sign-Type", "1")
        .header("AccessToken", token)
        .header("Timestamp", time.to_string())
        .header("Signature", signature)
        .header("User-Agent", WEB_UA)
        .send()
        .await?
        .json()
        .await?;
    let res_code = json.get("res_code").and_then(|x| x.as_i64()).unwrap_or(-1);
    if res_code != 0 {
        bail!("{}", share_error(res_code, json.get("res_message").and_then(|x| x.as_str()).unwrap_or("")));
    }
    let link = json
        .get("fileDownloadUrl")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if link.is_empty() {
        bail!("天翼没有返回文件直链");
    }
    Ok(link)
}

pub async fn personal_download_link(fid: &str, cookie: &str) -> Result<String> {
    let token = fetch_access_token(cookie).await?;
    get_download_url(fid, None, &token).await
}

/// 天翼不支持转存（Kotlin 同样为空实现）——需要网页端转存。
pub async fn save_share(
    _share: &ShareRef,
    _token: &ShareToken,
    _file: &ShareFile,
    _src_pdir_fid: &str,
    _to_pdir_fid: &str,
    _cookie: &str,
) -> Result<String> {
    bail!("天翼云盘暂不支持程序内转存，请先在网页端转存后重试")
}

pub async fn wait_save_task(_task_id: &str, _cookie: &str) -> Result<Option<String>> {
    bail!("天翼云盘暂不支持程序内转存")
}

pub async fn ensure_temp_dir(_cookie: &str, _dir_name: &str) -> Result<String> {
    bail!("天翼云盘暂不支持程序内转存")
}

pub async fn create_sub_dir(_cookie: &str, _parent_fid: &str, _name: &str) -> Result<String> {
    bail!("天翼云盘暂不支持程序内转存")
}

pub async fn delete_file(_fid: &str, _cookie: &str) -> Result<()> {
    bail!("天翼云盘暂不支持该操作")
}

pub async fn list_my_files(_cookie: &str, _pdir_fid: &str) -> Result<Vec<ShareFile>> {
    bail!("天翼云盘暂不支持该操作（需要网页端）")
}

pub async fn find_file_in_dir(
    _cookie: &str,
    _dir_fid: &str,
    _name: &str,
) -> Result<Option<ShareFile>> {
    Ok(None)
}

fn share_error(code: i64, raw: &str) -> String {
    let m = raw.to_lowercase();
    if m.contains("invalidsessionkey") || code == 40001 {
        "天翼登录已失效，请重新登录".to_string()
    } else if m.contains("sharenotfound") || code == 40002 {
        "分享不存在或已被取消，请检查链接".to_string()
    } else if m.contains("accesscode") || m.contains("密码") {
        "提取码不正确".to_string()
    } else if raw.is_empty() {
        format!("天翼返回错误 res_code={code}")
    } else {
        format!("{raw}（res_code={code}）")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_t_link() {
        let r = parse_share_url("https://cloud.189.cn/t/abc123?accessCode=8888").unwrap();
        assert_eq!(r.pwd_id, "abc123");
        assert_eq!(r.passcode, "8888");
    }

    #[test]
    fn parse_web_share() {
        let r = parse_share_url("https://cloud.189.cn/web/share?code=xyz789").unwrap();
        assert_eq!(r.pwd_id, "xyz789");
    }

    #[test]
    fn rejects_other() {
        assert!(parse_share_url("https://pan.quark.cn/s/abc").is_err());
    }

    #[test]
    fn md5_matches_known_vector() {
        assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
    }
}
