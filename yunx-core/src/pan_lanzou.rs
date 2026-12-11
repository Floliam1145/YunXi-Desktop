//! 蓝奏云：分享页 HTML 解析 + 个人盘 doupload 系列（与 Kotlin 版 LanzouApi 对齐）。
//!
//! 来源：YunX-Desktop `core/src/main/kotlin/com/yunx/app/data/network/LanzouApi.kt`
//! 与 `LanzouConstants.kt`（YunX 云析，AGPL-3.0）。蓝奏是 **HTML 页面解析型** API，没有统一的
//! JSON 分享接口：
//! - 匿名分享：分享页 HTML → 同源 iframe（新版模板是 `/fn?...`）→ `ajaxfiles.php` / `ajaxm.php` /
//!   `ajaxfile.php` 取下载参数 → 下载节点 HEAD 探测直链 →（节点风控时）「验证并下载」ajax.php
//!   → 最终 CDN 直链；
//! - 个人盘：Cookie（ylogin + phpdisk_info）→ `mydisk.php` 取 uid/vei → `doupload.php` 系列 task。
//! - 下载节点 / CDN 会**强制** gzip 响应（连 `Accept-Encoding: identity` 都不理会），依赖白名单里
//!   没有 gzip 类 crate，所以文件内置一个最小 gzip/DEFLATE 解码器（stored + 固定/动态 Huffman）。
//!
//! 移植约定：
//! - 不引入 regex crate（依赖白名单限制）：Kotlin 里的所有正则都用标准库字符串扫描（`find` /
//!   `char` 判断）等价实现，语义逐条对齐；`acw_sc__v2` 的置换 + 异或算法原样移植（测试里用真实
//!   挑战页 JS 跑出的向量做了断言）。
//! - `ShareToken.stoken` 在蓝奏没有服务端 token 概念，这里承载「分享页解析结果」（页面地址、
//!   origin、是否文件夹、是否需要提取码、folder 分页参数等）的 JSON，供 `list_share_with_token` /
//!   `share_download_link` 复用，避免重复拉分享页；解码失败会回退重新拉页面。
//! - 蓝奏分享页有两代模板（旧模板 `var lx/fid/t/k`、新模板变量名随机 + `/fn` iframe +
//!   `ajaxfiles.php`），两者都支持；文件夹分享的 `pdir_fid` 传子目录 fid 时会重新解析该成员分享页。
//! - 蓝奏分享不支持「程序内转存」：`save_share` / `wait_save_task` 直接返回「不支持」，
//!   与 Kotlin 版 `LanzouResolveRepository` 的 UnsupportedOperationException 一致。

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use reqwest::header::{
    CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, LOCATION, SET_COOKIE,
};

// ---------- 常量（LanzouConstants.kt） ----------

const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 分享页主域。蓝奏各域名族（lanzoui / lanzoux / lanzouj / lanzoup / lanzouk / lanzn ...）共享
/// 同一套后端，实测 `https://pan.lanzoui.com/<shareId>` 可以解析其它域名族链接里的分享码，
/// 因此这里只按 shareId 重建分享页地址（`ShareRef` 只有 pwd_id/passcode 两个字段）。
const DEFAULT_SHARE_HOST: &str = "https://pan.lanzoui.com";

/// 个人盘登录入口（文档 §1.2）
const MYDISK_URL: &str = "https://pc.woozooo.com/mydisk.php";
const MYDISK_FILES_URL: &str = "https://pc.woozooo.com/mydisk.php?item=files&action=index";
const DOUPLOAD_URL: &str = "https://pc.woozooo.com/doupload.php";
const ORIGIN: &str = "https://pc.woozooo.com";

/// 个人盘根目录 folder_id
const ROOT_FOLDER_ID: &str = "-1";

/// 分页上限（文档 §B3/§B4）
const MAX_FILE_PAGES: usize = 1000;
const MAX_FOLDER_PAGES: usize = 500;

/// 下载节点注入的 Cookie（文档 §A4）
const DOWN_IP_COOKIE: &str = "down_ip=1";

/// 文件夹 id 前缀 d: / 文件 id 前缀 f:
const FOLDER_PREFIX: &str = "d:";
const FILE_PREFIX: &str = "f:";

/// `acw_sc__v2` 人机校验：页面给 40 位十六进制 arg1，按固定位置重排后与掩码逐字节异或。
/// 下面两张表与 Kotlin 版逐字符一致（测试向量见文件末尾）。
const ACW_POS: [usize; 40] = [
    15, 35, 29, 24, 33, 16, 1, 38, 10, 9, 19, 31, 40, 27, 22, 23, 25, 13, 6, 11, 39, 18, 20, 8,
    14, 21, 32, 26, 2, 30, 7, 4, 17, 5, 3, 28, 34, 37, 12, 36,
];
const ACW_MASK: &str = "3000176000856006061501533003690027800375";

// ---------- 公开数据结构（与 quark.rs / pan_uc.rs 保持同名同风格） ----------

/// 分享链接解析结果。蓝奏只有「分享码 + 提取码」两个概念。
#[derive(Debug, Clone)]
pub struct ShareRef {
    pub pwd_id: String,
    pub passcode: String,
}

/// 分享会话令牌。蓝奏没有服务端 token，`stoken` 内部承载分享页解析结果（JSON）。
#[derive(Debug, Clone)]
pub struct ShareToken {
    pub stoken: String,
    pub title: String,
    pub first_fid: String,
}

/// 文件/目录项。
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

// ---------- 内部数据结构 ----------

/// 文件夹分享的分页参数。
///
/// 蓝奏文件夹分享有两代模板：
/// - 旧模板：页面直接给 `var lx/fid/t/k`，接口固定为 `/filemoreajax.php`；
/// - 新模板（2026 实测）：变量名随机（`ibavrx` 等），但 ajax 的 `data` 对象仍带
///   `lx/fid/uid/puid/rep/t/k/up/ls`，接口地址是 `/filemoreajax.php?file=N`。
///
/// 两种都归一到「接口地址 + 固定字段表」，分页时再补 pwd/pg。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FolderParams {
    /// 完整的 filemoreajax 接口地址（新模板带 `?file=N`；旧模板为空则用 origin + /filemoreajax.php）
    #[serde(default)]
    endpoint: String,
    /// 页面给出的固定表单字段（不含 pwd/pg）
    #[serde(default)]
    fields: Vec<(String, String)>,
}

/// 分享页解析结果（LanzouSharePage，去掉未使用的 html/iframeUrl 字段）。
#[derive(Debug, Clone)]
struct LanzouSharePage {
    share_url: String,
    base_url: String,
    title: String,
    is_folder: bool,
    needs_pwd: bool,
    file_id: String,
    folder: Option<FolderParams>,
    single_file: Option<ShareFile>,
}

/// `stoken` 的序列化形态（字段名压短，保持 token 紧凑；全为内部约定）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PageToken {
    /// 分享页最终地址（跟随跳转后）
    u: String,
    /// 站点 origin
    o: String,
    /// 标题
    t: String,
    /// 是否文件夹分享
    f: bool,
    /// 是否需要提取码
    p: bool,
    /// 单文件分享的展示大小（文件夹分享为 0）
    #[serde(default)]
    ss: u64,
    /// 单文件分享的 fid（文件夹分享为空）
    #[serde(default)]
    sf: String,
    /// 文件 id（页面里 ajaxm/ajaxfile/ajaxfiles 的 file=N）
    #[serde(default)]
    d: String,
    /// 文件夹分页接口地址
    #[serde(default)]
    fe: String,
    /// 文件夹分页固定字段
    #[serde(default)]
    ff: Vec<(String, String)>,
}

// ---------- Web 会话：HTTP 客户端 + 按 host 的 Cookie 罐 ----------

/// 蓝奏可能返回 acw_sc__v2 的 JS 校验页（并下发 acw_tc / down_ip 等 Cookie）：
/// 按 host 记录 Cookie，遇到校验页时本地计算 Cookie 并重放一次（算法见 `acw_sc_v2`）。
struct Web {
    /// 跟随跳转（普通页面 / GET；对应 Kotlin 的 client）
    client: reqwest::Client,
    /// 不跟随跳转（HEAD 探测、取参数 POST；对应 Kotlin 的 noRedirect）
    raw: reqwest::Client,
    jar: Mutex<HashMap<String, HashMap<String, String>>>,
}

impl Web {
    fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(45))
            .user_agent(WEB_UA)
            .build()
            .context("初始化 HTTP 客户端失败")?;
        let raw = reqwest::Client::builder()
            .timeout(Duration::from_secs(45))
            .user_agent(WEB_UA)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("初始化 HTTP 客户端失败")?;
        Ok(Self {
            client,
            raw,
            jar: Mutex::new(HashMap::new()),
        })
    }

    fn set_cookie(&self, host: &str, name: &str, value: &str) {
        if host.is_empty() || name.is_empty() {
            return;
        }
        if let Ok(mut jar) = self.jar.lock() {
            jar.entry(host.to_string())
                .or_default()
                .insert(name.to_string(), value.to_string());
        }
    }

    /// 把响应里的 Set-Cookie 收进罐（acw_tc / cdn_sec_tc 等 CDN 会话 Cookie 对下载节点校验有用）。
    fn store_set_cookies(&self, resp: &reqwest::Response) {
        let host = resp
            .url()
            .host_str()
            .map(|h| h.to_ascii_lowercase())
            .unwrap_or_default();
        if host.is_empty() {
            return;
        }
        let mut pairs: Vec<(String, String)> = Vec::new();
        for value in resp.headers().get_all(SET_COOKIE).iter() {
            if let Ok(raw) = value.to_str() {
                let head = raw.split(';').next().unwrap_or("").trim();
                if let Some((k, v)) = head.split_once('=') {
                    let name = k.trim();
                    if !name.is_empty() {
                        pairs.push((name.to_string(), v.trim().to_string()));
                    }
                }
            }
        }
        if pairs.is_empty() {
            return;
        }
        if let Ok(mut jar) = self.jar.lock() {
            let entry = jar.entry(host).or_default();
            for (k, v) in pairs {
                entry.insert(k, v);
            }
        }
    }

    /// 按 host 合并 Cookie 罐与调用方追加的 Cookie 串（如 down_ip=1）。
    fn merged_cookie(&self, host: &str, extra: Option<&str>) -> String {
        let mut merged: HashMap<String, String> = HashMap::new();
        if let Ok(jar) = self.jar.lock() {
            if let Some(cookies) = jar.get(host) {
                for (k, v) in cookies {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
        if let Some(extra) = extra {
            for part in extra.split(';') {
                let part = part.trim();
                if let Some((k, v)) = part.split_once('=') {
                    merged.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
        let mut out: Vec<String> = merged
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        out.sort();
        out.join("; ")
    }
}

// ---------- URL / 表单小工具 ----------

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn origin_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    Some(format!("{}://{}", parsed.scheme(), host))
}

/// 蓝奏域名族：`lanzou*`、`lan[zs]o[ux]`、`lanzn`，后缀 com/net/org/cn。
/// ★ lanzn 是 2026-10 起在用的新域名族（与 Kotlin `LanzouConstants.HOST_REGEX` 保持一致）。
/// 注意必须整段匹配主域 label，不能只 `contains("lanzou")`，否则 `www.ilanzou.com`（蓝奏优享版）
/// 会被误判成蓝奏云。
fn is_lanzou_host(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let tld = labels[labels.len() - 1];
    if !matches!(tld, "com" | "net" | "org" | "cn") {
        return false;
    }
    let label = labels[labels.len() - 2];
    if label == "lanzn" {
        return true;
    }
    if let Some(rest) = label.strip_prefix("lanzou") {
        return rest.is_empty()
            || (rest.len() == 1 && rest.as_bytes()[0].is_ascii_alphabetic());
    }
    // lan[zs]o[ux] 里除 lanzou 之外的三个：lansou / lansox / lanzox
    matches!(label, "lansou" | "lansox" | "lanzox")
}

/// 相对地址合并：补全 `//host`、`/path`、`?query`、`./`、`../`（与 Kotlin absolutize 一致，
/// 非 http(s) 的相对地址按「站点根」解析）。
fn absolutize(base: &str, target: &str) -> String {
    if target.starts_with("http://") || target.starts_with("https://") {
        return target.to_string();
    }
    let parsed = match reqwest::Url::parse(base) {
        Ok(parsed) => parsed,
        Err(_) => return target.to_string(),
    };
    let scheme = parsed.scheme();
    let host = match parsed.host_str() {
        Some(host) => host,
        None => return target.to_string(),
    };
    if let Some(rest) = target.strip_prefix("//") {
        return format!("{scheme}://{rest}");
    }
    if target.starts_with('/') {
        return format!("{scheme}://{host}{target}");
    }
    if target.starts_with('?') {
        return format!("{scheme}://{host}{}{target}", parsed.path());
    }
    let root = format!("{scheme}://{host}/");
    match reqwest::Url::parse(&root).and_then(|u| u.join(target)) {
        Ok(url) => url.to_string(),
        Err(_) => format!("{root}{target}"),
    }
}

/// application/x-www-form-urlencoded 表单体（字段顺序保留，与 Kotlin FormBody 一致）。
fn form_body(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn is_url_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c)
}

// ---------- JSON 取值小工具（对齐 JSONObject.optXxx 的宽松转换） ----------

fn opt_i64(value: &Value, key: &str, default: i64) -> i64 {
    match value.get(key) {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(default),
        Some(Value::Bool(b)) => *b as i64,
        _ => default,
    }
}

fn as_i64(value: &Value, key: &str) -> i64 {
    opt_i64(value, key, 0)
}

/// 对齐 `JSONObject.optString`：字符串原样返回，数字/布尔转文本，其余返回空串。
fn as_text(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn first_non_blank(values: &[&str]) -> String {
    values
        .iter()
        .map(|v| v.trim())
        .find(|v| !v.is_empty())
        .unwrap_or("")
        .to_string()
}

// ---------- HTML 解析（替代 Kotlin 里的正则，不引入 regex crate） ----------

fn find_between<'a>(haystack: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let index = haystack.find(start)?;
    let rest = haystack.get(index + start.len()..)?;
    let end_index = rest.find(end)?;
    rest.get(..end_index)
}

/// 解析一个 HTML 标签里的属性表（属性名统一小写；引号可单可双）。
fn tag_attrs(tag: &str) -> Vec<(String, String)> {
    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut chars = tag.chars().peekable();
    // 跳过标签名
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            break;
        }
        chars.next();
    }
    loop {
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || c == '/' {
                chars.next();
            } else {
                break;
            }
        }
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || c == '=' || c == '>' {
                break;
            }
            key.push(c);
            chars.next();
        }
        if key.is_empty() {
            match chars.peek() {
                Some(_) => {
                    chars.next();
                    continue;
                }
                None => break,
            }
        }
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                chars.next();
            } else {
                break;
            }
        }
        let mut value = String::new();
        if let Some(&c) = chars.peek() {
            if c == '=' {
                chars.next();
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() {
                        chars.next();
                    } else {
                        break;
                    }
                }
                if let Some(&quote) = chars.peek() {
                    if quote == '\'' || quote == '"' {
                        chars.next();
                        for c in chars.by_ref() {
                            if c == quote {
                                break;
                            }
                            value.push(c);
                        }
                    } else {
                        while let Some(&c) = chars.peek() {
                            if c.is_whitespace() || c == '>' {
                                break;
                            }
                            value.push(c);
                            chars.next();
                        }
                    }
                }
            }
        }
        attrs.push((key.to_ascii_lowercase(), value));
    }
    attrs
}

