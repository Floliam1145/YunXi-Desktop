//! 夸克网盘：分享 token → 文件列表 → 免转存直链（与 Kotlin 版 QuarkApi 对齐）。

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::json;

const API_BASE: &str = "https://drive-pc.quark.cn";
const SHARE_TOKEN_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/share/sharepage/token?pr=ucpro&fr=pc";
const SHARE_DETAIL_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/share/sharepage/detail?pr=ucpro&fr=pc";
const DOWNLOAD_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/file/download?pr=ucpro&fr=pc&sys=win32&ve=3.23.2";
const REFERER: &str = "https://pan.quark.cn/";
const API_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) quark-cloud-drive/3.23.2 Chrome/112.0.5615.165 Electron/24.1.3.8 Safari/537.36 Channel/pckk_other_ch";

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
    pub share_fid_token: String,
    pub file_name: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub dir: bool,
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().build()?)
}

/// 从分享链接里取出 pwd_id 与提取码：支持 /s/<id> 与 ?pwd= 两种携带方式。
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let url = input.trim();
    if !url.contains("pan.quark.cn") {
        bail!("不是夸克分享链接");
    }
    let pwd_id = url
        .split("/s/")
        .nth(1)
        .map(|s| s.split(['?', '&', '/', '#']).next().unwrap_or("").to_string())
        .filter(|s| !s.is_empty())
        .context("链接里没有分享码（/s/<code>）")?;
    let mut passcode = String::new();
    for part in url.split(['?', '&']) {
        if let Some(v) = part.strip_prefix("pwd=") {
            passcode = v.to_string();
        }
    }
    Ok(ShareRef { pwd_id, passcode })
}

fn headers(cookie: &str) -> Vec<(String, String)> {
    vec![
        ("Cookie".into(), cookie.to_string()),
        ("User-Agent".into(), API_UA.into()),
        ("Referer".into(), REFERER.into()),
        ("Origin".into(), "https://pan.quark.cn".into()),
        ("Content-Type".into(), "application/json".into()),
    ]
}

fn check_ok(v: &serde_json::Value) -> Result<()> {
    let status = v.get("status").and_then(|x| x.as_i64()).unwrap_or(0);
    let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(0);
    if status == 200 && code == 0 {
        return Ok(());
    }
    let msg = v.get("message").and_then(|x| x.as_str()).unwrap_or("");
    match code {
        31001 => bail!("夸克登录态失效，请重新登录（{msg}）"),
        41004 => bail!("分享提取码不对（{msg}）"),
        41006 => bail!("分享已失效（{msg}）"),
        _ => bail!("夸克接口返回 status={status} code={code} {msg}"),
    }
}

pub async fn share_token(share: &ShareRef, cookie: &str) -> Result<ShareToken> {
    let body = json!({
        "pwd_id": share.pwd_id,
        "passcode": share.passcode,
        "support_visit_limit_private_share": true
    });
    let mut req = client()?.post(SHARE_TOKEN_URL).json(&body);
    for (k, v) in headers(cookie) { req = req.header(k, v); }
    let v: serde_json::Value = req.send().await?.json().await?;
    check_ok(&v)?;
    let data = v.get("data").context("缺少 data")?;
    Ok(ShareToken {
        stoken: data.get("stoken").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        title: data.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        first_fid: data.get("first_fid").and_then(|x| x.as_str()).unwrap_or("").to_string(),
    })
}

pub async fn list_share(share: &ShareRef, cookie: &str) -> Result<Vec<ShareFile>> {
    let token = share_token(share, cookie).await?;
    let url = format!(
        "{SHARE_DETAIL_URL}&pwd_id={}&stoken={}&pdir_fid=0&ver=2&force=0&_page=1&_size=100&_fetch_banner=0&_fetch_share=0&fetch_relate_conversation=0",
        share.pwd_id,
        urlencoding::encode(&token.stoken)
    );
    let mut req = client()?.get(&url);
    for (k, v) in headers(cookie) { req = req.header(k, v); }
    let v: serde_json::Value = req.send().await?.json().await?;
    check_ok(&v)?;
    let list = v
        .get("data")
        .and_then(|d| d.get("list"))
        .and_then(|l| l.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in list {
        if let Ok(f) = serde_json::from_value::<ShareFile>(item) {
            out.push(f);
        }
    }
    Ok(out)
}

/// 免转存直链：不往用户网盘里转存，直接取分享文件的下载地址。
pub async fn share_download_link(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<String> {
    let body = json!({
        "fids": [file.fid],
        "fids_token": [file.share_fid_token],
        "pwd_id": share.pwd_id,
        "stoken": token.stoken,
    });
    let mut req = client()?.post(DOWNLOAD_URL).json(&body);
    for (k, v) in headers(cookie) { req = req.header(k, v); }
    let v: serde_json::Value = req.send().await?.json().await?;
    check_ok(&v)?;
    let url = v
        .get("data")
        .and_then(|d| d.as_array())
        .and_then(|a| a.first())
        .and_then(|x| x.get("download_url"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    if url.is_empty() {
        bail!("夸克没有返回下载地址（可能需要登录或触发风控）");
    }
    Ok(url.to_string())
}