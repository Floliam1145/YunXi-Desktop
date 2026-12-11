//! 光鸭网盘（GuangYa）：分享访问令牌 → 游标翻页列目录 → 分享直链 / 转存 → 个人盘取链。
//!
//! 移植自 Kotlin 版 `GuangYaApi.kt` / `GuangYaConstants.kt`（光鸭云盘文档 §1-§7）。
//! 与夸克/UC 模板的差异都集中在「光鸭独有实现」：
//!
//! - 业务 API 固定公共头 `did/dt/traceparent`；分享类接口匿名可用（Kotlin 显式 token=null）；
//! - 分享链接的 `shareId` + 提取码先去 `get_share_access_token` 换「分享访问令牌」，
//!   列目录/取链时把它放 body 的 `accessToken` 字段（即 Kotlin `ShareSession.stoken`）；
//! - 分享列目录是**游标翻页**（不是页码）：`hasMore` 缺失时要按 `total` 与游标偏移判定，
//!   详见 [`list_share_files`] 里的三级回落注释（只信 `hasMore` 会让大目录只出第一页）；
//! - 转存/删除是**异步任务**：接口只回 `taskId`，要轮询 `get_task_status` 到
//!   `status == 2 && detail.code == 0` 才算完成（光鸭异步校验，不轮询列表里看不到文件）；
//! - 分享取链业务码 207 = 分享者未开免登录下载，需登录后转存再从个人盘取链。
//!
//! 凭据约定：本模块所有 `cookie` 参数实际传光鸭账号的 **access token**
//! （请求头 `Authorization: Bearer <token>`，与 Kotlin 版同款）；匿名分享函数传空串即可。
//!
//! 未移植：上传链路（`get_res_center_token` 建任务 → OSS 直传 → `get_info_by_task_id`
//! 轮询 fileId）依赖 Kotlin 的 `UploadIo` / `UploadSource` 文件流抽象，且不在本模块接口清单内。

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

// ---------- 常量（对齐 GuangYaConstants） ----------

const API_BASE: &str = "https://api.guangyapan.com";
const WEB_SITE: &str = "https://www.guangyapan.com";
/// 下载直链必须携带的 Referer（文档 §5.6/§7.1）
const DOWNLOAD_REFERER: &str = "https://www.guangyapan.com/";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const SHARE_SUMMARY_PATH: &str = "/userres/v1/get_share_summary";
const SHARE_ACCESS_TOKEN_PATH: &str = "/userres/v1/get_share_access_token";
const SHARE_FILES_PATH: &str = "/userres/v1/get_share_page_files_list";
const SHARE_DOWNLOAD_PATH: &str = "/userres/v1/get_share_download_url";
const RESTORE_SHARE_PATH: &str = "/userres/v1/restore_share";

const FILE_LIST_PATH: &str = "/userres/v1/file/get_file_list";
const CREATE_DIR_PATH: &str = "/userres/v1/file/create_dir";
const DELETE_FILE_PATH: &str = "/userres/v1/file/delete_file";
const RES_DOWNLOAD_PATH: &str = "/userres/v1/get_res_download_url";
const TASK_STATUS_PATH: &str = "/userres/v1/get_task_status";

/// 分享根目录 / 个人盘根目录 id（空串，文档 §4.3/§5.1）
const ROOT_PARENT_ID: &str = "";
/// 分页大小（文档 §4.3/§5.1）
const PAGE_SIZE: u64 = 100;
/// 任务轮询：首次前等 750ms，最多 80 次（文档 §5.7/§8.2）
const TASK_DELAY_MS: u64 = 750;
const TASK_MAX_POLLS: usize = 80;
/// 列目录翻页上限，防服务端游标异常时死循环（Kotlin 同款 1000）
const MAX_PAGES: usize = 1000;

// ---------- 数据结构（与 quark.rs / pan_uc.rs 对齐） ----------

/// 分享链接解析结果：光鸭的 `pwd_id` 即 `https://www.guangyapan.com/s/<shareId>` 里的 shareId。
#[derive(Debug, Clone)]
pub struct ShareRef {
    pub pwd_id: String,
    pub passcode: String,
}

/// 分享会话：`stoken` 是「分享访问令牌」（get_share_access_token 返回的 accessToken），
/// 列目录/取链时放 body 的 `accessToken` 字段。光鸭接口不返回 first_fid，恒为空串。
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

// ---------- 通用请求层 ----------

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().build()?)
}

/// 业务 API 公共头：did/dt/traceparent 每次请求重新生成（文档 §1.3）。
/// `token` 非空时追加 `Authorization: Bearer`，分享类接口传 None（匿名）。
fn business_headers(token: Option<&str>) -> Vec<(&'static str, String)> {
    let mut headers: Vec<(&'static str, String)> = vec![
        ("Accept", "application/json, text/plain, */*".to_string()),
        ("Content-Type", "application/json".to_string()),
        ("User-Agent", WEB_UA.to_string()),
        ("Origin", WEB_SITE.to_string()),
        ("Referer", DOWNLOAD_REFERER.to_string()),
        ("dt", "4".to_string()),
        ("traceparent", new_traceparent()),
        ("did", public_device_id().to_string()),
    ];
    if let Some(token) = token {
        let token = token.trim();
        if !token.is_empty() {
            headers.push(("Authorization", format!("Bearer {token}")));
        }
    }
    headers
}

async fn post_api(path: &str, body: &Value, token: Option<&str>) -> Result<Value> {
    let url = format!("{API_BASE}{path}");
    let mut request = client()?.post(&url).json(body);
    for (key, value) in business_headers(token) {
        request = request.header(key, value);
    }
    let response = request
        .send()
        .await
        .with_context(|| format!("光鸭请求发送失败：{path}"))?;
    execute_json(response).await
}

/// 对齐 Kotlin `executeJson`：HTTP 非 2xx 也先解析 body（业务码在 JSON 里），
/// 只有响应为空/不是 JSON 才报请求失败。
async fn execute_json(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let body = response.text().await.context("读取光鸭响应失败")?;
    if body.trim().is_empty() {
        if !status.is_success() {
            bail!("光鸭请求失败（HTTP {}）", status.as_u16());
        }
        bail!("光鸭请求失败：响应为空");
    }
    serde_json::from_str(&body)
        .with_context(|| format!("光鸭返回的不是合法 JSON（HTTP {}）", status.as_u16()))
}