/// 读取 `<input name=.. value=..>` 的 value（属性顺序无关，与 Kotlin inputValue 覆盖两种顺序一致）。
fn input_value(html: &str, name: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(rel) = html[from..].find("<input") {
        let pos = from + rel;
        let tag_end = html[pos..]
            .find('>')
            .map(|e| pos + e + 1)
            .unwrap_or(html.len());
        let attrs = tag_attrs(&html[pos..tag_end]);
        let mut input_name: Option<&str> = None;
        let mut value: Option<String> = None;
        for (key, attr_value) in &attrs {
            if key == "name" {
                input_name = Some(attr_value);
            } else if key == "value" {
                value = Some(attr_value.clone());
            }
        }
        if let (Some(n), Some(v)) = (input_name, value) {
            if n == name {
                return Some(v);
            }
        }
        from = tag_end.max(pos + 1);
    }
    None
}

/// 取分享页里的 iframe src（新版模板 `<iframe ... src="/fn?...">`）。
fn find_iframe_src(html: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(rel) = html[from..].find("<iframe") {
        let pos = from + rel;
        let tag_end = html[pos..]
            .find('>')
            .map(|e| pos + e + 1)
            .unwrap_or(html.len());
        for (key, value) in tag_attrs(&html[pos..tag_end]) {
            if key == "src" && !value.is_empty() {
                return Some(value);
            }
        }
        from = tag_end.max(pos + 1);
    }
    None
}

/// 读取 JS 变量赋值（等价 Kotlin `jsVar`：`var x = '...'` / `x = "..."`，只认引号字符串）。
fn js_var(html: &str, name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let mut from = 0usize;
    while let Some(rel) = html[from..].find(name) {
        let pos = from + rel;
        let boundary_ok = match html.get(..pos).and_then(|s| s.chars().next_back()) {
            Some(c) => !(c.is_ascii_alphanumeric() || c == '_' || c == '$'),
            None => true,
        };
        if boundary_ok {
            if let Some(value) = js_quoted_assignment(html, pos + name.len()) {
                return Some(value);
            }
        }
        from = pos + name.len();
    }
    None
}

fn js_quoted_assignment(html: &str, start: usize) -> Option<String> {
    let rest = html.get(start..)?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=')?;
    let rest = rest.trim_start();
    let quote = rest.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let body = &rest[quote.len_utf8()..];
    let end = body.find(quote)?;
    Some(body[..end].to_string())
}

/// 读取未加引号的 JS 变量值（等价 Kotlin `jsVarRaw`，如 `var fid = 175599606;`）。
fn js_var_raw(html: &str, name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let mut from = 0usize;
    while let Some(rel) = html[from..].find(name) {
        let pos = from + rel;
        let boundary_ok = match html.get(..pos).and_then(|s| s.chars().next_back()) {
            Some(c) => !(c.is_ascii_alphanumeric() || c == '_' || c == '$'),
            None => true,
        };
        if boundary_ok {
            let rest = &html[pos + name.len()..];
            let rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix('=') {
                let raw: String = after
                    .trim_start()
                    .chars()
                    .take_while(|&c| c != ';' && c != ',' && c != '\n' && c != '\r')
                    .collect();
                let raw = raw.trim().trim_matches('\'').trim_matches('"').trim();
                if !raw.is_empty() {
                    return Some(raw.to_string());
                }
            }
        }
        from = pos + name.len();
    }
    None
}

/// 解析 `data : { ... }` 形式的 JS 对象字面量（新版蓝奏把下载参数放在 data 对象里）。
/// 返回每个对象的属性表；调用方按出现顺序取最后一个匹配项（页面里常有注释掉的诱饵对象）。
fn data_objects(html: &str) -> Vec<HashMap<String, String>> {
    let mut objects: Vec<HashMap<String, String>> = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = html[from..].find("data") {
        let pos = from + rel;
        let boundary_ok = match html.get(..pos).and_then(|s| s.chars().next_back()) {
            Some(c) => !(c.is_ascii_alphanumeric() || c == '_' || c == '$'),
            None => true,
        };
        if boundary_ok {
            let after = html[pos + "data".len()..].trim_start();
            if let Some(after_colon) = after.strip_prefix(':') {
                let after_colon = after_colon.trim_start();
                if let Some(body) = after_colon.strip_prefix('{') {
                    if let Some(end) = body.find('}') {
                        let snippet = &body[..end];
                        // 与 Kotlin 的 `[^{}]*` 一致：含嵌套花括号的 data 对象不参与匹配
                        if !snippet.contains('{') {
                            objects.push(js_properties(snippet, html));
                        }
                    }
                }
            }
        }
        from = pos + "data".len();
    }
    objects
}

/// 解析 JS 对象字面量属性：键可带引号；值是引号字符串、数字，或同一页面里的 var 变量名。
fn js_properties(source: &str, page: &str) -> HashMap<String, String> {
    let chars: Vec<char> = source.chars().collect();
    let mut out: HashMap<String, String> = HashMap::new();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len()
            && (chars[i].is_whitespace()
                || chars[i] == ','
                || chars[i] == '{'
                || chars[i] == '}')
        {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        // 键
        let (key, mut j) = if chars[i] == '\'' || chars[i] == '"' {
            let quote = chars[i];
            let mut j = i + 1;
            let start = j;
            while j < chars.len() && chars[j] != quote {
                j += 1;
            }
            let key: String = chars[start..j.min(chars.len())].iter().collect();
            (key, (j + 1).min(chars.len()))
        } else if chars[i].is_ascii_alphabetic() || chars[i] == '_' {
            let start = i;
            let mut j = i;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            (chars[start..j].iter().collect::<String>(), j)
        } else {
            i += 1;
            continue;
        };
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        if j >= chars.len() || chars[j] != ':' {
            i = j.max(i + 1);
            continue;
        }
        j += 1;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        if j >= chars.len() {
            break;
        }
        // 值
        let (value, next) = if chars[j] == '\'' || chars[j] == '"' {
            let quote = chars[j];
            let start = j + 1;
            let mut k = start;
            while k < chars.len() {
                if chars[k] == '\\' {
                    k += 2;
                    continue;
                }
                if chars[k] == quote {
                    break;
                }
                k += 1;
            }
            let end = k.min(chars.len());
            (
                Some(chars[start..end.min(chars.len())].iter().collect::<String>()),
                (end + 1).min(chars.len()),
            )
        } else if chars[j].is_ascii_digit() {
            let start = j;
            let mut k = j;
            while k < chars.len() && chars[k].is_ascii_digit() {
                k += 1;
            }
            (Some(chars[start..k].iter().collect::<String>()), k)
        } else if chars[j].is_ascii_alphabetic() || chars[j] == '_' {
            let start = j;
            let mut k = j;
            while k < chars.len() && (chars[k].is_ascii_alphanumeric() || chars[k] == '_') {
                k += 1;
            }
            let ident: String = chars[start..k].iter().collect();
            // 变量引用：到同一页面的 var 定义里找（`sign: sign` 这种赋值）
            (js_var(page, &ident), k)
        } else {
            (None, j + 1)
        };
        if let Some(v) = value {
            out.insert(key, v);
        }
        i = next.max(i + 1);
    }
    out
}

/// 扫描 `key : 'value'`（key 可带引号）并返回第一个满足 predicate 的值。
fn find_quoted_after_key_matching(
    html: &str,
    key: &str,
    predicate: impl Fn(&str) -> bool,
) -> Option<String> {
    let mut from = 0usize;
    while let Some(rel) = html[from..].find(key) {
        let pos = from + rel;
        let boundary_ok = match html.get(..pos).and_then(|s| s.chars().next_back()) {
            Some(c) => !(c.is_ascii_alphanumeric() || c == '_' || c == '$'),
            None => true,
        };
        if boundary_ok {
            let mut rest = &html[pos + key.len()..];
            rest = rest.trim_start();
            if rest.starts_with('\'') || rest.starts_with('"') {
                rest = &rest[1..];
                rest = rest.trim_start();
            }
            if let Some(after) = rest.strip_prefix(':') {
                let after = after.trim_start();
                let mut chars = after.chars();
                if let Some(quote) = chars.next() {
                    if quote == '\'' || quote == '"' {
                        let body = &after[quote.len_utf8()..];
                        if let Some(end) = body.find(quote) {
                            let value = &body[..end];
                            if predicate(value) {
                                return Some(value.to_string());
                            }
                        }
                    }
                }
            }
        }
        from = pos + key.len();
    }
    None
}

/// 在页面里找包含指定片段的绝对地址（用于兜底的 `https://.../ajaxm.php?file=N`）。
fn find_absolute_url_containing(html: &str, needle: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(rel) = html[from..].find(needle) {
        let pos = from + rel;
        let prefix = &html[..pos];
        let https = prefix.rfind("https://");
        let http = prefix.rfind("http://");
        let start = match (https, http) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let Some(start) = start {
            let tail = &html[start..];
            let end = tail.find(|c: char| !is_url_char(c)).unwrap_or(tail.len());
            return Some(tail[..end].to_string());
        }
        from = pos + needle.len();
    }
    None
}

fn digits_after(haystack: &str, needle: &str) -> Option<String> {
    let index = haystack.find(needle)?;
    let rest = &haystack[index + needle.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

/// 页面里的下载文件 id：ajaxm/ajaxfile/ajaxfiles 的 file=N，其次 input name=file，最后裸 file=N。
fn find_file_id(html: &str) -> Option<String> {
    for needle in [
        "ajaxm.php?file=",
        "ajaxfile.php?file=",
        "ajaxfiles.php?file=",
    ] {
        if let Some(digits) = digits_after(html, needle) {
            return Some(digits);
        }
    }
    if let Some(value) = input_value(html, "file") {
        if !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()) {
            return Some(value);
        }
    }
    // 新版模板的根页面用未加引号的 `var fid = 175599606;` 标注文件 id
    if let Some(raw) = js_var_raw(html, "fid") {
        if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
            return Some(raw);
        }
    }
    digits_after(html, "file=")
}

fn extract_title(html: &str) -> String {
    if let Some(title) = find_between(html, "<title>", "</title>") {
        let clean = title.replace(" - 蓝奏云", "").replace("蓝奏云", "");
        let clean = clean.trim();
        if !clean.is_empty() && !clean.contains("密码") {
            return clean.to_string();
        }
    }
    for pattern in ["class=\"n\">", "class='n'>"] {
        if let Some(title) = find_between(html, pattern, "<") {
            let title = title.trim();
            if !title.is_empty() {
                return title.to_string();
            }
        }
    }
    js_var(html, "filename").unwrap_or_default()
}

/// 展示大小（`1.5 M` / `100 K` / 纯字节）→ 字节数，与 Kotlin parseDisplaySize 一致。
fn parse_display_size(text: &str) -> u64 {
    let mut number = String::new();
    let mut unit = '\0';
    for c in text.chars() {
        if c.is_ascii_digit() || (c == '.' && !number.contains('.')) {
            number.push(c);
        } else if !number.is_empty() {
            // Kotlin 正则在数字与单位之间允许空白：`([\d.]+)\s*([KMGT]?)`
            if c.is_whitespace() {
                continue;
            }
            if "KMGTkmgt".contains(c) {
                unit = c.to_ascii_uppercase();
            }
            break;
        }
    }
    if number.is_empty() {
        return 0;
    }
    let number = if number.starts_with('.') {
        format!("0{number}")
    } else {
        number
    };
    let value = match number.parse::<f64>() {
        Ok(value) => value,
        Err(_) => return 0,
    };
    let factor: f64 = match unit {
        'K' => 1024.0,
        'M' => 1024.0 * 1024.0,
        'G' => 1024.0 * 1024.0 * 1024.0,
        'T' => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => 1.0,
    };
    (value * factor) as u64
}

/// 从分享页 HTML 的「文件大小：68.9 M」里读展示大小。
fn extract_display_size(html: &str) -> u64 {
    let marker = if html.contains("文件大小") {
        "文件大小"
    } else {
        "大小"
    };
    let Some(pos) = html.find(marker) else {
        return 0;
    };
    let rest = &html[pos + marker.len()..];
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ':' || c == '：');
    let number: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if number.is_empty() {
        return 0;
    }
    let after = rest[number.len()..].trim_start();
    let unit: String = after
        .chars()
        .next()
        .filter(|c| "KMGTkmgt".contains(*c))
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_default();
    parse_display_size(&format!("{number} {unit}"))
}

/// 分享码：路径最后一个非空 segment（Kotlin `uri.path.trim('/').substringAfterLast('/')`）。
fn share_id_of(url: &str) -> String {
    let path = match reqwest::Url::parse(url) {
        Ok(parsed) => parsed.path().to_string(),
        Err(_) => return String::new(),
    };
    let trimmed = path.trim_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if last.is_empty() {
        trimmed.to_string()
    } else {
        last.to_string()
    }
}

/// 从粘贴文本里截出 URL（允许前后有中文说明文字 / 标点）。
fn extract_url(input: &str) -> String {
    let text = input.trim();
    let start = text
        .find("https://")
        .or_else(|| text.find("http://"))
        .unwrap_or(0);
    let rest = &text[start..];
    let end = rest
        .find(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '，' | '。'
                        | '；'
                        | '、'
                        | '（'
                        | '）'
                        | '('
                        | ')'
                        | '"'
                        | '\''
                        | '<'
                        | '>'
                )
        })
        .unwrap_or(rest.len());
    rest[..end]
        .trim_end_matches(|c: char| {
            matches!(
                c,
                '。' | '，' | ',' | '；' | ';' | ')' | ']' | '}' | '"' | '\''
            )
        })
        .to_string()
}

