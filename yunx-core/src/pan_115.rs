//! 115 网盘：分享解析（免转存直链）+ 个人盘操作（转存 / 建目录 / 删除 / 取直链）。
//!
//! 移植自 Kotlin 版 (`core/.../network/Pan115Api.kt`、`Pan115Constants.kt`、
//! `Pan115Crypto.kt` 与 `Pan115ResolveRepository.kt`)，接口签名对齐本项目
//! `quark.rs` / `pan_uc.rs`，由 `pan_dispatch` 统一分发。
//!
//! 115 与夸克/UC 的核心差异（调用方需要知道）：
//! - **分享直链必须带分享者的 `user_id`**（不是自己的 UID），它只出现在 `share/snap`
//!   的 `userinfo.user_id` 里。Rust 的 `ShareToken` 没有独立字段，所以 `stoken` 按
//!   Kotlin 的 `encodeShareToken` 打包成 `<receive_code>|<user_id>` 带走；
//! - 分享列表项**不带 pickcode**，`share_fid_token` 恒为空；媒体直链走 `share/downurl`；
//! - 直链 CDN 要求响应头下发的 900 秒 Cookie，且要与登录 Cookie 拼接后一起发。
//!   统一接口只能返回 URL，所以额外提供 `share_download_link_with_cookie` /
//!   `personal_download_link_with_cookie` 让下载器把 Cookie 一起带上；
//! - 个人盘取直链只认 **pickcode**（列表项的 `pc`），不认 file_id。统一接口
//!   `personal_download_link(fid)` 只有 fid，这里先用 `list_my_files` / `find_file_in_dir`
//!   记录的 fid→pickcode 映射解析；没有登记过时按「调用方直接传 pickcode」处理；
//! - `share/receive` 是**同步接口且不回新文件 id**（Kotlin 文档 §6），因此
//!   `save_share` 返回空 task_id、`wait_save_task` 直接给 `None`，调用方转存后用
//!   `find_file_in_dir` 按文件名（含重名后的 `xxx(1).ext`）到目标目录认领；
//! - 删除接口要父目录 `pid`，而统一接口 `delete_file(fid)` 只有 fid：这里先找
//!   「YunX临时转存」根目录当父目录（本模块的临时子目录都建在那里），找不到才回退根目录。
//!
//! 电脑端下载接口 `proapi.115.com/app/chrome/downurl` 的私有协议（base64 + 1024 位
//! RSA 公钥模幂 + XOR 混淆）按 `Pan115Crypto.kt` 逐函数移植在文件末尾的 `crypto` 模块；
//! 依赖里没有 bigint/base64/rand crate，所以这三块都是本文件内自实现的。
//!
//! Kotlin 版的网页端上传（OSS 直传）、空间信息、创建分享、重命名、移动等不在这组统一
//! 接口里，本模块未移植（统一接口没有对应函数，而不是「不支持」）。

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

// ---------- 基址与常量（对齐 Pan115Constants.kt） ----------
// 业务 API 主域为 `https://webapi.115.com`（个人盘 + 分享接口同域），各接口常量直接写全。

/// 分享链接域名（新分享默认 115cdn.com；115.com / 115rc.com 同样有效）
const SHARE_HOST: &str = "https://115cdn.com";
/// 通用 Referer
const REFERER: &str = "https://115.com/";
/// 直链下载必须携带的 Referer
const DOWNLOAD_REFERER: &str = "https://115.com/";
/// 桌面 Chrome UA（115 对非浏览器 UA 有风控，与网页版保持一致）
const WEB_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/127.0.0.0 Safari/537.36";
/// 携带 Cookie 时必须声明的请求头
const X_REQUESTED_WITH: &str = "XMLHttpRequest";

/// 个人盘列目录
const FILES_URL: &str = "https://webapi.115.com/files";
/// 新建文件夹（pid、cname）
const FILE_ADD_URL: &str = "https://webapi.115.com/files/add";
/// 删除（进回收站；pid、fid[0]、ignore_warn=1）
const FILE_DELETE_URL: &str = "https://webapi.115.com/rb/delete";
/// 个人盘直链（pickcode=<列表项的 pc>）。仅小文件可用，大文件返回 50028
const FILE_DOWNLOAD_URL: &str = "https://webapi.115.com/files/download";
/// 「电脑端」直链接口（加密协议，见 crypto 模块），需拼 `?t=<unix秒>`
const APP_DOWNLOAD_URL: &str = "https://proapi.115.com/app/chrome/downurl";
/// 分享列目录（cid=0 为分享根）
const SHARE_SNAP_URL: &str = "https://webapi.115.com/share/snap";
/// 分享直链（user_id 为分享者 UID）
const SHARE_DOWNLOAD_URL: &str = "https://webapi.115.com/share/downurl";
/// 转存（接收分享到自己的网盘）
const SHARE_RECEIVE_URL: &str = "https://webapi.115.com/share/receive";
/// 115 客户端版本接口（`data.win.version_code` 为当前 Windows 版版本号，免登录可用）
const APP_VERSION_URL: &str = "https://appversion.115.com/1/web/1.0/api/chrome";

/// 115 会校验客户端版本，UA 里版本过低时取直链直接 50029（alist 默认 27.0.5.7 已过低）
const CLIENT_UA_VERSION_FALLBACK: &str = "36.0.1";

/// 个人盘区域 ID（固定 1）
const AID_PERSONAL: &str = "1";
/// 根目录 cid
const ROOT_CID: &str = "0";
/// 个人盘每页条数（与网页版一致）
const PAGE_LIMIT: i64 = 100;
/// 分享列目录每页条数
const SHARE_PAGE_LIMIT: i64 = 100;

/// 临时转存根目录名（分享直链被拒时，先转存到这里再用电脑端接口取链）
const TEMP_DIR_NAME: &str = "YunX临时转存";

// ---------- 错误码（115_api.md §1.1 / 115_share_api.md §7） ----------

const ERRNO_LOGIN_TIMEOUT: i64 = 990001;
const ERRNO_NEED_CODE: i64 = 4100012;
const ERRNO_WRONG_CODE: i64 = 4100008;
const ERRNO_SHARE_GONE: i64 = 4100026;
const ERRNO_EMPTY_FOLDER: i64 = 4100016;
const ERRNO_BUSY: i64 = 990009;
const ERRNO_NEED_CONFIRM: i64 = 800007;
const ERRNO_WEB_SIZE_LIMIT: i64 = 50028;
const ERRNO_CLIENT_TOO_OLD: i64 = 50029;

// ---------- 数据结构（与 quark.rs / pan_uc.rs 同名同风格） ----------

/// 分享链接解析结果：`pwd_id` 是 115 的 share_code，`passcode` 是访问码。
#[derive(Debug, Clone)]
pub struct ShareRef {
    pub pwd_id: String,
    pub passcode: String,
}

/// 分享会话：115 没有独立的 stoken，这里塞 `<receive_code>|<分享者UID>`。
#[derive(Debug, Clone)]
pub struct ShareToken {
    pub stoken: String,
    pub title: String,
    pub first_fid: String,
}

/// 列表项：115 的 `fid` 对文件是 file_id、对文件夹是 cid；
/// `share_fid_token` 在个人盘列表里放 pickcode（`pc`），在分享列表里恒为空。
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

// ---------- fid → pickcode 映射 ----------

/// 统一接口 `personal_download_link(fid)` 只给 fid，而 115 取直链只认 pickcode。
/// 个人盘列表（`list_my_files`）里同时有两者，顺手登记，转存取链链路就能自洽。
static PICKCODE_CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn pickcode_cache() -> &'static Mutex<HashMap<String, String>> {
    PICKCODE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_pickcode(fid: &str, pickcode: &str) {
    if fid.is_empty() || pickcode.is_empty() {
        return;
    }
    let mut map = pickcode_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // 简单上限，避免长跑进程无限膨胀（一份目录最多几百条，4096 足够）
    if map.len() >= 4096 {
        map.clear();
    }
    map.insert(fid.to_string(), pickcode.to_string());
}

fn cached_pickcode(fid: &str) -> Option<String> {
    pickcode_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(fid)
        .cloned()
}

// ---------- 客户端版本（取直链必需） ----------

static VERSION_FETCHED: AtomicBool = AtomicBool::new(false);
static CLIENT_UA: OnceLock<String> = OnceLock::new();

/// 拼客户端 UA（形如 `Mozilla/5.0 115Browser/<版本>`，同 alist `drivers/115/util.go`）
fn client_ua(version: &str) -> String {
    format!("Mozilla/5.0 115Browser/{version}")
}

