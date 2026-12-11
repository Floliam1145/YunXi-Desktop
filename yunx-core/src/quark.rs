//! 夸克网盘：分享 token → 文件列表 → 免转存直链（与 Kotlin 版 QuarkApi 对齐）。

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::json;

const API_BASE: &str = "https://drive-pc.quark.cn";
const SHARE_TOKEN_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/share/sharepage/token?pr=ucpro&fr=pc";
const SHARE_DETAIL_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/share/sharepage/detail?pr=ucpro&fr=pc";
const DOWNLOAD_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/file/download?pr=ucpro&fr=pc&sys=win32&ve=3.23.2";
const FILE_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/file?pr=ucpro&fr=pc";
const SAVE_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/share/sharepage/save?pr=ucpro&fr=pc";
const TASK_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/task?pr=ucpro&fr=pc";
const DELETE_URL: &str = "https://drive-pc.quark.cn/1/clouddrive/file/delete?pr=ucpro&fr=pc&uc_param_str=";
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

/// 与 Kotlin 版 postJson 保持一致：只带 Cookie / UA / Content-Type。
/// 多带 Referer/Origin 会让取链接口回 41020（服务端当成异常来源）。
fn headers(cookie: &str) -> Vec<(String, String)> {
    vec![
        ("Cookie".into(), cookie.to_string()),
        ("User-Agent".into(), API_UA.into()),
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

/// 列表 + 配套的 stoken：转存必须用「列这份列表时的同一个 stoken」，
/// 否则文件 token 对不上，服务端回 41020。
pub async fn list_share_with_token(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let token = share_token(share, cookie).await?;
    let url = format!(
        "{SHARE_DETAIL_URL}&pwd_id={}&stoken={}&pdir_fid={}&ver=2&force=0&_page=1&_size=100&_fetch_banner=0&_fetch_share=0&fetch_relate_conversation=0",
        share.pwd_id,
        urlencoding::encode(&token.stoken),
        pdir_fid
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
        if std::env::var("YUNX_DEBUG").is_ok() {
            if let Some(obj) = item.as_object() {
                println!(
                    "[debug] share_fid_token={:?}",
                    obj.get("share_fid_token")
                );
            }
        }
        if let Ok(f) = serde_json::from_value::<ShareFile>(item) {
            out.push(f);
        }
    }
    Ok((token, out))
}

/// 只要列表，丢弃 stoken（用于"看一眼有什么文件"）。
pub async fn list_share(share: &ShareRef, cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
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
        // 与游客取链同一端点：speedup_session / token 留空即可
        // （token 是社交转存令牌，免转存取不到，官方前端同样传空串；
        //   缺了这两个字段服务端会回 41020 "转存文件token校验异常"）
        "speedup_session": "",
        "token": "",
    });
    if std::env::var("YUNX_DEBUG").is_ok() {
        println!("[debug] download body: {}", body);
    }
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
/// 在个人盘根目录建一个临时目录（已存在则返回同名目录的 fid）。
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
    // 已存在：从根目录列表里找
    let list = list_my_files(cookie, "0").await?;
    for f in &list {
        if f.dir && f.file_name == dir_name {
            return Ok(f.fid.clone());
        }
    }
    bail!("无法创建/找到临时目录 {dir_name}（code={code}）");
}