/// 从整段文案里读提取码（「提取码：abcd」/「访问码 abcd」/「密码:abcd」）。
fn pwd_from_text(text: &str) -> Option<String> {
    for keyword in ["提取码", "访问码", "密码"] {
        if let Some(pos) = text.find(keyword) {
            let rest = &text[pos + keyword.len()..];
            let rest = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || c == ':' || c == '：' || c == '=' || c == '＝'
            });
            let value: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

// ---------- gzip 解压（下载节点/CDN 会强制 gzip 响应） ----------
//
// 依赖白名单里没有 gzip 类 crate，而蓝奏下载节点的 HTML（acw_sc__v2 挑战页、「验证并下载」页）
// 会**无条件**返回 Content-Encoding: gzip（连 Accept-Encoding: identity 都不理会）。Kotlin 版用
// OkHttp 的透明解压，Rust 侧只带 reqwest 默认特性不会解压，所以这里内置一个最小 gzip/DEFLATE
// 解码器（RFC1952 + RFC1951，覆盖 stored / 固定 Huffman / 动态 Huffman 三种块）。

/// 响应体 → 文本：按 Content-Encoding（或 gzip 魔数）解压后按 UTF-8 有损解码。
async fn response_text(response: reqwest::Response) -> String {
    let content_encoding = header_value(&response, CONTENT_ENCODING).to_ascii_lowercase();
    let bytes = response.bytes().await.unwrap_or_default().to_vec();
    let decompressed = decode_gzip_if_needed(bytes, &content_encoding);
    String::from_utf8_lossy(&decompressed).into_owned()
}

fn decode_gzip_if_needed(bytes: Vec<u8>, content_encoding: &str) -> Vec<u8> {
    let looks_gzip = bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b;
    if content_encoding.contains("gzip") || looks_gzip {
        if let Ok(out) = gunzip(&bytes) {
            return out;
        }
    }
    bytes
}

fn gunzip(data: &[u8]) -> std::result::Result<Vec<u8>, String> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b {
        return Err("不是 gzip 数据".to_string());
    }
    if data[2] != 8 {
        return Err("gzip 压缩方法不是 deflate".to_string());
    }
    let flags = data[3];
    let mut pos = 10usize;
    if flags & 0x04 != 0 {
        // FEXTRA
        if pos + 2 > data.len() {
            return Err("gzip 头不完整".to_string());
        }
        let extra_len = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2 + extra_len;
    }
    if flags & 0x08 != 0 {
        // FNAME
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if flags & 0x10 != 0 {
        // FCOMMENT
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if flags & 0x02 != 0 {
        // FHCRC
        pos += 2;
    }
    if pos > data.len() {
        return Err("gzip 头不完整".to_string());
    }
    inflate(&data[pos..])
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_count: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    /// 小端序读 n 位（DEFLATE 的位序：低位先出）。
    fn bits(&mut self, n: u32) -> std::result::Result<u32, String> {
        while self.bit_count < n {
            if self.pos >= self.data.len() {
                return Err("deflate 数据提前结束".to_string());
            }
            self.bit_buf |= (self.data[self.pos] as u32) << self.bit_count;
            self.pos += 1;
            self.bit_count += 8;
        }
        let value = if n >= 32 {
            self.bit_buf
        } else {
            self.bit_buf & ((1u32 << n) - 1)
        };
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(value)
    }

    fn align_to_byte(&mut self) {
        let rem = self.bit_count % 8;
        let _ = self.bits(rem);
    }
}

/// 规范 Huffman 树（按 RFC1951 的码长表构建；解码用 zlib puff 的逐位算法）。
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> std::result::Result<Self, String> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len > 15 {
                return Err("Huffman 码长非法".to_string());
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut offsets = [0u16; 17];
        for len in 1..=15 {
            offsets[len + 1] = offsets[len] + counts[len];
        }
        let mut symbols = vec![0u16; offsets[16] as usize];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let slot = offsets[len as usize] as usize;
                if slot >= symbols.len() {
                    return Err("Huffman 表越界".to_string());
                }
                symbols[slot] = symbol as u16;
                offsets[len as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader) -> std::result::Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=15usize {
            code |= reader.bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                let slot = (index + (code - first)) as usize;
                return self
                    .symbols
                    .get(slot)
                    .copied()
                    .ok_or_else(|| "Huffman 符号越界".to_string());
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("Huffman 解码失败".to_string())
    }
}

fn fixed_literal_huffman() -> &'static Huffman {
    static TREE: OnceLock<Huffman> = OnceLock::new();
    TREE.get_or_init(|| {
        let mut lengths = vec![0u8; 288];
        for (symbol, slot) in lengths.iter_mut().enumerate() {
            *slot = match symbol {
                0..=143 => 8,
                144..=255 => 9,
                256..=279 => 7,
                _ => 8,
            };
        }
        Huffman::new(&lengths).expect("固定 Huffman 表")
    })
}

fn fixed_distance_huffman() -> &'static Huffman {
    static TREE: OnceLock<Huffman> = OnceLock::new();
    TREE.get_or_init(|| Huffman::new(&[5u8; 32]).expect("固定距离 Huffman 表"))
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DISTANCE_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DISTANCE_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn inflate(data: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let mut reader = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = reader.bits(1)?;
        let block_type = reader.bits(2)?;
        match block_type {
            0 => {
                // stored：不是位对齐，而是字节对齐
                reader.align_to_byte();
                let len = reader.bits(16)? as usize;
                let nlen = reader.bits(16)? as usize;
                if len != (!nlen & 0xffff) {
                    return Err("stored 块长度校验失败".to_string());
                }
                for _ in 0..len {
                    out.push(reader.bits(8)? as u8);
                }
            }
            1 => inflate_codes(
                &mut reader,
                &mut out,
                fixed_literal_huffman(),
                fixed_distance_huffman(),
            )?,
            2 => {
                let literal_count = reader.bits(5)? as usize + 257;
                let distance_count = reader.bits(5)? as usize + 1;
                let code_length_count = reader.bits(4)? as usize + 4;
                // 码长码表按 RFC1951 规定的顺序存放
                let order = [
                    16usize, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut code_lengths = [0u8; 19];
                for &slot in order.iter().take(code_length_count) {
                    code_lengths[slot] = reader.bits(3)? as u8;
                }
                let code_length_tree = Huffman::new(&code_lengths)?;
                let total = literal_count + distance_count;
                let mut lengths = vec![0u8; total];
                let mut index = 0usize;
                while index < total {
                    let symbol = code_length_tree.decode(&mut reader)?;
                    match symbol {
                        0..=15 => {
                            lengths[index] = symbol as u8;
                            index += 1;
                        }
                        16 => {
                            if index == 0 {
                                return Err("动态 Huffman 重复码非法".to_string());
                            }
                            let previous = lengths[index - 1];
                            let repeat = reader.bits(2)? as usize + 3;
                            if index + repeat > total {
                                return Err("动态 Huffman 码长溢出".to_string());
                            }
                            for _ in 0..repeat {
                                lengths[index] = previous;
                                index += 1;
                            }
                        }
                        17 | 18 => {
                            let repeat = if symbol == 17 {
                                reader.bits(3)? as usize + 3
                            } else {
                                reader.bits(7)? as usize + 11
                            };
                            if index + repeat > total {
                                return Err("动态 Huffman 码长溢出".to_string());
                            }
                            index += repeat;
                        }
                        _ => return Err("动态 Huffman 码长符号非法".to_string()),
                    }
                }
                let literal_tree = Huffman::new(&lengths[..literal_count])?;
                let distance_tree = Huffman::new(&lengths[literal_count..])?;
                inflate_codes(&mut reader, &mut out, &literal_tree, &distance_tree)?;
            }
            _ => return Err("deflate 块类型非法".to_string()),
        }
        if last == 1 {
            break;
        }
        // 防御压缩炸弹（正常页面远小于此）
        if out.len() > 8 * 1024 * 1024 {
            return Err("gzip 解压后内容过大".to_string());
        }
    }
    Ok(out)
}

fn inflate_codes(
    reader: &mut BitReader,
    out: &mut Vec<u8>,
    literal_tree: &Huffman,
    distance_tree: &Huffman,
) -> std::result::Result<(), String> {
    loop {
        let symbol = literal_tree.decode(reader)?;
        if symbol < 256 {
            out.push(symbol as u8);
            continue;
        }
        if symbol == 256 {
            return Ok(());
        }
        let length_index = (symbol - 257) as usize;
        if length_index >= LENGTH_BASE.len() {
            return Err("deflate 长度码非法".to_string());
        }
        let length = LENGTH_BASE[length_index] as usize
            + reader.bits(LENGTH_EXTRA[length_index] as u32)? as usize;
        let distance_symbol = distance_tree.decode(reader)? as usize;
        if distance_symbol >= DISTANCE_BASE.len() {
            return Err("deflate 距离码非法".to_string());
        }
        let distance = DISTANCE_BASE[distance_symbol] as usize
            + reader.bits(DISTANCE_EXTRA[distance_symbol] as u32)? as usize;
        if distance == 0 || distance > out.len() {
            return Err("deflate 回溯距离越界".to_string());
        }
        let start = out.len() - distance;
        for offset in 0..length {
            let byte = out[start + offset];
            out.push(byte);
        }
    }
}

// ---------- acw_sc__v2 人机校验 ----------

/// 计算 JS 人机校验 Cookie `acw_sc__v2`（固定公开变换，仅字符串运算、不执行页面脚本）：
/// 页面给 40 位十六进制 arg1，按固定位置重排后与掩码逐字节异或。
fn acw_sc_v2(arg1: &str) -> String {
    let chars: Vec<char> = arg1.chars().collect();
    let mut shuffled = vec!['\0'; ACW_POS.len()];
    for (x, ch) in chars.iter().enumerate() {
        for (z, pos) in ACW_POS.iter().enumerate() {
            if *pos == x + 1 {
                shuffled[z] = *ch;
            }
        }
    }
    let shuffled: String = shuffled.into_iter().collect();
    let mask = ACW_MASK;
    let mut out = String::new();
    let mut i = 0usize;
    while i + 2 <= shuffled.len() && i + 2 <= mask.len() {
        let a = u8::from_str_radix(&shuffled[i..i + 2], 16).unwrap_or(0);
        let b = u8::from_str_radix(&mask[i..i + 2], 16).unwrap_or(0);
        out.push_str(&format!("{:02x}", a ^ b));
        i += 2;
    }
    out
}

/// 页面若是 acw_sc__v2 校验页则返回应设置的 Cookie 值（arg1 必须是 40 位十六进制）。
fn lanzou_challenge_cookie(source: &str) -> Option<String> {
    let arg1 = js_var(source, "arg1")?;
    if arg1.len() != 40 || !arg1.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(acw_sc_v2(&arg1))
}

// ---------- 分享页解析（LanzouSharePage） ----------

fn share_url_of(share: &ShareRef) -> String {
    let raw = share.pwd_id.trim();
    if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        format!("{DEFAULT_SHARE_HOST}/{}", raw.trim_start_matches('/'))
    }
}

/// 解析文件夹分享的分页参数（旧模板的 var lx/fid/t/k，或新模板的 ajax data 对象）。
fn parse_folder_params(html: &str, base_url: &str, share_id: &str) -> Option<FolderParams> {
    // 旧模板：var lx = '2'; var fid = '...'; var t = '...'; var k = '...'
    let old_lx = js_var(html, "lx");
    let old_t = js_var(html, "t");
    let old_k = js_var(html, "k");
    if let (Some(lx), Some(t), Some(k)) = (old_lx, old_t, old_k) {
        let fid = js_var(html, "fid")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| share_id.to_string());
        if !lx.is_empty() && !fid.is_empty() {
            return Some(FolderParams {
                endpoint: format!("{}/filemoreajax.php", base_url.trim_end_matches('/')),
                fields: vec![
                    ("lx".to_string(), lx),
                    ("fid".to_string(), fid),
                    ("t".to_string(), t),
                    ("k".to_string(), k),
                ],
            });
        }
    }
    // 新模板：变量名随机（in7jvj / ibavrx / _h97tq…），但 filemoreajax 的 data 对象仍带
    // lx/fid/uid/puid/rep/t/k/up/ls；其中 t/k 是随机变量名，靠 js_var 反查拿值。
    let endpoint_raw = find_quoted_after_key_matching(html, "url", |value| {
        value.contains("filemoreajax")
    })?;
    let data = data_objects(html).into_iter().find(|object| {
        object.contains_key("fid") && (object.contains_key("lx") || object.contains_key("uid"))
    })?;
    let mut fields: Vec<(String, String)> = Vec::new();
    for key in ["lx", "fid", "uid", "puid", "rep", "t", "k", "up", "ls"] {
        if let Some(value) = data.get(key) {
            if !value.trim().is_empty() {
                fields.push((key.to_string(), value.clone()));
            }
        }
    }
    if !fields.iter().any(|(key, _)| key == "fid") || !fields.iter().any(|(key, _)| key == "lx") {
        return None;
    }
    Some(FolderParams {
        endpoint: absolutize(base_url, &endpoint_raw),
        fields,
    })
}

/// 解析分享页 HTML（对齐 Kotlin resolveShare 的字段提取逻辑）。
fn parse_share_page(share_url: &str, html: &str) -> LanzouSharePage {
    let base_url = origin_of(share_url).unwrap_or_else(|| DEFAULT_SHARE_HOST.to_string());
    let title = {
        let title = extract_title(html);
        if title.is_empty() {
            "蓝奏分享".to_string()
        } else {
            title
        }
    };
    let needs_pwd = html.contains("请输入密码")
        || html.contains("id=\"pwbox\"")
        || html.contains("input_password")
        || html.contains("密码不正确")
        || html.contains("function down_p(");
    let is_folder = html.contains("filemoreajax")
        || html.contains("class=\"filemore\"")
        || html.contains("file_more");
    let file_id = find_file_id(html).unwrap_or_default();
    let share_id = share_id_of(share_url);
    let folder = if is_folder {
        parse_folder_params(html, &base_url, &share_id)
    } else {
        None
    };
    let display_size = extract_display_size(html);
    let single_file = if is_folder {
        None
    } else {
        Some(ShareFile {
            fid: share_id,
            share_fid_token: String::new(),
            file_name: title.clone(),
            size: display_size,
            dir: false,
        })
    };
    LanzouSharePage {
        share_url: share_url.to_string(),
        base_url,
        title,
        is_folder,
        needs_pwd,
        file_id,
        folder,
        single_file,
    }
}

async fn resolve_share_page(web: &Web, share: &ShareRef) -> Result<LanzouSharePage> {
    let share_url = share_url_of(share);
    let (html, final_url) = fetch_page_following_lanzou(web, &share_url).await?;
    Ok(parse_share_page(&final_url, &html))
}