/// 匿名场景兜底设备 id（文档 §1.3：业务 API 始终需要 did）。
fn public_device_id() -> &'static str {
    static DEVICE_ID: OnceLock<String> = OnceLock::new();
    DEVICE_ID.get_or_init(|| rand_hex(32)).as_str()
}

/// 生成 traceparent：`00-<32hex>-<16hex>-01`（文档 §1.3）。
fn new_traceparent() -> String {
    format!("00-{}-{}-01", rand_hex(32), rand_hex(16))
}

/// 生成十六进制随机串。不额外引入 rand crate：xorshift64 以时间戳+进程 id 播种。
fn rand_hex(len: usize) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut state = STATE.load(Ordering::Relaxed);
    if state == 0 {
        state = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15)
            ^ ((std::process::id() as u64) << 32);
        if state == 0 {
            state = 0x2545_f491_4f6c_dd1d;
        }
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push(HEX[(state & 0xf) as usize] as char);
    }
    STATE.store(state, Ordering::Relaxed);
    out
}

// ---------- JSON 读取辅助（对齐 Kotlin 的 optString/optBoolean/optLong 容错口径） ----------

fn text_of(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn num_of(value: &Value, key: &str) -> i64 {
    match value.get(key) {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn bool_of(value: &Value, key: &str) -> bool {
    match value.get(key) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0) != 0,
        Some(Value::String(text)) => matches!(text.trim(), "true" | "1"),
        _ => false,
    }
}

/// 取第一个非空字段（对应 Kotlin `firstNonBlank`，结果会 trim）。
fn first_non_blank(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|key| text_of(value, key))
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

fn server_msg(json: &Value) -> String {
    first_non_blank(json, &["msg", "message", "error_description"])
}

/// 业务成功判定：`success` 非 false、`error` 为空、`code` 为空或 "0"（Kotlin isSuccess）。
fn is_success(json: &Value) -> bool {
    if matches!(json.get("success").and_then(Value::as_bool), Some(false)) {
        return false;
    }
    if !text_of(json, "error").is_empty() {
        return false;
    }
    let code = text_of(json, "code");
    code.is_empty() || code == "0"
}

/// 失败时把文档 §10 的业务码映射成可读文案，其余情况用服务端 msg/兜底文案。
fn check_business(json: &Value, fallback: &str) -> Result<()> {
    if is_success(json) {
        return Ok(());
    }
    let code = text_of(json, "code");
    let mapped = match code.as_str() {
        "209" => Some("光鸭分享提取码错误或缺失"),
        "200" | "201" | "202" => Some("光鸭分享已取消、过期或不可访问"),
        "205" | "206" | "207" | "504" => Some("光鸭分享下载受限，请在官网确认该分享的下载权限"),
        "157" => Some("光鸭网盘空间不足"),
        _ => None,
    };
    if let Some(message) = mapped {
        bail!("{message}");
    }
    let message = server_msg(json);
    if message.is_empty() {
        bail!("{fallback}（code={code}）");
    }
    bail!("{message}");
}

/// 业务响应一般裹在 `data` 里，但少数接口（分享摘要等）把字段直接放顶层；
/// 只认 `data` 会让顶层返回的接口静默变空，故回退顶层（Kotlin `dataOf` 同款）。
fn data_of(json: &Value) -> Option<&Value> {
    if let Some(data) = json.get("data") {
        if data.is_object() {
            return Some(data);
        }
    }
    if json
        .as_object()
        .map(|object| !object.is_empty())
        .unwrap_or(false)
    {
        Some(json)
    } else {
        None
    }
}

/// 列表字段名在光鸭不同接口/版本里不统一：list / items / files / records / content 逐个兼容。
fn list_array(data: &Value) -> Option<&Vec<Value>> {
    for key in ["list", "items", "files", "records", "content"] {
        if let Some(array) = data.get(key).and_then(Value::as_array) {
            return Some(array);
        }
    }
    None
}

fn parse_file_list(data: &Value) -> Vec<ShareFile> {
    list_array(data)
        .map(|items| {
            items
                .iter()
                .filter(|item| item.is_object())
                .map(parse_file)
                .collect()
        })
        .unwrap_or_default()
}

/// 单文件解析：字段名多套兜底 + 目录判定 + 缩略图以外的元数据（对齐 Kotlin `parseFile`）。
fn parse_file(item: &Value) -> ShareFile {
    let fid = first_non_blank(item, &["fileId", "file_id", "id", "resId", "resourceId"]);
    let file_name = first_non_blank(item, &["fileName", "name", "filename", "dirName", "title"]);
    let size = first_non_blank(item, &["fileSize", "size", "file_size"])
        .parse::<u64>()
        .unwrap_or(0);
    let res_type = text_of(item, "resType");
    let dir_type = text_of(item, "dirType");
    let dir = match res_type.as_str() {
        "2" => true,
        "1" => false,
        _ => {
            bool_of(item, "isDir")
                || bool_of(item, "isdir")
                || bool_of(item, "dir")
                || bool_of(item, "isFolder")
                || bool_of(item, "folder")
                || !text_of(item, "dirName").is_empty()
                || matches!(
                    text_of(item, "type").to_lowercase().as_str(),
                    "folder" | "dir" | "directory" | "0"
                )
                || matches!(
                    text_of(item, "fileType").to_lowercase().as_str(),
                    "folder" | "dir" | "directory" | "0"
                )
                || (!file_name.contains('.') && dir_type == "1")
        }
    };
    ShareFile {
        fid,
        // 光鸭没有「文件 token」概念（转存只认 fileId），字段保留只为与夸克/UC 接口同形
        share_fid_token: String::new(),
        file_name,
        size,
        dir,
    }
}

/// 从响应 data 里按多套字段名取下载直链（签名 URL）。
fn download_url_of(data: &Value) -> Result<String> {
    let url = first_non_blank(
        data,
        &[
            "signedURL",
            "signedUrl",
            "downloadUrl",
            "download_url",
            "url",
            "cdnUrl",
        ],
    );
    if url.is_empty() {
        bail!("光鸭未返回有效下载地址，请确认下载权限");
    }
    Ok(url)
}

fn require_token(cookie: &str) -> Result<()> {
    if cookie.trim().is_empty() {
        bail!("光鸭该操作需要登录后的 access token（cookie 参数为空）");
    }
    Ok(())
}

// ---------- 分享链接解析 ----------

/// 从分享链接/整段分享文案里取出 shareId 与提取码：
/// 链接形态 `https://www.guangyapan.com/s/<shareId>`（shareId 字符集 `[A-Za-z0-9_-]`，文档 §1.1），
/// 提取码可由 `?pwd=` 或文案「提取码：xxxx」指定（对齐 Kotlin `ShareLinkParser` 的光鸭分支）。
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let text = input.trim();
    if text.is_empty() {
        bail!("光鸭分享链接为空");
    }
    let host_at = find_domain(text).context("不是光鸭分享链接")?;
    let after_host = &text[host_at + "guangyapan.com".len()..];
    let path_at = find_ascii_ci(after_host, "/s/").context("链接里没有分享码（/s/<shareId>）")?;
    let rest = &after_host[path_at + "/s/".len()..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(rest.len());
    let pwd_id = &rest[..end];
    if pwd_id.is_empty() {
        bail!("链接里没有分享码（/s/<shareId>）");
    }
    let passcode = passcode_from_query(text)
        .or_else(|| passcode_from_text(text))
        .unwrap_or_default();
    Ok(ShareRef {
        pwd_id: pwd_id.to_string(),
        passcode,
    })
}

/// 在文本里找 guangyapan.com，要求前面不是字母数字（避免 evilguangyapan.com 之类误判）。
fn find_domain(text: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(offset) = find_ascii_ci(&text[from..], "guangyapan.com") {
        let index = from + offset;
        let boundary_ok = match text[..index].chars().next_back() {
            None => true,
            Some(previous) => {
                !previous.is_ascii_alphanumeric() && previous != '-' && previous != '_'
            }
        };
        if boundary_ok {
            return Some(index);
        }
        from = index + 1;
    }
    None
}

/// ASCII 不区分大小写的子串查找，返回字节下标。
fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .find(|&index| haystack[index..index + needle.len()].eq_ignore_ascii_case(needle))
}

