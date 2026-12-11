//! 139 网盘（中国移动云盘 / 和彩云，`pan.rs` 里记为「天翼139」）：
//! 分享解析 → 列目录 → 免转存直链 → 转存 → 个人盘管理。
//!
//! 注意：139（中国移动·和彩云）与 `pan_189.rs` 的天翼云盘（189）是**两家不同平台**，勿混用。
//! 移植自 Kotlin 版 `C139Api` / `C139Constants` / `C139Kouling`（YunX，AGPL-3.0），
//! 对外接口签名对齐本仓库 `quark.rs` / `pan_uc.rs`。139 的协议与其它网盘差异较大，都体现在这里：
//!
//! - 分享链路走 `share-kd-njs.yun.139.com`：**请求体与响应体整体 AES-128-CBC 加密**
//!   （固定密钥 `PVGDwmcvfs1uV3d1`，随机 IV 前置成 base64），匿名列目录 `getOutLinkInfoV6`、
//!   取直链 `dlFromOutLinkV3`（OBS 预签名，900s 有效）；
//! - 转存走 share host 的 `IBatchOprTask`（同样 AES 加密）：创建批量任务 → 轮询任务详情；
//! - 个人盘管理走 `personal-kd-njs.yun.139.com` 的**明文 JSON**，认证靠 `Authorization` +
//!   `mcloud-sign`（对「明文 body」计算的 md5/base64 签名链）以及一整套 x-yun-*/mcloud-* 渠道头，
//!   缺任一渠道头会被网关判 `04000005` 认证失败；
//! - 139 没有 stoken：`ShareToken.stoken` 按 Kotlin 版 `ShareSession` 的约定**暂存提取码**，
//!   `share_fid_token` 恒为空串（取链/转存都用 coID + linkID）；
//! - 分享接口的解密结果可能是 gzip（alist YunCrypto 同款），解压后才拿得到 JSON。
//!
//! ⚠️ 依赖约束：本模块只允许用 anyhow / reqwest / tokio / serde_json，因此 AES-CBC、MD5、
//!    base64、gzip/inflate 都在文件内自带实现（Kotlin 版来自 JCE 与 android.util.Base64）。
//!    分享接口的加解密/签名已按 Kotlin 源逐行对齐，单测里有 NIST AES 向量与 Kotlin 参考签名值。

use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tokio::time::{sleep, Instant};

// ---------- 常量（C139Constants.kt） ----------

/// 分享列目录（getOutLinkInfoV6，请求/响应 AES 加密；host = share-kd-njs.yun.139.com）
const SHARE_LIST_URL: &str =
    "https://share-kd-njs.yun.139.com/yun-share/richlifeApp/devapp/IOutLink/getOutLinkInfoV6";
/// 分享取直链（dlFromOutLinkV3，请求/响应 AES 加密）
const SHARE_LINK_URL: &str =
    "https://share-kd-njs.yun.139.com/yun-share/richlifeApp/devapp/IOutLink/dlFromOutLinkV3";
/// 分享标题/提取码（getOutLinkGeneral，匿名）
const SHARE_GENERAL_URL: &str =
    "https://share-kd-njs.yun.139.com/yun-share/richlifeApp/devapp/IOutLink/getOutLinkGeneral";
/// 转存：创建批量任务（share host，AES 加密）
const TRANSFER_CREATE_URL: &str =
    "https://share-kd-njs.yun.139.com/yun-share/richlifeApp/devapp/IBatchOprTask/createOuterLinkBatchOprTask";
/// 转存：查询任务详情（share host，AES 加密）
const TRANSFER_QUERY_URL: &str =
    "https://share-kd-njs.yun.139.com/yun-share/richlifeApp/devapp/IBatchOprTask/queryBatchOprTaskDetail";
/// 个人盘列目录（可加 type:"folder" 只列文件夹；host = personal-kd-njs.yun.139.com）
const FILE_LIST_URL: &str = "https://personal-kd-njs.yun.139.com/hcy/file/list";
/// 新建目录 / 上传预创建（同一端点，靠 type 区分；这里只用 folder）
const FILE_CREATE_URL: &str = "https://personal-kd-njs.yun.139.com/hcy/file/create";
/// 删除（异步移入回收站，返回 taskId）
const BATCH_TRASH_URL: &str = "https://personal-kd-njs.yun.139.com/hcy/recyclebin/batchTrash";
/// 下载直链（OBS 预签名，900s 有效）
const DOWNLOAD_URL: &str = "https://personal-kd-njs.yun.139.com/hcy/file/getDownloadUrl";
/// 异步任务轮询
const TASK_GET_URL: &str = "https://personal-kd-njs.yun.139.com/hcy/task/get";

/// §14 分享接口 AES-CBC 固定密钥（16 字节，所有账号共用）
const SHARE_AES_KEY: &[u8] = b"PVGDwmcvfs1uV3d1";

/// 分享接口必带设备/渠道上下文头（设备头修复文档 §3：缺任一即 9530）
const SHARE_X_DEVICEINFO: &str = "||3|12.27.0|||||chrome 150.0.0.0|360X444|zh-cn|||";
const SHARE_X_HUAWEI_CHANNELSRC: &str = "10245500";
const SHARE_X_MM_SOURCE: &str = "0002";

/// 分享接口 User-Agent（必须浏览器/WebView UA，不能用 okhttp/4.x）
const SHARE_MOBILE_UA: &str = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/150.0.0.0 Mobile Safari/537.36";

/// 下载直链（OBS 预签名）必须带 PC UA + 官方 Referer，缺一个就 403。
pub const DOWNLOAD_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
/// 下载直链（OBS 预签名）必须带的 Referer。
pub const DOWNLOAD_REFERER: &str = "https://yun.139.com/";

/// 个人盘管理接口的 PC UA（与下载直链同一个）
const PC_UA: &str = DOWNLOAD_UA;

// —— 渠道/上下文头（《139网盘管理认证失败修复》：缺失 → 04000005 认证失败；值来自成功抓包）——

const YUN_CHANNEL_SOURCE: &str = "10000034";
const MCLOUD_VERSION: &str = "7.17.9";
const MCLOUD_CLIENT: &str = "10701";
const MCLOUD_CHANNEL: &str = "1000101";
const YUN_MODULE_TYPE: &str = "100";
const M4C_SRC: &str = "10002";
const M4C_CALLER: &str = "PC";
const X_DEVICEINFO: &str =
    "||9|7.17.9|chrome|116.0.0.0|2cdaf7ada9e353c70eba99092e177991||windows 10||zh-CN|||";
const X_CLIENT_INFO: &str = "||9|7.17.9|chrome|116.0.0.0|2cdaf7ada9e353c70eba99092e177991||windows 10||zh-CN|||dW5kZWZpbmVk||";

/// 139 个人盘根目录的 parentFileId 约定（对齐 Kotlin `CloudDriveController`：BAIDU / C139 根都是 "/"）
const ROOT_FID: &str = "/";

// ---------- 数据结构（与 quark.rs / pan_uc.rs 同形） ----------

#[derive(Debug, Clone)]
pub struct ShareRef {
    /// 139 的 linkID（分享 ID），取自 `/w/i/<id>` 或 `/m/i?<id>`
    pub pwd_id: String,
    /// 提取码（可空；139 还会在 getOutLinkGeneral 里明文回吐）
    pub passcode: String,
}

#[derive(Debug, Clone)]
pub struct ShareToken {
    /// 139 没有 stoken：这里按 Kotlin `ShareSession` 的约定暂存**最终提取码**
    pub stoken: String,
    pub title: String,
    /// 139 分享没有「第一个文件」的概念，恒为空串
    pub first_fid: String,
}

#[derive(Debug, Clone)]
pub struct ShareFile {
    pub fid: String,
    /// 139 的取链/转存只需要 coID，没有单独的 token，恒为空串
    pub share_fid_token: String,
    pub file_name: String,
    pub size: u64,
    pub dir: bool,
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().build()?)
}

// ---------- 分享链接解析 ----------

/// 从 139 分享链接（或整段分享文案）里取出 linkID 与提取码。
///
/// 支持形态（Kotlin `ShareLinkParser.c139ShareIdRegex` 只认第一种，另外两种是移动端实际在用的短链）：
/// - `https://yun.139.com/shareweb/#/w/i/<linkID>`
/// - `https://caiyun.139.com/m/i?<linkID>`（`?` 后整段就是 linkID，可能再跟 `&` 参数）
/// - `https://caiyun.139.com/w/i/<linkID>` / `/m/i/<linkID>`
///
/// 提取码优先级：`?pwd=` / `?passcode=` / `?accessCode=` / `?password=` → 文案「提取码：xxxx」
/// （与 Kotlin `pwdInUrlRegex` / `pwdInTextRegex` 的取值口径一致）。
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let text = input.trim();
    if !text.to_ascii_lowercase().contains("139.com") {
        bail!("不是 139 网盘分享链接");
    }
    // 用户粘进来的往往是「链接 + 提取码」整段文案：取含 139.com 的那个词当链接，
    // 提取码则允许从整段文案里找（对齐 Kotlin `urlRegex` + `pwdInTextRegex`）。
    let url = text
        .split_whitespace()
        .find(|part| part.to_ascii_lowercase().contains("139.com"))
        .unwrap_or(text);
    let pwd_id = extract_share_id(url)
        .context("链接里没有 139 分享码（形如 /w/i/<linkID> 或 /m/i?<linkID>）")?;
    let passcode = extract_passcode(url)
        .or_else(|| extract_passcode(text))
        .unwrap_or_default();
    Ok(ShareRef { pwd_id, passcode })
}