fn token_from_page(page: &LanzouSharePage) -> ShareToken {
    let (folder_endpoint, folder_fields) = match &page.folder {
        Some(folder) => (folder.endpoint.clone(), folder.fields.clone()),
        None => (String::new(), Vec::new()),
    };
    let single_fid = page
        .single_file
        .as_ref()
        .map(|file| file.fid.clone())
        .unwrap_or_default();
    let page_token = PageToken {
        u: page.share_url.clone(),
        o: page.base_url.clone(),
        t: page.title.clone(),
        f: page.is_folder,
        p: page.needs_pwd,
        ss: page.single_file.as_ref().map(|file| file.size).unwrap_or(0),
        sf: single_fid.clone(),
        d: page.file_id.clone(),
        fe: folder_endpoint,
        ff: folder_fields,
    };
    let stoken = serde_json::to_string(&page_token).unwrap_or_default();
    let first_fid = if !single_fid.is_empty() {
        single_fid
    } else {
        page.folder
            .as_ref()
            .and_then(|folder| {
                folder
                    .fields
                    .iter()
                    .find(|(key, _)| key == "fid")
                    .map(|(_, value)| value.clone())
            })
            .unwrap_or_default()
    };
    ShareToken {
        stoken,
        title: page.title.clone(),
        first_fid,
    }
}

fn page_from_token(stoken: &str) -> Option<LanzouSharePage> {
    let token: PageToken = serde_json::from_str(stoken).ok()?;
    if token.u.is_empty() {
        return None;
    }
    let folder = if !token.ff.is_empty() {
        Some(FolderParams {
            endpoint: token.fe.clone(),
            fields: token.ff.clone(),
        })
    } else {
        None
    };
    let single_file = if token.f {
        None
    } else {
        Some(ShareFile {
            fid: if token.sf.is_empty() {
                share_id_of(&token.u)
            } else {
                token.sf.clone()
            },
            share_fid_token: String::new(),
            file_name: token.t.clone(),
            size: token.ss,
            dir: false,
        })
    };
    Some(LanzouSharePage {
        share_url: token.u,
        base_url: token.o,
        title: token.t,
        is_folder: token.f,
        needs_pwd: token.p,
        file_id: token.d,
        folder,
        single_file,
    })
}

// ---------- 匿名分享公开接口（文档 §3） ----------

/// 从分享链接里取出分享码与提取码。
///
/// 支持蓝奏域名族（lanzou* / lan[zs]o[ux] / lanzn，后缀 com/net/org/cn）的
/// `https://<域名>/<shareId>` 形态；提取码取 `?pwd=` / `?pass=` / `?passcode=` /
/// `?password=`（大小写不敏感），链接没带时回退读整段文案的「提取码：xxxx」。
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let raw = input.trim();
    if raw.is_empty() {
        bail!("蓝奏分享链接为空");
    }
    let extracted = extract_url(raw);
    if extracted.is_empty() {
        bail!("蓝奏分享链接为空");
    }
    let lower = extracted.to_ascii_lowercase();
    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        extracted.clone()
    } else {
        format!("https://{}", extracted.trim_start_matches("//"))
    };
    let url = reqwest::Url::parse(&with_scheme).context("蓝奏分享链接格式不正确")?;
    let host = url
        .host_str()
        .context("蓝奏分享链接格式不正确")?
        .to_ascii_lowercase();
    if !is_lanzou_host(&host) {
        bail!("不是蓝奏云分享链接");
    }
    let pwd_id = url
        .path()
        .split('/')
        .find(|segment| !segment.is_empty())
        .unwrap_or("")
        .trim()
        .to_string();
    if pwd_id.is_empty() {
        bail!("链接里没有分享码（形如 https://<域名>/iXXXX）");
    }
    if !pwd_id.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("蓝奏分享码格式异常：{pwd_id}");
    }
    let mut passcode = String::new();
    for (key, value) in url.query_pairs() {
        let key = key.to_ascii_lowercase();
        if matches!(key.as_str(), "pwd" | "pass" | "passcode" | "password") {
            let value: String = value
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !value.is_empty() {
                passcode = value;
                break;
            }
        }
    }
    if passcode.is_empty() {
        if let Some(fragment) = url.fragment() {
            for part in fragment.split(['&', '?', ';']) {
                if let Some((key, value)) = part.split_once('=') {
                    let key = key.trim().to_ascii_lowercase();
                    if matches!(key.as_str(), "pwd" | "pass" | "passcode" | "password") {
                        let value: String = value
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric())
                            .collect();
                        if !value.is_empty() {
                            passcode = value;
                            break;
                        }
                    }
                }
            }
        }
    }
    if passcode.is_empty() {
        if let Some(from_text) = pwd_from_text(raw) {
            passcode = from_text;
        }
    }
    Ok(ShareRef { pwd_id, passcode })
}

/// 拉分享页并解析，产出会话令牌（蓝奏没有独立 token 接口，这里就是一次页面 GET）。
pub async fn share_token(share: &ShareRef, _cookie: &str) -> Result<ShareToken> {
    let web = Web::new()?;
    let page = resolve_share_page(&web, share).await?;
    Ok(token_from_page(&page))
}

/// 列分享目录 + 配套 token。
///
/// - 单文件分享：返回 `single_file` 一项；
/// - 文件夹分享：走 `filemoreajax.php` 分页；
/// - 子目录：蓝奏的子文件夹本身是另一个 `bXXXX` 分享，`pdir_fid` 传子目录 fid 时会重新解析
///   该成员分享页再列它（Kotlin 版 listShareFolder 的 dirFid 参数未实现，这里是补全）。
pub async fn list_share_with_token(
    share: &ShareRef,
    _cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let web = Web::new()?;
    let target = nested_share_ref(share, pdir_fid);
    let page = resolve_share_page(&web, &target).await?;
    let passcode = share.passcode.trim().to_string();
    if page.needs_pwd && passcode.is_empty() {
        bail!("此蓝奏分享需要提取码，请填写后重新解析");
    }
    let files = if page.is_folder {
        list_folder_files(&web, &page, &passcode).await?
    } else {
        page.single_file.clone().into_iter().collect()
    };
    let mut token = token_from_page(&page);
    if token.first_fid.is_empty() {
        if let Some(first) = files.first() {
            token.first_fid = first.fid.clone();
        }
    }
    Ok((token, files))
}

/// `pdir_fid` 非空且不是根目录时，视作「子文件夹的 bXXXX 分享 id」重新解析（蓝奏的嵌套目录
/// 只能靠成员自己的分享页进入）。空串 / 0 / -1 / root / 与自身相同都回退到原分享。
fn nested_share_ref(share: &ShareRef, pdir_fid: &str) -> ShareRef {
    let raw = pdir_fid.trim();
    let raw = raw.strip_prefix(FOLDER_PREFIX).unwrap_or(raw).trim();
    if raw.is_empty()
        || raw == "0"
        || raw == ROOT_FOLDER_ID
        || raw.eq_ignore_ascii_case("root")
        || raw == share.pwd_id.trim()
        || !raw.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return share.clone();
    }
    ShareRef {
        pwd_id: raw.to_string(),
        passcode: share.passcode.clone(),
    }
}

/// 只要列表，丢弃 token。
pub async fn list_share(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
}

/// 分享文件取直链（匿名）。
///
/// 流程（文档 §A2-A6）：成员页（可选）→ 同源 iframe → `ajaxm/ajaxfile/ajaxfiles` 取
/// `dom + url` → HEAD 探测跳转 → 节点风控时「验证并下载」→ 最终 CDN 直链。
pub async fn share_download_link(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    _cookie: &str,
) -> Result<String> {
    if file.dir {
        bail!("蓝奏文件夹不支持直接下载，请先进入目录后选择文件");
    }
    let web = Web::new()?;
    let page = match page_from_token(&token.stoken) {
        Some(page) => page,
        None => resolve_share_page(&web, share).await?,
    };
    download_page_link(&web, &page, file, share.passcode.trim()).await
}

// ---------- 文件夹分页（文档 §A7） ----------

async fn list_folder_files(
    web: &Web,
    page: &LanzouSharePage,
    passcode: &str,
) -> Result<Vec<ShareFile>> {
    let params = page
        .folder
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("蓝奏分享分页异常，请重试"))?;
    let url = if params.endpoint.trim().is_empty() {
        format!("{}/filemoreajax.php", page.base_url.trim_end_matches('/'))
    } else {
        params.endpoint.clone()
    };
    let mut all: Vec<ShareFile> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut pg = 1usize;
    let mut retries = 0usize;
    while pg <= MAX_FOLDER_PAGES {
        // 翻页之间退避：蓝奏对连续分页很敏感（zt=4），每页前要等 600ms×(retries+1)
        if pg > 1 || retries > 0 {
            let delay_ms = if retries > 0 {
                600u64 * (retries as u64 + 1)
            } else {
                250
            };
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        let pg_text = pg.to_string();
        let mut fields: Vec<(String, String)> = params.fields.clone();
        fields.push(("pwd".to_string(), passcode.to_string()));
        fields.push(("pg".to_string(), pg_text));
        let field_refs: Vec<(&str, &str)> = fields
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let body = match form_post(web, &url, &field_refs, &page.share_url, &page.base_url, None).await
        {
            Ok(value) => value,
            Err(_) => {
                retries += 1;
                if retries > 2 {
                    bail!("蓝奏请求过于频繁，请稍后再试");
                }
                continue;
            }
        };
        let zt = as_i64(&body, "zt");
        if zt == 4 {
            retries += 1;
            if retries > 2 {
                bail!("蓝奏请求过于频繁，请稍后再试");
            }
            continue;
        }
        retries = 0;
        if zt == 2 {
            return Ok(all);
        }
        if zt == 3 {
            bail!("蓝奏提取码错误，请检查后重新解析");
        }
        if zt != 1 {
            bail!("蓝奏解析失败，请确认分享链接和提取码后重试");
        }
        let items = match body.get("text").and_then(|text| text.as_array()) {
            Some(items) if !items.is_empty() => items,
            _ => break,
        };
        let mut added = 0usize;
        for item in items {
            // 文件夹成员的 id 可能是 `iXXXX?...`（带签名参数，新模板是 `?webpage=...`）：
            // 裸 id 用于去重/匹配，完整地址存进 share_fid_token —— 取下载参数时要用它二次
            // 落地成员自己的分享页（文件夹页本身没有这些参数）。
            let reference = as_text(item, "id").trim().to_string();
            if reference.is_empty()
                || reference == "-1"
                || reference.starts_with("http://")
                || reference.starts_with("https://")
                || reference.starts_with("javascript")
            {
                continue;
            }
            let id = reference
                .split('?')
                .next()
                .unwrap_or("")
                .trim_start_matches('/')
                .to_string();
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            let name_all = as_text(item, "name_all");
            let name = as_text(item, "name");
            // 子文件夹的成员本身也是一个 bXXXX 分享，先按目录标记（取直链时拒绝目录）；
            // 其它成员一律用成员的完整地址二次落地。
            let dir = id.starts_with('b') || id.starts_with('B');
            let share_fid_token = format!(
                "{}/{}",
                page.base_url.trim_end_matches('/'),
                reference.trim_start_matches('/')
            );
            all.push(ShareFile {
                fid: id,
                share_fid_token,
                file_name: first_non_blank(&[&name_all, &name]),
                size: if dir {
                    0
                } else {
                    parse_display_size(&as_text(item, "size"))
                },
                dir,
            });
            added += 1;
        }
        if added == 0 {
            bail!("蓝奏分页重复，请重新打开目录");
        }
        pg += 1;
    }
    Ok(all)
}

// ---------- 分享取直链内部实现 ----------

async fn download_page_link(
    web: &Web,
    page: &LanzouSharePage,
    file: &ShareFile,
    passcode: &str,
) -> Result<String> {
    let origin = page.base_url.clone();
    // ★ 文件夹分享的成员：落地页里没有该文件的下载参数（没有 ajaxm?file=N，也没有 sign），
    //   必须先用成员自己的地址（list_folder_files 存在 share_fid_token 里的 `iXXXX?...`）
    //   二次落地，再从这个成员页取参（文件夹页本身没有这些参数）。
    let member_url = file.share_fid_token.trim();
    let (mut html, mut referer) = if !member_url.is_empty() {
        let (html, _) = fetch_page_following_lanzou(web, member_url).await?;
        (html, member_url.to_string())
    } else {
        let (html, _) = fetch_page_following_lanzou(web, &page.share_url).await?;
        (html, page.share_url.clone())
    };
    // 提取码要求要按「当前落地页」判断：文件夹分享页自己可能要提取码（page.needs_pwd），
    // 但它的成员文件页（带 webpage 签名地址）不一定还要一次 p 参数 —— 拿文件夹页的
    // needs_pwd 去走带密码分支会被服务端判成「提取码错误」。
    let landing_html_has_pwd = html.contains("请输入密码")
        || html.contains("id=\"pwbox\"")
        || html.contains("input_password")
        || html.contains("function down_p(");
    // A2：同源 iframe 下载页（从当前落地页里取，成员页也走同一套）
    if let Some(iframe_src) = find_iframe_src(&html) {
        let iframe_url = absolutize(&origin, &iframe_src);
        let iframe_host = host_of(&iframe_url);
        let referer_host = host_of(&referer);
        if !iframe_host.is_empty() && iframe_host.eq_ignore_ascii_case(&referer_host) {
            html = fetch_page(web, &iframe_url, Some(&referer), None).await?;
            referer = iframe_url;
        } else if !iframe_host.is_empty() {
            bail!("蓝奏下载页面地址异常，请检查分享链接");
        }
    }
    let file_id = if !page.file_id.is_empty() {
        page.file_id.clone()
    } else if let Some(id) = find_file_id(&html) {
        id
    } else {
        bail!("蓝奏解析失败，请确认分享链接和提取码后重试");
    };
    // 是否走「带密码」分支要看**页面本身**要不要提取码，不能只看用户填没填。
    let password_required = if member_url.is_empty() {
        page.needs_pwd || landing_html_has_pwd
    } else {
        landing_html_has_pwd
    };
    if password_required && passcode.is_empty() {
        bail!("此蓝奏分享需要提取码，请填写后重新解析");
    }
    let with_pwd = password_required && !passcode.is_empty();
    let ajax_url = resolve_ajax_url(&html, &origin, &file_id, with_pwd);
    // 新版把参数放在 data:{action:'downprocess',sign:…} 里，旧版才是 var sign / wp_sign
    let down_data = data_objects(&html).into_iter().rev().find(|object| {
        object
            .get("action")
            .map(|action| action == "downprocess")
            .unwrap_or(false)
            && object
                .get("sign")
                .map(|sign| !sign.trim().is_empty())
                .unwrap_or(false)
    });
    let sign = down_data
        .as_ref()
        .and_then(|object| object.get("sign").cloned())
        .or_else(|| js_var(&html, "wp_sign"))
        .or_else(|| js_var(&html, "sign"))
        .or_else(|| input_value(&html, "sign"))
        .ok_or_else(|| anyhow::anyhow!("蓝奏分享页缺少下载参数，请重新解析"))?;
    // 无密码协议：signs/websignkey 来自 ajaxdata（或 data 对象），websign 原样透传，kd 固定 1。
    // 这些值以 &str 形式进 fields，必须活在 form_post 的 await 之后，所以先在外面算好。
    let (ajax_data, websignkey, websign) = if with_pwd {
        (String::new(), String::new(), String::new())
    } else {
        let ajax_data = js_var(&html, "ajaxdata")
            .or_else(|| down_data.as_ref().and_then(|object| object.get("signs").cloned()))
            .unwrap_or_default();
        let websignkey = down_data
            .as_ref()
            .and_then(|object| object.get("websignkey").cloned())
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                if ajax_data.is_empty() {
                    js_var(&html, "websignkey").or_else(|| input_value(&html, "websignkey"))
                } else {
                    Some(ajax_data.clone())
                }
            })
            .unwrap_or_default();
        if websignkey.trim().is_empty() {
            bail!("蓝奏分享页缺少下载参数，请重新解析");
        }
        let websign = down_data
            .as_ref()
            .and_then(|object| object.get("websign").cloned())
            .or_else(|| js_var(&html, "websign"))
            .unwrap_or_default();
        (ajax_data, websignkey, websign)
    };
    let mut fields: Vec<(&str, &str)> = vec![
        ("action", "downprocess"),
        ("sign", sign.as_str()),
    ];
    if with_pwd {
        fields.push(("p", passcode));
        fields.push(("kd", "1"));
    } else {
        if !ajax_data.is_empty() {
            fields.push(("signs", ajax_data.as_str()));
        }
        fields.push(("websignkey", websignkey.as_str()));
        fields.push(("websign", websign.as_str()));
        fields.push(("kd", "1"));
        fields.push(("ves", "1"));
    }
    let ajax_json = form_post(web, &ajax_url, &fields, &referer, &origin, None).await?;
    validate_ajax(&ajax_json)?;
    let dom = as_text(&ajax_json, "dom").trim().to_string();
    let rel = as_text(&ajax_json, "url").trim().to_string();
    if dom.is_empty() || rel.is_empty() || rel.starts_with('/') || rel.contains("://") {
        bail!("蓝奏解析失败，请确认分享链接和提取码后重试");
    }
    let dom_origin = origin_of(&dom)
        .ok_or_else(|| anyhow::anyhow!("蓝奏解析失败，请确认分享链接和提取码后重试"))?;
    let jump = format!("{}/file/{}", dom_origin.trim_end_matches('/'), rel);
    probe_and_verify(web, &jump, &origin).await
}

