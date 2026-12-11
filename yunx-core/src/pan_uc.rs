//! UC 网盘：与夸克共用 API 结构，仅域名、参数与 UA 不同。
//! 对齐 Kotlin 版 UCApi / UCConstants（官方抓包：token 带 share_for_transfer，
//! 列表走 transfer_share/detail，取链走 file/download?entry=ft）。

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::json;

const API_BASE: &str = "https://pc-api.uc.cn";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) uc-cloud-drive/1.6.1 Chrome/100.0.4896.160 Electron/18.3.5.16-b62cf9c50d Safari/537.36 Channel/ucpan_other_ch";
const SHARE_TOKEN_URL: &str = "https://pc-api.uc.cn/1/clouddrive/share/sharepage/token?pr=UCBrowser&fr=pc";
const TRANSFER_SHARE_DETAIL_URL: &str = "https://pc-api.uc.cn/1/clouddrive/transfer_share/detail?entry=ft&fr=pc&pr=UCBrowser";
const SAVE_URL: &str = "https://pc-api.uc.cn/1/clouddrive/share/sharepage/save?pr=UCBrowser&fr=pc";
const TASK_URL: &str = "https://pc-api.uc.cn/1/clouddrive/task?pr=UCBrowser&fr=pc";
const DOWNLOAD_URL: &str = "https://pc-api.uc.cn/1/clouddrive/file/download?entry=ft&fr=pc&pr=UCBrowser";
const FILE_URL: &str = "https://pc-api.uc.cn/1/clouddrive/file?pr=UCBrowser&fr=pc";
const FILE_SORT_URL: &str = "https://pc-api.uc.cn/1/clouddrive/file/sort?pr=UCBrowser&fr=pc";
const DELETE_URL: &str = "https://pc-api.uc.cn/1/clouddrive/file/delete?pr=UCBrowser&fr=pc";
/// 下载 OSS 直链必须携带的 Referer（缺它被回调限速）
pub const DOWNLOAD_REFERER: &str = "https://drive.uc.cn/";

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
    #[serde(default, rename = "dir")]
    pub dir: bool,
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().build()?)
}

fn headers(cookie: &str) -> Vec<(String, String)> {
    vec![
        ("Cookie".into(), cookie.to_string()),
        ("User-Agent".into(), USER_AGENT.into()),
        ("Content-Type".into(), "application/json".into()),
    ]
}

/// transfer_share/detail 需要 Origin/Referer 为 fast.uc.cn（官方抓包）。
fn transfer_headers(cookie: &str) -> Vec<(String, String)> {
    let mut h = headers(cookie);
    h.push(("Origin".into(), "https://fast.uc.cn".into()));
    h.push(("Referer".into(), "https://fast.uc.cn/".into()));
    h
}

fn check_ok(v: &serde_json::Value) -> Result<()> {
    let status = v.get("status").and_then(|x| x.as_i64()).unwrap_or(0);
    let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(0);
    if status == 200 && code == 0 {
        return Ok(());
    }
    let msg = v.get("message").and_then(|x| x.as_str()).unwrap_or("");
    match code {
        31001 => bail!("UC 登录态失效，请重新登录（{msg}）"),
        23018 => bail!("服务端按游客限制拒绝了该文件（UC 约 50MB 上限）"),
        41004 => bail!("分享提取码不对（{msg}）"),
        41006 => bail!("分享已失效（{msg}）"),
        _ => bail!("UC 接口返回 status={status} code={code} {msg}"),
    }
}