/// 取 linkID：`/w/i/<id>` → `/m/i?<id>` → `/m/i/<id>` → query 里的 linkID/linkCode/shareId。
fn extract_share_id(url: &str) -> Option<String> {
    // 1) PC 分享页：https://yun.139.com/shareweb/#/w/i/<linkID>
    if let Some(pos) = url.find("/w/i/") {
        let id = take_id(&url[pos + "/w/i/".len()..]);
        if !id.is_empty() {
            return Some(id);
        }
    }
    // 2) 移动端口令短链：https://caiyun.139.com/m/i?<linkID>[&...]
    //    注意 ? 后如果已经是 key=value（例如 pwd=），说明不是这种形态，交给后面的显式参数分支。
    if let Some(pos) = url.find("/m/i?") {
        let query = &url[pos + "/m/i?".len()..];
        let raw = query.split(['&', '#']).next().unwrap_or("");
        // linkID 只由字母数字/-/_ 组成；带 '=' 说明是别的 query 参数，交给后面分支
        if !raw.is_empty()
            && !raw.contains('=')
            && raw
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Some(raw.to_string());
        }
    }
    // 3) /m/i/<id> 或 /w/i/<id> 之外的路径段形态
    if let Some(pos) = url.find("/m/i/") {
        let id = take_id(&url[pos + "/m/i/".len()..]);
        if !id.is_empty() {
            return Some(id);
        }
    }
    // 4) 显式 query 参数（部分分享页把 linkID 放在 query 上）
    for key in ["linkid", "linkcode", "shareid"] {
        if let Some(v) = query_value(url, key) {
            let v = v.trim().to_string();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// 截取 linkID（字母数字/-/_），遇到 `/`、`?`、`#`、`&` 等分隔符停止。
fn take_id(rest: &str) -> String {
    rest.chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

/// 取 URL query 中某个参数（要求参数名前是 `?` 或 `&`，避免误命中路径里的同名字符串）。
fn query_value(url: &str, key: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let needle = format!("{key}=");
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(&needle) {
        let abs = start + rel;
        let prev = if abs == 0 {
            None
        } else {
            lower.as_bytes().get(abs - 1).copied()
        };
        if matches!(prev, Some(b'?') | Some(b'&')) {
            let value = &url[abs + needle.len()..];
            let value = value.split(['&', '#']).next().unwrap_or("");
            return Some(value.to_string());
        }
        start = abs + needle.len();
    }
    None
}

/// 提取码：先看 URL 参数，再看「提取码：xxxx / 访问码:xxxx / 密码 xxxx」文案。
fn extract_passcode(text: &str) -> Option<String> {
    for key in ["pwd", "passcode", "accesscode", "password"] {
        if let Some(v) = query_value(text, key) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    for kw in ["提取码", "访问码", "密码"] {
        if let Some(pos) = text.find(kw) {
            let rest = text[pos + kw.len()..].trim_start();
            let rest = rest
                .strip_prefix('：')
                .or_else(|| rest.strip_prefix(':'))
                .map(str::trim_start)
                .unwrap_or(rest);
            let code: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if (4..=8).contains(&code.len()) {
                return Some(code);
            }
        }
    }
    None
}

// ---------- 分享接口（匿名 / 加密） ----------

/// 139 分享没有 stoken：这里用匿名 `getOutLinkGeneral` 取标题 + 服务端明文回吐的提取码，
/// 并把「最终提取码」放进 `ShareToken.stoken`（与 Kotlin 版 `ShareSession(shareId, passwd, title)`
/// 的约定一致：列表、取链、转存都从这里拿提取码）。
///
/// 密码优先级对齐 Kotlin `C139ResolveRepository.createSession`：用户手输 > 服务端回吐；
/// 标题取不到时回退 linkID。`cookie` 不使用（139 的分享端点全部匿名，Kotlin 同）。
pub async fn share_token(share: &ShareRef, cookie: &str) -> Result<ShareToken> {
    let _ = cookie;
    let (title, leaked) = get_out_link_general(&share.pwd_id).await?;
    let passcode = if share.passcode.is_empty() {
        leaked
    } else {
        share.passcode.clone()
    };
    Ok(ShareToken {
        stoken: passcode,
        title: if title.is_empty() {
            share.pwd_id.clone()
        } else {
            title
        },
        first_fid: String::new(),
    })
}

/// 匿名 getOutLinkGeneral：取分享标题（lkName）与服务端回吐的提取码（passwd）。
/// 业务失败按 Kotlin 语义吞掉（返回空串），由后续列目录给出真正的错误。
async fn get_out_link_general(link_id: &str) -> Result<(String, String)> {
    let body = json!({
        "getOutLinkGeneralReq": {
            "linkID": link_id,
            "isPasswd": 1,
            "account": "",
        }
    })
    .to_string();
    let v = share_post_anonymous(SHARE_GENERAL_URL, &body).await?;
    let code = val_str(&v, "resultCode");
    if (!code.is_empty() && code != "0") || !val_bool(&v, "success") {
        return Ok((String::new(), String::new()));
    }
    let item = match v.pointer("/data/getOutLinkGeneralResp/outLinkGeneral/0") {
        Some(item) => item,
        None => return Ok((String::new(), String::new())),
    };
    Ok((
        val_str(item, "lkName").trim().to_string(),
        val_str(item, "passwd").trim().to_string(),
    ))
}

/// 分享列目录：`getOutLinkInfoV6`，返回（token，文件列表）。
///
/// 139 把【子文件夹】放在 `caLst`、【文件】放在 `coLst`（coType==2 的 coLst 项也可能是文件夹），
/// 两边都要解析并合并（文件夹在前）——只读 coLst 会让「顶层是文件夹」的分享显示为空。
/// 分页参数与 Kotlin `getShareFiles` 一致（bNum/eNum，每页 200），这里自动翻完整个目录。
pub async fn list_share_with_token(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let token = share_token(share, cookie).await?;
    // 根目录必须传 "root"（空串会报 pCaID 不能为空，§16.2）；子目录传父 caID / coID
    let pca_id = share_parent_id(pdir_fid);
    let mut out: Vec<ShareFile> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut begin: u64 = 1;
    while begin <= 20_000 {
        let body = json!({
            "getOutLinkInfoReq": {
                // 列表端点 account 必须为空串，且请求不带鉴权头（匿名）
                "account": "",
                "linkID": share.pwd_id.clone(),
                "passwd": token.stoken.clone(),
                "caSrt": 1, // 目录按创建时间
                "coSrt": 1, // 文件按创建时间
                "srtDr": 0, // 降序
                "bNum": begin,
                "pCaID": pca_id,
                "eNum": begin + 199,
            }
        })
        .to_string();
        let v = share_post_anonymous(SHARE_LIST_URL, &body).await?;
        check_share_result(&v, "获取 139 分享文件列表失败")?;
        let data = match v.get("data") {
            Some(d) if d.is_object() => d,
            _ => break, // 空目录：data 缺失时按空列表处理（Kotlin 同）
        };
        let mut added = 0usize;
        let mut batch_len = 0usize;
        // 1) caLst：子文件夹
        if let Some(items) = data.get("caLst").and_then(|a| a.as_array()) {
            for item in items {
                batch_len += 1;
                let fid = val_str(item, "caID");
                if fid.is_empty() || !seen.insert(fid.clone()) {
                    continue;
                }
                added += 1;
                out.push(ShareFile {
                    fid,
                    share_fid_token: String::new(),
                    file_name: val_str(item, "caName"),
                    size: 0,
                    dir: true,
                });
            }
        }
        // 2) coLst：文件 + coType==2 的文件夹
        if let Some(items) = data.get("coLst").and_then(|a| a.as_array()) {
            for item in items {
                batch_len += 1;
                let fid = val_str(item, "coID");
                if fid.is_empty() || !seen.insert(fid.clone()) {
                    continue;
                }
                added += 1;
                let dir = match item.get("isdir") {
                    Some(Value::Bool(b)) => *b,
                    _ => val_i64(item, "coType") == 2,
                };
                out.push(ShareFile {
                    fid,
                    share_fid_token: String::new(),
                    file_name: val_str(item, "coName"),
                    size: val_i64(item, "coSize").max(0) as u64,
                    dir,
                });
            }
        }
        // 不满一页 / 没有新条目（服务端忽略分页）→ 到末页
        if batch_len < 200 || added == 0 {
            break;
        }
        begin += 200;
    }
    Ok((token, out))
}

/// 只要列表（丢掉 token）。
pub async fn list_share(share: &ShareRef, cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
}

/// 分享免转存直链：`dlFromOutLinkV3` → `data.redrUrl`（OBS S3 预签名，900s 有效）。
///
/// 需要登录态里的**完整账号**（`commonAccountInfo.account`）与可选的 `Authorization`：
/// 账号从 Cookie 的 `ORCHES-I-ACCOUNT-ENCRYPT` / `authorization` / `Login_UserNumber` 解析。
pub async fn share_download_link(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<String> {
    // 139 取直链不带 passwd（提取码在列目录那一步已经用掉），与 Kotlin 一致
    let _ = token;
    let account = extract_account_full(cookie).context("登录态缺少 139 账号信息，请重新登录")?;
    let authorization = extract_authorization(cookie);
    let body = json!({
        "dlFromOutLinkReqV3": {
            "account": account.clone(),
            "linkID": share.pwd_id.clone(),
            "coIDLst": { "item": [file.fid.clone()] },
            "commonAccountInfo": { "account": account, "accountType": 1 },
        }
    })
    .to_string();
    let v = share_post_encrypted(SHARE_LINK_URL, &body, authorization.as_deref()).await?;
    check_share_result(&v, "获取 139 下载链接失败")?;
    let url = text_at(&v, "/data/redrUrl");
    if url.is_empty() {
        bail!("139 没有返回下载直链（可能需要登录或分享已失效）");
    }
    Ok(url)
}

// ---------- 转存（分享导入，share host AES 加密） ----------

/// 把分享文件转存到个人盘指定目录，返回 taskID（含 sk* 前缀），配合 [`wait_save_task`] 轮询。
///
/// Kotlin 版 `createTransferTask` 的请求里**没有 passwd 字段**（只带 `needPassword: true`），
/// 139 服务端按当前登录账号与 linkID 自行校验；这里保持一致，`token` / `src_pdir_fid` 不参与请求。
pub async fn save_share(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    src_pdir_fid: &str,
    to_pdir_fid: &str,
    cookie: &str,
) -> Result<String> {
    // 139 转存按 coID 定位，与分享内目录无关；提取码不在请求体里（Kotlin 同）
    let _ = (token, src_pdir_fid);
    let account = extract_account_full(cookie).context("登录态缺少 139 账号信息，请重新登录")?;
    let authorization = extract_authorization(cookie);
    let link_id = share.pwd_id.clone();
    let body = json!({
        "createOuterLinkBatchOprTaskReq": {
            "msisdn": account.clone(),
            "ownerAccount": "",
            "taskType": 1,
            "taskInfo": {
                "contentInfoList": [format!("/{}", file.fid)],
                "catalogInfoList": [],
                "newCatalogID": to_pdir_fid,
                "linkID": link_id.clone(),
                "newCatalogName": "手机图片",
                "needPassword": true,
            },
            "linkID": link_id,
            "needPassword": true,
        },
        "commonAccountInfo": { "account": account, "accountType": 1 },
    })
    .to_string();
    let v = share_post_encrypted(TRANSFER_CREATE_URL, &body, authorization.as_deref()).await?;
    check_share_result(&v, "创建 139 转存任务失败")?;
    let task_id = text_at(&v, "/data/taskID");
    if task_id.is_empty() {
        bail!("139 转存没有返回 taskID");
    }
    Ok(task_id)
}

/// 轮询转存任务直到完成，返回**转存后的新 fileId**（个人盘取直链必须用它）。
///
/// 完成判断对齐 Kotlin `queryTransferTask`：`progress >= 100 && taskStatus == 2`；
/// 新 fid 取 `data.contentList.idRspInfo[]` 中 `reason=="0000"` 的 `rstId`。
/// Kotlin 返回的是 srcId→rstId 映射表，这里按单文件任务只回传第一个新 fid（接口签名要求 `Option<String>`），
/// 映射为空时返回 `None`（调用方可回退 [`find_file_in_dir`]）。
pub async fn wait_save_task(task_id: &str, cookie: &str) -> Result<Option<String>> {
    let account = extract_account_full(cookie).context("登录态缺少 139 账号信息，请重新登录")?;
    let authorization = extract_authorization(cookie);
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut delay_ms: u64 = 800;
    loop {
        if Instant::now() >= deadline {
            bail!("139 转存任务超时（5 分钟仍未完成，task={task_id}）");
        }
        let body = json!({
            "queryBatchOprTaskDetailReq": {
                "taskID": task_id,
                "msisdn": account.clone(),
                "commonAccountInfo": { "account": account, "accountType": 1 },
            }
        })
        .to_string();
        let attempt = async {
            share_post_encrypted(TRANSFER_QUERY_URL, &body, authorization.as_deref()).await
        }
        .await;
        let v = match attempt {
            Ok(v) => v,
            Err(err) => {
                // 单次网络抖动不该让整个转存失败：等下一轮
                debug_log(&format!("139 转存轮询失败：{err}"));
                delay_ms = (delay_ms * 2).min(5000);
                sleep(Duration::from_millis(delay_ms)).await;
                continue;
            }
        };
        // 查询接口自身报错是终态（Kotlin 直接抛异常），不再空等
        check_share_result(&v, "查询 139 转存结果失败")?;
        let task = v.pointer("/data/batchOprTask");
        let progress = task.map(|t| val_i64(t, "progress")).unwrap_or(0);
        let task_status = task.map(|t| val_i64(t, "taskStatus")).unwrap_or(0);
        if progress >= 100 && task_status == 2 {
            let mut saved: Option<String> = None;
            if let Some(items) = v
                .pointer("/data/contentList/idRspInfo")
                .and_then(|a| a.as_array())
            {
                for item in items {
                    if val_str(item, "reason") != "0000" {
                        continue;
                    }
                    let rst = val_str(item, "rstId");
                    if !rst.is_empty() {
                        saved = Some(rst);
                        break;
                    }
                }
            }
            return Ok(saved);
        }
        debug_log(&format!(
            "139 转存中 task={task_id} progress={progress} status={task_status}"
        ));
        sleep(Duration::from_millis(delay_ms)).await;
        delay_ms = (delay_ms + 400).min(3000);
    }
}

// ---------- 个人网盘管理（明文 JSON + Authorization + mcloud-sign） ----------

/// 个人盘下载直链（OBS 预签名，900s 有效）。转存完成后用新 fileId 调它。
pub async fn personal_download_link(fid: &str, cookie: &str) -> Result<String> {
    let authorization =
        extract_authorization(cookie).context("登录态缺少 139 authorization，请重新登录")?;
    let body = json!({ "fileId": fid }).to_string();
    let v = cloud_post(DOWNLOAD_URL, &body, &authorization).await?;
    check_cloud(&v, "获取 139 下载链接失败")?;
    let url = text_at(&v, "/data/url");
    if url.is_empty() {
        bail!("139 个人盘取链没有返回地址");
    }
    Ok(url)
}

/// 个人盘目录列表（自动翻页，返回该目录全部文件）。
///
/// 对齐 Kotlin `listCloudFiles`：按 `updated_at` 倒序、每页 100 条、游标翻页；
/// 同一 fid 去重（时间相同的文件游标可能重复回吐边界项）；
/// `nextPageCursor` 为 JSON null / 空串 / 字符串 "null" 都视为末页。
/// 根目录 parentFileId 传 `"/"`。
pub async fn list_my_files(cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    let authorization =
        extract_authorization(cookie).context("登录态缺少 139 authorization，请重新登录")?;
    let mut out: Vec<ShareFile> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..200 {
        // ⚠️ pageCursor 必须是真正的 JSON null；传字符串 "null" 会被服务端当成无效游标忽略而回吐第一页
        let cursor_value = match &cursor {
            Some(c) => Value::String(c.clone()),
            None => Value::Null,
        };
        let body = json!({
            "pageInfo": { "pageSize": 100, "pageCursor": cursor_value },
            "orderBy": "updated_at",
            "orderDirection": "DESC",
            "parentFileId": pdir_fid,
            "imageThumbnailStyleList": ["Small", "Large"],
        })
        .to_string();
        let v = cloud_post(FILE_LIST_URL, &body, &authorization).await?;
        check_cloud(&v, "获取 139 文件列表失败")?;
        let data = match v.get("data") {
            Some(d) if d.is_object() => d,
            _ => break,
        };
        if let Some(items) = data.get("items").and_then(|a| a.as_array()) {
            for item in items {
                let fid = val_str(item, "fileId");
                if fid.is_empty() || !seen.insert(fid.clone()) {
                    continue;
                }
                out.push(ShareFile {
                    share_fid_token: fid.clone(),
                    file_name: val_str(item, "name"),
                    size: val_i64(item, "size").max(0) as u64,
                    dir: val_str(item, "type") == "folder",
                    fid,
                });
            }
        }
        let next = match data.get("nextPageCursor") {
            Some(Value::String(s)) => {
                let s = s.trim();
                if s.is_empty() || s == "null" {
                    None
                } else {
                    Some(s.to_string())
                }
            }
            _ => None, // 真 JSON null / 缺字段 = 末页
        };
        match next {
            None => break,
            // 游标没有推进（服务端异常回吐同一游标）立即终止，避免重复请求同一页
            Some(next) if cursor.as_deref() == Some(next.as_str()) => break,
            Some(next) => cursor = Some(next),
        }
    }
    Ok(out)
}

/// 在个人盘根目录下保证临时目录存在（已存在则返回同名目录 fid）。
///
/// Kotlin 的 139 仓库没有实现这个方法（139 免转存不需要临时目录），这里按服务器真实行为补齐：
/// 先列根目录找同名文件夹，没有就 `createDir("/")` 建；建失败（并发/重名）再查一次。
pub async fn ensure_temp_dir(cookie: &str, dir_name: &str) -> Result<String> {
    if let Ok(files) = list_my_files(cookie, ROOT_FID).await {
        if let Some(dir) = files.into_iter().find(|f| f.dir && f.file_name == dir_name) {
            return Ok(dir.fid);
        }
    }
    match create_sub_dir(cookie, ROOT_FID, dir_name).await {
        Ok(fid) => Ok(fid),
        Err(err) => {
            let files = list_my_files(cookie, ROOT_FID).await?;
            match files.into_iter().find(|f| f.dir && f.file_name == dir_name) {
                Some(dir) => Ok(dir.fid),
                None => Err(err),
            }
        }
    }
}

/// 在个人盘指定父目录下新建文件夹，返回新文件夹的 fileId。
///
/// `fileRenameMode = "force_rename"`：重名由服务端自动改名（文档只列了这个取值）。
pub async fn create_sub_dir(cookie: &str, parent_fid: &str, name: &str) -> Result<String> {
    let authorization =
        extract_authorization(cookie).context("登录态缺少 139 authorization，请重新登录")?;
    let body = json!({
        "parentFileId": parent_fid,
        "name": name,
        "description": "",
        "type": "folder",
        "fileRenameMode": "force_rename",
    })
    .to_string();
    let v = cloud_post(FILE_CREATE_URL, &body, &authorization).await?;
    check_cloud(&v, "新建 139 文件夹失败")?;
    let fid = text_at(&v, "/data/fileId");
    if fid.is_empty() {
        bail!("139 未返回文件夹编号");
    }
    Ok(fid)
}

/// 删除文件/文件夹（`batchTrash` 移入回收站，是异步任务）。
///
/// 139 删除只返回 taskId，文件不是立刻消失；这里在请求受理后**best-effort** 等一小段任务完成，
/// 超时/查询失败都不算删除失败（对齐 quark.rs 的删除语义：请求受理即成功）。
pub async fn delete_file(fid: &str, cookie: &str) -> Result<()> {
    let authorization =
        extract_authorization(cookie).context("登录态缺少 139 authorization，请重新登录")?;
    let body = json!({ "fileIds": [fid] }).to_string();
    let v = cloud_post(BATCH_TRASH_URL, &body, &authorization).await?;
    check_cloud(&v, "删除 139 文件失败")?;
    let task_id = text_at(&v, "/data/taskId");
    if !task_id.is_empty() {
        let _ = wait_cloud_task(&task_id, &authorization, Duration::from_secs(15)).await;
    }
    Ok(())
}

/// 个人盘异步任务（移动/删除）轮询：139 没有文档化的终态取值，进度到 100 或 status 形如成功即停；
/// 超时按「已受理」处理，不阻塞调用方。
async fn wait_cloud_task(task_id: &str, authorization: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() >= deadline {
            return Ok(());
        }
        let body = json!({ "taskId": task_id }).to_string();
        let v = cloud_post(TASK_GET_URL, &body, authorization).await?;
        if check_cloud(&v, "查询 139 任务失败").is_err() {
            return Ok(());
        }
        let progress = v
            .pointer("/data/taskInfo/progress")
            .and_then(|p| p.as_i64())
            .unwrap_or(0);
        let status = text_at(&v, "/data/taskInfo/status");
        if progress >= 100
            || matches!(
                status.as_str(),
                "2" | "success" | "SUCCESS" | "finished" | "FINISHED"
            )
        {
            return Ok(());
        }
        sleep(Duration::from_millis(600)).await;
    }
}

/// 在个人盘某目录里找同名文件（带重试：转存/删除完成后列表有秒级延迟）。
pub async fn find_file_in_dir(
    cookie: &str,
    dir_fid: &str,
    name: &str,
) -> Result<Option<ShareFile>> {
    for _ in 0..6 {
        let files = list_my_files(cookie, dir_fid).await?;
        if let Some(f) = files.into_iter().find(|f| f.file_name == name) {
            return Ok(Some(f));
        }
        sleep(Duration::from_secs(1)).await;
    }
    Ok(None)
}

// ---------- 请求构造与响应解析 ----------

/// 匿名 POST（列表/标题端点专用）：
/// 不带 Authorization、不带 mcloud-sign、不带 mcloud-* 头；body 仍加密；
/// 必须带 `hcy-cool-flag: 1`（139 网关选择解密方案的开关，缺它业务层拿不到明文 → 9530）。
async fn share_post_anonymous(url: &str, plain_body: &str) -> Result<Value> {
    let encrypted = share_encrypt(plain_body)?;
    let resp = client()?
        .post(url)
        .header("hcy-cool-flag", "1")
        .header("x-deviceinfo", SHARE_X_DEVICEINFO)
        .header("x-huawei-channelsrc", SHARE_X_HUAWEI_CHANNELSRC)
        .header("x-mm-source", SHARE_X_MM_SOURCE)
        .header("Content-Type", "application/json;charset=UTF-8")
        .header("User-Agent", SHARE_MOBILE_UA)
        .header("Origin", "https://yun.139.com")
        .header("Referer", "https://yun.139.com/")
        .header("Accept", "application/json, text/plain, */*")
        .body(encrypted)
        .send()
        .await
        .context("139 分享接口请求失败")?;
    let status = resp.status();
    let text = resp.text().await.context("读取 139 分享接口响应失败")?;
    if text.trim().is_empty() {
        bail!("139 分享接口响应为空（HTTP {status}）");
    }
    parse_share_response(&text, "139 分享接口")
        .with_context(|| format!("139 分享接口 HTTP {status}"))
}

/// 分享专用 POST（取直链/转存）：body 加密发送，`mcloud-sign` 按**明文**算，
/// 必须带 `hcy-cool-flag: 1`；响应解密（兼容网关明文透传）。
async fn share_post_encrypted(
    url: &str,
    plain_body: &str,
    authorization: Option<&str>,
) -> Result<Value> {
    let encrypted = share_encrypt(plain_body)?;
    let mut req = client()?
        .post(url)
        .header("hcy-cool-flag", "1")
        .header("x-deviceinfo", SHARE_X_DEVICEINFO)
        .header("x-huawei-channelsrc", SHARE_X_HUAWEI_CHANNELSRC)
        .header("x-mm-source", SHARE_X_MM_SOURCE)
        .header("mcloud-sign", sign_header(plain_body))
        .header("Content-Type", "application/json;charset=UTF-8")
        .header("User-Agent", SHARE_MOBILE_UA)
        .header("Origin", "https://yun.139.com")
        .header("Referer", "https://yun.139.com/")
        .header("Accept", "application/json, text/plain, */*");
    if let Some(auth) = authorization {
        if !auth.trim().is_empty() {
            req = req.header("Authorization", auth);
        }
    }
    let resp = req
        .body(encrypted)
        .send()
        .await
        .context("139 分享接口请求失败")?;
    let status = resp.status();
    let text = resp.text().await.context("读取 139 分享接口响应失败")?;
    if text.trim().is_empty() {
        bail!("139 分享接口响应为空（HTTP {status}）");
    }
    parse_share_response(&text, "139 分享接口")
        .with_context(|| format!("139 分享接口 HTTP {status}"))
}

/// 个人网盘管理专用 POST：明文 JSON，`Authorization` + `mcloud-sign`（签名按明文算），
/// 不需要 hcy-cool-flag / 加密，也不带 Cookie（本模块用到的端点都不需要 mcloud-skey）。
async fn cloud_post(url: &str, plain_body: &str, authorization: &str) -> Result<Value> {
    debug_log(&format!("139 管理接口 POST {url} body={plain_body}"));
    let resp = client()?
        .post(url)
        // —— 鉴权 ——
        .header("Authorization", authorization)
        .header("mcloud-sign", sign_header(plain_body))
        // —— 渠道/上下文头（缺失 → 04000005 认证失败；值来自成功抓包写死）——
        .header("x-yun-channel-source", YUN_CHANNEL_SOURCE)
        .header("x-yun-app-channel", YUN_CHANNEL_SOURCE)
        .header("x-huawei-channelSrc", YUN_CHANNEL_SOURCE)
        .header("mcloud-version", MCLOUD_VERSION)
        .header("mcloud-client", MCLOUD_CLIENT)
        .header("mcloud-channel", MCLOUD_CHANNEL)
        .header("mcloud-route", "001")
        .header("x-yun-module-type", YUN_MODULE_TYPE)
        .header("x-yun-api-version", "v1")
        .header("x-yun-svc-type", "1")
        .header("x-SvcType", "1")
        .header("caller", "web")
        .header("x-inner-ntwk", "2")
        .header("CMS-DEVICE", "default")
        .header("x-m4c-src", M4C_SRC)
        .header("x-m4c-caller", M4C_CALLER)
        .header("X-Deviceinfo", X_DEVICEINFO)
        .header("x-yun-client-info", X_CLIENT_INFO)
        .header("INNER-HCY-ROUTER-HTTPS", "1")
        .header("Sec-Fetch-Site", "same-site")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .header("X-Requested-With", "mark.via")
        // —— 基础头 ——
        .header("Content-Type", "application/json;charset=UTF-8")
        .header("User-Agent", PC_UA)
        .header("Origin", "https://yun.139.com")
        .header("Referer", "https://yun.139.com/")
        .header("Accept", "application/json, text/plain, */*")
        .body(plain_body.to_string())
        .send()
        .await
        .context("139 管理接口请求失败")?;
    let status = resp.status();
    let text = resp.text().await.context("读取 139 管理接口响应失败")?;
    if text.trim().is_empty() {
        bail!("139 管理接口响应为空（HTTP {status}）");
    }
    serde_json::from_str::<Value>(&text)
        .with_context(|| format!("139 管理接口返回的不是 JSON（HTTP {status}）"))
}

/// 解析分享接口响应：正常情况下是「加密 base64」，网关也可能直接透传明文 JSON
/// （对齐 Kotlin：先 `JSONObject(decryptBody(body))`，失败再 `JSONObject(body)`）。
fn parse_share_response(text: &str, what: &str) -> Result<Value> {
    let text = text.trim();
    if let Ok(plain) = share_decrypt(text) {
        if let Ok(v) = serde_json::from_str::<Value>(plain.trim()) {
            return Ok(v);
        }
    }
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        return Ok(v);
    }
    bail!("{what}：139 响应既不是可解密的加密 JSON，也不是明文 JSON")
}

/// 分享接口结果判定：`resultCode`（或 `code`）必须为 "0"，`success` 不能被显式置 false。
/// 对齐 Kotlin：列表/取链/转存都抛带 `desc` 的异常。
fn check_share_result(v: &Value, fallback: &str) -> Result<()> {
    let code = share_result_code(v);
    if !code.is_empty() && code != "0" {
        let mut desc = val_str(v, "desc");
        if desc.is_empty() {
            desc = val_str(v, "message");
        }
        if desc.is_empty() {
            bail!("{fallback}（{code}）");
        }
        bail!("{desc}（{code}）");
    }
    if !val_bool(v, "success") {
        let mut desc = val_str(v, "desc");
        if desc.is_empty() {
            desc = fallback.to_string();
        }
        bail!("{desc}");
    }
    Ok(())
}

/// 转存接口的成功码字段名不统一：`resultCode` 优先，其次 `code`。
fn share_result_code(v: &Value) -> String {
    let code = val_str(v, "resultCode");
    if code.is_empty() {
        val_str(v, "code")
    } else {
        code
    }
}

/// 管理接口成功判定：`success==true` 且 `code ∈ {"0000","0"}`（Kotlin `checkCloud`）。
fn check_cloud(v: &Value, fallback: &str) -> Result<()> {
    let code = val_str(v, "code");
    if val_bool(v, "success") && (code == "0000" || code == "0") {
        return Ok(());
    }
    let mut message = val_str(v, "message");
    if message.is_empty() {
        message = fallback.to_string();
    }
    bail!("{message}（code={code}）")
}

// ---------- 小工具（JSON / Cookie / 调试） ----------

/// 把 JSON 值当字符串取（等价 org.json `optString`：数字/布尔也转成字面量）。
fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn val_str(v: &Value, key: &str) -> String {
    v.get(key).map(as_text).unwrap_or_default()
}

fn val_i64(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// 等价 org.json `optBoolean(key, true)`：缺字段默认 true。
fn val_bool(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(1) != 0,
        Some(Value::String(s)) => !s.is_empty() && s != "false" && s != "0",
        _ => true,
    }
}

/// 取 JSON pointer 处的字符串（缺失 → 空串）。
fn text_at(v: &Value, pointer: &str) -> String {
    v.pointer(pointer).map(as_text).unwrap_or_default()
}

fn debug_log(message: &str) {
    if std::env::var("YUNX_DEBUG").is_ok() {
        println!("[debug] {message}");
    }
}

/// 分享列目录的父节点：根目录必须传 "root"（空串会报 pCaID 不能为空）。
fn share_parent_id(pdir_fid: &str) -> &str {
    if pdir_fid.is_empty() || pdir_fid == "0" || pdir_fid == "/" {
        "root"
    } else {
        pdir_fid
    }
}

/// Cookie 里取某个键（`k=v; k2=v2`），空值按不存在处理。
fn cookie_value(cookie: &str, key: &str) -> Option<String> {
    for part in cookie.split(';') {
        let kv = part.trim();
        if let Some(rest) = kv.strip_prefix(key).and_then(|r| r.strip_prefix('=')) {
            let value = rest.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// 提取 authorization（§3.5.5，形如 "Basic cGM6..."；没有返回 None）。
fn extract_authorization(cookie: &str) -> Option<String> {
    cookie_value(cookie, "authorization")
}

/// authorization = base64("pc:<account>:<authToken>") → 取账号。
fn account_from_authorization(authorization: &str) -> Option<String> {
    let auth = authorization.trim();
    let b64 = auth.strip_prefix("Basic").unwrap_or(auth).trim();
    let decoded = base64_decode(b64)?;
    let text = String::from_utf8(decoded).ok()?;
    text.split(':')
        .nth(1)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 从 Cookie 提取完整账号（解析接口用，必须完整手机号）：
/// `ORCHES-I-ACCOUNT-ENCRYPT`（base64 手机号）→ authorization 解码 → `Login_UserNumber`。
fn extract_account_full(cookie: &str) -> Option<String> {
    if let Some(v) = cookie_value(cookie, "ORCHES-I-ACCOUNT-ENCRYPT") {
        if let Some(decoded) = base64_decode(&v).and_then(|b| String::from_utf8(b).ok()) {
            let decoded = decoded.trim();
            if !decoded.is_empty() {
                return Some(decoded.to_string());
            }
        }
    }
    if let Some(auth) = extract_authorization(cookie) {
        if let Some(account) = account_from_authorization(&auth) {
            return Some(account);
        }
    }
    cookie_value(cookie, "Login_UserNumber")
}

// ---------- mcloud-sign 签名（§4） ----------

/// 生成 `mcloud-sign` 头值：`<ts>,<rand>,<sign>`。
/// ts 格式 `YYYY-MM-DD HH:MM:SS`（Kotlin 用设备本地时区），rand 为 16 位字母数字。
fn sign_header(plain_body: &str) -> String {
    let ts = format_timestamp();
    let rand = rand_alnum(16);
    format!("{ts},{rand},{}", cal_sign(plain_body, &ts, &rand))
}

/// §4.2 calSign：body 明文 → encodeURIComponent → 单字符 ASCII 升序 → base64 →
/// `md5(base64) + md5(ts:rand)` → md5 → 大写。
/// 注意签名必须基于与实际发送完全一致的「明文 JSON」字符串（字段顺序、无空格）。
fn cal_sign(body_json: &str, ts: &str, rand: &str) -> String {
    let mut encoded: Vec<u8> = encode_uri_component(body_json).into_bytes();
    encoded.sort_unstable();
    let b64 = base64_encode(&encoded);
    let res = format!(
        "{}{}",
        md5_hex(b64.as_bytes()),
        md5_hex(format!("{ts}:{rand}").as_bytes())
    );
    md5_hex(res.as_bytes()).to_uppercase()
}

/// §4.1 encodeURIComponent 的 Kotlin 等价实现（Java `URLEncoder` + 逐项还原）：
/// 保留字符集 = 字母数字 + `.` `-` `*` `_` `!` `'` `(` `)`，空格 → `%20`，其余按 UTF-8 字节 %XX。
/// （Kotlin 先把 `+`→`%20`，再把 `%21/%27/%28/%29/%2A` 还原成字符，结果等价于这套保留集。）
fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for &b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'.' | b'-' | b'*' | b'_' | b'!' | b'\'' | b'(' | b')');
        if keep {
            out.push(b as char);
        } else if b == b' ' {
            out.push_str("%20");
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 时间戳：Kotlin 用 `SimpleDateFormat` 的**本地时间**；本模块没有 chrono，
/// 默认按 UTC+8 输出（139 服务端与用户主要在国内），可用环境变量
/// `YUNX_C139_TZ_OFFSET_MINUTES` 覆盖（例如 UTC 传 0）。
fn tz_offset_minutes() -> i64 {
    std::env::var("YUNX_C139_TZ_OFFSET_MINUTES")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(480)
}

fn format_timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, mo, d, h, mi, s) = civil_from_unix(now + tz_offset_minutes() * 60);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// Unix 秒 → (年, 月, 日, 时, 分, 秒)，Howard Hinnant 的 civil_from_days 算法。
fn civil_from_unix(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, mi, s) = (
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    );
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    (y, mo as u32, d as u32, h, mi, s)
}

// ---------- 随机数（IV / mcloud-sign rand） ----------

/// 时间 + 进程号 + 自增计数器混合的 splitmix64 伪随机字节。
/// 这里只用于「每条请求不同的 IV」和 16 位 rand，不承担安全随机职责。
fn random_bytes(len: usize) -> Vec<u8> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut state = nanos
        ^ ((std::process::id() as u64) << 32)
        ^ COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
    if state == 0 {
        state = 0x9e37_79b9_7f4a_7c15;
    }
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        out.extend_from_slice(&z.to_le_bytes());
    }
    out.truncate(len);
    out
}

fn random_iv() -> [u8; 16] {
    let bytes = random_bytes(16);
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&bytes);
    iv
}

fn rand_alnum(len: usize) -> String {
    const POOL: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    random_bytes(len)
        .iter()
        .map(|b| POOL[(*b as usize) % POOL.len()] as char)
        .collect()
}

// ---------- base64 ----------

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for ch in input.chars() {
        let v = match ch {
            'A'..='Z' => ch as u32 - 'A' as u32,
            'a'..='z' => ch as u32 - 'a' as u32 + 26,
            '0'..='9' => ch as u32 - '0' as u32 + 52,
            '+' => 62,
            '/' => 63,
            '=' | '\r' | '\n' | ' ' | '\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

// ---------- MD5（mcloud-sign 用） ----------

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
    21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

/// MD5 摘要（小写 hex，等价 Kotlin `md5()` 的 `"%02x"` 拼接）。
fn md5_hex(input: &[u8]) -> String {
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(input.len() + 72);
    msg.extend_from_slice(input);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let rotated = a
                .wrapping_add(f)
                .wrapping_add(MD5_K[i])
                .wrapping_add(m[g])
                .rotate_left(MD5_S[i]);
            let old_d = d;
            d = c;
            c = b;
            b = b.wrapping_add(rotated);
            a = old_d;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for word in h {
        for byte in word.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
}

// ---------- AES-128/192/256 CBC（分享接口加解密） ----------

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const INV_SBOX: [u8; 256] = [
    0x52, 0x09, 0x6a, 0xd5, 0x30, 0x36, 0xa5, 0x38, 0xbf, 0x40, 0xa3, 0x9e, 0x81, 0xf3, 0xd7, 0xfb,
    0x7c, 0xe3, 0x39, 0x82, 0x9b, 0x2f, 0xff, 0x87, 0x34, 0x8e, 0x43, 0x44, 0xc4, 0xde, 0xe9, 0xcb,
    0x54, 0x7b, 0x94, 0x32, 0xa6, 0xc2, 0x23, 0x3d, 0xee, 0x4c, 0x95, 0x0b, 0x42, 0xfa, 0xc3, 0x4e,
    0x08, 0x2e, 0xa1, 0x66, 0x28, 0xd9, 0x24, 0xb2, 0x76, 0x5b, 0xa2, 0x49, 0x6d, 0x8b, 0xd1, 0x25,
    0x72, 0xf8, 0xf6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xd4, 0xa4, 0x5c, 0xcc, 0x5d, 0x65, 0xb6, 0x92,
    0x6c, 0x70, 0x48, 0x50, 0xfd, 0xed, 0xb9, 0xda, 0x5e, 0x15, 0x46, 0x57, 0xa7, 0x8d, 0x9d, 0x84,
    0x90, 0xd8, 0xab, 0x00, 0x8c, 0xbc, 0xd3, 0x0a, 0xf7, 0xe4, 0x58, 0x05, 0xb8, 0xb3, 0x45, 0x06,
    0xd0, 0x2c, 0x1e, 0x8f, 0xca, 0x3f, 0x0f, 0x02, 0xc1, 0xaf, 0xbd, 0x03, 0x01, 0x13, 0x8a, 0x6b,
    0x3a, 0x91, 0x11, 0x41, 0x4f, 0x67, 0xdc, 0xea, 0x97, 0xf2, 0xcf, 0xce, 0xf0, 0xb4, 0xe6, 0x73,
    0x96, 0xac, 0x74, 0x22, 0xe7, 0xad, 0x35, 0x85, 0xe2, 0xf9, 0x37, 0xe8, 0x1c, 0x75, 0xdf, 0x6e,
    0x47, 0xf1, 0x1a, 0x71, 0x1d, 0x29, 0xc5, 0x89, 0x6f, 0xb7, 0x62, 0x0e, 0xaa, 0x18, 0xbe, 0x1b,
    0xfc, 0x56, 0x3e, 0x4b, 0xc6, 0xd2, 0x79, 0x20, 0x9a, 0xdb, 0xc0, 0xfe, 0x78, 0xcd, 0x5a, 0xf4,
    0x1f, 0xdd, 0xa8, 0x33, 0x88, 0x07, 0xc7, 0x31, 0xb1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xec, 0x5f,
    0x60, 0x51, 0x7f, 0xa9, 0x19, 0xb5, 0x4a, 0x0d, 0x2d, 0xe5, 0x7a, 0x9f, 0x93, 0xc9, 0x9c, 0xef,
    0xa0, 0xe0, 0x3b, 0x4d, 0xae, 0x2a, 0xf5, 0xb0, 0xc8, 0xeb, 0xbb, 0x3c, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2b, 0x04, 0x7e, 0xba, 0x77, 0xd6, 0x26, 0xe1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0c, 0x7d,
];

fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if b & 1 != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    p
}

/// AES 分组密码（128/192/256 位密钥通用；139 分享接口只用 128 位）。
struct Aes {
    round_keys: Vec<[u8; 4]>,
    rounds: usize,
}

impl Aes {
    fn new(key: &[u8]) -> Result<Self> {
        if !matches!(key.len(), 16 | 24 | 32) {
            bail!("AES 密钥长度非法（{} 字节）", key.len());
        }
        let nk = key.len() / 4;
        let rounds = nk + 6;
        let total_words = 4 * (rounds + 1);
        let mut words: Vec<[u8; 4]> = key
            .chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect();
        let mut rcon = 1u8;
        for i in nk..total_words {
            let mut temp = words[i - 1];
            if i % nk == 0 {
                // RotWord + SubWord + Rcon
                temp = [
                    SBOX[temp[1] as usize],
                    SBOX[temp[2] as usize],
                    SBOX[temp[3] as usize],
                    SBOX[temp[0] as usize],
                ];
                temp[0] ^= rcon;
                rcon = gmul(rcon, 2);
            } else if nk > 6 && i % nk == 4 {
                temp = [
                    SBOX[temp[0] as usize],
                    SBOX[temp[1] as usize],
                    SBOX[temp[2] as usize],
                    SBOX[temp[3] as usize],
                ];
            }
            let prev = words[i - nk];
            words.push([
                prev[0] ^ temp[0],
                prev[1] ^ temp[1],
                prev[2] ^ temp[2],
                prev[3] ^ temp[3],
            ]);
        }
        Ok(Self {
            round_keys: words,
            rounds,
        })
    }

    fn add_round_key(&self, state: &mut [u8; 16], round: usize) {
        for col in 0..4 {
            let word = self.round_keys[round * 4 + col];
            for row in 0..4 {
                state[row + 4 * col] ^= word[row];
            }
        }
    }

    fn encrypt_block(&self, state: &mut [u8; 16]) {
        self.add_round_key(state, 0);
        for round in 1..self.rounds {
            for b in state.iter_mut() {
                *b = SBOX[*b as usize];
            }
            shift_rows(state);
            mix_columns(state);
            self.add_round_key(state, round);
        }
        for b in state.iter_mut() {
            *b = SBOX[*b as usize];
        }
        shift_rows(state);
        self.add_round_key(state, self.rounds);
    }

    fn decrypt_block(&self, state: &mut [u8; 16]) {
        self.add_round_key(state, self.rounds);
        for round in (1..self.rounds).rev() {
            inv_shift_rows(state);
            for b in state.iter_mut() {
                *b = INV_SBOX[*b as usize];
            }
            self.add_round_key(state, round);
            inv_mix_columns(state);
        }
        inv_shift_rows(state);
        for b in state.iter_mut() {
            *b = INV_SBOX[*b as usize];
        }
        self.add_round_key(state, 0);
    }
}

fn shift_rows(s: &mut [u8; 16]) {
    for row in 1..4 {
        let old = [s[row], s[row + 4], s[row + 8], s[row + 12]];
        for col in 0..4 {
            s[row + 4 * col] = old[(col + row) % 4];
        }
    }
}

fn inv_shift_rows(s: &mut [u8; 16]) {
    for row in 1..4 {
        let old = [s[row], s[row + 4], s[row + 8], s[row + 12]];
        for col in 0..4 {
            s[row + 4 * col] = old[(col + 4 - row) % 4];
        }
    }
}

fn mix_columns(s: &mut [u8; 16]) {
    for col in 0..4 {
        let c = [s[4 * col], s[4 * col + 1], s[4 * col + 2], s[4 * col + 3]];
        s[4 * col] = gmul(c[0], 2) ^ gmul(c[1], 3) ^ c[2] ^ c[3];
        s[4 * col + 1] = c[0] ^ gmul(c[1], 2) ^ gmul(c[2], 3) ^ c[3];
        s[4 * col + 2] = c[0] ^ c[1] ^ gmul(c[2], 2) ^ gmul(c[3], 3);
        s[4 * col + 3] = gmul(c[0], 3) ^ c[1] ^ c[2] ^ gmul(c[3], 2);
    }
}

fn inv_mix_columns(s: &mut [u8; 16]) {
    for col in 0..4 {
        let c = [s[4 * col], s[4 * col + 1], s[4 * col + 2], s[4 * col + 3]];
        s[4 * col] = gmul(c[0], 14) ^ gmul(c[1], 11) ^ gmul(c[2], 13) ^ gmul(c[3], 9);
        s[4 * col + 1] = gmul(c[0], 9) ^ gmul(c[1], 14) ^ gmul(c[2], 11) ^ gmul(c[3], 13);
        s[4 * col + 2] = gmul(c[0], 13) ^ gmul(c[1], 9) ^ gmul(c[2], 14) ^ gmul(c[3], 11);
        s[4 * col + 3] = gmul(c[0], 11) ^ gmul(c[1], 13) ^ gmul(c[2], 9) ^ gmul(c[3], 14);
    }
}

/// AES-CBC 加密（PKCS#7 填充，指定 IV；仅测试与内部复用）。
fn aes_cbc_encrypt_with_iv(key: &[u8], iv: &[u8; 16], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = Aes::new(key)?;
    let mut data = plaintext.to_vec();
    let pad = 16 - data.len() % 16;
    data.extend(std::iter::repeat(pad as u8).take(pad));
    let mut prev = *iv;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks_exact(16) {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev[i];
        }
        cipher.encrypt_block(&mut block);
        out.extend_from_slice(&block);
        prev = block;
    }
    Ok(out)
}

/// AES-CBC 解密（PKCS#7 去填充，指定 IV）。填充非法时保留原字节（渲染服务端异常数据）。
fn aes_cbc_decrypt_with_iv(key: &[u8], iv: &[u8; 16], ciphertext: &[u8]) -> Result<Vec<u8>> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        bail!("AES-CBC 密文长度非法（{} 字节）", ciphertext.len());
    }
    let cipher = Aes::new(key)?;
    let mut prev = *iv;
    let mut out = Vec::with_capacity(ciphertext.len());
    for chunk in ciphertext.chunks_exact(16) {
        let mut block = [0u8; 16];
        block.copy_from_slice(chunk);
        let mut plain = block;
        cipher.decrypt_block(&mut plain);
        for i in 0..16 {
            out.push(plain[i] ^ prev[i]);
        }
        prev = block;
    }
    let pad = *out.last().unwrap_or(&0) as usize;
    if (1..=16).contains(&pad)
        && pad <= out.len()
        && out[out.len() - pad..].iter().all(|b| *b as usize == pad)
    {
        out.truncate(out.len() - pad);
    }
    Ok(out)
}

/// 分享接口请求体加密：`base64(IV(16B) ‖ AES-CBC(明文))`（Kotlin `encryptBody`）。
fn share_encrypt(plaintext: &str) -> Result<String> {
    let iv = random_iv();
    let ciphertext = aes_cbc_encrypt_with_iv(SHARE_AES_KEY, &iv, plaintext.as_bytes())?;
    let mut raw = Vec::with_capacity(16 + ciphertext.len());
    raw.extend_from_slice(&iv);
    raw.extend_from_slice(&ciphertext);
    Ok(base64_encode(&raw))
}

/// 分享接口响应解密：`base64` → AES-CBC →（必要时）gzip 解压（Kotlin `decryptBody`）。
fn share_decrypt(b64: &str) -> Result<String> {
    let raw = base64_decode(b64).context("139 响应密文不是合法 base64")?;
    if raw.len() < 32 || raw.len() % 16 != 0 {
        bail!("139 响应密文长度非法（{} 字节）", raw.len());
    }
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&raw[..16]);
    let mut plain = aes_cbc_decrypt_with_iv(SHARE_AES_KEY, &iv, &raw[16..])?;
    // alist YunCrypto 同款：解密后若为 gzip（首两字节 1f 8b）先解压
    if plain.len() > 2 && plain[0] == 0x1f && plain[1] == 0x8b {
        plain = gunzip(&plain).context("139 响应 gzip 解压失败")?;
    }
    String::from_utf8(plain).context("139 响应解密后不是 UTF-8 文本")
}