/// 下载接口 URL（A3）。
///
/// 优先级：脚本里 `url : '…/ajaxm.php?file=N'` 显式给出的（新版，可能是跨域 apifile）→
/// `domain1`/`domain2` → 页面里的绝对地址 → 页面里出现 ajaxfiles 时用它 → 最后回退同源。
///
/// ★ 同源回退是最后手段：按「有没有密码」猜端点（带密码 ajaxfile / 不带 ajaxm）实测会把页面
///   打错接口，只有页面完全没线索时才用（能确定端点时不做猜测）。
fn resolve_ajax_url(html: &str, origin: &str, file_id: &str, with_pwd: bool) -> String {
    let is_ajax_url = |value: &str| {
        value.contains("ajaxm.php?file=")
            || value.contains("ajaxfile.php?file=")
            || value.contains("ajaxfiles.php?file=")
    };
    if let Some(value) = find_quoted_after_key_matching(html, "url", is_ajax_url) {
        return absolutize(origin, &value);
    }
    for name in ["domain1", "domain2"] {
        if let Some(value) = js_var(html, name) {
            if value.contains("/ajax") {
                return absolutize(origin, &value);
            }
        }
    }
    for needle in [
        "ajaxm.php?file=",
        "ajaxfile.php?file=",
        "ajaxfiles.php?file=",
    ] {
        if let Some(value) = find_absolute_url_containing(html, needle) {
            return value;
        }
    }
    // 新版模板（/fn iframe）的接口名是 ajaxfiles.php（复数），旧代码按 ajaxm/ajaxfile 猜会打错。
    if html.contains("ajaxfiles.php") {
        return format!(
            "{}/ajaxfiles.php?file={}",
            origin.trim_end_matches('/'),
            file_id
        );
    }
    let endpoint = if with_pwd { "ajaxfile.php" } else { "ajaxm.php" };
    format!(
        "{}/{}?file={}",
        origin.trim_end_matches('/'),
        endpoint,
        file_id
    )
}

fn validate_ajax(json: &Value) -> Result<()> {
    if as_i64(json, "zt") == 1 {
        return Ok(());
    }
    let inf = as_text(json, "inf");
    if inf.contains("密码") || inf.contains("提取码") {
        bail!("蓝奏提取码错误，请检查后重新解析");
    }
    if inf.contains("不存在") || inf.contains("取消") || inf.contains("过期") || inf.contains("删除") {
        bail!("蓝奏文件已取消分享或不存在");
    }
    if inf.contains("频繁") || inf.contains("次数") || inf.contains("稍后") {
        bail!("蓝奏请求过于频繁，请稍后再试");
    }
    bail!("蓝奏解析失败，请确认分享链接和提取码后重试")
}

// ---------- 下载节点探测 / 验证（A4-A6） ----------

/// 下载节点 HEAD 探测；跟随即 3xx Location，遇到 acw_sc__v2 挑战本地计算 Cookie 后重放，
/// 遇到「验证并下载」提交 ajax.php，返回最终直链。
async fn probe_and_verify(web: &Web, jump: &str, share_origin: &str) -> Result<String> {
    let initial_host = host_of(jump);
    // 下载节点要求注入 down_ip=1 Cookie（文档 §A4）
    web.set_cookie(&initial_host, "down_ip", "1");
    let mut confirmed_hosts: HashSet<String> = HashSet::new();
    let mut challenges: HashSet<String> = HashSet::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut url = jump.to_string();
    for _ in 0..8 {
        let parsed = match reqwest::Url::parse(&url) {
            Ok(parsed) => parsed,
            Err(_) => bail!("蓝奏下载地址暂时不可用，请稍后重试"),
        };
        let host = parsed.host_str().unwrap_or("").to_string();
        if host.is_empty() {
            bail!("蓝奏下载地址暂时不可用，请稍后重试");
        }
        if !visited.insert(url.clone()) {
            bail!("蓝奏下载地址循环跳转，请重新解析");
        }
        let response = head_request(web, &url, share_origin).await?;
        let code = response.status().as_u16();
        if (300..400).contains(&code) {
            let location = header_value(&response, LOCATION);
            if location.is_empty() {
                bail!("蓝奏下载地址暂时不可用，请稍后重试");
            }
            let base = format!(
                "{}://{}",
                parsed.scheme(),
                parsed.host_str().unwrap_or_default()
            );
            url = absolutize(&base, &location);
            continue;
        }
        if code == 200 || code == 206 {
            let content_range = header_value(&response, CONTENT_RANGE);
            let content_length = header_value(&response, CONTENT_LENGTH);
            let content_type = header_value(&response, CONTENT_TYPE).to_ascii_lowercase();
            let size = if !content_range.is_empty() {
                content_range
                    .rsplit('/')
                    .next()
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .unwrap_or(0)
            } else if code == 200 {
                content_length.trim().parse::<u64>().unwrap_or(0)
            } else {
                0
            };
            if content_type.contains("text/html") {
                let body = http_get_text(web, &url, Some(share_origin)).await?;
                // 下载节点可能先返回 acw_sc__v2 人机校验页：计算 Cookie 后重放
                if let Some(challenge) = lanzou_challenge_cookie(&body) {
                    if !challenges.insert(host.clone()) {
                        bail!("蓝奏需要进一步验证，请在分享页完成验证后重试");
                    }
                    web.set_cookie(&host, "acw_sc__v2", &challenge);
                    // 带 Cookie 重放的是**同一个 URL**：先摘掉「已访问」，否则下一轮会误判循环跳转
                    visited.remove(&url);
                    continue;
                }
                if body.contains("验证并下载") {
                    if confirmed_hosts.insert(host.clone()) {
                        if let Some(verified) = submit_verify(web, &url, &body).await? {
                            url = verified;
                            continue;
                        }
                    }
                    bail!("蓝奏需要进一步验证，请在分享页完成验证后重试");
                }
                bail!("蓝奏返回的是验证页面，未创建下载任务，请在分享页完成验证后重试");
            }
            // HEAD 未给大小：回退 GET Range 探测
            if size == 0 {
                if let Some(fallback) = range_probe(web, &url, share_origin).await {
                    if fallback > 0 {
                        return Ok(url);
                    }
                }
            }
            return Ok(url);
        }
        if code == 403 || code == 404 || code == 410 {
            bail!("蓝奏下载地址已失效，请稍后重新解析");
        }
        if code == 429 {
            bail!("蓝奏下载请求过于频繁，请稍后再试");
        }
        if let Some(fallback) = range_probe(web, &url, share_origin).await {
            if fallback > 0 {
                return Ok(url);
            }
        }
        bail!("蓝奏下载地址暂时不可用，请稍后重试");
    }
    bail!("蓝奏下载地址暂时不可用，请稍后重试")
}

/// A6：提交「验证并下载」，返回新的直链 URL（页面里缺参数时返回 None）。
async fn submit_verify(web: &Web, node_url: &str, html: &str) -> Result<Option<String>> {
    let node_uri = match reqwest::Url::parse(node_url) {
        Ok(uri) => uri,
        Err(_) => return Ok(None),
    };
    // 新版确认页：data : { 'file':'<base64>','el':el,'sign':'<base64>' }
    let data_match = data_objects(html)
        .into_iter()
        .find(|object| object.contains_key("file"));
    let file = match data_match
        .as_ref()
        .and_then(|object| object.get("file").cloned())
        .filter(|value| !value.is_empty())
        .or_else(|| input_value(html, "file").filter(|value| !value.is_empty()))
    {
        Some(file) => file,
        None => return Ok(None),
    };
    let sign = match data_match
        .as_ref()
        .and_then(|object| object.get("sign").cloned())
        .filter(|value| !value.is_empty())
        .or_else(|| js_var(html, "sign").filter(|value| !value.is_empty()))
        .or_else(|| input_value(html, "sign").filter(|value| !value.is_empty()))
    {
        Some(sign) => sign,
        None => return Ok(None),
    };
    // 节点页面 2 秒后才显示按钮，需等同样时长再提交
    tokio::time::sleep(Duration::from_secs(2)).await;
    let node_origin = format!(
        "{}://{}",
        node_uri.scheme(),
        node_uri.host_str().unwrap_or_default()
    );
    let ajax_url = node_uri
        .join("ajax.php")
        .map(|url| url.to_string())
        .unwrap_or_else(|_| format!("{node_origin}/ajax.php"));
    let fields: [(&str, &str); 3] = [("file", file.as_str()), ("el", "2"), ("sign", sign.as_str())];
    let json = match form_post(web, &ajax_url, &fields, node_url, &node_origin, None).await {
        Ok(json) => json,
        Err(_) => bail!("蓝奏下载验证服务暂时不可用，请稍后重试"),
    };
    let zt = as_i64(&json, "zt");
    let url = as_text(&json, "url");
    if zt != 1 || url.is_empty() {
        // zt!=1 时 url 字段承载错误文案（如「验证码错误」）
        if url.is_empty() {
            bail!("蓝奏需要进一步验证，请在分享页完成验证后重试");
        }
        bail!("{url}");
    }
    if url == "?SignError" {
        bail!("蓝奏下载验证已过期，请重新解析");
    }
    Ok(Some(url))
}

fn header_value(response: &reqwest::Response, name: reqwest::header::HeaderName) -> String {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string()
}

async fn head_request(web: &Web, url: &str, share_origin: &str) -> Result<reqwest::Response> {
    let host = host_of(url);
    let cookie = web.merged_cookie(&host, Some(DOWN_IP_COOKIE));
    let referer = format!("{}/", share_origin.trim_end_matches('/'));
    let mut request = web.raw.head(url).header("Referer", referer);
    if !cookie.is_empty() {
        request = request.header("Cookie", cookie);
    }
    let response = request
        .send()
        .await
        .context("蓝奏下载地址暂时不可用，请稍后重试")?;
    web.store_set_cookies(&response);
    Ok(response)
}

async fn range_probe(web: &Web, url: &str, share_origin: &str) -> Option<u64> {
    let host = host_of(url);
    let cookie = web.merged_cookie(&host, Some(DOWN_IP_COOKIE));
    let referer = format!("{}/", share_origin.trim_end_matches('/'));
    let mut request = web
        .raw
        .get(url)
        .header("Referer", referer)
        .header("Range", "bytes=0-8191");
    if !cookie.is_empty() {
        request = request.header("Cookie", cookie);
    }
    let response = request.send().await.ok()?;
    web.store_set_cookies(&response);
    let content_range = header_value(&response, CONTENT_RANGE);
    if content_range.is_empty() {
        return None;
    }
    content_range
        .rsplit('/')
        .next()
        .and_then(|value| value.trim().parse::<u64>().ok())
}

async fn http_get_text(web: &Web, url: &str, referer: Option<&str>) -> Result<String> {
    let host = host_of(url);
    let cookie = web.merged_cookie(&host, Some(DOWN_IP_COOKIE));
    let mut request = web.client.get(url);
    if let Some(referer) = referer {
        request = request.header("Referer", referer);
    }
    if !cookie.is_empty() {
        request = request.header("Cookie", cookie);
    }
    let response = request
        .send()
        .await
        .context("蓝奏下载地址暂时不可用，请稍后重试")?;
    web.store_set_cookies(&response);
    Ok(response_text(response).await)
}