/// 从 query/fragment 的 `pwd=` 取提取码。
fn passcode_from_query(text: &str) -> Option<String> {
    for part in text.split(['?', '&', '#']) {
        let part = part.trim();
        if let Some(equals) = part.find('=') {
            let key = part[..equals].trim();
            if key.eq_ignore_ascii_case("pwd") {
                let value = &part[equals + 1..];
                let end = value
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                    .unwrap_or(value.len());
                if end > 0 {
                    return Some(value[..end].to_string());
                }
            }
        }
    }
    None
}

/// 从分享文案的「提取码/访问码/密码：xxxx」里取提取码（4-8 位字母数字）。
fn passcode_from_text(text: &str) -> Option<String> {
    for key in ["提取码", "访问码", "密码"] {
        let Some(position) = text.find(key) else {
            continue;
        };
        let rest = text[position + key.len()..]
            .trim_start_matches(|c: char| c == ':' || c == '：' || c.is_whitespace());
        let code: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .take(8)
            .collect();
        if (4..=8).contains(&code.len()) {
            return Some(code);
        }
    }
    None
}

// ---------- 分享（文档 §4） ----------

/// 分享摘要标题（文档 §4.1）。取不到标题不致命，调用方按需忽略。
pub async fn share_summary(share_id: &str) -> Result<Option<String>> {
    let body = json!({ "shareId": share_id });
    let json = post_api(SHARE_SUMMARY_PATH, &body, None).await?;
    check_business(&json, "获取分享信息失败")?;
    let data = data_of(&json).unwrap_or(&json);
    let title = first_non_blank(data, &["title", "shareName"]);
    Ok(if title.is_empty() { None } else { Some(title) })
}

/// 用提取码换取分享访问令牌（文档 §4.2）。业务码 209 = 提取码错误。
pub async fn share_access_token(share_id: &str, passcode: &str) -> Result<String> {
    let body = json!({
        "shareId": share_id,
        "code": passcode,
    });
    let json = post_api(SHARE_ACCESS_TOKEN_PATH, &body, None).await?;
    check_business(&json, "获取分享访问令牌失败")?;
    let data = data_of(&json).context("光鸭分享链接无效")?;
    let token = first_non_blank(data, &["accessToken", "access_token"]);
    if token.is_empty() {
        bail!("光鸭分享链接无效");
    }
    Ok(token)
}

/// 分享会话：访问令牌 + 标题（标题失败回退「光鸭分享」，不阻断）。
///
/// `cookie` 不参与：分享接口匿名可用（对齐 Kotlin：token=null）；参数保留与其它网盘同签名。
pub async fn share_token(share: &ShareRef, cookie: &str) -> Result<ShareToken> {
    // 分享接口匿名可用（Kotlin 同款：token=null），账号凭据不参与这里
    let _ = cookie;
    let stoken = share_access_token(&share.pwd_id, &share.passcode).await?;
    // 标题只是展示信息，取不到不阻断（Kotlin 仓库回退「光鸭分享」）
    let title = share_summary(&share.pwd_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "光鸭分享".to_string());
    Ok(ShareToken {
        stoken,
        title,
        first_fid: String::new(),
    })
}