/// 当前客户端 UA：版本接口没拉到时用兜底版本
fn current_client_ua() -> String {
    CLIENT_UA
        .get()
        .cloned()
        .unwrap_or_else(|| client_ua(CLIENT_UA_VERSION_FALLBACK))
}

/// 用最新版本号刷新进程级 UA（非法值忽略，失败保留兜底值）
fn apply_client_version(version: &str) {
    let value = version.trim();
    if value.is_empty() || value.len() > 16 {
        return;
    }
    if !value.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
        return;
    }
    if !value.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return;
    }
    if current_client_ua().ends_with(&format!("/{value}")) {
        return;
    }
    let _ = CLIENT_UA.set(client_ua(value));
}

/// 刷新客户端版本号（进程内只拉一次，失败不阻塞后续请求）
async fn refresh_client_version() {
    if VERSION_FETCHED.swap(true, Ordering::SeqCst) {
        return;
    }
    let fetched: Result<String> = async {
        let value = get_json(APP_VERSION_URL, "", REFERER, WEB_UA).await?;
        let version = value
            .get("data")
            .and_then(|d| d.get("win"))
            .and_then(|w| w.get("version_code"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        Ok(version)
    }
    .await;
    match fetched {
        Ok(version) => apply_client_version(&version),
        Err(err) => debug_log(format!("拉取 115 客户端版本失败，使用兜底版本：{err}")),
    }
}

// ---------- HTTP 基础 ----------

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().build()?)
}

fn debug_enabled() -> bool {
    std::env::var("YUNX_DEBUG").is_ok()
}

fn debug_log(message: impl AsRef<str>) {
    if debug_enabled() {
        println!("[115] {}", message.as_ref());
    }
}

fn base_headers(cookie: &str, referer: &str, user_agent: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("User-Agent".to_string(), user_agent.to_string()),
        ("Accept".to_string(), "application/json, text/plain, */*".to_string()),
        ("X-Requested-With".to_string(), X_REQUESTED_WITH.to_string()),
        ("Referer".to_string(), referer.to_string()),
    ];
    if !cookie.trim().is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    headers
}

fn with_headers(
    mut request: reqwest::RequestBuilder,
    headers: &[(String, String)],
) -> reqwest::RequestBuilder {
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request
}

/// 读响应：返回 JSON + 响应头里的「下载专用 Cookie」（文档 §4.2）
async fn read_json(response: reqwest::Response) -> Result<(Value, Option<String>)> {
    let download_cookie = download_cookie(response.headers());
    let status = response.status();
    let body = response.text().await.context("读取 115 响应失败")?;
    if body.trim().is_empty() {
        bail!("115 请求失败：响应为空（HTTP {status}）");
    }
    let value: Value = serde_json::from_str(&body)
        .map_err(|_| anyhow::anyhow!("115 返回的不是 JSON（HTTP {status}）：{}", brief(&body)))?;
    Ok((value, download_cookie))
}

async fn get_json_with_cookie(
    url: &str,
    cookie: &str,
    referer: &str,
    user_agent: &str,
) -> Result<(Value, Option<String>)> {
    let request = with_headers(client()?.get(url), &base_headers(cookie, referer, user_agent));
    let response = request
        .send()
        .await
        .with_context(|| format!("115 请求失败（{url}）"))?;
    read_json(response).await
}

async fn get_json(url: &str, cookie: &str, referer: &str, user_agent: &str) -> Result<Value> {
    Ok(get_json_with_cookie(url, cookie, referer, user_agent).await?.0)
}

async fn post_form_with_cookie(
    url: &str,
    cookie: &str,
    referer: &str,
    body: &str,
    user_agent: &str,
) -> Result<(Value, Option<String>)> {
    let request = with_headers(client()?.post(url), &base_headers(cookie, referer, user_agent))
        // 与网页版一致（抓到的是 `application/x-www-form-urlencoded; charset=utf-8`）
        .header("Content-Type", "application/x-www-form-urlencoded; charset=utf-8")
        .body(body.to_string());
    let response = request
        .send()
        .await
        .with_context(|| format!("115 请求失败（{url}）"))?;
    read_json(response).await
}

async fn post_form(
    url: &str,
    cookie: &str,
    referer: &str,
    body: &str,
    user_agent: &str,
) -> Result<Value> {
    Ok(post_form_with_cookie(url, cookie, referer, body, user_agent).await?.0)
}