/// 跟随蓝奏页面跳转（手工处理 3xx，避免离开蓝奏域名族）；遇到挑战页算 Cookie 后重放。
/// 返回 (HTML, 最终 URL)。
async fn fetch_page_following_lanzou(web: &Web, url: &str) -> Result<(String, String)> {
    let mut current = url.trim().to_string();
    let mut challenged: HashSet<String> = HashSet::new();
    for _ in 0..8 {
        let host = host_of(&current);
        let cookie = web.merged_cookie(&host, None);
        let mut request = web
            .raw
            .get(&current)
            .header("Referer", current.clone())
            .header("User-Agent", WEB_UA);
        if !cookie.is_empty() {
            request = request.header("Cookie", cookie);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("蓝奏页面请求失败：{current}"))?;
        web.store_set_cookies(&response);
        let code = response.status().as_u16();
        if (300..400).contains(&code) {
            let location = header_value(&response, LOCATION);
            if location.is_empty() {
                bail!("蓝奏页面跳转次数过多，请重新解析");
            }
            let next = absolutize(&current, &location);
            let next_host = host_of(&next);
            if next_host.is_empty() || !is_lanzou_host(&next_host) {
                bail!("蓝奏分享链接无效");
            }
            current = next;
            continue;
        }
        let body = response_text(response).await;
        if body.len() > 2_000_000 {
            bail!("蓝奏分享页面过大或异常");
        }
        // 分享页可能先返回 acw_sc__v2 人机校验页：计算 Cookie 后重放
        if let Some(challenge) = lanzou_challenge_cookie(&body) {
            if !challenged.insert(host.clone()) {
                bail!("蓝奏需要进一步验证，请在分享页完成验证后重试");
            }
            web.set_cookie(&host, "acw_sc__v2", &challenge);
            continue;
        }
        if body.contains("文件已取消") || body.contains("不存在") {
            bail!("蓝奏文件已取消分享或不存在");
        }
        if body.contains("请求过于频繁") || body.contains("稍后再试") {
            bail!("蓝奏请求过于频繁，请稍后再试");
        }
        return Ok((body, current));
    }
    bail!("蓝奏页面跳转次数过多，请重新解析")
}

async fn fetch_page(
    web: &Web,
    url: &str,
    referer: Option<&str>,
    cookie_extra: Option<&str>,
) -> Result<String> {
    let host = host_of(url);
    let cookie = web.merged_cookie(&host, cookie_extra);
    let mut request = web
        .client
        .get(url)
        .header("Referer", referer.unwrap_or(url))
        .header("User-Agent", WEB_UA);
    if !cookie.is_empty() {
        request = request.header("Cookie", cookie);
    }
    let response = request
        .send()
        .await
        .context("蓝奏文件已取消分享或不存在")?;
    web.store_set_cookies(&response);
    if !response.status().is_success() {
        bail!("蓝奏文件已取消分享或不存在");
    }
    Ok(response_text(response).await)
}

// ---------- 转存（蓝奏分享不支持程序内转存） ----------

/// 蓝奏分享暂不支持程序内转存（Kotlin 版 LanzouResolveRepository 同样抛 UnsupportedOperationException）。
pub async fn save_share(
    _share: &ShareRef,
    _token: &ShareToken,
    _file: &ShareFile,
    _src_pdir_fid: &str,
    _to_pdir_fid: &str,
    _cookie: &str,
) -> Result<String> {
    bail!("蓝奏云不支持该操作")
}

/// 蓝奏没有转存任务，自然也没有可轮询的任务 id。
pub async fn wait_save_task(_task_id: &str, _cookie: &str) -> Result<Option<String>> {
    bail!("蓝奏云不支持该操作")
}

// ---------- 个人盘（文档 §4） ----------

/// `doupload.php` 系列统一请求；allow_end 时 zt==2 视为成功（列表结束）。
async fn doupload(
    web: &Web,
    cookie: &str,
    uid: &str,
    vei: &str,
    fields: &[(&str, &str)],
    allow_end: bool,
) -> Result<Value> {
    let url = format!(
        "{DOUPLOAD_URL}?uid={}&vei={}",
        urlencoding::encode(uid),
        urlencoding::encode(vei)
    );
    let mut request = web
        .client
        .post(&url)
        .header("User-Agent", WEB_UA)
        .header("Referer", MYDISK_URL)
        .header("Origin", ORIGIN)
        .header("X-Requested-With", "XMLHttpRequest")
        .header("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")
        .body(form_body(fields));
    if !cookie.trim().is_empty() {
        request = request.header("Cookie", cookie);
    }
    let response = request
        .send()
        .await
        .context("蓝奏个人盘请求失败，请检查网络")?;
    web.store_set_cookies(&response);
    let code = response.status().as_u16();
    if code == 401 || code == 403 {
        bail!("蓝奏登录已过期，请重新网页登录");
    }
    let body = response_text(response).await;
    let json: Value = serde_json::from_str(&body)
        .map_err(|_| anyhow::anyhow!("蓝奏文件操作失败，请在官网检查权限和文件类型"))?;
    let zt = opt_i64(&json, "zt", -1);
    if zt == 1 || (zt == 2 && allow_end) {
        return Ok(json);
    }
    match zt {
        4 => bail!("蓝奏请求频繁，请稍后重试"),
        9 => bail!("蓝奏登录已过期，请重新网页登录"),
        _ => bail!("蓝奏文件操作失败（{zt}），请在官网检查权限和文件类型"),
    }
}

async fn form_post(
    web: &Web,
    url: &str,
    fields: &[(&str, &str)],
    referer: &str,
    origin: &str,
    cookie_extra: Option<&str>,
) -> Result<Value> {
    let body = form_post_raw(web, url, fields, referer, origin, cookie_extra).await?;
    match serde_json::from_str::<Value>(&body) {
        Ok(json) => Ok(json),
        Err(_) => {
            if body.trim_start().starts_with('<') {
                bail!("蓝奏返回了验证页面，请稍后重试或在分享页完成验证");
            }
            bail!("蓝奏解析服务响应异常，请稍后重试")
        }
    }
}

async fn form_post_raw(
    web: &Web,
    url: &str,
    fields: &[(&str, &str)],
    referer: &str,
    origin: &str,
    cookie_extra: Option<&str>,
) -> Result<String> {
    let host = host_of(url);
    let cookie = web.merged_cookie(&host, cookie_extra);
    let mut request = web
        .raw
        .post(url)
        .header("User-Agent", WEB_UA)
        .header("Referer", referer)
        .header("Origin", origin)
        .header("X-Requested-With", "XMLHttpRequest")
        .header("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")
        .body(form_body(fields));
    if !cookie.is_empty() {
        request = request.header("Cookie", cookie);
    }
    let response = request
        .send()
        .await
        .context("蓝奏解析服务请求失败，请稍后重试")?;
    web.store_set_cookies(&response);
    let code = response.status().as_u16();
    if code == 429 {
        bail!("蓝奏请求过于频繁，请稍后再试");
    }
    let body = response_text(response).await;
    if body.len() > 4_000_000 {
        bail!("蓝奏解析服务返回内容过多，请稍后重试");
    }
    if code >= 400 && body.trim().is_empty() {
        bail!("蓝奏解析服务响应异常（HTTP {code}），请稍后重试");
    }
    Ok(body)
}

/// 从 mydisk.php 提取 uid / vei（对齐 Kotlin fetchLoginParams）。
async fn fetch_login_params(web: &Web, cookie: &str) -> Result<(String, String)> {
    let mut request = web
        .client
        .get(MYDISK_FILES_URL)
        .header("User-Agent", WEB_UA)
        .header("Referer", MYDISK_URL)
        .header("Origin", ORIGIN);
    if !cookie.trim().is_empty() {
        request = request.header("Cookie", cookie);
    }
    let response = request
        .send()
        .await
        .context("蓝奏个人盘请求失败，请检查网络")?;
    web.store_set_cookies(&response);
    if !response.status().is_success() {
        bail!("蓝奏登录态无效，请重新登录");
    }
    let html = response_text(response).await;
    // 文件页里形如：url:'/doupload.php?uid=4133097', data:{ 'vei':'B1UHVFBWVQgFB1JWAFo=' }
    let uid = find_login_value(&html, "uid", |c| c.is_ascii_digit());
    let vei = find_login_value(&html, "vei", |c| {
        c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '=')
    });
    match (uid, vei) {
        (Some(uid), Some(vei)) if !uid.is_empty() && !vei.is_empty() => Ok((uid, vei)),
        _ => bail!("蓝奏登录态无效，请重新登录"),
    }
}

fn find_login_value(html: &str, name: &str, accept: impl Fn(char) -> bool) -> Option<String> {
    let mut from = 0usize;
    while let Some(rel) = html[from..].find(name) {
        let pos = from + rel;
        let boundary_ok = match html.get(..pos).and_then(|s| s.chars().next_back()) {
            Some(c) => !(c.is_ascii_alphanumeric() || c == '_' || c == '$'),
            None => true,
        };
        if boundary_ok {
            let rest = &html[pos + name.len()..];
            let rest = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || c == '\'' || c == '"'
            });
            let rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':')) {
                let after = after.trim_start_matches(|c: char| {
                    c.is_whitespace() || c == '\'' || c == '"'
                });
                let value: String = after.chars().take_while(|&c| accept(c)).collect();
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
        from = pos + name.len();
    }
    None
}

/// 个人盘列目录：文件夹（task=47）+ 文件（task=5）合并。
async fn list_cloud_files(
    web: &Web,
    cookie: &str,
    uid: &str,
    vei: &str,
    folder_id: &str,
) -> Result<Vec<ShareFile>> {
    let mut result: Vec<ShareFile> = Vec::new();
    // 文件夹
    let folder_json = doupload(
        web,
        cookie,
        uid,
        vei,
        &[("task", "47"), ("folder_id", folder_id)],
        true,
    )
    .await?;
    if let Some(items) = folder_json.get("text").and_then(|text| text.as_array()) {
        for item in items {
            let fol_id = as_text(item, "fol_id");
            let id = as_text(item, "id");
            let id = first_non_blank(&[&fol_id, &id]);
            if id.is_empty() {
                continue;
            }
            let name = as_text(item, "name");
            let name_all = as_text(item, "name_all");
            result.push(ShareFile {
                fid: format!("{FOLDER_PREFIX}{id}"),
                share_fid_token: String::new(),
                file_name: first_non_blank(&[&name, &name_all]),
                size: 0,
                dir: true,
            });
        }
    }
    // 文件（分页）
    let mut seen: HashSet<String> = HashSet::new();
    let mut pg = 1usize;
    while pg <= MAX_FILE_PAGES {
        let pg_text = pg.to_string();
        let json = doupload(
            web,
            cookie,
            uid,
            vei,
            &[
                ("task", "5"),
                ("folder_id", folder_id),
                ("pg", pg_text.as_str()),
            ],
            true,
        )
        .await?;
        let items = match json.get("text").and_then(|text| text.as_array()) {
            Some(items) if !items.is_empty() => items,
            _ => break,
        };
        let mut added = 0usize;
        for item in items {
            let id = as_text(item, "id");
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            let name_all = as_text(item, "name_all");
            let name = as_text(item, "name");
            result.push(ShareFile {
                fid: format!("{FILE_PREFIX}{id}"),
                share_fid_token: String::new(),
                file_name: first_non_blank(&[&name_all, &name]),
                size: parse_display_size(&as_text(item, "size")),
                dir: false,
            });
            added += 1;
        }
        if added == 0 {
            bail!("蓝奏文件分页重复，请刷新后重试");
        }
        pg += 1;
    }
    Ok(result)
}

/// 目录 fid 归一化：去掉 `d:` 前缀；空 / 0 / root 视为个人盘根目录 `-1`。
fn normalize_dir_fid(fid: &str) -> String {
    let raw = fid.trim();
    let raw = raw.strip_prefix(FOLDER_PREFIX).unwrap_or(raw).trim();
    if raw.is_empty() || raw == "0" || raw.eq_ignore_ascii_case("root") {
        ROOT_FOLDER_ID.to_string()
    } else {
        raw.to_string()
    }
}

/// B4：新建文件夹，返回新目录数字 id。
async fn create_folder(
    web: &Web,
    cookie: &str,
    uid: &str,
    vei: &str,
    parent_id: &str,
    name: &str,
) -> Result<String> {
    let json = doupload(
        web,
        cookie,
        uid,
        vei,
        &[
            ("task", "2"),
            ("parent_id", parent_id),
            ("folder_name", name),
            ("folder_description", ""),
        ],
        false,
    )
    .await?;
    let text = as_text(&json, "text");
    if text.is_empty() || !text.chars().all(|c| c.is_ascii_digit()) {
        bail!("蓝奏未返回新文件夹信息");
    }
    Ok(text)
}

/// B10：生成文件分享链接（个人盘文件 → 分享页），返回 (分享 URL, 提取码)。
async fn create_file_share(
    web: &Web,
    cookie: &str,
    uid: &str,
    vei: &str,
    file_id: &str,
) -> Result<(String, String)> {
    let json = doupload(
        web,
        cookie,
        uid,
        vei,
        &[("task", "22"), ("file_id", file_id)],
        false,
    )
    .await?;
    let info = json
        .get("info")
        .ok_or_else(|| anyhow::anyhow!("蓝奏未返回分享链接"))?;
    let raw = as_text(info, "f_id");
    if raw.trim().is_empty() {
        bail!("蓝奏未返回分享链接");
    }
    Ok((
        build_share_url(&raw, &as_text(info, "is_newd")),
        as_text(info, "pwd"),
    ))
}

/// 分享信息 → 完整分享 URL（对齐 Kotlin buildShareInfo）。
fn build_share_url(raw: &str, domain: &str) -> String {
    let raw = raw.trim();
    if raw.contains("://") {
        return raw.to_string();
    }
    let domain = domain.trim();
    let base = if domain.is_empty() {
        DEFAULT_SHARE_HOST.to_string()
    } else if domain.contains("://") {
        domain.to_string()
    } else {
        format!("https://{domain}")
    };
    let origin = origin_of(&base).unwrap_or(base);
    format!(
        "{}/{}",
        origin.trim_end_matches('/'),
        raw.trim_start_matches('/')
    )
}

/// 个人盘文件下载：蓝奏文档未提供个人盘直链接口，这里按官方能力组合实现 ——
/// 先用 task=22 生成该文件的分享链接，再走匿名分享的下载链路取直链。
pub async fn personal_download_link(fid: &str, cookie: &str) -> Result<String> {
    let raw = fid.trim();
    if raw.starts_with(FOLDER_PREFIX) {
        bail!("蓝奏文件夹不支持直接下载");
    }
    let file_id = raw.strip_prefix(FILE_PREFIX).unwrap_or(raw).trim();
    if file_id.is_empty() || !file_id.chars().all(|c| c.is_ascii_digit()) {
        bail!("蓝奏文件 id 格式不正确：{fid}");
    }
    let web = Web::new()?;
    let (uid, vei) = fetch_login_params(&web, cookie).await?;
    let (share_url, passcode) = create_file_share(&web, cookie, &uid, &vei, file_id).await?;
    let (html, final_url) = fetch_page_following_lanzou(&web, &share_url).await?;
    let page = parse_share_page(&final_url, &html);
    let file = page.single_file.clone().unwrap_or_else(|| ShareFile {
        fid: share_id_of(&final_url),
        share_fid_token: String::new(),
        file_name: page.title.clone(),
        size: 0,
        dir: false,
    });
    download_page_link(&web, &page, &file, passcode.trim()).await
}