/// 分享列目录的单页请求（文档 §4.3）：返回 (文件列表, 下一页游标 or None=无更多)。
///
/// ★ 翻页判定必须三级回落（网页端 `more` 的计算口径，Kotlin 注释同款）：
///   ① 有 `hasMore` 就听它的；
///   ② 没有 `hasMore` 但有 `total`，就用「下一页游标的数值偏移 < total」
///      （total 含被过滤条目，拿可见条数去比会永远翻不完或提前停）；
///   ③ 两者都没有，才退回「本页满 100 条且给了游标」。
/// 旧实现只看 `hasMore` —— 服务端不返回该字段时默认 false，大目录只会出第一页。
pub async fn list_share_files(
    access_token: &str,
    parent_id: &str,
    cursor: Option<&str>,
) -> Result<(Vec<ShareFile>, Option<String>)> {
    let mut body = json!({
        "parentId": parent_id,
        "pageSize": PAGE_SIZE,
        "orderBy": 0,
        "sortType": 0,
        "accessToken": access_token,
    });
    // 游标在网页端是数值偏移：能解析成数字就按数字发，否则按字符串发（Kotlin 同款）
    if let Some(cursor) = cursor.map(str::trim).filter(|cursor| !cursor.is_empty()) {
        let value = cursor
            .parse::<i64>()
            .map(|number| json!(number))
            .unwrap_or_else(|_| json!(cursor));
        body["cursor"] = value;
    }
    let json = post_api(SHARE_FILES_PATH, &body, None).await?;
    check_business(&json, "获取分享文件列表失败")?;
    let data = match data_of(&json) {
        Some(data) => data,
        None => return Ok((Vec::new(), None)),
    };
    let files = parse_file_list(data);
    let next = {
        let cursor = text_of(data, "cursor");
        if cursor.is_empty() {
            None
        } else {
            Some(cursor)
        }
    };
    let has_more = if data.get("hasMore").is_some() {
        bool_of(data, "hasMore")
    } else if data.get("total").is_some() {
        let total = num_of(data, "total");
        // 下一页的起始偏移：游标是数字就用它，否则用「已取条数」近似
        let offset = next
            .as_deref()
            .and_then(|cursor| cursor.parse::<i64>().ok())
            .unwrap_or(files.len() as i64);
        total > 0 && offset < total
    } else {
        (files.len() as u64) >= PAGE_SIZE && next.is_some()
    };
    Ok((files, if has_more { next } else { None }))
}

/// 分享会话 + 完整目录列表（自动翻页；每轮重新换一次访问令牌，令牌过期不影响长时间浏览）。
pub async fn list_share_with_token(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let token = share_token(share, cookie).await?;
    let mut all = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let (files, next) = list_share_files(&token.stoken, pdir_fid, cursor.as_deref()).await?;
        for file in files {
            if seen.insert(file.fid.clone()) {
                all.push(file);
            }
        }
        match next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok((token, all))
}

/// 只要列表，丢弃 token。
pub async fn list_share(share: &ShareRef, cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
}