/// 从 Set-Cookie 里取「下载专用 Cookie」：优先返回 path 绑定的那条
/// （直链 CDN 只认 `path=/<对象路径>/` 的 Cookie，WAF 的 acw_tc 之类不是它）。
fn download_cookie(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let mut fallback: Option<String> = None;
    for raw in headers.get_all(reqwest::header::SET_COOKIE).iter() {
        let raw = match raw.to_str() {
            Ok(value) => value,
            Err(_) => continue,
        };
        let pair = raw.split(';').next().unwrap_or("").trim();
        let name = pair.split('=').next().unwrap_or("").trim();
        if name.is_empty() || !pair.contains('=') {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower == "expires" || lower == "path" || lower == "domain" {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(pair.to_string());
        }
        if let Some(path) = cookie_path(raw) {
            if !path.is_empty() && path != "/" {
                return Some(pair.to_string());
            }
        }
    }
    fallback
}

/// 取 Set-Cookie 里的 path 属性（对齐 Kotlin 的 `[;\s]path=([^;]+)`）
fn cookie_path(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let needle = b"path=";
    let mut index = 0usize;
    while index + needle.len() <= bytes.len() {
        if &bytes[index..index + needle.len()] == needle {
            let preceded = index > 0
                && (bytes[index - 1] == b';' || bytes[index - 1].is_ascii_whitespace());
            if preceded {
                let value = raw[index + needle.len()..]
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim();
                return Some(value.to_string());
            }
        }
        index += 1;
    }
    None
}

fn enc(value: &str) -> String {
    urlencoding::encode(value).to_string()
}

/// 表单编码：和 Java `URLEncoder` 一样用 `+` 表示空格（网页版抓包如此）
fn form_enc(value: &str) -> String {
    urlencoding::encode(value).replace("%20", "+")
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", form_enc(key), form_enc(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn brief(body: &str) -> String {
    let snippet: String = body.trim().chars().take(200).collect();
    snippet.replace('\r', " ").replace('\n', " ")
}

// ---------- JSON 小工具（对齐 org.json 的 optXxx 语义） ----------

/// optString：字符串原样，数字/布尔转字符串，缺失或 null 为空串
fn json_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

/// optLong / optInt：数字与数字字符串都接受
fn json_i64(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

fn json_u64(value: Option<&Value>) -> Option<u64> {
    match value {
        Some(Value::Number(number)) => number
            .as_u64()
            .or_else(|| number.as_i64().map(|raw| raw.max(0) as u64)),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

/// optBoolean：接受布尔与 "true"/"false" 字符串
fn json_bool(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => text.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn errno_of(value: &Value) -> i64 {
    json_i64(value.get("errno"))
        .or_else(|| json_i64(value.get("errNo")))
        .unwrap_or(0)
}

/// 成功判定：`state == true`；失败按抓包错误码给出可读提示（文档 §7）
fn check_state(value: &Value, fallback: &str) -> Result<()> {
    if json_bool(value.get("state")) {
        return Ok(());
    }
    let errno = errno_of(value);
    let raw = {
        let error = json_text(value.get("error"));
        if error.is_empty() {
            json_text(value.get("msg"))
        } else {
            error
        }
    };
    let message = match errno {
        ERRNO_LOGIN_TIMEOUT => "登录已过期，请重新登录115网盘".to_string(),
        ERRNO_NEED_CODE => "该分享需要访问码，请填写访问码后重试".to_string(),
        ERRNO_WRONG_CODE => "访问码错误，请检查后重试".to_string(),
        ERRNO_SHARE_GONE => "分享链接不存在或已被删除".to_string(),
        ERRNO_EMPTY_FOLDER => "不允许分享空文件夹".to_string(),
        ERRNO_BUSY => "上一次操作还没完成，请稍后重试".to_string(),
        ERRNO_WEB_SIZE_LIMIT => {
            "115 拒绝向网页端下发该文件的直链（文件过大），请改用115电脑端/手机客户端下载".to_string()
        }
        ERRNO_CLIENT_TOO_OLD => {
            "115 判定当前标识版本过低、拒绝下发直链，请改用115电脑端/手机客户端下载".to_string()
        }
        _ => {
            if raw.is_empty() {
                fallback.to_string()
            } else {
                raw
            }
        }
    };
    let suffix = if errno != 0 && !message.contains(&errno.to_string()) {
        format!("（errno={errno}）")
    } else {
        String::new()
    };
    bail!("{message}{suffix}")
}

fn first_non_empty(values: &[String]) -> Option<String> {
    values
        .iter()
        .find(|value| !value.trim().is_empty())
        .cloned()
}

// ---------- 分享链接解析 ----------

/// 从分享链接或整段分享文案里取 share_code 与提取码。
///
/// 支持（对齐 Kotlin `ShareLinkParser` 的 115 分支）：
/// - `https://115.com/s/<code>` / `https://115cdn.com/s/<code>` / `https://115rc.com/s/<code>`；
/// - 提取码在 `?password=xxxx`，或文案里的「访问码/提取码/密码：xxxx」；
/// - 口令短链 `https://115.com/<share_code>-<pwd>/`。
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let text = input.trim();
    if text.is_empty() {
        bail!("115 分享链接为空");
    }
    let lower = text.to_ascii_lowercase();
    let mut pwd_id = String::new();
    let mut passcode = String::new();
    // 1) 标准分享链接 /s/<share_code>（Kotlin 只认 sw 开头，这里放宽到任意字母数字，
    //    真正的合法性由 share/snap 返回的 errno 判定）
    for pattern in ["115cdn.com/s/", "115rc.com/s/", "115.com/s/"] {
        if let Some(code) = find_share_code(text, &lower, pattern) {
            pwd_id = code;
            break;
        }
    }
    // 2) 口令短链：115.com/<code>-<pwd>/
    if pwd_id.is_empty() {
        if let Some((code, pwd)) = find_command_share(&lower, text) {
            pwd_id = code;
            passcode = pwd;
        }
    }
    if pwd_id.is_empty() {
        if !lower.contains("115.com") && !lower.contains("115cdn.com") && !lower.contains("115rc.com") {
            bail!("不是 115 分享链接");
        }
        bail!("链接里没有分享码（/s/<share_code>）");
    }
    // 3) URL 里的 ?password=
    if passcode.is_empty() {
        if let Some(pwd) = query_password(&lower, text) {
            passcode = pwd;
        }
    }
    // 4) 文案里的「访问码：xxxx」
    if passcode.is_empty() {
        if let Some(pwd) = text_passcode(text) {
            passcode = pwd;
        }
    }
    Ok(ShareRef { pwd_id, passcode })
}

/// 在（小写化的）文本里找 `115.com/s/` 这类模式并取出后面的分享码。
/// 要求模式前一个字符不是字母数字，避免把 `not115.com` 误认成 115。
fn find_share_code(text: &str, lower: &str, pattern: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(offset) = lower[from..].find(pattern) {
        let index = from + offset;
        let boundary = index == 0 || !lower.as_bytes()[index - 1].is_ascii_alphanumeric();
        if boundary {
            let code: String = text[index + pattern.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !code.is_empty() {
                return Some(code);
            }
        }
        from = index + pattern.len();
    }
    None
}

/// 115 口令短链：域名后面直接跟 `<share_code>-<提取码>`（如 `115.com/sws8lxs36jf-n307/`）
fn find_command_share(lower: &str, text: &str) -> Option<(String, String)> {
    for pattern in ["115cdn.com/", "115rc.com/", "115.com/"] {
        let mut from = 0usize;
        while let Some(offset) = lower[from..].find(pattern) {
            let index = from + offset;
            let boundary = index == 0 || !lower.as_bytes()[index - 1].is_ascii_alphanumeric();
            if boundary {
                let segment: String = text[index + pattern.len()..]
                    .chars()
                    .take_while(|c| !c.is_whitespace() && !matches!(c, '/' | '?' | '&' | '#'))
                    .collect();
                if let Some((code, pwd)) = segment.split_once('-') {
                    let valid_code = code.starts_with("sw")
                        && !code.is_empty()
                        && code.chars().all(|c| c.is_ascii_alphanumeric());
                    let valid_pwd = !pwd.is_empty() && pwd.chars().all(|c| c.is_ascii_alphanumeric());
                    if valid_code && valid_pwd {
                        return Some((code.to_string(), pwd.to_string()));
                    }
                }
            }
            from = index + pattern.len();
        }
    }
    None
}

/// URL 里的 `?password=xxxx`（对齐 Kotlin 的 `[?&]password=([A-Za-z0-9]+)`）
fn query_password(lower: &str, text: &str) -> Option<String> {
    let needle = "password=";
    let mut from = 0usize;
    while let Some(offset) = lower[from..].find(needle) {
        let index = from + offset;
        let preceded = index > 0 && matches!(lower.as_bytes()[index - 1], b'?' | b'&');
        if preceded {
            let value: String = text[index + needle.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !value.is_empty() {
                return Some(value);
            }
        }
        from = index + needle.len();
    }
    None
}

/// 文案里的「访问码：xxxx / 提取码：xxxx / 密码：xxxx」
fn text_passcode(text: &str) -> Option<String> {
    for key in ["提取码", "访问码", "密码"] {
        if let Some(index) = text.find(key) {
            let after = &text[index + key.len()..];
            let after = match after.strip_prefix('：').or_else(|| after.strip_prefix(':')) {
                Some(rest) => rest.trim_start(),
                None => continue,
            };
            let value: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if value.len() >= 4 && value.len() <= 8 {
                return Some(value);
            }
        }
    }
    None
}

/// 分享会话 token：`<receive_code>|<分享者 user_id>`（对齐 Kotlin encodeShareToken）
fn encode_share_token(receive_code: &str, user_id: &str) -> String {
    format!("{receive_code}|{user_id}")
}

/// 反解分享会话 token；没有 `|` 时把整串当提取码、UID 视为空
fn decode_share_token(token: &str) -> (String, String) {
    match token.find('|') {
        Some(index) => (token[..index].to_string(), token[index + 1..].to_string()),
        None => (token.to_string(), String::new()),
    }
}

/// 分享页 Referer（alist 实践：`https://115cdn.com/s/<code>?password=<code>&`）
fn share_referer(share_code: &str, receive_code: &str) -> String {
    if receive_code.trim().is_empty() {
        format!("{SHARE_HOST}/s/{share_code}")
    } else {
        format!("{SHARE_HOST}/s/{share_code}?password={receive_code}&")
    }
}

// ---------- Cookie 工具 ----------

fn cookie_value(cookie: &str, name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    cookie
        .split(';')
        .map(|part| part.trim())
        .find(|part| part.starts_with(&prefix))
        .map(|part| part[prefix.len()..].trim().to_string())
        .filter(|value| !value.is_empty())
}

/// 登录态 Cookie 是否可用：只校验 UID（缺失时服务端会用 errno=990001 明确报错）
fn has_login_cookie(cookie: &str) -> bool {
    cookie_value(cookie, "UID").is_some()
}

// ---------- 分享：目录 / 直链 / 转存 ----------

struct SharePage {
    files: Vec<ShareFile>,
    total: i64,
    user_id: String,
    title: String,
}

impl SharePage {
    fn empty() -> Self {
        Self {
            files: Vec::new(),
            total: 0,
            user_id: String::new(),
            title: String::new(),
        }
    }
}

/// `GET /share/snap`（`cid=0` 为分享根），同时带回分享者 UID 与分享标题
async fn fetch_share_page(
    share: &ShareRef,
    receive_code: &str,
    cid: &str,
    cookie: &str,
    offset: i64,
) -> Result<SharePage> {
    let cid = if cid.trim().is_empty() { ROOT_CID } else { cid };
    let url = format!(
        "{SHARE_SNAP_URL}?share_code={}&receive_code={}&offset={offset}&limit={SHARE_PAGE_LIMIT}&asc=0&cid={}&format=json",
        enc(&share.pwd_id),
        enc(receive_code),
        enc(cid)
    );
    let referer = share_referer(&share.pwd_id, receive_code);
    let value = get_json(&url, cookie, &referer, WEB_UA).await?;
    check_state(&value, "获取分享列表失败")?;
    let data = match value.get("data") {
        Some(data) if !data.is_null() => data,
        _ => return Ok(SharePage::empty()),
    };
    let files = parse_share_page_files(data);
    let total = json_i64(data.get("count")).unwrap_or(0);
    let user_id = json_text(data.get("userinfo").and_then(|info| info.get("user_id")));
    let title = json_text(
        data.get("shareinfo")
            .and_then(|info| info.get("share_title")),
    );
    Ok(SharePage {
        files,
        total,
        user_id,
        title,
    })
}

/// 分享列表解析：`fc == 0` 为目录，目录 ID 取 `cid`、文件 ID 取 `fid`
fn parse_share_page_files(data: &Value) -> Vec<ShareFile> {
    let items = data
        .get("list")
        .and_then(|list| list.as_array())
        .map(|list| list.as_slice())
        .unwrap_or(&[]);
    let mut files = Vec::with_capacity(items.len());
    for item in items {
        let fid = json_text(item.get("fid"));
        let is_dir = json_i64(item.get("fc")).unwrap_or(if fid.is_empty() { 0 } else { 1 }) == 0;
        let id = if is_dir { json_text(item.get("cid")) } else { fid };
        if id.is_empty() {
            continue;
        }
        files.push(ShareFile {
            fid: id,
            // 分享列表项不带 pickcode（会话用 share/downurl 取链）
            share_fid_token: String::new(),
            file_name: json_text(item.get("n")),
            size: if is_dir {
                0
            } else {
                json_u64(item.get("s")).unwrap_or(0)
            },
            dir: is_dir,
        });
    }
    files
}

/// 分享会话：探一次分享根目录，拿到分享者 UID / 标题，并把 UID 塞进 stoken。
pub async fn share_token(share: &ShareRef, cookie: &str) -> Result<ShareToken> {
    let page = fetch_share_page(share, &share.passcode, ROOT_CID, cookie, 0).await?;
    Ok(ShareToken {
        stoken: encode_share_token(&share.passcode, &page.user_id),
        title: if page.title.is_empty() {
            share.pwd_id.clone()
        } else {
            page.title
        },
        // 115 分享根目录固定 cid=0，调用方拿它当 pdir_fid 用
        first_fid: ROOT_CID.to_string(),
    })
}

/// 列表 + 配套 token：115 的分享列表不绑定 token（只有取直链要分享者 UID），
/// 这里仍按统一接口语义先取 token 再分页列目录，调用方拿到的是同一份会话。
pub async fn list_share_with_token(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let token = share_token(share, cookie).await?;
    let cid = if pdir_fid.trim().is_empty() {
        ROOT_CID
    } else {
        pdir_fid
    };
    let mut files = Vec::new();
    let mut offset: i64 = 0;
    loop {
        let page = fetch_share_page(share, &share.passcode, cid, cookie, offset).await?;
        let page_count = page.files.len() as i64;
        let total = page.total;
        files.extend(page.files);
        offset += page_count;
        // 115 的 offset 是索引分页：空页 / 不足一页 / 已取满 count 都说明到底了
        let done = page_count == 0
            || page_count < SHARE_PAGE_LIMIT
            || (total > 0 && files.len() as i64 >= total);
        if done {
            break;
        }
    }
    Ok((token, files))
}

/// 只要列表，丢弃 token。
pub async fn list_share(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
}

/// 分享直链（只返回 URL；CDN Cookie 变体见 [`share_download_link_with_cookie`]）。
///
/// 小文件可直接下载；大文件 115 会回 `50029`（按 UA 判定客户端版本/网页端），
/// 此时调用方应改用「转存 + 电脑端加密接口」链路（见 [`save_share`] / [`personal_download_link`]）。
pub async fn share_download_link(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<String> {
    Ok(share_download_link_with_cookie(share, token, file, cookie)
        .await?
        .0)
}

/// [`share_download_link`] 的完整版：额外返回响应头下发的 900 秒 CDN Cookie。
/// 下载器需要把这份 Cookie 与登录 Cookie 拼起来发（`mergeCookies`），否则 CDN 403。
pub async fn share_download_link_with_cookie(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<(String, String)> {
    let (receive_code, user_id) = decode_share_token(&token.stoken);
    if user_id.trim().is_empty() {
        bail!("缺少分享者标识，请重新解析分享链接");
    }
    refresh_client_version().await;
    let user_agent = current_client_ua();
    let mut url = format!(
        "{SHARE_DOWNLOAD_URL}?dl=1&user_id={}&share_code={}&file_id={}",
        enc(&user_id),
        enc(&share.pwd_id),
        enc(&file.fid)
    );
    if !receive_code.trim().is_empty() {
        url.push_str(&format!("&receive_code={}", enc(&receive_code)));
    }
    let referer = share_referer(&share.pwd_id, &receive_code);
    let (value, cdn_cookie) =
        get_json_with_cookie(&url, cookie, &referer, &user_agent).await?;
    check_state(&value, "获取下载链接失败")?;
    let data = value
        .get("data")
        .filter(|data| !data.is_null())
        .context("115 分享直链没有返回数据（大文件请走转存 + 电脑端取链）")?;
    // 网页 JS 取的是 file_url_302 || file_url || url.url，三种形态都兜住
    let file_url = first_non_empty(&[
        json_text(data.get("file_url_302")),
        json_text(data.get("file_url")),
        json_text(data.get("url").and_then(|url| url.get("url"))),
    ])
    .context("115 分享直链没有返回地址（大文件请走转存 + 电脑端取链）")?;
    Ok((file_url, cdn_cookie.unwrap_or_default()))
}

/// 转存分享到自己的网盘。
///
/// `share/receive` 是同步接口且**不回传新文件 id**（Kotlin 文档 §6），所以返回空 task_id；
/// `src_pdir_fid` 在 115 没有意义（保留形参对齐统一接口）。
pub async fn save_share(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    _src_pdir_fid: &str,
    to_pdir_fid: &str,
    cookie: &str,
) -> Result<String> {
    if !has_login_cookie(cookie) {
        bail!("请先登录115网盘");
    }
    let (receive_code, _user_id) = decode_share_token(&token.stoken);
    let cid = if to_pdir_fid.trim().is_empty() {
        ROOT_CID
    } else {
        to_pdir_fid
    };
    let body = form(&[
        ("share_code", share.pwd_id.as_str()),
        ("receive_code", receive_code.as_str()),
        ("file_id", file.fid.as_str()),
        ("cid", cid),
    ]);
    let value = post_form(SHARE_RECEIVE_URL, cookie, REFERER, &body, WEB_UA).await?;
    check_state(&value, "转存失败")?;
    Ok(String::new())
}

/// 115 没有转存任务可轮询：转存同步完成，返回 `Ok(None)` 让调用方按文件名去目标目录认领。
pub async fn wait_save_task(_task_id: &str, _cookie: &str) -> Result<Option<String>> {
    Ok(None)
}

// ---------- 个人盘：列表 / 目录 / 删除 / 取直链 ----------

/// 个人盘目录列表（自动翻页）。
pub async fn list_my_files(cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    let cid = if pdir_fid.trim().is_empty() {
        ROOT_CID
    } else {
        pdir_fid
    };
    let mut files: Vec<ShareFile> = Vec::new();
    let mut offset: i64 = 0;
    loop {
        let url = format!(
            "{FILES_URL}?aid={AID_PERSONAL}&cid={}&o=user_ptime&asc=0&offset={offset}&show_dir=1&limit={PAGE_LIMIT}&snap=0&natsort=1&record_open_time=1&count_folders=1&format=json",
            enc(cid)
        );
        let value = get_json(&url, cookie, REFERER, WEB_UA).await?;
        check_state(&value, "获取文件列表失败")?;
        let items = value
            .get("data")
            .and_then(|data| data.as_array())
            .map(|items| items.as_slice())
            .unwrap_or(&[]);
        if items.is_empty() {
            break;
        }
        let before = files.len();
        for item in items {
            if let Some(file) = parse_personal_file(item) {
                if !file.dir {
                    // 个人盘列表同时带 file_id 与 pickcode，顺手登记，personal_download_link 要用
                    cache_pickcode(&file.fid, &file.share_fid_token);
                }
                files.push(file);
            }
        }
        let page_count = (files.len() - before) as i64;
        let total = json_i64(value.get("count")).unwrap_or(0);
        offset += page_count;
        let done = page_count == 0
            || page_count < PAGE_LIMIT
            || (total > 0 && files.len() as i64 >= total);
        if done {
            break;
        }
    }
    Ok(files)
}

/// 个人盘列表解析：文件夹没有 `fid`（自身 ID 在 `cid`，父目录在 `pid`），
/// 文件的 `fid` 是自身、`cid` 是父目录（文档 §2.1）。
fn parse_personal_file(item: &Value) -> Option<ShareFile> {
    let fid = json_text(item.get("fid"));
    let is_dir = fid.is_empty();
    let id = if is_dir {
        json_text(item.get("cid"))
    } else {
        fid
    };
    if id.is_empty() {
        return None;
    }
    Some(ShareFile {
        fid: id,
        share_fid_token: json_text(item.get("pc")),
        file_name: json_text(item.get("n")),
        size: if is_dir {
            0
        } else {
            json_u64(item.get("s")).unwrap_or(0)
        },
        dir: is_dir,
    })
}

/// 新建文件夹：`POST /files/add` → data.cid
async fn create_dir(cookie: &str, parent_fid: &str, name: &str) -> Result<String> {
    let pid = if parent_fid.trim().is_empty() {
        ROOT_CID
    } else {
        parent_fid
    };
    let body = form(&[("pid", pid), ("cname", name)]);
    let value = post_form(FILE_ADD_URL, cookie, REFERER, &body, WEB_UA).await?;
    check_state(&value, "新建文件夹失败")?;
    // 有的接口把结果放 data 内层，两层都读
    let cid = {
        let top = json_text(value.get("cid"));
        if !top.is_empty() {
            top
        } else {
            json_text(value.get("data").and_then(|data| data.get("cid")))
        }
    };
    if cid.is_empty() {
        bail!("新建文件夹失败：响应缺少 cid");
    }
    Ok(cid)
}

/// 确保个人盘根目录下存在临时转存根目录，返回它的 cid。
pub async fn ensure_temp_dir(cookie: &str, dir_name: &str) -> Result<String> {
    if !has_login_cookie(cookie) {
        bail!("请先登录115网盘");
    }
    let root = list_my_files(cookie, ROOT_CID).await?;
    if let Some(dir) = root.iter().find(|file| file.dir && file.file_name == dir_name) {
        return Ok(dir.fid.clone());
    }
    create_dir(cookie, ROOT_CID, dir_name)
        .await
        .context("创建115临时转存根目录失败")
}

/// 在个人盘指定父目录下建子目录（名字应唯一，如 `tr_<时间戳>`）。
pub async fn create_sub_dir(cookie: &str, parent_fid: &str, name: &str) -> Result<String> {
    if !has_login_cookie(cookie) {
        bail!("请先登录115网盘");
    }
    create_dir(cookie, parent_fid, name)
        .await
        .context("创建115临时转存子目录失败")
}

/// 删除文件/目录（进回收站）。
///
/// 115 的 `rb/delete` 需要父目录 `pid`，而统一接口只有 `fid`：先按「临时转存根目录的
/// 子项」推断，推断不到就回退根目录（此时服务端可能拒绝，错误会原样带回）。
pub async fn delete_file(fid: &str, cookie: &str) -> Result<()> {
    if !has_login_cookie(cookie) {
        bail!("请先登录115网盘");
    }
    if fid.trim().is_empty() {
        bail!("请选择要删除的文件");
    }
    let pid = infer_parent_fid(fid, cookie).await;
    let body = form(&[
        ("pid", pid.as_str()),
        ("fid[0]", fid),
        ("ignore_warn", "1"),
    ]);
    let mut value = post_form(FILE_DELETE_URL, cookie, REFERER, &body, WEB_UA).await?;
    // errno=800007 时按文档再确认一次（同一份表单重发即可）
    if errno_of(&value) == ERRNO_NEED_CONFIRM {
        value = post_form(FILE_DELETE_URL, cookie, REFERER, &body, WEB_UA).await?;
    }
    check_state(&value, "删除失败")?;
    Ok(())
}

/// 推断 fid 的父目录 cid：本模块的临时子目录都建在「YunX临时转存」下，绝大多数删除都命中它。
async fn infer_parent_fid(fid: &str, cookie: &str) -> String {
    if let Ok(root) = list_my_files(cookie, ROOT_CID).await {
        if let Some(temp_root) = root
            .iter()
            .find(|file| file.dir && file.file_name == TEMP_DIR_NAME)
        {
            if let Ok(children) = list_my_files(cookie, &temp_root.fid).await {
                if children.iter().any(|child| child.fid == fid) {
                    return temp_root.fid.clone();
                }
            }
        }
    }
    ROOT_CID.to_string()
}

/// 个人盘文件取直链（只返回 URL；CDN Cookie 变体见 [`personal_download_link_with_cookie`]）。
///
/// 先走「电脑端」加密接口（大文件唯一通道），失败再退回网页端接口（小文件可用）。
/// 入参按 pickcode 处理：先查 fid→pickcode 登记表（[`list_my_files`] 建过），没有则把传入值
/// 直接当 pickcode（115 的取链接口本来就只认 pickcode）。
pub async fn personal_download_link(fid: &str, cookie: &str) -> Result<String> {
    Ok(personal_download_link_with_cookie(fid, cookie).await?.0)
}

/// [`personal_download_link`] 的完整版：额外返回响应头下发的 CDN Cookie
/// （电脑端接口同样下发，缺它直链 403 `no cookie value`）。
pub async fn personal_download_link_with_cookie(
    fid: &str,
    cookie: &str,
) -> Result<(String, String)> {
    let pickcode = resolve_pickcode(fid);
    if pickcode.trim().is_empty() {
        bail!("缺少 pickcode，无法获取下载链接");
    }
    refresh_client_version().await;
    let user_agent = current_client_ua();
    match app_download_link(&pickcode, cookie, &user_agent).await {
        Ok((url, cdn_cookie)) => Ok((url, cdn_cookie.unwrap_or_default())),
        Err(app_error) => {
            debug_log(format!("115 电脑端取链失败，改用网页端兜底：{app_error}"));
            let (url, cdn_cookie) = web_download_link(&pickcode, cookie, &user_agent)
                .await
                .with_context(|| {
                    format!("115 电脑端取链失败（{app_error}），网页端取链也失败")
                })?;
            Ok((url, cdn_cookie.unwrap_or_default()))
        }
    }
}

fn resolve_pickcode(fid: &str) -> String {
    let key = fid.trim();
    if key.is_empty() {
        return String::new();
    }
    if let Some(pickcode) = cached_pickcode(key) {
        return pickcode;
    }
    key.to_string()
}

/// 「电脑端」直链：`POST https://proapi.115.com/app/chrome/downurl?t=<unix秒>`。
/// 请求体加密 `data=<crypto::encode(json{"pickcode":…}, key)>`，响应 data 用同一个 key 解密。
async fn app_download_link(
    pickcode: &str,
    cookie: &str,
    user_agent: &str,
) -> Result<(String, Option<String>)> {
    let key = crypto::new_key();
    let payload = json!({ "pickcode": pickcode }).to_string();
    let encrypted_payload = crypto::encode(&payload, &key)?;
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let url = format!("{APP_DOWNLOAD_URL}?t={seconds}");
    let body = form(&[("data", encrypted_payload.as_str())]);
    let (value, cdn_cookie) =
        post_form_with_cookie(&url, cookie, DOWNLOAD_REFERER, &body, user_agent).await?;
    check_state(&value, "获取下载链接失败")?;
    let encrypted = json_text(value.get("data"));
    if encrypted.is_empty() {
        bail!("115 电脑端没有返回加密数据");
    }
    let decoded = crypto::decode(&encrypted, &key)?;
    let decoded: Value = serde_json::from_str(&decoded)
        .context("115 下载响应解密后不是 JSON")?;
    let info = decoded
        .as_object()
        .and_then(|map| {
            map.values().find(|item| {
                item.get("url")
                    .map(|url| url.is_object())
                    .unwrap_or(false)
            })
        })
        .context("115 下载响应里没有文件信息")?;
    let file_url = json_text(info.get("url").and_then(|url| url.get("url")));
    if file_url.is_empty() {
        bail!("115 电脑端没有返回下载地址");
    }
    Ok((file_url, cdn_cookie))
}

/// 网页端直链：`GET /files/download?pickcode=<pc>`（大文件会被 50028 拒绝，仅作兜底）。
async fn web_download_link(
    pickcode: &str,
    cookie: &str,
    user_agent: &str,
) -> Result<(String, Option<String>)> {
    let url = format!("{FILE_DOWNLOAD_URL}?pickcode={}", enc(pickcode));
    let (value, cdn_cookie) =
        get_json_with_cookie(&url, cookie, DOWNLOAD_REFERER, user_agent).await?;
    check_state(&value, "获取下载链接失败")?;
    let file_url = json_text(value.get("data").and_then(|data| data.get("file_url")));
    if file_url.is_empty() {
        bail!("115 网页端没有返回下载地址");
    }
    Ok((file_url, cdn_cookie))
}

/// 在个人盘某目录里找同名文件（带重试：转存完成后列表有秒级延迟）。
/// 目标目录已有同名文件时 115 会命名成 `原名(1).后缀`，所以要按前缀+后缀一起匹配。
pub async fn find_file_in_dir(
    cookie: &str,
    dir_fid: &str,
    name: &str,
) -> Result<Option<ShareFile>> {
    let cid = if dir_fid.trim().is_empty() {
        ROOT_CID
    } else {
        dir_fid
    };
    let (base, ext) = split_name_ext(name);
    for attempt in 0..6 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        let files = list_my_files(cookie, cid).await?;
        if let Some(hit) = files
            .into_iter()
            .find(|file| matches_transferred_name(&file.file_name, name, base, ext))
        {
            return Ok(Some(hit));
        }
    }
    Ok(None)
}

/// 拆文件名与扩展名（对齐 Kotlin `substringBeforeLast('.') / substringAfterLast('.')`）
fn split_name_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(index) => (&name[..index], &name[index + 1..]),
        None => (name, ""),
    }
}

/// 候选名是否为「原名」或重名后的「原名(序号).后缀」
fn matches_transferred_name(candidate: &str, name: &str, base: &str, ext: &str) -> bool {
    if candidate == name {
        return true;
    }
    let Some(rest) = candidate.strip_prefix(base) else {
        return false;
    };
    if !rest.starts_with('(') {
        return false;
    }
    if ext.is_empty() {
        rest.ends_with(')')
    } else {
        rest.ends_with(&format!(".{ext}"))
    }
}

// ==========================================================================
// 115「电脑端」下载协议加解密（移植自 Kotlin Pan115Crypto.kt）
// ==========================================================================

mod crypto {
    use anyhow::{bail, Context, Result};
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;

    /// XOR 密钥表（144 字节，与参考实现的 `xorKeySeed` / `KEY_TABLE` 逐字节一致）
    const KEY_TABLE: [u8; 144] = [
        0xf0, 0xe5, 0x69, 0xae, 0xbf, 0xdc, 0xbf, 0x8a, 0x1a, 0x45, 0xe8, 0xbe, 0x7d, 0xa6, 0x73, 0xb8,
        0xde, 0x8f, 0xe7, 0xc4, 0x45, 0xda, 0x86, 0xc4, 0x9b, 0x64, 0x8b, 0x14, 0x6a, 0xb4, 0xf1, 0xaa,
        0x38, 0x01, 0x35, 0x9e, 0x26, 0x69, 0x2c, 0x86, 0x00, 0x6b, 0x4f, 0xa5, 0x36, 0x34, 0x62, 0xa6,
        0x2a, 0x96, 0x68, 0x18, 0xf2, 0x4a, 0xfd, 0xbd, 0x6b, 0x97, 0x8f, 0x4d, 0x8f, 0x89, 0x13, 0xb7,
        0x6c, 0x8e, 0x93, 0xed, 0x0e, 0x0d, 0x48, 0x3e, 0xd7, 0x2f, 0x88, 0xd8, 0xfe, 0xfe, 0x7e, 0x86,
        0x50, 0x95, 0x4f, 0xd1, 0xeb, 0x83, 0x26, 0x34, 0xdb, 0x66, 0x7b, 0x9c, 0x7e, 0x9d, 0x7a, 0x81,
        0x32, 0xea, 0xb6, 0x33, 0xde, 0x3a, 0xa9, 0x59, 0x34, 0x66, 0x3b, 0xaa, 0xba, 0x81, 0x60, 0x48,
        0xb9, 0xd5, 0x81, 0x9c, 0xf8, 0x6c, 0x84, 0x77, 0xff, 0x54, 0x78, 0x26, 0x5f, 0xbe, 0xe8, 0x1e,
        0x36, 0x9f, 0x34, 0x80, 0x5c, 0x45, 0x2c, 0x9b, 0x76, 0xd5, 0x1b, 0x8f, 0xcc, 0xc3, 0xb8, 0xf5,
    ];

    /// 12 字节长密钥（参考实现的 xorClientKey / LONG_KEY）
    const LONG_KEY: [u8; 12] = [
        0x78, 0x06, 0xad, 0x4c, 0x33, 0x86, 0x5d, 0x18, 0x4c, 0x01, 0x3f, 0x46,
    ];

    /// 1024 位 RSA 公钥模数（115 电脑端内置公钥，两份参考实现一致）
    const MODULUS_HEX: &str = concat!(
        "8686980c0f5a24c4b9d43020cd2c22703ff3f450756529058b1cf88f09b86021",
        "36477198a6e2683149659bd122c33592fdb5ad47944ad1ea4d36c6b172aad633",
        "8c3bb6ac6227502d010993ac967d1aef00f0c8e038de2e4d3bc2ec368af2e9f1",
        "0a6f1eda4f7262f136420c07c331b871bf139f74f3010e3c4fe57df3afb71683",
    );

    /// 公钥指数
    const EXPONENT: u64 = 0x10001;

    /// RSA 分块：加密 117 字节（128 - 11），解密 128 字节
    const RSA_BLOCK: usize = 128;
    const RSA_ENCODE_BLOCK: usize = 117;

    /// 生成一次请求用的 16 字节 key（响应必须用同一个 key 解）
    pub(super) fn new_key() -> [u8; 16] {
        // 依赖里没有 rand crate：用 std 的随机哈希种子 + 时间 + 计数器 + 地址凑 128 位熵。
        // 这个 key 只用于本次请求的 XOR 混淆，且会随请求一起 RSA 包起来，不做安全用途。
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0);
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let address = &counter as *const u64 as usize as u64;
        let mut key = [0u8; 16];
        for (index, chunk) in key.chunks_mut(8).enumerate() {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(nanos ^ (index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
            hasher.write_u64(counter);
            hasher.write_u64(address);
            let value = hasher.finish();
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        key
    }

    /// 明文 payload → 请求体 `data` 参数值（base64）
    pub(super) fn encode(payload: &str, key: &[u8; 16]) -> Result<String> {
        let mut body = payload.as_bytes().to_vec();
        symmetric_encode(&mut body, key);
        let mut plain = Vec::with_capacity(16 + body.len());
        plain.extend_from_slice(key);
        plain.extend_from_slice(&body);
        Ok(base64_encode(&rsa_encrypt(&plain)))
    }

    /// 响应 `data` 字段（base64）→ 明文 JSON
    pub(super) fn decode(data: &str, key: &[u8; 16]) -> Result<String> {
        let decoded = rsa_decrypt(&base64_decode(data)?)?;
        if decoded.len() <= 16 {
            bail!("115 下载响应长度异常");
        }
        let (salt, body) = decoded.split_at(16);
        let mut body = body.to_vec();
        symmetric_decode(&mut body, key, salt);
        String::from_utf8(body).context("115 下载响应解密后不是 UTF-8")
    }

    // ---------- XOR 混淆 ----------

    /// 参考实现的 deriveKey：
    /// `key[i] = ((seed[i] + KEY_TABLE[size*i]) & 0xff) ^ KEY_TABLE[size*(size-1-i)]`
    fn derive_key(seed: &[u8], size: usize) -> Vec<u8> {
        let mut out = vec![0u8; size];
        for index in 0..size {
            let left = KEY_TABLE[size * index];
            let right = KEY_TABLE[size * (size - 1 - index)];
            let mixed = seed[index % seed.len()].wrapping_add(left);
            out[index] = mixed ^ right;
        }
        out
    }

    /// 参考实现的 xorTransform：先处理 len%4 的前缀，其余整体平移
    fn xor_transform(data: &mut [u8], key: &[u8]) {
        if key.is_empty() {
            return;
        }
        let offset = data.len() % 4;
        for index in 0..offset {
            data[index] ^= key[index % key.len()];
        }
        for index in offset..data.len() {
            data[index] ^= key[(index - offset) % key.len()];
        }
    }

    /// XOR → 反转 → 用长密钥再 XOR（对上参考实现的 symmetricEncode）
    fn symmetric_encode(data: &mut [u8], key: &[u8; 16]) {
        xor_transform(data, &derive_key(key, 4));
        data.reverse();
        xor_transform(data, &LONG_KEY);
    }

    /// 用服务端 salt 反 XOR → 反转 → 用请求 key 再 XOR（对上 symmetricDecode）
    fn symmetric_decode(data: &mut [u8], key: &[u8; 16], salt: &[u8]) {
        xor_transform(data, &derive_key(salt, 12));
        data.reverse();
        xor_transform(data, &derive_key(key, 4));
    }

    // ---------- RSA（1024 位，无 bigint 依赖） ----------

    const LIMBS: usize = 16;
    type Big = [u64; LIMBS];

    fn modulus() -> &'static Big {
        static MODULUS: OnceLock<Big> = OnceLock::new();
        MODULUS.get_or_init(|| {
            let hex = MODULUS_HEX.as_bytes();
            debug_assert_eq!(hex.len(), 256);
            let mut bytes = [0u8; 128];
            for (index, byte) in bytes.iter_mut().enumerate() {
                let high = hex_digit(hex[2 * index]);
                let low = hex_digit(hex[2 * index + 1]);
                *byte = (high << 4) | low;
            }
            big_from_be(&bytes)
        })
    }

    fn hex_digit(byte: u8) -> u8 {
        match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => 0,
        }
    }

    /// 大端 128 字节 → 小端 u64 limb 数组
    fn big_from_be(bytes: &[u8; 128]) -> Big {
        let mut out = [0u64; LIMBS];
        for (limb_index, limb) in out.iter_mut().enumerate() {
            let start = 128 - 8 * (limb_index + 1);
            let mut value = 0u64;
            for offset in 0..8 {
                value = (value << 8) | bytes[start + offset] as u64;
            }
            *limb = value;
        }
        out
    }

    /// 小端 u64 limb 数组 → 固定 128 字节大端（左补 0）
    fn big_to_be(value: &Big) -> [u8; 128] {
        let mut out = [0u8; 128];
        for (limb_index, limb) in value.iter().enumerate() {
            let start = 128 - 8 * (limb_index + 1);
            for offset in 0..8 {
                out[start + offset] = (limb >> (8 * (7 - offset))) as u8;
            }
        }
        out
    }

    /// 1024×1024 位乘法 → 2048 位小端 limb 数组
    fn big_mul(left: &Big, right: &Big) -> [u64; 2 * LIMBS] {
        let mut out = [0u64; 2 * LIMBS];
        for i in 0..LIMBS {
            let mut carry: u64 = 0;
            for j in 0..LIMBS {
                let current = out[i + j] as u128
                    + (left[i] as u128) * (right[j] as u128)
                    + carry as u128;
                out[i + j] = current as u64;
                carry = (current >> 64) as u64;
            }
            let mut k = i + LIMBS;
            while carry > 0 && k < 2 * LIMBS {
                let current = out[k] as u128 + carry as u128;
                out[k] = current as u64;
                carry = (current >> 64) as u64;
                k += 1;
            }
        }
        out
    }

    fn big_one() -> Big {
        let mut value = [0u64; LIMBS];
        value[0] = 1;
        value
    }

    /// 逐位长除法：rem = (rem << 1 | bit)，rem >= m 时减 m（处理 2048 位被 1024 位除）
    fn big_mod(product: &[u64; 2 * LIMBS], modulus: &Big) -> Big {
        let mut remainder = [0u64; LIMBS + 1];
        let mut extended_modulus = [0u64; LIMBS + 1];
        extended_modulus[..LIMBS].copy_from_slice(modulus);
        for bit in (0..(2 * LIMBS * 64)).rev() {
            let mut carry = 0u64;
            for limb in remainder.iter_mut() {
                let next = (*limb >> 63) & 1;
                *limb = (*limb << 1) | carry;
                carry = next;
            }
            remainder[0] |= (product[bit / 64] >> (bit % 64)) & 1;
            if big_ge(&remainder, &extended_modulus) {
                big_sub(&mut remainder, &extended_modulus);
            }
        }
        let mut out = [0u64; LIMBS];
        out.copy_from_slice(&remainder[..LIMBS]);
        out
    }

    fn big_ge(left: &[u64; LIMBS + 1], right: &[u64; LIMBS + 1]) -> bool {
        for index in (0..=LIMBS).rev() {
            if left[index] != right[index] {
                return left[index] > right[index];
            }
        }
        true
    }

    fn big_sub(minuend: &mut [u64; LIMBS + 1], subtrahend: &[u64; LIMBS + 1]) {
        let mut borrow = 0u64;
        for index in 0..=LIMBS {
            let (diff, overflow_a) = minuend[index].overflowing_sub(subtrahend[index]);
            let (diff, overflow_b) = diff.overflowing_sub(borrow);
            minuend[index] = diff;
            borrow = (overflow_a as u64) | (overflow_b as u64);
        }
    }

    fn big_modmul(left: &Big, right: &Big, modulus: &Big) -> Big {
        big_mod(&big_mul(left, right), modulus)
    }

    /// 公钥模幂（指数固定 65537，左到右平方-乘）
    fn big_modpow(base: &Big, exponent: u64, modulus: &Big) -> Big {
        let mut result = big_one();
        if exponent == 0 {
            return result;
        }
        let bits = (64 - exponent.leading_zeros()) as usize;
        for bit in (0..bits).rev() {
            result = big_modmul(&result, &result, modulus);
            if (exponent >> bit) & 1 == 1 {
                result = big_modmul(&result, base, modulus);
            }
        }
        result
    }

    /// RSA 分块「加密」：PKCS#1 v1.5 填充后按公钥指数做 modPow（参考实现的 rsaEncrypt）
    fn rsa_encrypt(input: &[u8]) -> Vec<u8> {
        let modulus = modulus();
        let mut out = Vec::with_capacity((input.len() / RSA_ENCODE_BLOCK + 1) * RSA_BLOCK);
        let mut offset = 0usize;
        while offset < input.len() {
            let size = RSA_ENCODE_BLOCK.min(input.len() - offset);
            let mut block = [0xffu8; RSA_BLOCK];
            block[0] = 0;
            block[1] = 2;
            let separator = RSA_BLOCK - size - 1;
            block[separator] = 0;
            block[separator + 1..separator + 1 + size]
                .copy_from_slice(&input[offset..offset + size]);
            let plain = big_from_be(&block);
            let cipher = big_modpow(&plain, EXPONENT, modulus);
            out.extend_from_slice(&big_to_be(&cipher));
            offset += size;
        }
        out
    }

    /// RSA 分块「解密」：服务端用私钥加密，这里用公钥指数还原（参考实现的 rsaDecrypt）
    fn rsa_decrypt(input: &[u8]) -> Result<Vec<u8>> {
        let modulus = modulus();
        let mut out = Vec::new();
        let mut offset = 0usize;
        while offset < input.len() {
            let size = RSA_BLOCK.min(input.len() - offset);
            let mut block = [0u8; RSA_BLOCK];
            block[..size].copy_from_slice(&input[offset..offset + size]);
            let cipher = big_from_be(&block);
            let plain = big_to_be(&big_modpow(&cipher, EXPONENT, modulus));
            // PKCS#1 v1.5：0x00 0x02 <填充> 0x00 <数据>，从第 2 字节起找第一个 0x00
            let mut start = None;
            for index in 2..plain.len() {
                if plain[index] == 0 {
                    start = Some(index + 1);
                    break;
                }
            }
            let start = match start {
                Some(start) if start < plain.len() => start,
                _ => bail!("115 下载响应缺少 RSA 分隔符"),
            };
            out.extend_from_slice(&plain[start..]);
            offset += size;
        }
        Ok(out)
    }

    // ---------- Base64（dependency 里没有 base64 crate） ----------

    const BASE64_ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    fn base64_encode(input: &[u8]) -> String {
        let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
        for chunk in input.chunks(3) {
            let first = chunk[0] as u32;
            let second = *chunk.get(1).unwrap_or(&0) as u32;
            let third = *chunk.get(2).unwrap_or(&0) as u32;
            let value = (first << 16) | (second << 8) | third;
            out.push(BASE64_ALPHABET[((value >> 18) & 0x3f) as usize] as char);
            out.push(BASE64_ALPHABET[((value >> 12) & 0x3f) as usize] as char);
            if chunk.len() > 1 {
                out.push(BASE64_ALPHABET[((value >> 6) & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(BASE64_ALPHABET[(value & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    fn base64_decode(input: &str) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(input.len() / 4 * 3);
        let mut buffer = [0u8; 4];
        let mut count = 0usize;
        for byte in input.bytes() {
            if byte == b'=' {
                break;
            }
            if byte.is_ascii_whitespace() {
                continue;
            }
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => bail!("115 加密响应 base64 非法"),
            };
            buffer[count] = value;
            count += 1;
            if count == 4 {
                let value = ((buffer[0] as u32) << 18)
                    | ((buffer[1] as u32) << 12)
                    | ((buffer[2] as u32) << 6)
                    | buffer[3] as u32;
                out.push((value >> 16) as u8);
                out.push((value >> 8) as u8);
                out.push(value as u8);
                count = 0;
            }
        }
        match count {
            0 => {}
            1 => bail!("115 加密响应 base64 长度非法"),
            2 => {
                let value = ((buffer[0] as u32) << 18) | ((buffer[1] as u32) << 12);
                out.push((value >> 16) as u8);
            }
            3 => {
                let value = ((buffer[0] as u32) << 18)
                    | ((buffer[1] as u32) << 12)
                    | ((buffer[2] as u32) << 6);
                out.push((value >> 16) as u8);
                out.push((value >> 8) as u8);
            }
            _ => unreachable!(),
        }
        Ok(out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn hex(bytes: &[u8]) -> String {
            bytes.iter().map(|byte| format!("{byte:02x}")).collect()
        }

        #[test]
        fn base64_known_vectors() {
            for (input, expected) in [
                ("", ""),
                ("f", "Zg=="),
                ("fo", "Zm8="),
                ("foo", "Zm9v"),
                ("foob", "Zm9vYg=="),
                ("fooba", "Zm9vYmE="),
                ("foobar", "Zm9vYmFy"),
            ] {
                assert_eq!(base64_encode(input.as_bytes()), expected);
                assert_eq!(base64_decode(expected).unwrap(), input.as_bytes());
            }
        }

        #[test]
        fn base64_roundtrip_all_bytes() {
            let data: Vec<u8> = (0..=255u8).collect();
            let encoded = base64_encode(&data);
            assert_eq!(base64_decode(&encoded).unwrap(), data);
        }

        /// 反转 derive_key：构造一个能让 symmetric_decode 抵消 symmetric_encode 的 salt。
        /// （服务端 salt 就是按这个关系选出来的，测试里自造一个等价向量即可验证互为逆操作）
        fn salt_for_long_key() -> [u8; 16] {
            let mut salt = [0u8; 16];
            for index in 0..LONG_KEY.len() {
                let left = KEY_TABLE[LONG_KEY.len() * index];
                let right = KEY_TABLE[LONG_KEY.len() * (LONG_KEY.len() - 1 - index)];
                salt[index] = (LONG_KEY[index] ^ right).wrapping_sub(left);
            }
            salt
        }

        #[test]
        fn symmetric_encode_decode_are_inverse() {
            let mut key = [0u8; 16];
            key[0] = 0x11;
            key[15] = 0xee;
            let original = br#"{"pickcode":"f2r5k7m9p1s3t5v7"}"#;
            let mut encoded = original.to_vec();
            symmetric_encode(&mut encoded, &key);
            assert_ne!(encoded.as_slice(), original.as_slice());
            let mut decoded = encoded.clone();
            symmetric_decode(&mut decoded, &key, &salt_for_long_key());
            assert_eq!(decoded, original);
        }

        #[test]
        fn rsa_encrypt_matches_reference_vector() {
            // 期望值由 Python 按 Pan115Crypto 的填充规则 + 公钥模幂离线算出：
            // block = 0x00 0x02 0xff... 0x00 "115-pan-rust-port"，c = block^65537 mod n
            let expected = concat!(
                "4e5c8d2d84b3ff1931c57c1deb61f5b3b35618732b87024d9857634e489e8139",
                "5116d0c53e13a2917826ca377f699974121f6e7c0dae553afed4a9f9dec13b4c",
                "dd68addd08fd12a04c53ab05b944aca0d5f87e76458cfd9df17903c2efe72008",
                "c2d9f5f60774d66d0229ad8cce03f600d4c560dbbf73b52286124c6b4494e249",
            );
            let cipher = rsa_encrypt(b"115-pan-rust-port");
            assert_eq!(cipher.len(), RSA_BLOCK);
            assert_eq!(hex(&cipher), expected);
        }

        #[test]
        fn modpow_matches_reference_vector() {
            let mut bytes = [0u8; 128];
            for (index, byte) in bytes.iter_mut().enumerate() {
                *byte = index as u8;
            }
            let base = big_from_be(&bytes);
            let result = big_modpow(&base, EXPONENT, modulus());
            let expected = concat!(
                "1ee992f09d983df8d00970363c28e05731f18bd21fc1239a23ba12db9f55c3be",
                "d28eefe6207d3d3ed50ee61ead821416a62c7c64b97eb928e4765e180661e259",
                "3990e86a47d4ee5bc8b8ea1533057f59a36d3da6f38561c7b28dc4d14bbe039f",
                "318f1d7bdf277714c40650f4915a389949f82201cdc76a310d408c7d76ddba2a",
            );
            assert_eq!(hex(&big_to_be(&result)), expected);
        }

        #[test]
        fn encode_wraps_single_rsa_block() {
            let key = new_key();
            let encoded = encode("{\"pickcode\":\"abc\"}", &key).unwrap();
            assert_eq!(base64_decode(&encoded).unwrap().len(), RSA_BLOCK);
        }
    }
}

// ==========================================================================
// 单元测试
// ==========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_standard_share_link() {
        let share = parse_share_url("https://115cdn.com/s/sws8lxs36jf?password=n307").unwrap();
        assert_eq!(share.pwd_id, "sws8lxs36jf");
        assert_eq!(share.passcode, "n307");
    }

    #[test]
    fn parse_standard_share_link_without_passcode() {
        let share = parse_share_url("https://115.com/s/swabc123").unwrap();
        assert_eq!(share.pwd_id, "swabc123");
        assert_eq!(share.passcode, "");
    }

    #[test]
    fn parse_share_text_with_passcode() {
        // 提取码只在文案里（链接不带 password）
        let text = "「4K 电影合集」https://115.com/s/swabc123 提取码：z9y8";
        let share = parse_share_url(text).unwrap();
        assert_eq!(share.pwd_id, "swabc123");
        assert_eq!(share.passcode, "z9y8");
        // URL 里的 password 优先于文案
        let text = "https://115.com/s/swabc123?password=ab12 访问码：cd34";
        let share = parse_share_url(text).unwrap();
        assert_eq!(share.pwd_id, "swabc123");
        assert_eq!(share.passcode, "ab12");
    }

    #[test]
    fn parse_command_share_link() {
        let share = parse_share_url("https://115.com/sws8lxs36jf-n307/").unwrap();
        assert_eq!(share.pwd_id, "sws8lxs36jf");
        assert_eq!(share.passcode, "n307");
    }

    #[test]
    fn parse_rejects_other_platform() {
        assert!(parse_share_url("https://pan.quark.cn/s/abc123").is_err());
        assert!(parse_share_url("https://115.com/").is_err());
        assert!(parse_share_url("").is_err());
        // 域名里带 115 但不是 115 站点
        assert!(parse_share_url("https://not115.com/s/abc123").is_err());
    }

    #[test]
    fn share_token_encode_decode_roundtrip() {
        let token = encode_share_token("ab12", "103616022");
        assert_eq!(token, "ab12|103616022");
        let (receive_code, user_id) = decode_share_token(&token);
        assert_eq!(receive_code, "ab12");
        assert_eq!(user_id, "103616022");
        // 没有分隔符时整串当提取码、UID 为空（对齐 Kotlin decodeShareToken）
        let (receive_code, user_id) = decode_share_token("ab12");
        assert_eq!(receive_code, "ab12");
        assert_eq!(user_id, "");
    }

    #[test]
    fn matches_renamed_transfer_file() {
        let (base, ext) = split_name_ext("电影.mkv");
        assert_eq!((base, ext), ("电影", "mkv"));
        assert!(matches_transferred_name("电影.mkv", "电影.mkv", base, ext));
        assert!(matches_transferred_name("电影(1).mkv", "电影.mkv", base, ext));
        assert!(!matches_transferred_name("电影2.mkv", "电影.mkv", base, ext));
        let (base, ext) = split_name_ext("README");
        assert_eq!((base, ext), ("README", ""));
        assert!(matches_transferred_name("README(2)", "README", base, ext));
    }

    #[test]
    fn share_referer_shapes() {
        assert_eq!(share_referer("swabc123", ""), "https://115cdn.com/s/swabc123");
        assert_eq!(
            share_referer("swabc123", "n307"),
            "https://115cdn.com/s/swabc123?password=n307&"
        );
    }

    #[test]
    fn cookie_helpers() {
        let cookie = "UID=103616022_A1_169; CID=abc; SEID=def";
        assert!(has_login_cookie(cookie));
        assert_eq!(cookie_value(cookie, "UID").as_deref(), Some("103616022_A1_169"));
        assert!(!has_login_cookie("CID=abc; SEID=def"));
    }

    #[test]
    fn extract_token_from_saved_file() {
        // 隐私：这里只验证字符串格式，不出现真实 UID
        assert_eq!(encode_share_token("", "100000001"), "|100000001");
    }
}