/// 个人盘目录列表（找已存在的文件/目录用）。
pub async fn list_my_files(cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    let url = format!(
        "{API_BASE}/1/clouddrive/file/sort?pr=ucpro&fr=pc&pdir_fid={pdir_fid}&_page=1&_size=100&_fetch_total=1&_sort=file_type:asc,updated_at:desc"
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

/// 把分享文件转存到指定目录，返回 task_id。
pub async fn save_share(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    // 文件在「分享内」所在的目录 fid：必须与 list_share 用的 pdir_fid 一致，
    // 否则服务端回 41020 token 校验异常（根目录传 "0"）。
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
        bail!("转存失败（code={code} {msg}）");
    }
    Ok(task_id)
}

/// 在个人盘指定父目录下建一个子目录（名字应唯一，如 tr_<时间戳>）。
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

/// 删除文件/目录（异步任务，无需轮询；对齐 Kotlin 版 deleteFile 抓包）。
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
    let task_id = v
        .get("data")
        .and_then(|d| d.get("task_id"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    if task_id.is_empty() {
        bail!("删除没有返回 task_id");
    }
    Ok(())
}

/// 在个人盘某目录里找同名文件（带重试：转存完成后列表有秒级延迟）。
/// 回退路径用：`data.save_as.save_as_top_fids` 没给新 fid 时兜底。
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

/// 轮询转存任务直到完成，返回**转存后的新 fid**（download 必须用它）。
///
/// 完成判断对齐 Kotlin 生产版：`finished_at > 0 || status == 2 || task_status == 2`；
/// 新 fid 在 `data.save_as.save_as_top_fids[0]`，接口没给时为 None（调用方可回退列表查找）。
/// 大文件（10 GB+）的服务端拷贝可能持续数分钟：指数退避 1s→5s，
/// 总预算 5 分钟；单次网络错误（被限流掐断）不中断，拉长间隔继续等。
pub async fn wait_save_task(task_id: &str, cookie: &str) -> Result<Option<String>> {
    let url = format!("{TASK_URL}&task_id={task_id}&retry_index=0");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
    let mut delay_ms: u64 = 1000;
    loop {
        if tokio::time::Instant::now() >= deadline {
            bail!("转存任务超时（5 分钟仍未完成，task={task_id}）");
        }
        // 单次网络抖动不该让整个转存失败：失败就等下一轮
        let attempt = async {
            let mut req = client()?.get(&url);
            for (k, v) in headers(cookie) { req = req.header(k, v); }
            let v: serde_json::Value = req.send().await?.json().await?;
            Ok::<serde_json::Value, anyhow::Error>(v)
        }
        .await;
        let v = match attempt {
            Ok(v) => v,
            Err(err) => {
                if std::env::var("YUNX_DEBUG").is_ok() {
                    println!("[debug] poll error: {err}");
                }
                delay_ms = (delay_ms * 2).min(5000);
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                continue;
            }
        };
        let data = v.get("data");
        let status = data.and_then(|d| d.get("status")).and_then(|x| x.as_i64()).unwrap_or(0);
        let task_status = data.and_then(|d| d.get("task_status")).and_then(|x| x.as_i64());
        let finished_at = data.and_then(|d| d.get("finished_at")).and_then(|x| x.as_i64()).unwrap_or(0);
        let finished = finished_at > 0 || status == 2 || task_status == Some(2);
        if finished {
            // 转存后的新 fid：download 必须用它（分享 fid 转存后已变更）
            let saved_fid = data
                .and_then(|d| d.get("save_as"))
                .and_then(|s| s.get("save_as_top_fids"))
                .and_then(|a| a.as_array())
                .and_then(|a| a.first())
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            return Ok(saved_fid);
        }
        // 失败态直接报错，不再空等 5 分钟（3/-1 是常见失败语义，真实验证时按 raw 校正）
        if status == 3 || status == -1 {
            let raw = serde_json::to_string(&v).unwrap_or_default();
            bail!("转存任务失败（status={status}）raw={raw}");
        }
        if std::env::var("YUNX_DEBUG").is_ok() {
            println!("[debug] task raw={}", serde_json::to_string(&v).unwrap_or_default());
        }
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        delay_ms = (delay_ms + 500).min(5000);
    }
}

/// 个人盘文件取直链（转存完成后用）。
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
        bail!("个人盘取链没有返回地址");
    }
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plain_share() {
        let r = parse_share_url("https://pan.quark.cn/s/abc123").unwrap();
        assert_eq!(r.pwd_id, "abc123");
        assert_eq!(r.passcode, "");
    }

    #[test]
    fn parse_share_with_pwd() {
        let r = parse_share_url("https://pan.quark.cn/s/abc123?pwd=456&entry=wechat").unwrap();
        assert_eq!(r.pwd_id, "abc123");
        assert_eq!(r.passcode, "456");
    }

    #[test]
    fn parse_share_trailing_slash_and_fragment() {
        let r = parse_share_url("https://pan.quark.cn/s/abc123/").unwrap();
        assert_eq!(r.pwd_id, "abc123");
        let r = parse_share_url("https://pan.quark.cn/s/abc123#/list/share/abc123?pwd=9").unwrap();
        assert_eq!(r.pwd_id, "abc123");
        assert_eq!(r.passcode, "9");
    }

    #[test]
    fn parse_rejects_non_quark() {
        assert!(parse_share_url("https://pan.baidu.com/s/abc").is_err());
        assert!(parse_share_url("https://pan.quark.cn/not-a-share").is_err());
    }
}