/// 分享取下载地址（文档 §4.4）；业务码 207 表示需登录并转存。
pub async fn share_download_link(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<String> {
    // 分享取链只认「分享访问令牌 + 文件 id」：pwd_id/账号 cookie 都不参与（对齐 Kotlin）
    let _ = (share, cookie);
    let body = json!({
        "fileId": file.fid,
        "accessToken": token.stoken,
    });
    let json = post_api(SHARE_DOWNLOAD_PATH, &body, None).await?;
    // 207 = 分享者未开免登录下载（Kotlin 抛 GuangYaShareRestrictedException）：
    // 调用方应登录后走 save_share 转存，再从个人盘 personal_download_link 取链。
    if text_of(&json, "code") == "207" {
        bail!("该光鸭分享未开启免登录下载，请先登录并转存后再从个人盘取链");
    }
    check_business(&json, "获取下载地址失败")?;
    let data = data_of(&json).context("光鸭未返回下载地址")?;
    download_url_of(data)
}

/// 转存分享到个人盘（文档 §4.5）：body 的 `accessToken` 是**分享访问令牌**，
/// `Authorization` 用**账号 access token**（cookie 参数），与网页端同款。
///
/// 返回异步任务 id（可能为空串 = 接口未给任务、视为已同步完成）。
/// 光鸭是异步校验：拿到非空 taskId 必须再调用 [`wait_save_task`] 轮询成功，
/// 文件才会真正出现在目标目录（不轮询时列表里看不到）。
pub async fn save_share(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    src_pdir_fid: &str,
    to_pdir_fid: &str,
    cookie: &str,
) -> Result<String> {
    require_token(cookie)?;
    // restore_share 只需要「分享访问令牌 + 文件 id + 目标目录」，源目录/shareId 不参与（对齐 Kotlin）
    let _ = (share, src_pdir_fid);
    let body = json!({
        "accessToken": token.stoken,
        "fileIds": [file.fid],
        "parentId": to_pdir_fid,
    });
    let json = post_api(RESTORE_SHARE_PATH, &body, Some(cookie)).await?;
    check_business(&json, "转存失败")?;
    Ok(data_of(&json)
        .map(|data| text_of(data, "taskId"))
        .unwrap_or_default())
}

/// 轮询异步任务直到完成（文档 §5.7）：`status == 2 && detail.code == 0` 为成功，
/// `status == 3`（或 status 2 带非 0 detail.code）为失败，其余继续等。
///
/// 光鸭任务状态接口不返回转存后的新 fid，成功返回 `None`；
/// 调用方用 [`find_file_in_dir`] 在目标目录里按文件名找转存后的文件。
pub async fn wait_save_task(task_id: &str, cookie: &str) -> Result<Option<String>> {
    if task_id.trim().is_empty() {
        return Ok(None);
    }
    require_token(cookie)?;
    // 任务刚提交时服务端状态还没建好，先等一个周期（Kotlin 同款）
    tokio::time::sleep(Duration::from_millis(TASK_DELAY_MS)).await;
    let body = json!({ "taskId": task_id });
    for _ in 0..TASK_MAX_POLLS {
        let json = post_api(TASK_STATUS_PATH, &body, Some(cookie)).await?;
        check_business(&json, "任务状态查询失败")?;
        if let Some(data) = data_of(&json) {
            let status = num_of(data, "status");
            let detail = data.get("detail");
            let detail_code = detail.map(|detail| num_of(detail, "code")).unwrap_or(0);
            if status == 2 && detail_code == 0 {
                return Ok(None);
            }
            if status == 3 || (status == 2 && detail_code != 0) {
                let message = detail
                    .map(|detail| text_of(detail, "msg"))
                    .unwrap_or_default();
                if message.is_empty() {
                    bail!("光鸭操作失败");
                }
                bail!("{message}");
            }
        }
        tokio::time::sleep(Duration::from_millis(TASK_DELAY_MS)).await;
    }
    bail!("光鸭操作仍在处理中，请稍后刷新列表确认结果")
}

// ---------- 个人盘（文档 §5） ----------

/// 个人盘列目录（文档 §5.1）：page 从 0 开始自动翻页并按 fid 去重。
pub async fn list_my_files(cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    require_token(cookie)?;
    let mut all: Vec<ShareFile> = Vec::new();
    let mut seen = HashSet::new();
    for page in 0..MAX_PAGES as u64 {
        let body = json!({
            "parentId": pdir_fid,
            "pageSize": PAGE_SIZE,
            "orderBy": 0,
            "sortType": 0,
            "page": page,
        });
        let json = post_api(FILE_LIST_PATH, &body, Some(cookie)).await?;
        check_business(&json, "获取文件列表失败")?;
        let data = match data_of(&json) {
            Some(data) => data,
            None => break,
        };
        let files = parse_file_list(data);
        if files.is_empty() {
            break;
        }
        let before = all.len();
        for file in files.iter() {
            if seen.insert(file.fid.clone()) {
                all.push(file.clone());
            }
        }
        if all.len() == before {
            bail!("光鸭文件列表分页重复，请重试");
        }
        let total = num_of(data, "total");
        if total > 0 && (all.len() as i64) >= total {
            break;
        }
        if total <= 0 && (files.len() as u64) < PAGE_SIZE {
            break;
        }
    }
    Ok(all)
}

/// 个人盘取下载地址（文档 §5.6）。
pub async fn personal_download_link(fid: &str, cookie: &str) -> Result<String> {
    require_token(cookie)?;
    let body = json!({ "fileId": fid });
    let json = post_api(RES_DOWNLOAD_PATH, &body, Some(cookie)).await?;
    check_business(&json, "获取下载地址失败")?;
    let data = data_of(&json).context("光鸭未返回下载地址")?;
    download_url_of(data)
}

/// 在个人盘根目录建临时目录（已存在则直接返回同名目录 fid）。
pub async fn ensure_temp_dir(cookie: &str, dir_name: &str) -> Result<String> {
    require_token(cookie)?;
    let root = list_my_files(cookie, ROOT_PARENT_ID).await?;
    if let Some(found) = root
        .iter()
        .find(|file| file.dir && file.file_name == dir_name)
    {
        return Ok(found.fid.clone());
    }
    create_sub_dir(cookie, ROOT_PARENT_ID, dir_name).await
}

/// 个人盘指定父目录下建子目录（文档 §5.2），返回新目录 fid。
pub async fn create_sub_dir(cookie: &str, parent_fid: &str, name: &str) -> Result<String> {
    require_token(cookie)?;
    let body = json!({
        "parentId": parent_fid,
        "dirName": name,
        "failIfNameExist": true,
    });
    let json = post_api(CREATE_DIR_PATH, &body, Some(cookie)).await?;
    check_business(&json, "新建文件夹失败")?;
    let data = data_of(&json).context("光鸭未创建文件夹，请检查是否存在同名文件")?;
    let fid = first_non_blank(data, &["fileId", "id"]);
    // resType == "1" 表示同名文件已存在（不是目录）：和 Kotlin 一样当作创建失败
    if fid.is_empty() || text_of(data, "resType") == "1" {
        bail!("光鸭未创建文件夹，请检查是否存在同名文件");
    }
    Ok(fid)
}

/// 删除文件/目录（文档 §5.5）。光鸭删除是异步任务，有 taskId 时等待完成。
pub async fn delete_file(fid: &str, cookie: &str) -> Result<()> {
    require_token(cookie)?;
    let body = json!({ "fileIds": [fid] });
    let json = post_api(DELETE_FILE_PATH, &body, Some(cookie)).await?;
    check_business(&json, "删除失败")?;
    if let Some(task_id) = data_of(&json)
        .map(|data| text_of(data, "taskId"))
        .filter(|task_id| !task_id.is_empty())
    {
        wait_save_task(&task_id, cookie).await?;
    }
    Ok(())
}

/// 在个人盘某目录里找同名文件（带重试：转存完成后列表有秒级延迟）。
pub async fn find_file_in_dir(
    cookie: &str,
    dir_fid: &str,
    name: &str,
) -> Result<Option<ShareFile>> {
    for _ in 0..6 {
        let files = list_my_files(cookie, dir_fid).await?;
        if let Some(found) = files.into_iter().find(|file| file.file_name == name) {
            return Ok(Some(found));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(None)
}

/// 光鸭直链下载所需的请求头（文档 §7.1）：网页端 UA + 官网 Referer，缺 Referer 会被 403/限速。
pub fn download_headers() -> [(&'static str, &'static str); 2] {
    [("User-Agent", WEB_UA), ("Referer", DOWNLOAD_REFERER)]
}

// ---------- 账号密码登录（文档 §2） ----------
//
// 移植自 Kotlin `GuangYaApi.signIn` / `doSignIn` / `initCaptcha` / `normalizeAccount` /
// `metaFor` / `accountRequest` / `parseTokens` / `mapSigninError`（GuangYaApi.kt 第 83-151、
// 685-786、911-946 行）与 `GuangYaConstants.kt` 的模块常量。
//
// 光鸭不支持「网页登录 → 抓 Cookie」（Kotlin 注释里说的网页登录是给用户去官网走短信/扫码，
// 本函数对应原生的账号密码通道）：账号 API 走 account.guangyapan.com，请求要带整套
// `X-Device-*` 设备头；密码登录前必须先 `POST /v1/shield/captcha/init` 初始化人机验证，
// 把它下发的 `captcha_token` 作为 `X-Captcha-Token` 头随 signin 一起发。
// 纯 HTTP 客户端无法执行网页人机验证，遇到 `captcha_required` / `captcha_invalid` 时按
// Kotlin 语义重新初始化并重试（首次之外最多 2 次），仍失败就返回明确中文错误、不 panic。

/// 账号 API 基址（文档 §1）
const ACCOUNT_BASE: &str = "https://account.guangyapan.com";
/// 客户端标识（文档 §1）
const CLIENT_ID: &str = "aMe-8VSlkrbQXpUR";
const CLIENT_VERSION: &str = "0.0.1";
const SDK_VERSION: &str = "9.1.3";
const PROTOCOL_VERSION: &str = "301";
/// 网页端设备指纹（注意 X-Device-Model 本身已是 URL 编码形态，与网页端同款）
const DEVICE_MODEL: &str = "chrome%2F131.0.0.0";
const DEVICE_NAME: &str = "PC-Chrome";
const OS_VERSION: &str = "Win32";
const PLATFORM_VERSION: &str = "1";

/// 人机验证初始化 / 密码登录端点（文档 §2.4/§2.5）
const CAPTCHA_INIT_PATH: &str = "/v1/shield/captcha/init";
const SIGNIN_PATH: &str = "/v1/auth/signin";
/// 登录用的人机验证 action（文档 §2.4）
const SIGNIN_CAPTCHA_ACTION: &str = "POST:/v1/auth/signin";
/// 人机验证令牌失效的重试上限（对齐 Kotlin：首次之外最多重试 2 次）
const SIGNIN_CAPTCHA_RETRIES: usize = 2;

/// 登录设备（deviceId 32 位十六进制 + deviceSign，文档 §1.4）。
///
/// Kotlin 由 `GuangYaAccountRepository` 缓存设备并注入 `signIn`；Rust 侧没有账号持久化层，
/// 这里用进程级 `OnceLock` 缓存同一套设备（同一进程内多次登录设备不变，接近 App 安装级设备标识）。
struct AccountDevice {
    id: String,
    sign: String,
}

/// 生成登录设备：32 位十六进制 deviceId + `wdi10.<deviceId><32hex>` deviceSign（文档 §1.4）。
fn new_account_device() -> AccountDevice {
    let id = rand_hex(32);
    let sign = format!("wdi10.{id}{}", rand_hex(32));
    AccountDevice { id, sign }
}

/// 进程级登录设备（首次登录时生成，后续登录复用同一套 deviceId / deviceSign）。
fn login_device() -> &'static AccountDevice {
    static DEVICE: OnceLock<AccountDevice> = OnceLock::new();
    DEVICE.get_or_init(new_account_device)
}

/// X-Device-Id：取 deviceSign 中第一个 "." 之后的 32 个字符；不足则回退 deviceId（文档 §1.4）。
fn device_id_from_sign(sign: &str, fallback: &str) -> String {
    if let Some((_, rest)) = sign.split_once('.') {
        if rest.chars().count() >= 32 {
            return rest.chars().take(32).collect();
        }
    }
    fallback.to_string()
}

/// 账号 API 公共头（文档 §1.3）：一整套 `X-Device-*` + Origin/Referer/Accept-Language/UA。
/// X-Device-Id / X-Device-Sign 需 URL 编码（网页端同款）；`authorization` 非空时追加 Bearer。
fn account_headers(
    device: &AccountDevice,
    authorization: Option<&str>,
) -> Vec<(&'static str, String)> {
    let device_id = device_id_from_sign(&device.sign, &device.id);
    let mut headers: Vec<(&'static str, String)> = vec![
        ("X-Client-Id", CLIENT_ID.to_string()),
        ("X-Client-Version", CLIENT_VERSION.to_string()),
        ("X-Device-Id", urlencoding::encode(&device_id).into_owned()),
        ("X-Device-Model", DEVICE_MODEL.to_string()),
        ("X-Device-Name", DEVICE_NAME.to_string()),
        (
            "X-Device-Sign",
            urlencoding::encode(&device.sign).into_owned(),
        ),
        ("X-Os-Version", OS_VERSION.to_string()),
        ("X-Platform-Version", PLATFORM_VERSION.to_string()),
        ("X-Protocol-Version", PROTOCOL_VERSION.to_string()),
        ("X-Sdk-Version", SDK_VERSION.to_string()),
        ("Accept", "application/json, text/plain, */*".to_string()),
        // 登录/发码/刷新这些账号接口同样要带 Origin、Referer、Accept-Language：
        // 只带 User-Agent 时风控严格的线路会直接 403 / 参数错误（Kotlin 同款注释）。
        ("Origin", WEB_SITE.to_string()),
        ("Referer", format!("{WEB_SITE}/")),
        ("Accept-Language", "zh-CN".to_string()),
        ("User-Agent", WEB_UA.to_string()),
    ];
    if let Some(token) = authorization.map(str::trim).filter(|token| !token.is_empty()) {
        headers.push(("Authorization", format!("Bearer {token}")));
    }
    headers
}

/// 账号 API 的 JSON POST 请求构造（对应 Kotlin `accountRequest` 的 POST 分支）。
fn account_request(
    client: &reqwest::Client,
    url: &str,
    body: &Value,
    device: &AccountDevice,
) -> reqwest::RequestBuilder {
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .body(body.to_string());
    for (key, value) in account_headers(device, None) {
        request = request.header(key, value);
    }
    request
}

/// 账号 API POST 并解析 JSON：HTTP 非 2xx 也先解析 body（业务码在 JSON 里），与 Kotlin 口径一致。
async fn account_post(
    client: &reqwest::Client,
    url: &str,
    body: &Value,
    device: &AccountDevice,
) -> Result<Value> {
    let response = account_request(client, url, body, device)
        .send()
        .await
        .with_context(|| format!("光鸭账号请求失败：{url}"))?;
    execute_json(response).await
}

/// 取字段文本，空串返回 None（对齐 Kotlin `optString(...).takeIf { it.isNotBlank() }`）。
fn non_empty_text(value: &Value, key: &str) -> Option<String> {
    let text = text_of(value, key);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// 人机验证初始化结果：token 可能为空（部分场景服务端不要求）；url 非空表示需要网页验证（文档 §2.4）。
#[derive(Debug, Clone)]
struct CaptchaInit {
    token: Option<String>,
    url: Option<String>,
}

/// 初始化人机验证（文档 §2.4）：登录用 `action = POST:/v1/auth/signin`。
async fn init_captcha(
    client: &reqwest::Client,
    device: &AccountDevice,
    meta: &Value,
    action: &str,
) -> Result<CaptchaInit> {
    let body = json!({
        "client_id": CLIENT_ID,
        "action": action,
        "device_id": device.id,
        "captcha_token": "",
        "meta": meta,
    });
    let url = format!("{ACCOUNT_BASE}{CAPTCHA_INIT_PATH}");
    let json = account_post(client, &url, &body, device).await?;
    Ok(CaptchaInit {
        token: non_empty_text(&json, "captcha_token"),
        url: non_empty_text(&json, "url"),
    })
}

/// 内部信号：signin 返回 `captcha_required` / `captcha_invalid`，需重新初始化人机验证后重试。
///
/// Kotlin 用私有异常 `CaptchaException` 表达同一语义；Rust 无异常，用可 downcast 的
/// 错误标记在 [`sign_in`] 里识别并重试，其它错误原样上抛。
#[derive(Debug)]
struct CaptchaRequired;

impl std::fmt::Display for CaptchaRequired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("光鸭需要人机验证")
    }
}

impl std::error::Error for CaptchaRequired {}

/// `code` / `error` 命中 `captcha_required` / `captcha_invalid`（Kotlin `doSignIn` 同款判定）。
fn is_captcha_error(json: &Value) -> bool {
    let code = text_of(json, "code");
    let error = text_of(json, "error");
    matches!(code.as_str(), "captcha_required" | "captcha_invalid")
        || matches!(error.as_str(), "captcha_required" | "captcha_invalid")
}

/// 账号规范化（文档 §2.5）：11 位手机号 → `+86 xxx`；带 +86 前缀去空格；其余原样（trim）。
fn normalize_account(raw: &str) -> String {
    let account = raw.trim();
    if account.is_empty() {
        return String::new();
    }
    let digits: String = account
        .chars()
        .filter(|character| character.is_ascii_digit())
        .collect();
    if account.starts_with("+86") {
        return format!("+86 {}", digits.strip_prefix("86").unwrap_or(&digits));
    }
    if account.chars().count() == 11 && account.chars().all(|character| character.is_ascii_digit())
    {
        return format!("+86 {account}");
    }
    account.to_string()
}

/// 登录 meta：按账号形态区分手机号 / 邮箱 / 用户名（文档 §2.5，Kotlin `metaFor`）。
fn meta_for(account: &str) -> Value {
    if account.starts_with('+') {
        json!({ "phone_number": account })
    } else if account.contains('@') {
        json!({ "email": account })
    } else {
        json!({ "username": account })
    }
}

/// signin 失败文案映射（文档 §10，Kotlin `mapSigninError`）：业务码优先，其次服务端 msg。
fn map_signin_error(json: &Value, error: &str) -> String {
    let mut code = text_of(json, "code");
    if code.is_empty() {
        code = error.trim().to_string();
    }
    let server = server_msg(json);
    let mapped = match code.as_str() {
        "too_many_requests" => "光鸭登录尝试过于频繁，请稍后重试",
        "invalid_password"
        | "invalid_account_or_password"
        | "invalid_credentials"
        | "unauthenticated"
        | "user_not_found" => "光鸭账号或密码不正确，请检查后重试",
        "password_required" | "password_not_set" => "该光鸭账号尚未设置密码，请切换网页登录",
        "verification_required" | "verification_code_required" => {
            "光鸭需要短信验证，请切换网页登录继续"
        }
        _ => "",
    };
    if !mapped.is_empty() {
        return mapped.to_string();
    }
    if server.is_empty() {
        "光鸭登录失败，请检查账号密码，或切换网页登录".to_string()
    } else {
        server
    }
}

/// 令牌解析：字段可能在 `data` 节点、也可能在顶层，两套命名都兼容（Kotlin `parseTokens`）。
///
/// 只取 access_token：本模块对外约定 `cookie` 参数就是光鸭 access token，返回签名固定为 String；
/// refresh_token / expires_in 供上层刷新用，Rust 版未建模（见文件头「未移植」说明）。
fn parse_access_token(json: &Value) -> Result<String> {
    let data = data_of(json).unwrap_or(json);
    let access = first_non_blank(data, &["access_token", "accessToken"]);
    if access.is_empty() {
        bail!("光鸭登录失败，请检查账号密码，或切换网页登录");
    }
    Ok(access)
}

/// 执行一次密码登录（文档 §2.5）：captcha 令牌非空时带 `X-Captcha-Token` 头。
/// 业务判定需要人机验证时返回 [`CaptchaRequired`] 信号，由 [`sign_in`] 重新初始化并重试。
async fn do_sign_in(
    client: &reqwest::Client,
    username: &str,
    password: &str,
    captcha_token: Option<&str>,
    device: &AccountDevice,
) -> Result<String> {
    let body = json!({
        "client_id": CLIENT_ID,
        "username": username,
        "password": password,
    });
    let url = format!("{ACCOUNT_BASE}{SIGNIN_PATH}");
    let mut request = account_request(client, &url, &body, device);
    if let Some(token) = captcha_token.map(str::trim).filter(|token| !token.is_empty()) {
        request = request.header("X-Captcha-Token", token);
    }
    let response = request
        .send()
        .await
        .context("光鸭登录请求发送失败，请检查网络")?;
    let json = execute_json(response).await?;
    if is_captcha_error(&json) {
        return Err(anyhow::Error::new(CaptchaRequired));
    }
    if !is_success(&json) {
        let error = text_of(&json, "error");
        bail!("{}", map_signin_error(&json, &error));
    }
    parse_access_token(&json)
}

/// 光鸭账号密码登录（含人机验证重试），成功返回 access_token。
///
/// 流程（Kotlin `signIn`，文档 §2.4/§2.5）：账号规范化 → 按账号形态组 meta →
/// 初始化人机验证 → signin（带 captcha_token）→ 仅在 `captcha_required` / `captcha_invalid`
/// 时重新初始化并重试（首次之外最多 2 次）→ 返回 access_token。
///
/// 纯 HTTP 客户端无法执行网页人机验证：初始化只给 `url`、不给 `captcha_token` 时直接返回
/// 明确中文提示（Kotlin `signIn` 未校验 url，这里按「不能卡死在重试」补强）。
pub async fn sign_in(username: &str, password: &str) -> anyhow::Result<String> {
    let client = client()?;
    let device = login_device();
    let account = normalize_account(username);
    let meta = meta_for(&account);
    let mut captcha = init_captcha(&client, device, &meta, SIGNIN_CAPTCHA_ACTION).await?;
    // 初始化返回 url 表示必须走网页人机验证：应用内（纯 HTTP）无法完成，直接给可执行提示
    if captcha.url.is_some() && captcha.token.is_none() {
        bail!("光鸭需要人机验证，请稍后在官方网页登录");
    }
    let mut retries = 0usize;
    loop {
        match do_sign_in(
            &client,
            &account,
            password,
            captcha.token.as_deref(),
            device,
        )
        .await
        {
            Ok(token) => return Ok(token),
            Err(error) => {
                // 只有 captcha 类失败才重试；账号密码错误等直接上抛
                if error.downcast_ref::<CaptchaRequired>().is_none() {
                    return Err(error);
                }
                if retries >= SIGNIN_CAPTCHA_RETRIES {
                    bail!("光鸭安全验证未通过，请重试或切换网页登录");
                }
                retries += 1;
                captcha = init_captcha(&client, device, &meta, SIGNIN_CAPTCHA_ACTION).await?;
                if captcha.url.is_some() && captcha.token.is_none() {
                    bail!("光鸭需要人机验证，请稍后在官方网页登录");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plain_share() {
        let parsed = parse_share_url("https://www.guangyapan.com/s/abc123").unwrap();
        assert_eq!(parsed.pwd_id, "abc123");
        assert_eq!(parsed.passcode, "");
    }

    #[test]
    fn parse_share_with_pwd_and_charset() {
        // shareId 字符集 [A-Za-z0-9_-]，提取码来自 ?pwd=
        let parsed = parse_share_url("https://www.guangyapan.com/s/AbC-123_x?pwd=4567").unwrap();
        assert_eq!(parsed.pwd_id, "AbC-123_x");
        assert_eq!(parsed.passcode, "4567");
    }

    #[test]
    fn parse_share_trailing_slash_and_fragment() {
        let parsed = parse_share_url("https://www.guangyapan.com/s/abc123/#/list").unwrap();
        assert_eq!(parsed.pwd_id, "abc123");
        let parsed = parse_share_url("https://www.guangyapan.com/s/abc123#pwd=8888").unwrap();
        assert_eq!(parsed.pwd_id, "abc123");
        assert_eq!(parsed.passcode, "8888");
    }

    #[test]
    fn parse_share_from_share_text() {
        // 整段分享文案：链接 + 「提取码：xxxx」（对齐 Kotlin ShareLinkParser）
        let parsed =
            parse_share_url("看看这个 https://www.guangyapan.com/s/xyz789 提取码：8888").unwrap();
        assert_eq!(parsed.pwd_id, "xyz789");
        assert_eq!(parsed.passcode, "8888");
    }

    #[test]
    fn parse_rejects_non_guangya() {
        assert!(parse_share_url("https://pan.quark.cn/s/abc123").is_err());
        assert!(parse_share_url("https://www.guangyapan.com/not-a-share").is_err());
        assert!(parse_share_url("https://evilguangyapan.com/s/abc123").is_err());
    }

    #[test]
    fn normalize_account_forms() {
        // 11 位手机号补 +86；已带 +86 的去空格重排；其余原样（仅 trim）
        assert_eq!(normalize_account(" 13800138000 "), "+86 13800138000");
        assert_eq!(normalize_account("+86 138 0013 8000"), "+86 13800138000");
        assert_eq!(normalize_account("1380013800"), "1380013800");
        assert_eq!(normalize_account("user@example.com"), "user@example.com");
        assert_eq!(normalize_account(""), "");
    }

    #[test]
    fn meta_for_switches_by_account_shape() {
        assert_eq!(meta_for("+86 13800138000")["phone_number"], "+86 13800138000");
        assert_eq!(meta_for("user@example.com")["email"], "user@example.com");
        assert_eq!(meta_for("someone")["username"], "someone");
    }

    #[test]
    fn device_id_from_sign_takes_32_chars_after_dot() {
        let id = "0123456789abcdef0123456789abcdef";
        let sign = format!("wdi10.{id}fedcba9876543210fedcba9876543210");
        assert_eq!(device_id_from_sign(&sign, "fallback"), id);
        assert_eq!(device_id_from_sign("nodot", "fallback"), "fallback");
        assert_eq!(device_id_from_sign("wdi10.short", "fallback"), "fallback");
    }

    #[test]
    fn map_signin_error_messages() {
        assert_eq!(
            map_signin_error(&json!({ "code": "invalid_password" }), ""),
            "光鸭账号或密码不正确，请检查后重试"
        );
        assert_eq!(
            map_signin_error(&json!({ "msg": "服务端提示" }), ""),
            "服务端提示"
        );
        assert_eq!(
            map_signin_error(&json!({}), ""),
            "光鸭登录失败，请检查账号密码，或切换网页登录"
        );
    }

    #[test]
    fn parse_access_token_nested_and_top_level() {
        assert_eq!(
            parse_access_token(&json!({ "data": { "access_token": "tok-1" } })).unwrap(),
            "tok-1"
        );
        assert_eq!(
            parse_access_token(&json!({ "accessToken": "tok-2" })).unwrap(),
            "tok-2"
        );
        assert!(parse_access_token(&json!({ "success": true })).is_err());
    }

}
