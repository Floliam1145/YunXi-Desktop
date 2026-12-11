//! 百度网盘：分享解析（verify → xpan/share）→ 转存（share/transfer）→ 高速直链（locatedownload）。
//!
//! 来源：对齐 Kotlin 版 `BaiduApi.kt` / `BaiduConstants.kt`（YunX-Desktop-git），
//! 接口形态与 `quark.rs` / `pan_uc.rs` 保持一致，差异全部收敛在本文件内部。
//!
//! 百度与夸克 / UC 的关键差异（照 Kotlin 抓包结论翻译）：
//! - 分享链接形如 `https://pan.baidu.com/s/1AbCdEf?pwd=1234`，接口里的 surl 是**去掉开头 `1`** 的部分；
//! - 认证是网页登录 Cookie（必须含 `BDUSS=`），没有独立 token 接口：
//!   `share/verify` 返回 `randsk`（= sekey），列表/转存还要 `bdstoken`（gettemplatevariable），
//!   子目录列表必须携带 `BDCLND` cookie（值就是 sekey，否则 errno=2）；
//! - 分享列表响应里带 `share_id` / `uk`，转存必须用，所以本模块把 sekey/share_id/uk 一起编码进
//!   `ShareToken.stoken`（JSON 字符串，只给本模块自己解释）；
//! - 目录导航用**绝对路径**（本模块所有 `pdir_fid` 参数都是路径，根目录传 `/`、空串或 `0`），不是数字 fid；
//! - `/share/transfer` 是同步接口：`save_share` 直接返回转存后的新 fs_id，`wait_save_task` 原样回传；
//! - 百度官方没有「免转存直链」：`share_download_link` 按 Kotlin `BaiduResolveRepository.getShareDownloadLink`
//!   的链路实现——临时转存 → locatedownload 取 appall 高速链 → 立即删除临时转存；
//! - 个人盘列表优先 App 通道（`bdstoken = MD5(BDUSS)`），失败回退网页通道（对齐 Kotlin `listCloudFiles`）；
//! - 按任务约束没有引入额外 crate：App 通道需要的 MD5 在本文件内联实现。

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

// ---------- 常量（对齐 BaiduConstants） ----------

/// PC 网页 UA（share/verify、xpan/share、gettemplatevariable、share/transfer 使用）
const UA_WEB: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";
/// 百度客户端 UA（filemanager、locatedownload、api/create 等老接口使用）
const UA_NETDISK: &str = "netdisk;12.24.6;piano;android-android;16;JSbridge4.4.0;jointBridge;1.1.0";
/// 个人盘列表「App 通道」UA：版本号必须与 [`APP_VERSION`] 成对，百度会交叉校验
const UA_APP: &str = "netdisk;13.15.4;piano;android-android;16;JSbridge4.4.0;jointBridge;1.1.0;";
/// 个人盘列表「App 通道」协议版本（api/list 的 version 参数）
const APP_VERSION: &str = "13.15.4";
/// 百度网盘统一 app_id
const APP_ID: &str = "250528";
/// 单页 100 条（接口上限）；两个通道页码语义不同，但页大小可以共用一个值
const LIST_PAGE_SIZE: usize = 100;
/// 翻页硬上限：防止服务端忽略偏移/翻页参数导致死循环
const LIST_MAX_PAGES: usize = 100;

/// 临时转存目录名（对齐 Kotlin BaiduConstants.TEMP_DIR_NAME）。
///
/// 注意：百度所有目录参数都是**绝对路径**，实际目录是 `/YunX临时转存`。
pub const TEMP_DIR_NAME: &str = "YunX临时转存";

// ---------- 对外数据结构（与 quark.rs / pan_uc.rs 同名同风格） ----------

/// 分享引用：`pwd_id` 是去掉开头 `1` 的 surl，`passcode` 是提取码（可为空）。
#[derive(Debug, Clone)]
pub struct ShareRef {
    pub pwd_id: String,
    pub passcode: String,
}

/// 分享会话令牌。
///
/// 百度没有独立的 token 接口，`stoken` 是本模块自造的 JSON 负载（sekey + share_id + uk），
/// 只用于把「列表时拿到的身份信息」传给转存/取链接口，不要当普通字符串解析。
#[derive(Debug, Clone)]
pub struct ShareToken {
    pub stoken: String,
    pub title: String,
    pub first_fid: String,
}

/// 统一文件项。
///
/// - `fid`：文件是 `fs_id`（转存/取链用）；**目录是分享内绝对路径**（可直接当 `pdir_fid` 传回来导航）
/// - `share_fid_token`：分享内 / 个人盘内的绝对路径（如 `/folder/movie.mp4`）
#[derive(Debug, Clone)]
pub struct ShareFile {
    pub fid: String,
    pub share_fid_token: String,
    pub file_name: String,
    pub size: u64,
    pub dir: bool,
}

// ---------- 通用请求工具 ----------

/// 与 Kotlin `HttpClients.apiClient()` 对齐：连接 15s、读写 60s（模板风格：每次按需建 client）。
fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(60))
        .build()?)
}

/// 空 Cookie（游客模式看公开分享）时不发 Cookie 头：
/// 部分百度接口对空 Cookie 头会直接判未登录，干脆别带。
fn with_cookie(req: reqwest::RequestBuilder, cookie: &str) -> reqwest::RequestBuilder {
    if cookie.trim().is_empty() {
        req
    } else {
        req.header("Cookie", cookie)
    }
}

/// 发请求并解析 JSON；解析失败时把 HTTP 状态码带出来
/// （百度鉴权失败时可能直接回 HTML 登录页，只报「解析失败」会查不出是哪一类）。
async fn execute_json(req: reqwest::RequestBuilder) -> Result<Value> {
    let response = req.send().await.context("请求百度网盘接口失败")?;
    let status = response.status();
    let body = response.text().await.context("读取百度网盘响应失败")?;
    serde_json::from_str(&body).with_context(|| format!("响应解析失败（HTTP {}）", status.as_u16()))
}