/// 从分享链接里取出 pwd_id 与提取码：支持 drive.uc.cn / fast.uc.cn 的 /s/<id> 与 ?pwd=。
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let url = input.trim();
    if !url.contains("drive.uc.cn") && !url.contains("fast.uc.cn") {
        bail!("不是 UC 分享链接");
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

/// 分享 token（官方抓包：body 为 pwd_id/passcode/share_for_transfer）。
pub async fn share_token(share: &ShareRef, cookie: &str) -> Result<ShareToken> {
    let body = json!({
        "pwd_id": share.pwd_id,
        "passcode": share.passcode,
        "share_for_transfer": true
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

/// 列表 + 配套 stoken（transfer_share/detail，share_fid_token 与 stoken 绑定）。
pub async fn list_share_with_token(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let token = share_token(share, cookie).await?;
    let url = format!(
        "{TRANSFER_SHARE_DETAIL_URL}&pwd_id={}&pdir_fid={}&fetch_file_list=1&passcode=&_page=1&_size=50&_fetch_total=1&_fetch_task=1&_fetch_share=1&_sort=&stoken={}",
        share.pwd_id,
        pdir_fid,
        urlencoding::encode(&token.stoken)
    );
    let mut req = client()?.get(&url);
    for (k, v) in transfer_headers(cookie) { req = req.header(k, v); }
    let v: serde_json::Value = req.send().await?.json().await?;
    check_ok(&v)?;
    // 兼容 data.list 与 data.detail_info.list 两种结构
    let data = v.get("data");
    let list = data
        .and_then(|d| d.get("list"))
        .or_else(|| data.and_then(|d| d.get("detail_info")).and_then(|d| d.get("list")))
        .and_then(|l| l.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in list {
        if let Ok(f) = serde_json::from_value::<ShareFile>(item) {
            out.push(f);
        }
    }
    Ok((token, out))
}

/// 只取列表。
pub async fn list_share(share: &ShareRef, cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
}

/// 免转存直链（官方抓包：file/download?entry=ft，body 无 speedup_session/token）。
pub async fn share_download_link(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<String> {
    let body = json!({
        "fids": [file.fid],
        "pwd_id": share.pwd_id,
        "stoken": token.stoken,
        "fids_token": [file.share_fid_token],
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
        bail!("UC 没有返回下载地址（可能需要登录或触发风控）");
    }
    Ok(url.to_string())
}

/// 个人盘根目录建临时目录（已存在则返回同名目录 fid）。
pub async fn ensure_temp_dir(cookie: &str, dir_name: &str) -> Result<String> {
    let body = json!({
        "pdir_fid": "0",
        "file_name": dir_name,
        "dir_path": "",
        "dir": true,
    });
    let mut req = client()?.post(FILE_URL).json(&body);
    for (k, v) in headers(cookie) { req = req.header(k, v); }
    let v: serde_json::Value = req.send().await?.json().await?;
    let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(-1);
    if code == 0 {
        if let Some(fid) = v
            .get("data")
            .and_then(|d| d.get("fid"))
            .and_then(|x| x.as_str())
        {
            if !fid.is_empty() {
                return Ok(fid.to_string());
            }
        }
    }
    let list = list_my_files(cookie, "0").await?;
    for f in &list {
        if f.dir && f.file_name == dir_name {
            return Ok(f.fid.clone());
        }
    }
    bail!("无法创建/找到临时目录 {dir_name}（code={code}）");
}

/// 个人盘指定父目录下建子目录。
pub async fn create_sub_dir(cookie: &str, parent_fid: &str, name: &str) -> Result<String> {
    let body = json!({
        "pdir_fid": parent_fid,
        "file_name": name,
        "dir_path": "",
        "dir": true,
    });
    let mut req = client()?.post(FILE_URL).json(&body);
    for (k, v) in headers(cookie) { req = req.header(k, v); }
    let v: serde_json::Value = req.send().await?.json().await?;
    let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(-1);
    let fid = v
        .get("data")
        .and_then(|d| d.get("fid"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    if fid.is_empty() {
        let msg = v.get("message").and_then(|x| x.as_str()).unwrap_or("");
        bail!("创建临时子目录失败（code={code} {msg}）");
    }
    Ok(fid.to_string())
}

/// 个人盘目录列表。
pub async fn list_my_files(cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    let url = format!(
        "{FILE_SORT_URL}&pdir_fid={pdir_fid}&_page=1&_size=100&_fetch_total=1&_sort=file_type:asc,updated_at:desc"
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

/// 转存分享文件，返回 task_id。
pub async fn save_share(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    src_pdir_fid: &str,
    to_pdir_fid: &str,
    cookie: &str,
) -> Result<String> {
    let body = json!({
        "fid_list": [file.fid],
        "fid_token_list": [file.share_fid_token],
        "to_pdir_fid": to_pdir_fid,
        "pwd_id": share.pwd_id,
        "stoken": token.stoken,
        "pdir_fid": src_pdir_fid,
        "scene": "link",
    });
    let mut req = client()?.post(SAVE_URL).json(&body);
    for (k, v) in headers(cookie) { req = req.header(k, v); }
    let v: serde_json::Value = req.send().await?.json().await?;
    let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(-1);
    let task_id = v
        .get("data")
        .and_then(|d| d.get("task_id"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if task_id.is_empty() {
        let msg = v.get("message").and_then(|x| x.as_str()).unwrap_or("");
        bail!("UC 转存失败（code={code} {msg}）");
    }
    Ok(task_id)
}

/// 轮询转存任务直到完成，返回转存后的新 fid（save_as_top_fids[0]）。
pub async fn wait_save_task(task_id: &str, cookie: &str) -> Result<Option<String>> {
    let url = format!("{TASK_URL}&task_id={task_id}&retry_index=0");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
    let mut delay_ms: u64 = 1000;
    loop {
        if tokio::time::Instant::now() >= deadline {
            bail!("UC 转存任务超时（5 分钟，task={task_id}）");
        }
        let attempt = async {
            let mut req = client()?.get(&url);
            for (k, v) in headers(cookie) { req = req.header(k, v); }
            let v: serde_json::Value = req.send().await?.json().await?;
            Ok::<serde_json::Value, anyhow::Error>(v)
        }
        .await;
        let v = match attempt {
            Ok(v) => v,
            Err(_) => {
                delay_ms = (delay_ms * 2).min(5000);
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                continue;
            }
        };
        let data = v.get("data");
        let status = data.and_then(|d| d.get("status")).and_then(|x| x.as_i64()).unwrap_or(0);
        let task_status = data.and_then(|d| d.get("task_status")).and_then(|x| x.as_i64());
        let finished_at = data.and_then(|d| d.get("finished_at")).and_then(|x| x.as_i64()).unwrap_or(0);
        if finished_at > 0 || status == 2 || task_status == Some(2) {
            let fid = data
                .and_then(|d| d.get("save_as"))
                .and_then(|s| s.get("save_as_top_fids"))
                .and_then(|a| a.as_array())
                .and_then(|a| a.first())
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            return Ok(fid);
        }
        if status == 3 || status == -1 {
            let raw = serde_json::to_string(&v).unwrap_or_default();
            bail!("UC 转存任务失败（status={status}）raw={raw}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        delay_ms = (delay_ms + 500).min(5000);
    }
}

/// 个人盘文件取直链。
pub async fn personal_download_link(fid: &str, cookie: &str) -> Result<String> {
    let body = json!({ "fids": [fid] });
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
        bail!("UC 个人盘取链没有返回地址");
    }
    Ok(url.to_string())
}

/// 删除文件/目录。
pub async fn delete_file(fid: &str, cookie: &str) -> Result<()> {
    let body = json!({
        "action_type": 2,
        "filelist": [fid],
        "exclude_fids": [],
    });
    let mut req = client()?.post(DELETE_URL).json(&body);
    for (k, v) in headers(cookie) { req = req.header(k, v); }
    let v: serde_json::Value = req.send().await?.json().await?;
    check_ok(&v)?;
    Ok(())
}

/// 在个人盘某目录里找同名文件（带重试）。
pub async fn find_file_in_dir(cookie: &str, dir_fid: &str, name: &str) -> Result<Option<ShareFile>> {
    for _ in 0..6 {
        let files = list_my_files(cookie, dir_fid).await?;
        if let Some(f) = files.into_iter().find(|f| f.file_name == name) {
            return Ok(Some(f));
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_drive_link() {
        let r = parse_share_url("https://drive.uc.cn/s/abc123?public=1").unwrap();
        assert_eq!(r.pwd_id, "abc123");
    }

    #[test]
    fn parse_fast_link_with_pwd() {
        let r = parse_share_url("https://fast.uc.cn/s/xyz789?pwd=8888").unwrap();
        assert_eq!(r.pwd_id, "xyz789");
        assert_eq!(r.passcode, "8888");
    }

    #[test]
    fn rejects_other() {
        assert!(parse_share_url("https://pan.quark.cn/s/abc").is_err());
    }
}