/// 个人盘目录列表（文件夹 + 文件合并；`pdir_fid` 支持 `-1` / `0` / `d:<id>`）。
pub async fn list_my_files(cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    let web = Web::new()?;
    let (uid, vei) = fetch_login_params(&web, cookie).await?;
    let folder_id = normalize_dir_fid(pdir_fid);
    list_cloud_files(&web, cookie, &uid, &vei, &folder_id).await
}

/// 在个人盘根目录建一个临时目录（已存在则返回同名目录的 fid，带 `d:` 前缀）。
pub async fn ensure_temp_dir(cookie: &str, dir_name: &str) -> Result<String> {
    let name = dir_name.trim();
    if name.is_empty() {
        bail!("蓝奏临时目录名不能为空");
    }
    let web = Web::new()?;
    let (uid, vei) = fetch_login_params(&web, cookie).await?;
    let root = list_cloud_files(&web, cookie, &uid, &vei, ROOT_FOLDER_ID).await?;
    if let Some(dir) = root.into_iter().find(|file| file.dir && file.file_name == name) {
        return Ok(dir.fid);
    }
    let id = create_folder(&web, cookie, &uid, &vei, ROOT_FOLDER_ID, name).await?;
    Ok(format!("{FOLDER_PREFIX}{id}"))
}

/// 在个人盘指定父目录下建子目录（返回 `d:<id>`）。
pub async fn create_sub_dir(cookie: &str, parent_fid: &str, name: &str) -> Result<String> {
    let parent = normalize_dir_fid(parent_fid);
    let web = Web::new()?;
    let (uid, vei) = fetch_login_params(&web, cookie).await?;
    let id = create_folder(&web, cookie, &uid, &vei, &parent, name.trim()).await?;
    Ok(format!("{FOLDER_PREFIX}{id}"))
}

/// 删除文件/文件夹：`d:` 前缀走删除文件夹（task=3），`f:` 或裸 id 走删除文件（task=6）。
pub async fn delete_file(fid: &str, cookie: &str) -> Result<()> {
    let raw = fid.trim();
    let web = Web::new()?;
    let (uid, vei) = fetch_login_params(&web, cookie).await?;
    if let Some(folder_id) = raw.strip_prefix(FOLDER_PREFIX) {
        let folder_id = folder_id.trim();
        if folder_id.is_empty() {
            bail!("蓝奏文件夹 id 为空");
        }
        doupload(
            &web,
            cookie,
            &uid,
            &vei,
            &[("task", "3"), ("folder_id", folder_id)],
            false,
        )
        .await?;
    } else {
        let file_id = raw.strip_prefix(FILE_PREFIX).unwrap_or(raw).trim();
        if file_id.is_empty() {
            bail!("蓝奏文件 id 为空");
        }
        doupload(
            &web,
            cookie,
            &uid,
            &vei,
            &[("task", "6"), ("file_id", file_id)],
            false,
        )
        .await?;
    }
    Ok(())
}