// ---------- gzip / deflate 解压（Kotlin 用 GZIPInputStream） ----------

/// 解 gzip（RFC 1952）：跳过头字段后 inflate deflate 流，忽略 CRC/ISIZE 校验。
fn gunzip(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b {
        bail!("不是 gzip 数据");
    }
    if data[2] != 8 {
        bail!("gzip 压缩方法不是 deflate（{}）", data[2]);
    }
    let flags = data[3];
    let mut pos = 10usize;
    if flags & 0x04 != 0 {
        // FEXTRA：2 字节长度 + 扩展数据
        if pos + 2 > data.len() {
            bail!("gzip 扩展头被截断");
        }
        let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2 + xlen;
        if pos > data.len() {
            bail!("gzip 扩展头被截断");
        }
    }
    if flags & 0x08 != 0 {
        // FNAME：以 0 结尾的文件名
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if flags & 0x10 != 0 {
        // FCOMMENT：以 0 结尾的注释
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if flags & 0x02 != 0 {
        pos += 2; // FHCRC
    }
    if pos >= data.len() {
        bail!("gzip 头被截断");
    }
    inflate(&data[pos..])
}

/// deflate 解压输出上限（防止异常数据把内存吃满）
const MAX_INFLATE_OUTPUT: usize = 64 * 1024 * 1024;

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_pos: 0,
        }
    }

    fn read_bit(&mut self) -> Result<u32> {
        if self.byte_pos >= self.data.len() {
            bail!("deflate 数据提前结束");
        }
        let bit = (self.data[self.byte_pos] >> self.bit_pos) & 1;
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
        Ok(bit as u32)
    }

    fn read_bits(&mut self, n: u32) -> Result<u32> {
        let mut value = 0u32;
        for i in 0..n {
            value |= self.read_bit()? << i;
        }
        Ok(value)
    }

    fn align_to_byte(&mut self) {
        if self.bit_pos != 0 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
    }

    fn read_raw(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.bit_pos != 0 {
            bail!("deflate 读取原始字节前未对齐");
        }
        let start = self.byte_pos;
        let end = start + n;
        if end > self.data.len() {
            bail!("deflate 数据提前结束");
        }
        let data = self.data;
        self.byte_pos = end;
        Ok(&data[start..end])
    }
}