/// errno == 0 视为成功；否则用 err_msg / show_msg / 兜底文案拼错误。
fn check_errno(json: &Value, fallback: &str) -> Result<()> {
    let errno = json_i64(json.get("errno"), 0);
    if errno == 0 {
        return Ok(());
    }
    // 常见：errno=-12 提取码错误 / 403 分享已失效 / 31066 文件不存在
    let mut message = String::new();
    for key in ["err_msg", "show_msg"] {
        let value = opt_text(json, key);
        if !value.trim().is_empty() && value != "null" {
            message = value;
            break;
        }
    }
    if message.is_empty() {
        message = fallback.to_string();
    }
    bail!("{message}（errno={errno}）")
}

/// 把 JSON 标量统一当字符串取：百度很多 id 字段一会儿数字一会儿字符串
/// （对应 Kotlin `JSONObject.optString`，数字会被转成字符串）。
fn as_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn opt_text(json: &Value, key: &str) -> String {
    as_text(json.get(key))
}

/// 取整数：兼容数字与数字字符串；缺失/非法时用默认值（对应 Kotlin optInt/optLong）。
fn json_i64(value: Option<&Value>, default: i64) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64))
            .unwrap_or(default),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(default),
        _ => default,
    }
}

/// 取无符号整数（size 用）：兼容数字与数字字符串。
fn json_u64(value: Option<&Value>, default: u64) -> u64 {
    match value {
        Some(Value::Number(number)) => number
            .as_u64()
            .or_else(|| number.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
            .unwrap_or(default),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(default),
        _ => default,
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn debug_enabled() -> bool {
    std::env::var("YUNX_DEBUG").is_ok()
}

// ---------- MD5（App 通道 bdstoken / 设备号需要） ----------
//
// 任务约束只允许 anyhow/reqwest/tokio/serde/serde_json/urlencoding/futures-util，
// 因此不引入 md-5 crate，内联一份标准 MD5（有单元测试校验已知向量）。

/// 标准 MD5，返回 32 位小写十六进制。
fn md5_hex(input: &[u8]) -> String {
    // 每轮左移位数
    const SHIFT: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    // K[i] = floor(2^32 * |sin(i + 1)|)
    const K: [u32; 64] = [
        0xd76a_a478,
        0xe8c7_b756,
        0x2420_70db,
        0xc1bd_ceee,
        0xf57c_0faf,
        0x4787_c62a,
        0xa830_4613,
        0xfd46_9501,
        0x6980_98d8,
        0x8b44_f7af,
        0xffff_5bb1,
        0x895c_d7be,
        0x6b90_1122,
        0xfd98_7193,
        0xa679_438e,
        0x49b4_0821,
        0xf61e_2562,
        0xc040_b340,
        0x265e_5a51,
        0xe9b6_c7aa,
        0xd62f_105d,
        0x0244_1453,
        0xd8a1_e681,
        0xe7d3_fbc8,
        0x21e1_cde6,
        0xc337_07d6,
        0xf4d5_0d87,
        0x455a_14ed,
        0xa9e3_e905,
        0xfcef_a3f8,
        0x676f_02d9,
        0x8d2a_4c8a,
        0xfffa_3942,
        0x8771_f681,
        0x6d9d_6122,
        0xfde5_380c,
        0xa4be_ea44,
        0x4bde_cfa9,
        0xf6bb_4b60,
        0xbebf_bc70,
        0x289b_7ec6,
        0xeaa1_27fa,
        0xd4ef_3085,
        0x0488_1d05,
        0xd9d4_d039,
        0xe6db_99e5,
        0x1fa2_7cf8,
        0xc4ac_5665,
        0xf429_2244,
        0x432a_ff97,
        0xab94_23a7,
        0xfc93_a039,
        0x655b_59c3,
        0x8f0c_cc92,
        0xffef_f47d,
        0x8584_5dd1,
        0x6fa8_7e4f,
        0xfe2c_e6e0,
        0xa301_4314,
        0x4e08_11a1,
        0xf753_7e82,
        0xbd3a_f235,
        0x2ad7_d2bb,
        0xeb86_d391,
    ];

    let mut message = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (
        0x6745_2301u32,
        0xefcd_ab89u32,
        0x98ba_dcfeu32,
        0x1032_5476u32,
    );
    for chunk in message.chunks_exact(64) {
        let mut words = [0u32; 16];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            words[index] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(words[g])
                    .rotate_left(SHIFT[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
}

// ---------- Cookie / 会话令牌 ----------

/// 关键 Cookie 字段：缺失 BDUSS 视为未登录（对齐 Kotlin `BaiduConstants.isValidCookie`）。
pub fn is_valid_cookie(cookie: &str) -> bool {
    cookie.contains("BDUSS=")
}

/// 从 Cookie 串取单个键（形如 `BDUSS=...; STOKEN=...`），缺失返回 None。
fn cookie_value<'a>(cookie: &'a str, name: &str) -> Option<&'a str> {
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some((key, value)) = part.split_once('=') {
            if key.trim() == name {
                return Some(value.trim());
            }
        }
    }
    None
}

/// App 通道 CSRF：百度 App 认的是 MD5(BDUSS)（32 位小写十六进制），不是网页返回的 bdstoken。
fn app_bdstoken(cookie: &str) -> String {
    let bduss = cookie_value(cookie, "BDUSS").unwrap_or("");
    md5_hex(bduss.as_bytes())
}

/// App 通道设备号：接口只要求形状像设备号（32 位大写十六进制 + "|0"）。
/// 不采集任何硬件标识，用 BDUSS 派生一个稳定的「账号级设备号」。
fn app_device_id(cookie: &str) -> String {
    let bduss = cookie_value(cookie, "BDUSS").unwrap_or("");
    format!(
        "{}|0",
        md5_hex(format!("yunx|{bduss}").as_bytes()).to_uppercase()
    )
}

/// bdstoken：gettemplatevariable 的网页 token（转存 / 建目录 / filemetas / 删除用）。
///
/// 与 Kotlin 的差异：Kotlin 在 `BaiduApi` 实例里缓存 bdstoken，本模块是无状态函数，
/// 每次按需重新取（多一次请求，但不会出现跨账号串用缓存的问题）。
async fn get_bdstoken(cookie: &str) -> Result<String> {
    let fields = urlencoding::encode(r#"["bdstoken"]"#);
    let url = format!(
        "https://pan.baidu.com/api/gettemplatevariable?clienttype=0&app_id={APP_ID}&web=1&fields={fields}"
    );
    let req = with_cookie(client()?.get(&url), cookie).header("User-Agent", UA_WEB);
    let json = execute_json(req)
        .await
        .context("获取百度 bdstoken 失败，请重新登录")?;
    let errno = json_i64(json.get("errno"), 0);
    if errno != 0 {
        bail!("获取百度 bdstoken 失败（errno={errno}），请重新登录");
    }
    let token = json
        .get("result")
        .map(|result| opt_text(result, "bdstoken"))
        .unwrap_or_default();
    if token.trim().is_empty() {
        bail!("获取百度 bdstoken 失败，请重新登录");
    }
    Ok(token)
}

/// 百度分享会话负载：sekey（randsk）+ 分享 id + 分享者 uk，编码进 `ShareToken.stoken`。
#[derive(Debug, Serialize, Deserialize)]
struct TokenPayload {
    #[serde(default)]
    sekey: String,
    #[serde(default)]
    share_id: String,
    #[serde(default)]
    uk: String,
}

fn encode_stoken(payload: &TokenPayload) -> Result<String> {
    serde_json::to_string(payload).context("序列化百度分享令牌失败")
}

fn parse_stoken(stoken: &str) -> Result<TokenPayload> {
    let payload: TokenPayload = serde_json::from_str(stoken.trim()).context(
        "百度分享令牌格式不正确（请使用本模块 share_token / list_share_with_token 返回的 stoken）",
    )?;
    Ok(payload)
}

// ---------- 分享链接解析 ----------

/// 从分享链接或整段分享文案里取分享码和提取码。
///
/// 百度分享码形如 `/s/1AbCdEfGh`，接口（share/verify、xpan/share、share/transfer）用的 surl
/// 是**去掉开头 `1`** 的部分（对齐 Kotlin `ShareLinkParser` 的抓包注释）。
/// 提取码优先取 `?pwd=`，其次取文案里的「提取码：xxxx」（也接受「访问码 / 密码」和全角冒号）。
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let text = input.trim();
    if text.is_empty() {
        bail!("百度分享链接为空");
    }
    if !text.to_ascii_lowercase().contains("pan.baidu.com") {
        bail!("不是百度网盘分享链接");
    }
    let raw_code: String = {
        let after = text
            .find("/s/")
            .map(|index| &text[index + 3..])
            .context("链接里没有分享码（/s/<code>）")?;
        after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect()
    };
    if raw_code.is_empty() {
        bail!("链接里没有分享码（/s/<code>）");
    }
    // 百度 surl 不包含开头的 "1"（Kotlin ShareLinkParser 同样先 removePrefix("1")）
    let pwd_id = raw_code
        .strip_prefix('1')
        .filter(|code| !code.is_empty())
        .map(|code| code.to_string())
        .context("百度分享码格式不正确（应为 /s/1...）")?;

    let mut passcode = String::new();
    // 链接参数：?pwd=xxxx（可能混在分享文案里，按 ? / & 切段找）
    for part in text.split(['?', '&']) {
        if let Some(value) = part.strip_prefix("pwd=") {
            let code: String = value
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !code.is_empty() {
                passcode = code;
                break;
            }
        }
    }
    if passcode.is_empty() {
        if let Some(code) = passcode_from_text(text) {
            passcode = code;
        }
    }
    Ok(ShareRef { pwd_id, passcode })
}

/// 文案里的「提取码: xxxx」：接受中英文冒号，取 4~8 位字母数字。
fn passcode_from_text(text: &str) -> Option<String> {
    for key in ["提取码", "访问码", "密码"] {
        let mut search_from = 0usize;
        while let Some(relative) = text[search_from..].find(key) {
            let position = search_from + relative;
            let after_key = position + key.len();
            let after = text[after_key..].trim_start();
            if let Some(after) = after.strip_prefix('：').or_else(|| after.strip_prefix(':')) {
                let code: String = after
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect();
                if (4..=8).contains(&code.len()) {
                    return Some(code);
                }
            }
            search_from = after_key;
            if search_from >= text.len() {
                break;
            }
        }
    }
    None
}

// ---------- 分享：验证 + 列表 ----------

/// 分享目录归一化：根目录是 "/"（接口 root=1），子目录是 "/folder" 形式（root=0）。
///
/// 根目录额外兼容 `""` / `"0"`（统一接口里常用 "0" 表示根，百度官方 xpan 接口也用 0 当根 fid），
/// 这样上层按「根目录传 0」的通用约定调用时不会把 "0" 当成 "/0" 目录。
fn normalize_share_dir(dir: &str) -> String {
    let dir = dir.trim();
    if dir.is_empty() || dir == "/" || dir == "0" {
        "/".to_string()
    } else if dir.starts_with('/') {
        dir.to_string()
    } else {
        format!("/{dir}")
    }
}

/// 有提取码才走 verify；公开分享（无提取码）直接返回空 sekey（游客也能列公开分享）。
async fn share_sekey(share: &ShareRef, cookie: &str) -> Result<String> {
    let passcode = share.passcode.trim();
    if passcode.is_empty() {
        return Ok(String::new());
    }
    verify_share(&share.pwd_id, passcode, cookie).await
}

/// 验证提取码：POST /share/verify，返回 randsk（URL 编码形式，直接当 sekey 用）。
async fn verify_share(surl: &str, pwd: &str, cookie: &str) -> Result<String> {
    let body = format!("pwd={}&vcode_str=&vcode=", urlencoding::encode(pwd));
    let url = format!("https://pan.baidu.com/share/verify?surl={surl}");
    let req = with_cookie(client()?.post(&url), cookie)
        .header("User-Agent", UA_WEB)
        .header("Referer", format!("https://pan.baidu.com/s/{surl}"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body);
    let json = execute_json(req).await?;
    check_errno(&json, "验证提取码失败")?;
    let sekey = opt_text(&json, "randsk");
    if sekey.trim().is_empty() {
        bail!("未返回分享密钥（randsk），请检查提取码或稍后重试");
    }
    Ok(sekey)
}

/// Cookie 里补 BDCLND（= sekey）：子目录列表 / 转存缺它会 errno=2；已有则不重复加。
fn cookie_with_bdclnd(cookie: &str, sekey: &str) -> String {
    if sekey.is_empty() || cookie.contains("BDCLND=") {
        return cookie.to_string();
    }
    if cookie.trim().is_empty() {
        format!("BDCLND={sekey}")
    } else {
        format!("{cookie}; BDCLND={sekey}")
    }
}

/// 分享列表一页：GET xpan/share?method=list。
///
/// 顶层 root=1、子目录 root=0（root=1 下百度会忽略 dir，子文件夹进不去）；
/// sekey 为空（公开分享）时省略 `&sekey=` 参数。
async fn fetch_share_list_page(
    surl: &str,
    sekey: &str,
    dir: &str,
    page: usize,
    cookie: &str,
) -> Result<Value> {
    let is_root = dir == "/";
    let mut url = format!(
        "https://pan.baidu.com/rest/2.0/xpan/share?method=list&shorturl={surl}&page={page}&num={LIST_PAGE_SIZE}&root={}&dir={}",
        if is_root { "1" } else { "0" },
        urlencoding::encode(dir)
    );
    if !sekey.is_empty() {
        url.push_str("&sekey=");
        url.push_str(sekey);
    }
    let cookie_header = cookie_with_bdclnd(cookie, sekey);
    let req = with_cookie(client()?.get(&url), &cookie_header)
        .header("User-Agent", UA_WEB)
        .header("Referer", format!("https://pan.baidu.com/s/{surl}"));
    execute_json(req).await
}

/// 分享列表的 errno 判定（对齐 Kotlin `listShare`）：
/// 无 sekey 却失败基本都是加密分享；errno=-6 是「未登录/身份验证失败」（游客模式常见），单独提示。
fn ensure_share_list_ok(json: &Value, sekey: &str) -> Result<()> {
    let errno = json_i64(json.get("errno"), 0);
    if errno == 0 {
        return Ok(());
    }
    if sekey.is_empty() {
        if errno == -6 {
            bail!("该分享需要提取码，或需要登录百度网盘（errno={errno}）");
        }
        bail!("该分享需要提取码（errno={errno}）");
    }
    check_errno(json, "获取分享文件列表失败")
}

/// 列表响应里的分享元信息：转存必须的 share_id / uk，以及分享标题。
#[derive(Debug, Default)]
struct ShareMeta {
    title: String,
    share_id: String,
    uk: String,
}

impl ShareMeta {
    fn merge(&mut self, json: &Value) {
        if self.title.is_empty() {
            self.title = opt_text(json, "title");
        }
        if self.share_id.is_empty() {
            self.share_id = as_text(json.get("share_id"));
        }
        if self.uk.is_empty() {
            self.uk = as_text(json.get("uk"));
        }
    }
}

/// 分享列表项 → 统一文件项。
///
/// 目录用 `path` 当 fid（导航时直接把它当 pdir_fid 传回来），文件用 `fs_id`（转存/取链用）；
/// `share_fid_token` 统一放分享内绝对路径，方便定位。
fn parse_share_item(item: &Value) -> Option<ShareFile> {
    let path = opt_text(item, "path");
    let fs_id = opt_text(item, "fs_id");
    let dir = opt_text(item, "isdir") == "1" || json_i64(item.get("isdir"), 0) == 1;
    let fid = if dir && !path.is_empty() {
        path.clone()
    } else if !fs_id.is_empty() {
        fs_id
    } else {
        path.clone()
    };
    if fid.is_empty() {
        return None;
    }
    let path_token = if path.is_empty() { fid.clone() } else { path };
    Some(ShareFile {
        fid,
        share_fid_token: path_token,
        file_name: opt_text(item, "server_filename"),
        size: json_u64(item.get("size"), 0),
        dir,
    })
}

/// 取分享元信息（标题 / share_id / uk）。
pub async fn share_token(share: &ShareRef, cookie: &str) -> Result<ShareToken> {
    let sekey = share_sekey(share, cookie).await?;
    let json = fetch_share_list_page(&share.pwd_id, &sekey, "/", 1, cookie).await?;
    ensure_share_list_ok(&json, &sekey)?;
    let mut meta = ShareMeta::default();
    meta.merge(&json);
    if meta.share_id.is_empty() || meta.uk.is_empty() {
        bail!("百度分享列表没有返回 share_id/uk，无法创建转存会话（分享可能已失效）");
    }
    let first_fid = json
        .get("list")
        .and_then(Value::as_array)
        .and_then(|list| list.iter().find_map(|item| parse_share_item(item)))
        .map(|file| file.fid)
        .unwrap_or_default();
    let payload = TokenPayload {
        sekey,
        share_id: meta.share_id,
        uk: meta.uk,
    };
    Ok(ShareToken {
        stoken: encode_stoken(&payload)?,
        title: meta.title,
        first_fid,
    })
}

/// 列表 + 配套令牌（转存必须用「列这份列表时的同一个 sekey / share_id / uk」）。
///
/// `pdir_fid` 在本模块里是**分享内绝对路径**：根目录传 `/`、空串或 `0`，子目录传 `/folder`。
/// 自动翻页（每页 100，最多 100 页）。
pub async fn list_share_with_token(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let sekey = share_sekey(share, cookie).await?;
    let dir = normalize_share_dir(pdir_fid);
    let mut meta = ShareMeta::default();
    let mut files = Vec::new();
    let mut page = 1usize;
    loop {
        let json = fetch_share_list_page(&share.pwd_id, &sekey, &dir, page, cookie).await?;
        ensure_share_list_ok(&json, &sekey)?;
        meta.merge(&json);
        let list = match json.get("list").and_then(Value::as_array) {
            Some(list) => list,
            None => bail!("百度分享文件列表响应不完整（缺少 list）"),
        };
        let count = list.len();
        for item in list {
            if let Some(file) = parse_share_item(item) {
                files.push(file);
            }
        }
        if count < LIST_PAGE_SIZE || page >= LIST_MAX_PAGES {
            break;
        }
        page += 1;
    }
    // 子目录的 list 响应可能不带 title/share_id/uk：补一次根目录元信息（转存必需）
    if meta.title.is_empty() || meta.share_id.is_empty() || meta.uk.is_empty() {
        if let Ok(json) = fetch_share_list_page(&share.pwd_id, &sekey, "/", 1, cookie).await {
            meta.merge(&json);
        }
    }
    if meta.share_id.is_empty() || meta.uk.is_empty() {
        bail!("百度分享列表没有返回 share_id/uk，无法创建转存会话（分享可能已失效）");
    }
    let first_fid = files
        .first()
        .map(|file| file.fid.clone())
        .unwrap_or_default();
    let payload = TokenPayload {
        sekey,
        share_id: meta.share_id,
        uk: meta.uk,
    };
    let token = ShareToken {
        stoken: encode_stoken(&payload)?,
        title: meta.title,
        first_fid,
    };
    Ok((token, files))
}

/// 只要列表，丢弃令牌。
pub async fn list_share(share: &ShareRef, cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
}

// ---------- 转存 ----------

/// 转存结果：新 fs_id + 新绝对路径（locatedownload 用路径取链）。
struct TransferResult {
    fs_id: String,
    path: String,
}

/// 把分享文件转存到个人盘指定目录（百度按**绝对路径**，`to_dir` 传 `/` 或 `/YunX临时转存`）。
///
/// 对应 Kotlin `BaiduApi.transfer`：POST /share/transfer?shareid=&from=&sekey=...
/// body 只有 fsidlist + path；verify 拿到的 BDCLND 也必须带（缺了 errno=2）。
async fn transfer_share_file(
    payload: &TokenPayload,
    file: &ShareFile,
    to_dir: &str,
    cookie: &str,
) -> Result<TransferResult> {
    if file.dir {
        bail!(
            "百度转存只支持文件，不支持直接转存文件夹（{}）",
            if file.file_name.is_empty() {
                "未命名"
            } else {
                file.file_name.as_str()
            }
        );
    }
    if payload.share_id.is_empty() || payload.uk.is_empty() {
        bail!("百度分享会话缺少 share_id/uk，请重新调用 list_share_with_token 获取");
    }
    let bdstoken = get_bdstoken(cookie).await?;
    let target_dir = normalize_personal_dir(to_dir);
    let url = format!(
        "https://pan.baidu.com/share/transfer?shareid={}&from={}&channel=chunlei&sekey={}&ondup=newcopy&web=1&app_id={APP_ID}&bdstoken={bdstoken}&clienttype=0",
        payload.share_id, payload.uk, payload.sekey
    );
    let fsid_list = json!([file.fid]).to_string();
    let body = format!(
        "fsidlist={}&path={}",
        urlencoding::encode(&fsid_list),
        urlencoding::encode(&target_dir)
    );
    let cookie_header = cookie_with_bdclnd(cookie, &payload.sekey);
    let req = with_cookie(client()?.post(&url), &cookie_header)
        .header("User-Agent", UA_WEB)
        .header("Origin", "https://pan.baidu.com")
        .header("Referer", "https://pan.baidu.com/s/")
        .header(
            "Content-Type",
            "application/x-www-form-urlencoded; charset=UTF-8",
        )
        .body(body);
    let json = execute_json(req).await?;
    check_errno(&json, "转存失败")?;
    let first = json
        .get("extra")
        .and_then(|extra| extra.get("list"))
        .and_then(Value::as_array)
        .and_then(|list| list.first());
    let fs_id = first
        .map(|item| opt_text(item, "to_fs_id"))
        .unwrap_or_default();
    if fs_id.is_empty() {
        bail!("转存失败：未返回新文件 fs_id");
    }
    let path = first.map(|item| opt_text(item, "to")).unwrap_or_default();
    let path = if path.is_empty() {
        join_path(&target_dir, &file.file_name)
    } else {
        path
    };
    Ok(TransferResult { fs_id, path })
}

/// 转存分享文件到指定目录，返回转存后的新 fs_id。
///
/// 与夸克/UC 的差异：百度 `/share/transfer` 是**同步**接口，没有 task_id，
/// 这里把新 fs_id 当作「任务标识」返回；`wait_save_task` 会原样回传它，上层可沿用统一流程。
pub async fn save_share(
    _share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    _src_pdir_fid: &str,
    to_pdir_fid: &str,
    cookie: &str,
) -> Result<String> {
    // 百度转存不需要 surl / 源目录：share_id + uk + sekey 全在 token 里，fs_id 定位文件
    let payload = parse_stoken(&token.stoken)?;
    let transferred = transfer_share_file(&payload, file, to_pdir_fid, cookie).await?;
    Ok(transferred.fs_id)
}

/// 百度转存是同步接口，没有真正的任务轮询：
/// 入参就是 `save_share` 返回的新 fs_id，这里原样回传（保留统一接口，调用方无需分支）。
pub async fn wait_save_task(task_id: &str, _cookie: &str) -> Result<Option<String>> {
    let fs_id = task_id.trim();
    if fs_id.is_empty() {
        bail!("百度转存任务标识为空");
    }
    Ok(Some(fs_id.to_string()))
}

// ---------- 下载直链 ----------

/// 获取高速下载直链（官方 locatedownload 接口，对齐 Kotlin `locateDownload`）：
/// POST d.pcs.baidu.com/rest/2.0/pcs/file?method=locatedownload&path=<完整路径>。
///
/// 响应 urls[] 按 rank 返回多个候选 CDN 直链（自带 sign/expires）：
/// - rank1 常见 d2-ant.baidu.com（encrypt=1 加密通道，内容需 AES-CTR 解密且部分网络 TLS 握手失败）
/// - rank2+ 是 appallNN.baidupcs.com（encrypt=0 明文通道，可直接 Range 下载）
/// 优先选 encrypt=0 的 https 直链；全加密时退回 https 候选，最后兜底第一个。
pub async fn locate_download(path: &str, cookie: &str) -> Result<String> {
    let time = now_secs();
    // 抓包常量：psign 写死；rand/devuid/cuid/deviceid 有 BDUSS 登录态时可直接复用
    let url = format!(
        "https://d.pcs.baidu.com/rest/2.0/pcs/file?method=locatedownload&app_id={APP_ID}&clienttype=17&ver=4.0&ant=1&check_blue=1&es=1&esl=1&apn_id=1_-1&freeisp=0&queryfree=0&use=1&dtype=1&eck=1&ehps=1&err_ver=1.0&network_type=WIFI&channel=0&path={}&time={time}&rand=5ed606e9da222cde0474cdf70eda884b&devuid=0F1E9FC2E084472DA5A61C4CF4C759AF&cuid=0F1E9FC2E084472DA5A61C4CF4C759AF&deviceid=348642637967375013&psign=860a071f77c860e8cea06e4e54c518f3&version=2.2.111.34&version_app=12.24.6&vip=0",
        urlencoding::encode(path)
    );
    let req = with_cookie(client()?.post(&url), cookie)
        .header("User-Agent", UA_NETDISK)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body("0");
    let json = execute_json(req).await?;
    check_errno(&json, "获取高速下载链接失败")?;
    let candidates: Vec<(String, i64)> = json
        .get("urls")
        .and_then(Value::as_array)
        .map(|urls| {
            urls.iter()
                .filter_map(|item| {
                    let url = opt_text(item, "url");
                    if url.trim().is_empty() {
                        None
                    } else {
                        Some((url, json_i64(item.get("encrypt"), 1)))
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let mut plain: Vec<(String, i64)> = candidates
        .iter()
        .filter(|(_, encrypt)| *encrypt == 0)
        .cloned()
        .collect();
    plain.sort_by_key(|(url, _)| !url.starts_with("https"));
    if let Some((url, _)) = plain.into_iter().next() {
        return Ok(url);
    }
    if let Some((url, _)) = candidates
        .iter()
        .find(|(url, _)| url.starts_with("https"))
        .cloned()
    {
        return Ok(url);
    }
    if let Some((url, _)) = candidates.into_iter().next() {
        return Ok(url);
    }
    bail!("未返回下载链接")
}

/// filemetas（按 fs_id 取 dlink + 绝对路径），个人盘文件取链用。
async fn file_metas(fs_id: &str, cookie: &str) -> Result<Value> {
    let bdstoken = get_bdstoken(cookie).await?;
    let fsids = json!([fs_id]).to_string();
    let url = format!(
        "https://pan.baidu.com/api/filemetas?dlink=1&fsids={}&bdstoken={bdstoken}&clienttype=0&app_id={APP_ID}&web=1",
        urlencoding::encode(&fsids)
    );
    let req = with_cookie(client()?.get(&url), cookie).header("User-Agent", UA_WEB);
    let json = execute_json(req).await?;
    check_errno(&json, "获取下载链接失败")?;
    match json
        .get("info")
        .and_then(Value::as_array)
        .and_then(|list| list.first())
        .cloned()
    {
        Some(info) => Ok(info),
        None => bail!("百度 filemetas 没有返回文件信息"),
    }
}

/// 个人盘文件取直链（转存完成后用）。
///
/// 优先用 locatedownload 的 appall 高速链（filemetas 会顺手返回绝对路径），
/// 失败再退回 filemetas 自带的 dlink（对齐 Kotlin `fileMetasDlink`）。
pub async fn personal_download_link(fid: &str, cookie: &str) -> Result<String> {
    let info = file_metas(fid, cookie).await?;
    let dlink = opt_text(&info, "dlink");
    let path = opt_text(&info, "path");
    if !path.is_empty() {
        if let Ok(link) = locate_download(&path, cookie).await {
            return Ok(link);
        }
    }
    if !dlink.is_empty() {
        return Ok(dlink);
    }
    bail!("百度个人盘取链失败：filemetas 未返回 dlink（文件可能已被删除）")
}

/// 分享文件取直链。
///
/// 百度没有官方「免转存直链」：这里对齐 Kotlin `BaiduResolveRepository.getShareDownloadLink`——
/// 临时转存 → locatedownload 取 appall 高速链 → 立即删除临时转存
/// （appall 直链自带签名，删除转存文件后仍然有效，所以网盘不留残留）。
pub async fn share_download_link(
    _share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<String> {
    if file.dir {
        bail!("百度分享的文件夹不能直接取下载链接，请展开目录后选择文件（或先转存）");
    }
    let payload = parse_stoken(&token.stoken)?;
    let temp_dir = ensure_temp_dir(cookie, TEMP_DIR_NAME).await?;
    let transferred = transfer_share_file(&payload, file, &temp_dir, cookie).await?;
    let link = locate_download(&transferred.path, cookie).await?;
    // appall 直链不依赖转存文件存活：取链成功后立即清理（失败不阻断，与 Kotlin 一致）
    let _ = delete_file(&transferred.path, cookie).await;
    let temp_root = format!("/{TEMP_DIR_NAME}");
    if transferred.path.starts_with(&format!("{temp_root}/")) {
        let _ = delete_file(&temp_root, cookie).await;
    }
    Ok(link)
}

// ---------- 个人盘目录 / 文件管理 ----------

/// 个人盘目录归一化：根目录 "/"；其余保证以 "/" 开头、去掉尾部 "/"。
///
/// 根目录兼容 `""` / `"0"`（沿统一接口「根目录 fid=0」的约定），避免被当成 "/0"。
fn normalize_personal_dir(dir: &str) -> String {
    let dir = dir.trim();
    if dir.is_empty() || dir == "/" || dir == "0" {
        return "/".to_string();
    }
    let mut out = if dir.starts_with('/') {
        dir.to_string()
    } else {
        format!("/{dir}")
    };
    while out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

/// 拼接绝对路径（父目录 + 名字）。
fn join_path(parent: &str, name: &str) -> String {
    let parent = normalize_personal_dir(parent);
    let name = name.trim().trim_matches('/');
    if parent == "/" {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// 个人盘列表（自动翻页）：`pdir_fid` 是目录**绝对路径**（根目录传 "/" / 空串 / "0"）。
///
/// 两个通道参数与 UA 不能混用（对齐 Kotlin `listCloudFiles`）：
/// - App 通道（首选）：clienttype=1 + 空 channel + bdstoken=MD5(BDUSS) + App UA；
/// - 网页通道（兜底）：channel=chunlei&clienttype=0&web=1 + 网页 UA + 站内 Referer。
pub async fn list_my_files(cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    let dir = normalize_personal_dir(pdir_fid);
    match fetch_personal_list(cookie, &dir, true).await {
        Ok(files) => Ok(files),
        Err(app_error) => {
            if debug_enabled() {
                eprintln!("[debug] 百度个人盘 App 通道失败，回退网页通道：{app_error:#}");
            }
            match fetch_personal_list(cookie, &dir, false).await {
                Ok(files) => Ok(files),
                // 两个通道都失败：把真实原因抛出去，不要假装成空目录
                Err(web_error) => {
                    bail!("百度文件列表加载失败（app: {app_error:#}; web: {web_error:#}）")
                }
            }
        }
    }
}

/// 个人盘列表页 URL：App 通道 / 网页通道两套参数，混用会被判参数错误（errno=2）。
fn list_page_url(cookie: &str, dir: &str, app: bool, page: usize) -> String {
    let encoded_dir = urlencoding::encode(dir);
    if app {
        let uid = app_device_id(cookie);
        format!(
            "https://pan.baidu.com/api/list?clienttype=1&app_id={APP_ID}&version={APP_VERSION}&channel=&bdstoken={}&devuid={uid}&cuid={uid}&apn_id=0_0&freeisp=0&queryfree=2&start={}&limit={LIST_PAGE_SIZE}&preset=0&order=time&desc=1&dir={encoded_dir}",
            app_bdstoken(cookie),
            page * LIST_PAGE_SIZE
        )
    } else {
        format!(
            "https://pan.baidu.com/api/list?channel=chunlei&clienttype=0&app_id={APP_ID}&web=1&page={}&num={LIST_PAGE_SIZE}&order=time&desc=1&dir={encoded_dir}",
            page + 1
        )
    }
}

/// 按指定通道逐页拉取目录。
///
/// 分页语义两边不同：App 通道用 `start/limit` 偏移，网页通道用 `page/num` 页码——
/// 所以只能整条通道走完再决定要不要换另一条，不能从中间页切换（会漏文件）。
async fn fetch_personal_list(cookie: &str, dir: &str, app: bool) -> Result<Vec<ShareFile>> {
    let mut files = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for page in 0..LIST_MAX_PAGES {
        let url = list_page_url(cookie, dir, app, page);
        let mut req = with_cookie(client()?.get(&url), cookie)
            .header("User-Agent", if app { UA_APP } else { UA_WEB });
        if !app {
            req = req.header("Referer", "https://pan.baidu.com/disk/main");
        }
        let json = execute_json(req).await?;
        if json_i64(json.get("errno"), 0) != 0 {
            bail!("{}", list_error_message(&json));
        }
        let list = match json.get("list").and_then(Value::as_array) {
            Some(list) => list,
            None => bail!("百度文件列表响应不完整，请刷新重试"),
        };
        let mut fresh = 0usize;
        for item in list {
            if let Some(file) = parse_personal_item(item) {
                if seen.insert(file.fid.clone()) {
                    fresh += 1;
                    files.push(file);
                }
            }
        }
        // 本页未满一页 → 已是最后一页；整页都是重复项 → 服务端忽略了偏移，继续翻只会死循环
        if list.len() < LIST_PAGE_SIZE || fresh == 0 {
            break;
        }
    }
    Ok(files)
}

/// 个人盘列表项 → 统一文件项（fid=fs_id，share_fid_token=绝对路径）。
fn parse_personal_item(item: &Value) -> Option<ShareFile> {
    let path = opt_text(item, "path");
    let fs_id = opt_text(item, "fs_id");
    let fid = if fs_id.is_empty() {
        path.clone()
    } else {
        fs_id
    };
    if fid.is_empty() {
        return None;
    }
    Some(ShareFile {
        fid,
        share_fid_token: path,
        file_name: opt_text(item, "server_filename"),
        size: json_u64(item.get("size"), 0),
        dir: opt_text(item, "isdir") == "1" || json_i64(item.get("isdir"), 0) == 1,
    })
}

/// 列表失败的错误文案：errno 一定带上，服务端有 err_msg 就一起显示（对齐 Kotlin `listErrorMessage`）。
fn list_error_message(json: &Value) -> String {
    let errno = json_i64(json.get("errno"), 0);
    // 字段为 JSON null 时 optString 会返回 "null"，直接拼进提示会变成「：null」
    let mut message = String::new();
    for key in ["err_msg", "errmsg", "show_msg"] {
        let value = opt_text(json, key);
        if !value.trim().is_empty() && value != "null" {
            message = value;
            break;
        }
    }
    let mut out = format!("百度文件列表加载失败（errno={errno}");
    if !message.is_empty() {
        out.push('：');
        out.push_str(&message);
    }
    out.push('）');
    if errno == -6 {
        out.push_str("，登录已失效，请重新登录百度网盘");
    }
    out
}

/// 创建目录（百度按绝对路径；用 api/create?a=commit，filemanager?opera=mkdir 在纯 Cookie 下恒 errno=2）。
async fn create_dir(cookie: &str, path: &str) -> Result<()> {
    let path = normalize_personal_dir(path);
    let bdstoken = get_bdstoken(cookie).await?;
    // body 里 `size` 故意不带值（对齐 Kotlin 抓包，百度这样也认）
    let body = format!(
        "path={}&isdir=1&size&block_list=%5B%5D&method=post&dataType=json",
        urlencoding::encode(&path)
    );
    let url = format!(
        "https://pan.baidu.com/api/create?a=commit&channel=chunlei&web=1&app_id={APP_ID}&clienttype=0&bdstoken={bdstoken}"
    );
    let req = with_cookie(client()?.post(&url), cookie)
        .header("User-Agent", UA_NETDISK)
        .header("Referer", "https://yun.baidu.com/disk/main")
        .header(
            "Content-Type",
            "application/x-www-form-urlencoded; charset=UTF-8",
        )
        .body(body);
    let json = execute_json(req).await?;
    check_errno(&json, "创建目录失败")?;
    Ok(())
}

/// 确保个人盘根目录下存在临时目录，返回其**绝对路径**（已存在直接复用）。
///
/// 与夸克/UC 不同：百度所有目录参数都是路径，所以返回的是 `/dir_name` 而不是数字 fid。
/// 对齐 Kotlin `ensureTempDir`：创建失败时回退根目录 "/"（不阻断后续转存）。
pub async fn ensure_temp_dir(cookie: &str, dir_name: &str) -> Result<String> {
    let name = dir_name.trim().trim_matches('/');
    if name.is_empty() {
        bail!("临时目录名不能为空");
    }
    let full = format!("/{name}");
    if let Ok(files) = list_my_files(cookie, "/").await {
        if files
            .iter()
            .any(|file| file.dir && (file.file_name == name || file.share_fid_token == full))
        {
            return Ok(full);
        }
    }
    match create_dir(cookie, &full).await {
        Ok(()) => Ok(full),
        Err(error) => {
            if debug_enabled() {
                eprintln!("[debug] 百度临时目录创建失败，回退根目录：{error:#}");
            }
            Ok("/".to_string())
        }
    }
}

/// 在个人盘指定父目录下建子目录，返回新目录的**绝对路径**（百度用路径不用 fid）。
///
/// 父目录参数和返回值都是路径：`parent_fid` 传 "/" 或 "/YunX临时转存"。
/// 若目录已存在（创建报「已存在」），从父目录列表里找到并返回它。
pub async fn create_sub_dir(cookie: &str, parent_fid: &str, name: &str) -> Result<String> {
    let name = name.trim().trim_matches('/');
    if name.is_empty() {
        bail!("子目录名不能为空");
    }
    let parent = normalize_personal_dir(parent_fid);
    let full = join_path(&parent, name);
    let create_error = match create_dir(cookie, &full).await {
        Ok(()) => return Ok(full),
        Err(error) => error,
    };
    // 已存在时 api/create 会报错：从父目录列表里确认一下，能复用就不算失败
    if let Ok(files) = list_my_files(cookie, &parent).await {
        if files
            .iter()
            .any(|file| file.dir && (file.file_name == name || file.share_fid_token == full))
        {
            return Ok(full);
        }
    }
    Err(create_error)
}

/// 把「fs_id 或绝对路径」统一成绝对路径（百度 filemanager 按路径操作）。
async fn resolve_path(fid_or_path: &str, cookie: &str) -> Result<String> {
    let key = fid_or_path.trim();
    if key.is_empty() {
        bail!("文件标识为空");
    }
    if key.starts_with('/') {
        return Ok(key.to_string());
    }
    let info = file_metas(key, cookie).await?;
    let path = opt_text(&info, "path");
    if path.is_empty() {
        bail!("无法定位百度文件路径（fs_id={key}）");
    }
    Ok(path)
}

/// 删除个人网盘文件（转存后清理用）。
///
/// 百度 filemanager 按**绝对路径**删除：入参是路径时直接用；是 fs_id 时先经 filemetas 换路径。
pub async fn delete_file(fid: &str, cookie: &str) -> Result<()> {
    let path = resolve_path(fid, cookie).await?;
    let bdstoken = get_bdstoken(cookie).await?;
    let filelist = json!([path]).to_string();
    let body = format!("filelist={}", urlencoding::encode(&filelist));
    let url = format!(
        "https://pan.baidu.com/api/filemanager?async=2&onnest=fail&opera=delete&bdstoken={bdstoken}&newVerify=1&clienttype=0&app_id={APP_ID}&web=1"
    );
    let req = with_cookie(client()?.post(&url), cookie)
        .header("User-Agent", UA_NETDISK)
        .header(
            "Content-Type",
            "application/x-www-form-urlencoded; charset=UTF-8",
        )
        .body(body);
    let json = execute_json(req).await?;
    // filemanager 删除走异步任务：errno==0 即已受理
    check_errno(&json, "删除文件失败")?;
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
        if let Some(file) = files.into_iter().find(|file| file.file_name == name) {
            return Ok(Some(file));
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    Ok(None)
}

// ---------- 单元测试（纯解析，不联网） ----------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_share_link_with_pwd() {
        let share = parse_share_url("https://pan.baidu.com/s/1AbCdEfGh?pwd=1234").unwrap();
        assert_eq!(share.pwd_id, "AbCdEfGh");
        assert_eq!(share.passcode, "1234");
    }

    #[test]
    fn parse_share_text_from_app() {
        let text = "链接: https://pan.baidu.com/s/1Xy-Z_9 提取码：ab12 复制这段内容后打开百度网盘";
        let share = parse_share_url(text).unwrap();
        assert_eq!(share.pwd_id, "Xy-Z_9");
        assert_eq!(share.passcode, "ab12");
    }

    #[test]
    fn parse_public_share_without_pwd() {
        let share = parse_share_url("https://pan.baidu.com/s/1abcDEF123").unwrap();
        assert_eq!(share.pwd_id, "abcDEF123");
        assert!(share.passcode.is_empty());
    }

    #[test]
    fn parse_rejects_non_baidu() {
        assert!(parse_share_url("https://pan.quark.cn/s/abc123").is_err());
        assert!(parse_share_url("https://pan.baidu.com/not-a-share").is_err());
    }

    #[test]
    fn token_payload_roundtrip() {
        let payload = TokenPayload {
            sekey: "rand%2Bsk".to_string(),
            share_id: "123".to_string(),
            uk: "456".to_string(),
        };
        let stoken = encode_stoken(&payload).unwrap();
        let parsed = parse_stoken(&stoken).unwrap();
        assert_eq!(parsed.sekey, payload.sekey);
        assert_eq!(parsed.share_id, payload.share_id);
        assert_eq!(parsed.uk, payload.uk);
        assert!(parse_stoken("").is_err());
    }

    #[test]
    fn normalizes_drive_paths() {
        assert_eq!(normalize_personal_dir(""), "/");
        assert_eq!(normalize_personal_dir("0"), "/");
        assert_eq!(normalize_personal_dir("YunX临时转存/"), "/YunX临时转存");
        assert_eq!(normalize_share_dir("folder"), "/folder");
        assert_eq!(normalize_share_dir("0"), "/");
        assert_eq!(join_path("/", "a"), "/a");
        assert_eq!(join_path("/x/", "y"), "/x/y");
    }

    #[test]
    fn md5_matches_known_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
    }
}