/// 在个人盘某目录里找同名文件/目录（带重试：新建目录/上传后列表有秒级延迟）。
pub async fn find_file_in_dir(cookie: &str, dir_fid: &str, name: &str) -> Result<Option<ShareFile>> {
    let web = Web::new()?;
    let (uid, vei) = fetch_login_params(&web, cookie).await?;
    let folder_id = normalize_dir_fid(dir_fid);
    for _ in 0..6 {
        let files = list_cloud_files(&web, cookie, &uid, &vei, &folder_id).await?;
        if let Some(file) = files.into_iter().find(|file| file.file_name == name) {
            return Ok(Some(file));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(None)
}

// ---------- 账号密码登录（文档 §1.2，Kotlin `LanzouApi.login`） ----------
//
// 蓝奏云自己的网页登录走官网 accounts.woozooo.com（不是分享页的 pan.lanzoui.com）：
// 1) POST /accounts.php 表单（task=uselogin / username / password / ref=pc.woozooo.com）；
// 2) 无挑战 Cookie 时服务端返回 JS 人机校验页（40 位十六进制 arg1 + acw_sc__v2），
//    本地按公开置换算法算出 Cookie 后重放登录请求（最多 4 次）；
// 3) 成功响应 `{zt:'1', msgs:<中转鉴权 URL>}` → GET msgs（带 Cookie、跟随跳转）下发登录 Cookie，
//    再访问一次文件页固定 PHPSESSID（vei 与该会话绑定，后续 doupload 需同一会话）；
// 4) 汇总 pc.woozooo.com 域的 Cookie 串返回（等价网页登录后的 ylogin + phpdisk_info）。
//
// 与 Kotlin 的差异只在 HTTP 层：OkHttp 的 CookieJar 会自动跟随跳转并**逐跳**保存 Set-Cookie，
// 而 reqwest 未启用 `cookies` 特性；若用自带跳转的 client 会丢掉 302 响应里的 Set-Cookie
// （登录任务态正是靠它下发），所以这里手动跟随跳转并在每一跳收 Cookie，语义与 OkHttp 一致。

/// 官网登录页（文档 §1.2）
const ACCOUNTS_URL: &str = "https://accounts.woozooo.com/accounts.php";
const ACCOUNTS_ORIGIN: &str = "https://accounts.woozooo.com";
const ACCOUNTS_HOST: &str = "accounts.woozooo.com";
/// 登录成功后下发的 Cookie 在 pc.woozooo.com 域（ylogin / phpdisk_info）
const LOGIN_COOKIE_HOST: &str = "pc.woozooo.com";
/// 登录表单 task / ref 参数（文档 §1.2）
const LOGIN_TASK: &str = "uselogin";
const LOGIN_REF: &str = "pc.woozooo.com";
/// 登录页 Referer（含 ref 参数，Kotlin 同款）
const ACCOUNTS_LOGIN_REFERER: &str =
    "https://accounts.woozooo.com/accounts.php?action=login&ref=pc.woozooo.com";
/// 人机校验重试上限（对齐 Kotlin：attempt < 4，即最多 4 次重放）
const LOGIN_CHALLENGE_MAX_RETRIES: usize = 4;
/// 登录跳转跟随上限（OkHttp 默认 20 跳）
const LOGIN_MAX_REDIRECTS: usize = 20;

/// 登录 POST 的固定请求头（Kotlin 在登录客户端上单独设置）。
const LOGIN_REQUEST_HEADERS: [(&str, &str); 5] = [
    ("User-Agent", WEB_UA),
    ("Origin", ACCOUNTS_ORIGIN),
    ("Referer", ACCOUNTS_LOGIN_REFERER),
    ("X-Requested-With", "XMLHttpRequest"),
    ("Accept", "application/json, text/javascript, */*; q=0.01"),
];

/// 登录专用请求：手动跟随跳转，并在**每一跳**把 Set-Cookie 收进 Cookie 罐。
///
/// 语义对齐 OkHttp `followRedirects(true)` + `CookieJar`：
/// - 每个请求按「当前 URL 的 host」取 Cookie 罐里的 Cookie；
/// - 301/302/303 后续请求改 GET（POST 的 body 不再发送），307/308 保留方法与 body；
/// - 最多跟随 20 跳；最终返回最后一跳的响应体文本。
async fn login_send(
    web: &Web,
    method: reqwest::Method,
    url: &str,
    headers: &[(&str, &str)],
    form: Option<&[(&str, &str)]>,
) -> Result<String> {
    let mut current_url = url.to_string();
    let mut current_method = method;
    let mut current_form = form;
    for _ in 0..LOGIN_MAX_REDIRECTS {
        let host = host_of(&current_url);
        let cookie = web.merged_cookie(&host, None);
        let mut request = if current_method == reqwest::Method::POST {
            web.raw.post(&current_url)
        } else {
            web.raw.get(&current_url)
        };
        for (key, value) in headers {
            request = request.header(*key, *value);
        }
        if !cookie.is_empty() {
            request = request.header("Cookie", cookie);
        }
        if let Some(fields) = current_form {
            request = request
                .header("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")
                .body(form_body(fields));
        }
        let response = request
            .send()
            .await
            .context("蓝奏云登录请求失败，请检查网络")?;
        web.store_set_cookies(&response);
        let status = response.status();
        let location = header_value(&response, LOCATION);
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            // 消费响应体，及时释放连接
            let _ = response.bytes().await;
            if location.trim().is_empty() {
                bail!("蓝奏云登录跳转异常，请稍后重试");
            }
            current_url = absolutize(&current_url, location.trim());
            if matches!(status.as_u16(), 301 | 302 | 303) {
                current_method = reqwest::Method::GET;
                current_form = None;
            }
            continue;
        }
        return Ok(response_text(response).await);
    }
    bail!("蓝奏云登录跳转次数过多，请稍后重试")
}

/// 从人机校验页取 `arg1`（40 位十六进制）。
/// 对齐 Kotlin `Regex("arg1\\s*=\\s*'([0-9A-Fa-f]{40})'")`：变量名边界 + 单引号包裹。
fn login_arg1(body: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(relative) = body[from..].find("arg1") {
        let position = from + relative;
        let boundary_ok = match body.get(..position).and_then(|text| text.chars().next_back()) {
            Some(character) => {
                !(character.is_ascii_alphanumeric() || character == '_' || character == '$')
            }
            None => true,
        };
        if boundary_ok {
            if let Some(rest) = body.get(position + "arg1".len()..) {
                let rest = rest.trim_start();
                if let Some(rest) = rest.strip_prefix('=') {
                    let rest = rest.trim_start();
                    if let Some(rest) = rest.strip_prefix('\'') {
                        let value: String = rest.chars().take(40).collect();
                        let quote_follows = rest
                            .get(value.len()..)
                            .map(|after| after.starts_with('\''))
                            .unwrap_or(false);
                        if value.len() == 40
                            && quote_follows
                            && value.chars().all(|character| character.is_ascii_hexdigit())
                        {
                            return Some(value);
                        }
                    }
                }
            }
        }
        from = position + "arg1".len();
    }
    None
}

/// 蓝奏账号密码登录，成功返回可用的 Cookie 串。
///
/// 官网 accounts.woozooo.com 表单登录（对齐 Kotlin `LanzouApi.login`）：
/// POST accounts.php →（人机校验页则本地算 acw_sc__v2 后重试）→ 校验 `zt` →
/// GET 中转鉴权地址 + 文件页固定会话 → 返回 `ylogin=..; ylogins=..; uag=..; phpdisk_info=..`。
/// 失败返回服务端文案（如「密码错误」「用户名不正确」）。
pub async fn login(account: &str, password: &str) -> anyhow::Result<String> {
    let name = account.trim();
    if name.is_empty() || password.is_empty() {
        bail!("请输入蓝奏云账号和密码");
    }
    let web = Web::new()?;
    let form_fields: [(&str, &str); 4] = [
        ("task", LOGIN_TASK),
        ("username", name),
        ("password", password),
        ("ref", LOGIN_REF),
    ];
    let mut body = login_send(
        &web,
        reqwest::Method::POST,
        ACCOUNTS_URL,
        &LOGIN_REQUEST_HEADERS,
        Some(form_fields.as_slice()),
    )
    .await?;
    // 人机校验页（含 arg1= 且没有 zt 字段）时算 acw_sc__v2 Cookie 后重放，最多 4 次（Kotlin 同款）
    let mut attempt = 0usize;
    while attempt < LOGIN_CHALLENGE_MAX_RETRIES
        && body.contains("arg1=")
        && !body.contains("\"zt\"")
    {
        let Some(arg1) = login_arg1(&body) else {
            break;
        };
        web.set_cookie(ACCOUNTS_HOST, "acw_sc__v2", &acw_sc_v2(&arg1));
        body = login_send(
            &web,
            reqwest::Method::POST,
            ACCOUNTS_URL,
            &LOGIN_REQUEST_HEADERS,
            Some(form_fields.as_slice()),
        )
        .await?;
        attempt += 1;
    }
    // 不是 JSON 对象（仍是校验页 / 网关错误页）按 Kotlin JSONObject 构造失败处理
    let json: Value = match serde_json::from_str::<Value>(body.trim()) {
        Ok(json) if json.is_object() => json,
        _ => bail!("蓝奏云登录失败，请稍后重试"),
    };
    if as_text(&json, "zt") != "1" {
        let message = as_text(&json, "msgs");
        if message.trim().is_empty() {
            bail!("蓝奏云登录失败，请检查账号密码");
        }
        bail!("{message}");
    }
    let relay = as_text(&json, "msgs");
    if !relay.trim().is_empty() {
        // 中转鉴权地址：跟随跳转以接收登录 Cookie（Kotlin runCatching，失败不致命，后面统一校验凭据）
        let relay_url = if relay.starts_with("http://") || relay.starts_with("https://") {
            relay.trim().to_string()
        } else {
            format!("{ACCOUNTS_ORIGIN}/{}", relay.trim().trim_start_matches('/'))
        };
        let relay_headers: [(&str, &str); 2] = [
            ("User-Agent", WEB_UA),
            ("Referer", "https://accounts.woozooo.com/"),
        ];
        let _ = login_send(
            &web,
            reqwest::Method::GET,
            &relay_url,
            &relay_headers,
            None,
        )
        .await;
        // 再访问一次文件页：获取/固定 PHPSESSID（vei 与该会话绑定，后续 doupload 需同一会话）
        let mydisk_headers: [(&str, &str); 2] =
            [("User-Agent", WEB_UA), ("Referer", MYDISK_URL)];
        let _ = login_send(
            &web,
            reqwest::Method::GET,
            MYDISK_FILES_URL,
            &mydisk_headers,
            None,
        )
        .await;
    }
    // 汇总 pc.woozooo.com 域下全部 Cookie（含 PHPSESSID），与网页登录得到的 Cookie 串等价
    let cookie = web.merged_cookie(LOGIN_COOKIE_HOST, None);
    if !cookie.contains("ylogin") || !cookie.contains("phpdisk_info") {
        bail!("蓝奏云登录未获取到有效凭据，请重试");
    }
    Ok(cookie)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plain_share() {
        let r = parse_share_url("https://wwx.lanzoux.com/iXnuF4c8sqmb").unwrap();
        assert_eq!(r.pwd_id, "iXnuF4c8sqmb");
        assert_eq!(r.passcode, "");
    }

    #[test]
    fn parse_share_with_pwd() {
        let r = parse_share_url("https://pan.lanzoui.com/ib8xyz?pwd=8k9m").unwrap();
        assert_eq!(r.pwd_id, "ib8xyz");
        assert_eq!(r.passcode, "8k9m");
        // 提取码参数别名（pass / passcode / password 都认）
        let r = parse_share_url("https://ww.lanzouj.com/b01abcd?passcode=1234").unwrap();
        assert_eq!(r.pwd_id, "b01abcd");
        assert_eq!(r.passcode, "1234");
    }

    #[test]
    fn parse_scheme_less_and_new_domains() {
        // 粘贴时可以没有协议头；lanzn 是 2026-10 起的域名族
        let r = parse_share_url("wwx.lanzoux.com/iXnuF4c8sqmb").unwrap();
        assert_eq!(r.pwd_id, "iXnuF4c8sqmb");
        let r = parse_share_url("https://abc.lanzn.com/iXnuF4c8sqmb").unwrap();
        assert_eq!(r.pwd_id, "iXnuF4c8sqmb");
        // 结尾斜杠 / 标点 / 片段都不影响
        let r = parse_share_url("https://wwx.lanzoux.com/iXnuF4c8sqmb/。").unwrap();
        assert_eq!(r.pwd_id, "iXnuF4c8sqmb");
    }

    #[test]
    fn parse_pwd_from_share_text() {
        let r = parse_share_url("蓝奏云分享：https://wwx.lanzoui.com/ih2y3j 提取码：abcd").unwrap();
        assert_eq!(r.pwd_id, "ih2y3j");
        assert_eq!(r.passcode, "abcd");
    }

    #[test]
    fn parse_rejects_non_lanzou() {
        // 蓝奏优享版（ilanzou.com）不是蓝奏云，不能被 contains("lanzou") 误判
        assert!(parse_share_url("https://www.ilanzou.com/s/abc123").is_err());
        assert!(parse_share_url("https://pan.quark.cn/s/abc123").is_err());
        assert!(parse_share_url("https://pan.baidu.com/s/1abc").is_err());
        assert!(parse_share_url("").is_err());
        assert!(parse_share_url("https://wwx.lanzoux.com/").is_err());
    }

    #[test]
    fn lanzou_host_family() {
        assert!(is_lanzou_host("wwx.lanzoux.com"));
        assert!(is_lanzou_host("pan.lanzoui.com"));
        assert!(is_lanzou_host("ww.lanzouj.com"));
        assert!(is_lanzou_host("wwo.lanzouk.com"));
        assert!(is_lanzou_host("lanzouv.com"));
        assert!(is_lanzou_host("lanzn.com"));
        assert!(is_lanzou_host("abc.lanzn.com"));
        assert!(is_lanzou_host("lansou.com"));
        assert!(!is_lanzou_host("www.ilanzou.com"));
        assert!(!is_lanzou_host("example.com"));
        assert!(!is_lanzou_host("notlanzou.com"));
        assert!(!is_lanzou_host("pan.lanzou.com.cn"));
    }

    #[test]
    fn acw_sc_v2_real_challenge_vector() {
        // 真实挑战页 `https://ww.lanzouj.com/iabc123xyz` 的 arg1 与页面 JS 跑出的 Cookie 值。
        assert_eq!(
            acw_sc_v2("4E6B81E6946A1F51A2C10CFB24EC1389C0BB8B74"),
            "6b1bd62b494d2ec927037345c0978aeb8fec0bde"
        );
        // 另一条真实向量（下载节点开发者域名下发的挑战页）
        assert_eq!(
            acw_sc_v2("4FA3E7C716780F52CE17AEEB8A4A17A2C4B9692B"),
            "6b1bd529619fd4e886622f24ca299ec3e92a45fc"
        );
    }

    #[test]
    fn display_size_units() {
        assert_eq!(parse_display_size("68.9 M"), 68 * 1024 * 1024 + (9 * 1024 * 1024) / 10);
        assert_eq!(parse_display_size("100 K"), 102400);
        assert_eq!(parse_display_size("1024"), 1024);
        assert_eq!(parse_display_size(""), 0);
        assert_eq!(
            extract_display_size(r#"<meta name="description" content="文件大小：68.9 M" />"#),
            parse_display_size("68.9 M")
        );
    }

    #[test]
    fn js_var_and_data_objects() {
        let html = r#"<script>
            var wp_sign = 'SIGN123';
            var ajaxdata = 'rTmP';
            $.ajax({ type:'post', url:'/ajaxfiles.php?file=175599606',
              data:{ 'action':'downprocess','websignkey':ajaxdata,'signs':ajaxdata,'sign':wp_sign,'websign':'','kd':1,'ves':1 } });
        </script>"#;
        assert_eq!(js_var(html, "wp_sign").as_deref(), Some("SIGN123"));
        assert_eq!(js_var(html, "ajaxdata").as_deref(), Some("rTmP"));
        let objects = data_objects(html);
        let down = objects
            .iter()
            .find(|object| object.get("action").map(|v| v.as_str()) == Some("downprocess"))
            .expect("downprocess data object");
        assert_eq!(down.get("sign").map(|v| v.as_str()), Some("SIGN123"));
        assert_eq!(down.get("websignkey").map(|v| v.as_str()), Some("rTmP"));
        assert_eq!(down.get("websign").map(|v| v.as_str()), Some(""));
        // data 里 el 是变量引用（el:el），页面没有 el 定义时跳过
        assert_eq!(find_file_id(html).as_deref(), Some("175599606"));
        assert_eq!(
            resolve_ajax_url(html, "https://pan.lanzoui.com", "175599606", false),
            "https://pan.lanzoui.com/ajaxfiles.php?file=175599606"
        );
    }

    #[test]
    fn iframe_and_input_parsing() {
        let html = r#"<iframe class="ifr2" name="1796986567" src="/fn?CW9XPVwwD2xV"></iframe>
            <input type="hidden" name="file" value="1234567">"#;
        assert_eq!(find_iframe_src(html).as_deref(), Some("/fn?CW9XPVwwD2xV"));
        assert_eq!(input_value(html, "file").as_deref(), Some("1234567"));
        assert_eq!(
            absolutize("https://pan.lanzoui.com", "/fn?abc"),
            "https://pan.lanzoui.com/fn?abc"
        );
        assert_eq!(
            absolutize("https://pan.lanzoui.com", "//down.example.com/file/1"),
            "https://down.example.com/file/1"
        );
    }

    #[test]
    fn parse_folder_share_page_and_token_roundtrip() {
        let html = r#"<title>我的文件夹 - 蓝奏云</title>
            <script>
            var lx = '2'; var fid = 'b01test'; var t = 'deadbeef'; var k = 'k123';
            function filemoreajax() {}
            </script>"#;
        let page = parse_share_page("https://pan.lanzoui.com/b01test", html);
        assert!(page.is_folder);
        assert_eq!(page.title, "我的文件夹");
        assert!(!page.needs_pwd);
        let folder = page.folder.as_ref().unwrap();
        let field = |name: &str| {
            folder
                .fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(field("lx"), Some("2"));
        assert_eq!(field("fid"), Some("b01test"));
        assert_eq!(field("t"), Some("deadbeef"));
        assert_eq!(field("k"), Some("k123"));
        assert_eq!(
            folder.endpoint,
            "https://pan.lanzoui.com/filemoreajax.php"
        );
        let token = token_from_page(&page);
        assert_eq!(token.title, "我的文件夹");
        assert_eq!(token.first_fid, "b01test");
        let back = page_from_token(&token.stoken).expect("token roundtrip");
        assert_eq!(back.share_url, page.share_url);
        assert_eq!(back.base_url, page.base_url);
        let back_folder = back.folder.as_ref().unwrap();
        assert_eq!(back_folder.endpoint, folder.endpoint);
        assert_eq!(back_folder.fields, folder.fields);
    }

    #[test]
    fn parse_new_folder_template_with_obfuscated_vars() {
        // 2026 年实测的新版文件夹分享页：变量名随机，filemoreajax 的 data 对象带 t/k 等字段
        let html = r#"<title>Inet-Download-Manager</title>
        <script>
        var in7jvj ='Inet-Download-Manager';
        var pwd;
        var pgs;
        var ibavrx = '1796987667';
        var _h97tq = 'd7196da350e6bb54ec8f8d15a82c4e85';
        pgs = 1;
        $.ajax({
          type:'post',
          url:'/filemoreajax.php?file=10593641',
          data:{'lx':2,'fid':10593641,'uid':'3693297','puid':'TOKEN','pg':pgs,
                'rep':'0','t':ibavrx,'k':_h97tq,'up':1,'ls':1,'pwd':pwd}
        });
        function filemoreajax() {}
        </script>"#;
        let page = parse_share_page("https://pan.lanzoui.com/b00momiusb", html);
        assert!(page.is_folder);
        let folder = page.folder.as_ref().expect("new template folder params");
        assert_eq!(
            folder.endpoint,
            "https://pan.lanzoui.com/filemoreajax.php?file=10593641"
        );
        let field = |name: &str| {
            folder
                .fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(field("lx"), Some("2"));
        assert_eq!(field("fid"), Some("10593641"));
        assert_eq!(field("uid"), Some("3693297"));
        assert_eq!(field("puid"), Some("TOKEN"));
        // 随机变量名反查：t/k 分别指向 ibavrx / _h97tq 的值
        assert_eq!(field("t"), Some("1796987667"));
        assert_eq!(field("k"), Some("d7196da350e6bb54ec8f8d15a82c4e85"));
        assert_eq!(field("up"), Some("1"));
        assert_eq!(field("ls"), Some("1"));
        // 动态字段（pg/pwd）不进固定字段表
        assert_eq!(field("pg"), None);
        assert_eq!(field("pwd"), None);
        let token = token_from_page(&page);
        assert_eq!(token.first_fid, "10593641");
        let back = page_from_token(&token.stoken).expect("token roundtrip");
        assert_eq!(back.folder.as_ref().unwrap().fields, folder.fields);
    }

    #[test]
    fn parse_single_file_share_page() {
        let html = r#"<title>测试文件.zip - 蓝奏云</title>
            <meta name="description" content="文件大小：1.5 M" />
            <iframe src="/fn?token"></iframe>
            <script>var fid = 175599606;</script>"#;
        let page = parse_share_page("https://pan.lanzoui.com/iabc123", html);
        assert!(!page.is_folder);
        assert_eq!(page.title, "测试文件.zip");
        assert_eq!(page.file_id, "175599606");
        let file = page.single_file.as_ref().unwrap();
        assert_eq!(file.fid, "iabc123");
        assert_eq!(file.file_name, "测试文件.zip");
        assert_eq!(file.size, parse_display_size("1.5 M"));
    }

    #[test]
    fn verify_page_data_object() {
        // 下载节点「验证并下载」页的真实结构（2026-12 实测）
        let html = r#"<script>
        function down_r(el){
          $.ajax({ type:'post', url:'ajax.php',
            data : { 'file':'AWkFJgApBSEF','el':el,'sign':'ADECYgtvUDIJZg==' },
            dataType:'json' });
        }
        </script><div onclick="down_r(2);">验证并下载</div>"#;
        let data = data_objects(html)
            .into_iter()
            .find(|object| object.contains_key("file"))
            .expect("verify data object");
        assert_eq!(data.get("file").map(|v| v.as_str()), Some("AWkFJgApBSEF"));
        assert_eq!(data.get("sign").map(|v| v.as_str()), Some("ADECYgtvUDIJZg=="));
        assert!(html.contains("验证并下载"));
    }

    #[test]
    fn gzip_decode_fixed_and_dynamic_blocks() {
        fn hex_to_bytes(hex: &str) -> Vec<u8> {
            let bytes = hex.as_bytes();
            let mut out = Vec::with_capacity(bytes.len() / 2);
            let mut i = 0;
            while i + 1 < bytes.len() {
                out.push(u8::from_str_radix(&hex[i..i + 2], 16).unwrap());
                i += 2;
            }
            out
        }
        // 固定 Huffman 块：gzip -9 "hello world"
        let fixed_blob =
            hex_to_bytes("1f8b080000000000020acb48cdc9c95728cf2fca49010085114a0d0b000000");
        assert_eq!(
            String::from_utf8(gunzip(&fixed_blob).unwrap()).unwrap(),
            "hello world"
        );
        // 动态 Huffman 块：重复 HTML（下载节点挑战页同款内容，4050 字节）
        let dynamic_blob = hex_to_bytes(
            "1f8b080000000000020aedce410e82301484e1abb82b5d41b122840709ade51e15a292d4d62068d4787713f402ee67398b7ff2d1693abb9aaedd385ca6fa66c7951d8fa262d2642a17262b64d68876239a548b44b72a95468b755ee844a95c6d252ba3c3ecbb69083ee2afa5af98b3fe196656be79c44b8a7fe7b40ffda3de85bb77c1f6142f93e22f000c30c000030c30c000030c30c000030c30c0f887f1016bb758ebd20f0000",
        );
        let decoded = gunzip(&dynamic_blob).unwrap();
        let text = String::from_utf8(decoded).unwrap();
        assert!(text.contains("var arg1='4E6B81E6946A1F51A2C10CFB24EC1389C0BB8B74'"));
        assert_eq!(text.len(), 4050);
        // 非 gzip 数据原样返回
        assert_eq!(
            decode_gzip_if_needed(b"<html>ok</html>".to_vec(), ""),
            b"<html>ok</html>"
        );
    }

    #[test]
    fn dir_fid_normalization() {
        assert_eq!(normalize_dir_fid(""), "-1");
        assert_eq!(normalize_dir_fid("0"), "-1");
        assert_eq!(normalize_dir_fid("root"), "-1");
        assert_eq!(normalize_dir_fid("d:12345"), "12345");
        assert_eq!(normalize_dir_fid("12345"), "12345");
    }

    #[test]
    fn login_arg1_parses_challenge_page() {
        // 真实挑战页片段：var arg1='40 位十六进制';
        let page = "var arg1='4E6B81E6946A1F51A2C10CFB24EC1389C0BB8B74';var arg2='x';";
        assert_eq!(
            login_arg1(page).as_deref(),
            Some("4E6B81E6946A1F51A2C10CFB24EC1389C0BB8B74")
        );
        // Kotlin 正则只认单引号
        assert!(login_arg1("var arg1=\"4E6B81E6946A1F51A2C10CFB24EC1389C0BB8B74\";").is_none());
        // 长度不是 40 / 非十六进制 / 页面里没有 arg1
        assert!(login_arg1("var arg1='1234';").is_none());
        assert!(login_arg1("var arg1='ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ';").is_none());
        assert!(login_arg1("<html>ok</html>").is_none());
    }

}