/// 规范霍夫曼解码表（puff.c 同款：counts[码长] + 按码长排序的符号表）。
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            counts[len as usize] += 1;
        }
        counts[0] = 0;
        // 码长合法性校验：left 不能为负
        let mut left: i32 = 1;
        for len in 1..16 {
            left <<= 1;
            left -= counts[len] as i32;
            if left < 0 {
                bail!("deflate 霍夫曼码非法（超订）");
            }
        }
        let mut offsets = [0u16; 16];
        for len in 1..15 {
            offsets[len + 1] = offsets[len] + counts[len];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len != 0 {
                symbols[offsets[len as usize] as usize] = symbol as u16;
                offsets[len as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader) -> Result<u16> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..16 {
            code |= br.read_bit()? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return Ok(self.symbols[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        bail!("deflate 霍夫曼码解码失败")
    }
}

fn fixed_literal_huffman() -> Result<Huffman> {
    let mut lengths = [0u8; 288];
    for (i, slot) in lengths.iter_mut().enumerate() {
        *slot = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    Huffman::new(&lengths)
}

fn fixed_distance_huffman() -> Result<Huffman> {
    Huffman::new(&[5u8; 30])
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut br = BitReader::new(data);
    let mut out = Vec::new();
    loop {
        let final_block = br.read_bit()? == 1;
        match br.read_bits(2)? {
            0 => {
                // 无压缩块：对齐后读 LEN / NLEN
                br.align_to_byte();
                let len = {
                    let raw = br.read_raw(2)?;
                    u16::from_le_bytes([raw[0], raw[1]]) as usize
                };
                let nlen = {
                    let raw = br.read_raw(2)?;
                    u16::from_le_bytes([raw[0], raw[1]])
                };
                if (len as u16) ^ 0xffff != nlen {
                    bail!("deflate 存储块长度校验失败");
                }
                out.extend_from_slice(br.read_raw(len)?);
            }
            1 => {
                let lit = fixed_literal_huffman()?;
                let dist = fixed_distance_huffman()?;
                inflate_block(&mut br, &lit, &dist, &mut out)?;
            }
            2 => {
                let (lit, dist) = read_dynamic_tables(&mut br)?;
                inflate_block(&mut br, &lit, &dist, &mut out)?;
            }
            _ => bail!("deflate 块类型非法"),
        }
        if out.len() > MAX_INFLATE_OUTPUT {
            bail!("deflate 解压结果过大（超过 64MB）");
        }
        if final_block {
            return Ok(out);
        }
    }
}

fn read_dynamic_tables(br: &mut BitReader) -> Result<(Huffman, Huffman)> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let hlit = br.read_bits(5)? as usize + 257;
    let hdist = br.read_bits(5)? as usize + 1;
    let hclen = br.read_bits(4)? as usize + 4;
    let mut code_lengths = [0u8; 19];
    for &slot in ORDER.iter().take(hclen) {
        code_lengths[slot] = br.read_bits(3)? as u8;
    }
    let code_huffman = Huffman::new(&code_lengths)?;

    let mut lengths = vec![0u8; hlit + hdist];
    let mut i = 0usize;
    while i < lengths.len() {
        match code_huffman.decode(br)? {
            value @ 0..=15 => {
                lengths[i] = value as u8;
                i += 1;
            }
            16 => {
                if i == 0 {
                    bail!("deflate 重复码缺少前值");
                }
                let prev = lengths[i - 1];
                let repeat = 3 + br.read_bits(2)? as usize;
                for _ in 0..repeat {
                    if i >= lengths.len() {
                        bail!("deflate 码长越界");
                    }
                    lengths[i] = prev;
                    i += 1;
                }
            }
            value @ (17 | 18) => {
                let repeat = if value == 17 {
                    3 + br.read_bits(3)? as usize
                } else {
                    11 + br.read_bits(7)? as usize
                };
                for _ in 0..repeat {
                    if i >= lengths.len() {
                        bail!("deflate 码长越界");
                    }
                    lengths[i] = 0;
                    i += 1;
                }
            }
            other => bail!("deflate 码长符号非法（{other}）"),
        }
    }
    let lit = Huffman::new(&lengths[..hlit])?;
    let dist = Huffman::new(&lengths[hlit..])?;
    Ok((lit, dist))
}

fn inflate_block(
    br: &mut BitReader,
    lit: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
) -> Result<()> {
    loop {
        let symbol = lit.decode(br)?;
        if symbol < 256 {
            out.push(symbol as u8);
        } else if symbol == 256 {
            return Ok(());
        } else {
            let index = (symbol - 257) as usize;
            if index >= LEN_BASE.len() {
                bail!("deflate 长度符号非法（{symbol}）");
            }
            let length = LEN_BASE[index] as usize + br.read_bits(LEN_EXTRA[index] as u32)? as usize;
            let dist_symbol = dist.decode(br)? as usize;
            if dist_symbol >= DIST_BASE.len() {
                bail!("deflate 距离符号非法（{dist_symbol}）");
            }
            let distance = DIST_BASE[dist_symbol] as usize
                + br.read_bits(DIST_EXTRA[dist_symbol] as u32)? as usize;
            if distance > out.len() {
                bail!("deflate 距离超出已解压数据");
            }
            let start = out.len() - distance;
            for k in 0..length {
                // 重叠拷贝必须逐字节（LZ77 的 run-length 语义）
                let byte = out[start + k];
                out.push(byte);
                if out.len() > MAX_INFLATE_OUTPUT {
                    bail!("deflate 解压结果过大（超过 64MB）");
                }
            }
        }
    }
}

// ---------- 单元测试 ----------

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(input: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len() / 2);
        let bytes = input.as_bytes();
        let mut i = 0;
        while i + 1 < bytes.len() {
            let hi = (bytes[i] as char).to_digit(16).expect("非法 hex") as u8;
            let lo = (bytes[i + 1] as char).to_digit(16).expect("非法 hex") as u8;
            out.push((hi << 4) | lo);
            i += 2;
        }
        out
    }

    fn to_hex(data: &[u8]) -> String {
        data.iter().map(|b| format!("{b:02x}")).collect()
    }

    // ---- 分享链接解析（Kotlin `ShareLinkParser.c139ShareIdRegex` 的实际形态） ----

    #[test]
    fn parse_share_web_link() {
        let r = parse_share_url("https://yun.139.com/shareweb/#/w/i/2q0tK9mF3xZ7").unwrap();
        assert_eq!(r.pwd_id, "2q0tK9mF3xZ7");
        assert_eq!(r.passcode, "");
    }

    #[test]
    fn parse_mobile_link_with_passcode_text() {
        let r = parse_share_url("https://caiyun.139.com/m/i?0g5CLd0SfWjqX 提取码：ab12").unwrap();
        assert_eq!(r.pwd_id, "0g5CLd0SfWjqX");
        assert_eq!(r.passcode, "ab12");
    }

    #[test]
    fn parse_link_with_pwd_query() {
        let r =
            parse_share_url("https://yun.139.com/shareweb/#/w/i/2q0tK9mF3xZ7?pwd=x7k2").unwrap();
        assert_eq!(r.pwd_id, "2q0tK9mF3xZ7");
        assert_eq!(r.passcode, "x7k2");
    }

    #[test]
    fn parse_rejects_other_clouds() {
        assert!(parse_share_url("https://pan.baidu.com/s/1abcdef").is_err());
        assert!(parse_share_url("https://cloud.189.cn/t/abc123").is_err());
        assert!(parse_share_url("https://yun.139.com/shareweb/#/list").is_err());
    }

    // ---- base64 / MD5 / AES（签名与加密链路的已知答案） ----

    #[test]
    fn base64_known_vectors() {
        assert_eq!(base64_encode(b"139 cloud drive"), "MTM5IGNsb3VkIGRyaXZl");
        assert_eq!(
            base64_decode("MTM5IGNsb3VkIGRyaXZl").unwrap(),
            b"139 cloud drive"
        );
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_decode("").unwrap(), Vec::<u8>::new());
        let raw: Vec<u8> = (0u8..=255).collect();
        assert_eq!(base64_decode(&base64_encode(&raw)).unwrap(), raw);
    }

    #[test]
    fn md5_known_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(
                b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            ),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn aes_cbc_matches_nist_vectors() {
        // NIST SP 800-38A AES-128/192/256-CBC 已知答案（PKCS#7 填充后的完整密文）
        let iv = unhex("000102030405060708090a0b0c0d0e0f");
        let mut iv16 = [0u8; 16];
        iv16.copy_from_slice(&iv);
        let plaintext = unhex(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51\
             30c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
        );
        let cases = [
            (
                "2b7e151628aed2a6abf7158809cf4f3c",
                "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2\
                 73bed6b8e3c1743b7116e69e222295163ff1caa1681fac09120eca307586e1a7\
                 8cb82807230e1321d3fae00d18cc2012",
            ),
            (
                "8e73b0f7da0e6452c810f32b809079e562f8ead2522c6b7b",
                "4f021db243bc633d7178183a9fa071e8b4d9ada9ad7dedf4e5e738763f69145a\
                 571b242012fb7ae07fa9baac3df102e008b0e27988598881d920a9e64f5615cd\
                 612ccd79224b350935d45dd6a98f8176",
            ),
            (
                "603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4",
                "f58c4c04d6e5f1ba779eabfb5f7bfbd69cfc4e967edb808d679f777bc6702c7d\
                 39f23369a9d9bacfa530e26304231461b2eb05e2c39be9fcda6c19078c6a9d1b\
                 3f461796d6b0d6b2e0c2a72b4d80e644",
            ),
        ];
        for (key_hex, ct_hex) in cases {
            let key = unhex(key_hex);
            let got = aes_cbc_encrypt_with_iv(&key, &iv16, &plaintext).unwrap();
            assert_eq!(to_hex(&got), to_hex(&unhex(ct_hex)), "key={key_hex}");
            assert_eq!(
                aes_cbc_decrypt_with_iv(&key, &iv16, &got).unwrap(),
                plaintext,
                "解密回落不一致 key={key_hex}"
            );
        }
    }

    #[test]
    fn share_aes_matches_reference_ciphertext() {
        // 固定 IV=000102...0f，明文为 139 列目录请求体；期望密文由 Kotlin 同款算法（Python 参考实现）生成
        let iv = unhex("000102030405060708090a0b0c0d0e0f");
        let mut iv16 = [0u8; 16];
        iv16.copy_from_slice(&iv);
        let plain = r#"{"getOutLinkInfoReq":{"account":"","linkID":"2q0tK9mF3xZ7","passwd":""}}"#;
        let ct = aes_cbc_encrypt_with_iv(SHARE_AES_KEY, &iv16, plain.as_bytes()).unwrap();
        assert_eq!(
            to_hex(&ct),
            concat!(
                "39c7b3d4c2135d98bb28adb5027b337354955154696d579ab2a8574883f87dafe4",
                "223d0a98db84426753ce504fe33c174e68d52b8d0b219e218db513a5cb163a26",
                "9e5c5c3f2c005ec36ed88b70f01568"
            )
        );
        assert_eq!(
            aes_cbc_decrypt_with_iv(SHARE_AES_KEY, &iv16, &ct).unwrap(),
            plain.as_bytes()
        );
    }

    // ---- mcloud-sign 签名链路（encodeURIComponent → 排序 → base64 → md5） ----

    #[test]
    fn encode_uri_component_matches_kotlin() {
        let body =
            r#"{"getOutLinkInfoReq":{"account":"","linkID":"2q0tK9mF3xZ7","passwd":"ab12"}}"#;
        assert_eq!(
            encode_uri_component(body),
            "%7B%22getOutLinkInfoReq%22%3A%7B%22account%22%3A%22%22%2C%22linkID%22%3A%222q0tK9mF3xZ7%22%2C%22passwd%22%3A%22ab12%22%7D%7D"
        );
        // Kotlin 会把 ! ' ( ) * 还原成字符，~ 仍按 %7E
        assert_eq!(encode_uri_component("a b!'()*~"), "a%20b!'()*%7E");
    }

    #[test]
    fn cal_sign_matches_kotlin_reference() {
        let body =
            r#"{"getOutLinkInfoReq":{"account":"","linkID":"2q0tK9mF3xZ7","passwd":"ab12"}}"#;
        assert_eq!(
            cal_sign(body, "2026-12-11 18:48:31", "abcdefghijklmnop"),
            "34560B480A8FFF2E5C782F5CE05F14C2"
        );
    }

    #[test]
    fn sign_header_has_three_parts() {
        let header = sign_header("{}");
        let parts: Vec<&str> = header.split(',').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].len(), 19); // YYYY-MM-DD HH:MM:SS
        assert_eq!(parts[1].len(), 16);
        assert_eq!(parts[2].len(), 32);
        assert!(parts[2].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn civil_from_unix_converts_date() {
        // 1796986111 = 2026-12-11 10:48:31 UTC
        assert_eq!(civil_from_unix(1_796_986_111), (2026, 12, 11, 10, 48, 31));
        assert_eq!(civil_from_unix(0), (1970, 1, 1, 0, 0, 0));
    }

    // ---- gzip（服务端可能把 JSON 压缩后再加密） ----

    /// 固定 Huffman 压缩的 `{"resultCode":"0","success":true,"data":{"coLst":[]}}`
    const GZ_FIXED_HEX: &str = "1f8b080000000000020aab562a4a2d2ecd2971ce4f4955b2523250d2512a2e4d4e4e2d2e56b22a292a4dd5514a492c4954b2aa564acef7292e51b28a8eadad0500e42b376435000000";
    /// stored（无压缩块）压缩的 redrUrl 响应
    const GZ_STORED_HEX: &str = concat!(
        "1f8b080000000000040a015a00a5ff7b22726573756c74436f6465223a2230222c2273756363657373223a747275652c2264",
        "617461223a7b227265647255726c223a2268747470733a2f2f6f62732e6578616d706c652e636f6d2f612e62696e3f736967",
        "3d31227d7dc927a0a65a000000"
    );
    /// 动态 Huffman 压缩的 5140 字节列目录响应
    const GZ_DYNAMIC_HEX: &str = concat!(
        "1f8b080000000000020a85d8c16a1b411084e177d9b308dbddd3ddb6af39e51942088e2d83c07682251f12a3778f7408a46a",
        "61ea3ada5fa78f99e9f958def6c7f7e7d3e79f8ffbe56e5997dd727c7f78d81f8fcbdde9ed7dbf5b1eef4ff7cbddc77238ed",
        "5f2e8b5f3f96a7c3f3fecbe3e5eba7ebe7aff72fd7f2baf87dfdf4e3f07afd8bc39fcbdaba5b4ebf7ffdfb7139effe4f8d52",
        "83d4d669ec143bc43e8f83e28038e6f1a078403ce671529c10e73c2e8a0be29ac74d7143dcf3f886e21b886fe6f12dc5b710",
        "dfce636360b6329379bf5146cc8433636886d24c5033b66688cd8436636e86de4c8033166748ce8439637486ea4cb0337667",
        "08cf843c637a86f64ce033d667c8cf843f677fbef24e33efd99fa33f57fbdc66a3a39d4ef873f6e7e8cf853f677f8efe5cf8",
        "73f6e7e8cf853f677f8efe5cf873f6e7e8cf853f677f8efe5cf873f6e7e8cf85bf607fb1f26135efd95fa0bf10fe82fd05fa",
        "0b75d46ece5a3a6c85bf607f81fe42f80bf617e82f84bf607f81fe42f80bf617e82f84bf607f81fe42f80bf617e82f84bfc1",
        "fec6caf79d79cffe06fa1bc2df607f03fd0de16fb0bf81fe86baed6dae7b74df13fe06fb1be86f087f83fd0df43784bfc1fe",
        "06fa1bc2df607f03fd0de16fb0bf81fe86f097ec2f57be32cf7bf697e82f85bf647f89fe52f84bf697e82f85bf647f89fe52",
        "0d1c9b8983460ee12fd95fa2bf14fe92fd25fa4be12fd95fa2bf14fe92fd25fa4be1afd85fad3c75cd7bf657e8af84bf627f",
        "85fe4af82bf657e8af84bf627f85fe4af82bf657e8afd4ccbb197a69ea15fe8afd15fa2be1afd85fa1bf12fe8afd15fa2be1",
        "afd95faf3cb8cf7bf6d7e8af85bf667f8dfe5af86bf6d7e8af85bf667f8dfe5af86bf6d7e8af85bf667f8dfe5a3dbb6cde5d",
        "e8e145f86bf6d7e8af85bf667f8dfe7aebefdbf9fc1789212ca514140000"
    );

    #[test]
    fn gunzip_fixed_huffman() {
        let plain = gunzip(&unhex(GZ_FIXED_HEX)).unwrap();
        assert_eq!(
            String::from_utf8(plain).unwrap(),
            r#"{"resultCode":"0","success":true,"data":{"coLst":[]}}"#
        );
    }

    #[test]
    fn gunzip_stored_block() {
        let plain = gunzip(&unhex(GZ_STORED_HEX)).unwrap();
        assert_eq!(md5_hex(&plain), "81b3103db5f6ce00a3c578c1010000e9");
        assert!(String::from_utf8(plain)
            .unwrap()
            .contains("https://obs.example.com/a.bin?sig=1"));
    }

    #[test]
    fn gunzip_dynamic_huffman() {
        let plain = gunzip(&unhex(GZ_DYNAMIC_HEX)).unwrap();
        assert_eq!(plain.len(), 5140);
        assert_eq!(md5_hex(&plain), "d739e61dc1c23a0dd11dc141c46ebd8e");
        assert!(String::from_utf8(plain)
            .unwrap()
            .contains(r#""fileId":"f79""#));
    }

    #[test]
    fn share_decrypt_unwraps_gzip_response() {
        // 服务端响应：base64(IV ‖ AES(gzip(json)))，验证 base64→AES→gzip 的完整解包链
        let gz = unhex(GZ_FIXED_HEX);
        let iv = [0x11u8; 16];
        let ct = aes_cbc_encrypt_with_iv(SHARE_AES_KEY, &iv, &gz).unwrap();
        let mut raw = iv.to_vec();
        raw.extend_from_slice(&ct);
        let text = share_decrypt(&base64_encode(&raw)).unwrap();
        assert_eq!(
            text,
            r#"{"resultCode":"0","success":true,"data":{"coLst":[]}}"#
        );
    }

    // ---- 请求体字段/工具 ----

    #[test]
    fn share_encrypt_is_iv_prefixed_base64() {
        let encrypted = share_encrypt("{}").unwrap();
        let raw = base64_decode(&encrypted).unwrap();
        assert_eq!(raw.len() % 16, 0);
        assert!(raw.len() >= 32);
        let plain = share_decrypt(&encrypted).unwrap();
        assert_eq!(plain, "{}");
    }

    #[test]
    fn cookie_helpers_extract_login_state() {
        // authorization = base64("pc:13800138000:token")
        let account_b64 = base64_encode(b"pc:13800138000:token123");
        let cookie = format!(
            "Os_SSo_Sid=abc; ORCHES-I-ACCOUNT-ENCRYPT={}; authorization=Basic {}; skey=sk1",
            base64_encode(b"13800138000"),
            account_b64
        );
        assert_eq!(
            extract_account_full(&cookie).as_deref(),
            Some("13800138000")
        );
        assert_eq!(
            extract_authorization(&cookie).as_deref(),
            Some(format!("Basic {account_b64}").as_str())
        );
        assert_eq!(
            account_from_authorization(&format!("Basic {account_b64}")).as_deref(),
            Some("13800138000")
        );
        assert!(extract_authorization("RMKEY=x").is_none());
    }

    #[test]
    fn share_parent_id_root_conventions() {
        assert_eq!(share_parent_id(""), "root");
        assert_eq!(share_parent_id("0"), "root");
        assert_eq!(share_parent_id("/"), "root");
        assert_eq!(share_parent_id("ca123"), "ca123");
    }
}
