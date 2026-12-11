//! 123 云盘：分享列表（匿名）→ 免转存取直链 / 转存到个人盘 → 个人盘取直链与文件管理。
//!
//! 协议来源：Kotlin 版 `Pan123Api.kt` / `Pan123Constants.kt` / `Pan123DeviceId.kt` /
//! `Pan123LoginSupport.kt`，链接形态对齐同目录 `ShareLinkParser.kt`，调用顺序对齐
//! `Pan123ResolveRepository.kt`（分享列表匿名、翻页靠 Page、`Next=="-1"` 结束）。
//!
//! 与夸克 / UC 的差异：
//! - 本模块的 `cookie` 参数实际是网页 `authorToken`（Bearer JWT），**不是 Cookie**；
//!   为兼容统一调用方，这里同时接受原值、`Bearer xxx` 和含 `authorToken=xxx` 的整段 Cookie；
//! - 分享列表匿名、无签名；分享下载与个人盘操作需要 `auth-key/auth-value` 签名头；
//! - 转存走 `<shareId>.mshare.123pan.cn` 子域，异步任务号必须同时知道 shareId，
//!   因此 `save_share` 返回 `"<shareId>:<taskID>"` 复合任务号，由 `wait_save_task` 拆开使用；
//! - 123 没有 stoken：`ShareToken.stoken` 占位放分享 ShareKey，`title` 取列表首个文件名。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use md5::Digest;
use serde_json::{json, Value};

// ---------- 常量（对齐 Pan123Constants.kt） ----------

/// 账号密码登录：另一个站（user.123pan.cn），不能与个人盘 API 混用 host
const SIGN_IN_URL: &str = "https://user.123pan.cn/api/user/sign_in";
const SIGN_IN_ORIGIN: &str = "https://user.123pan.cn";
const SIGN_IN_REFERER: &str = "https://user.123pan.cn/";
/// 账号密码登录专用 app-version（网页端是 3，登录接口要 132）
const APP_VERSION_SIGN_IN: &str = "132";

/// 分享文件列表（GET /b/api/share/get，匿名、无签名）
const SHARE_GET_URL: &str = "https://yun.123pan.cn/b/api/share/get";
/// 分享下载信息（POST /b/api/share/download/info，需登录 + 签名）
const SHARE_DOWNLOAD_INFO_URL: &str = "https://www.123865.com/b/api/share/download/info";
/// 个人盘文件列表（GET /b/api/file/list/new，需登录 + 签名）
const FILE_LIST_URL: &str = "https://yun.123pan.cn/b/api/file/list/new";
/// 个人盘下载信息（POST /api/file/download_info，注意无 /b/）
const FILE_DOWNLOAD_INFO_URL: &str = "https://yun.123pan.cn/api/file/download_info";
/// 删除 / 移入回收站（POST /b/api/file/trash）
const FILE_TRASH_URL: &str = "https://yun.123pan.cn/b/api/file/trash";
/// 新建文件夹 / 上传预创建（POST /b/api/file/upload_request，type=1 即建目录）
const FILE_UPLOAD_REQUEST_URL: &str = "https://yun.123pan.cn/b/api/file/upload_request";

/// 签名 path 必须与请求 path 逐字一致（含 /b、不含 host 与 query）
const PATH_SHARE_DOWNLOAD_INFO: &str = "/b/api/share/download/info";
const PATH_FILE_LIST: &str = "/b/api/file/list/new";
const PATH_FILE_DOWNLOAD_INFO: &str = "/api/file/download_info";
const PATH_FILE_TRASH: &str = "/b/api/file/trash";
const PATH_FILE_UPLOAD_REQUEST: &str = "/b/api/file/upload_request";

/// 浏览器 UA（web 系抓包）
const WEB_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/127.0.0.0 Safari/537.36";
/// Dart UA（分享列表 / 转存子域的匿名请求）
const DART_UA: &str = "Dart/3.12 (dart:io)";

/// platform：web（个人盘 / 分享列表 / 登录）
const PLATFORM_WEB: &str = "web";
/// platform：android（分享下载信息 www.123865.com）
const PLATFORM_ANDROID: &str = "android";
/// app-version：web 系
const APP_VERSION_WEB: &str = "3";
/// app-version：android 系（仅分享下载）
const APP_VERSION_ANDROID: &str = "39";

/// 下载 123 真实 CDN 直链时必须携带的 Referer
pub const DOWNLOAD_REFERER: &str = "https://yun.123pan.cn/";

/// 数字 0-9 的替换表（索引 = 数字值）
const SIGN_TABLE: &[u8; 10] = b"adefghlmyi";
/// 签名内部固定 OS
const SIGN_OS: &str = "web";
/// 签名内部固定 VER
const SIGN_VER: &str = "3";
/// timeSign 时间基准偏移：ts + 57600 秒（+16h，UTC 格式化；抓包实证）
const SIGN_OFFSET_SECONDS: u64 = 57_600;

// ---------- 数据结构（与 quark / uc 同名同形） ----------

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

#[derive(Debug, Clone)]
pub struct ShareFile {
    pub fid: String,
    /// 123 把下载 / 转存所需的字段编码进这个字段："S3KeyFlag|Etag|StorageNode"
    pub share_fid_token: String,
    pub file_name: String,
    pub size: u64,
    pub dir: bool,
}

/// 123 的文件元数据：个人盘取直链 / 删除时都要带 S3KeyFlag 与 Etag。
#[derive(Debug, Clone)]
struct FileMeta {
    id: String,
    s3_key_flag: String,
    etag: String,
    name: String,
    size: u64,
    dir: bool,
}

// ---------- 基础工具 ----------

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().build()?)
}

/// 请求体里的错误文案可能很长，日志 / 报错只留前缀。
fn brief(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= 160 {
        t.to_string()
    } else {
        let head: String = t.chars().take(160).collect();
        format!("{head}…")
    }
}

/// 从 JSON 里取字符串（123 的 id / 名字字段时而是数字时而是字符串，与 Kotlin optString 一致）。
fn text_of(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// 从 JSON 里取整数（对应 Kotlin `optInt/optLong` 的容错）。
fn num_of(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|x| x as i64))
            .or_else(|| n.as_f64().map(|x| x as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// 从 JSON 里取布尔（对应 Kotlin `optBoolean` 的容错）。
fn bool_of(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true") || s == "1",
        _ => false,
    }
}

/// `data` 字段（null / 缺失都当没有）。
fn data_of(v: &Value) -> Option<&Value> {
    v.get("data").filter(|d| !d.is_null())
}

/// 123 的 JSON 响应执行器：先拿文本，空响应与非法 JSON 都给可直接展示的中文错误。
async fn execute_json(resp: reqwest::Response) -> Result<Value> {
    let status = resp.status().as_u16();
    let text = resp.text().await.context("读取 123 接口响应失败")?;
    if text.trim().is_empty() {
        bail!("请求失败：响应为空（HTTP {status}）");
    }
    serde_json::from_str(&text)
        .with_context(|| format!("解析 123 接口响应失败（HTTP {status}）：{}", brief(&text)))
}

/// 成功判定（登录接口除外，业务接口统一 code == 0）。
fn check_ok(v: &Value, fallback: &str) -> Result<()> {
    let code = v.get("code").map(|_| num_of(v, "code")).unwrap_or(-1);
    if code == 0 {
        return Ok(());
    }
    let raw = text_of(v, "message");
    let message = if raw.trim().is_empty() {
        fallback
    } else {
        raw.trim()
    };
    match code {
        // 5112 = 没登录、5113 = 本月免费流量用尽：服务端原文往往很含糊
        5112 => bail!("请先在账号页登录 123 云盘，再获取下载地址"),
        5113 => bail!("123 云盘本月免费流量已用尽，需要开通会员或更换账号（{message}）"),
        _ => bail!("{message}（code={code}）"),
    }
}

// ---------- 签名算法（文档 §6，抓包逐字还原） ----------

/// 标准 CRC-32（IEEE 802.3）→ 小写十六进制，**不补前导零**
///（与 Kotlin `Long.toHexString(crc and 0xFFFFFFFF)` / Python `format('x')` 一致）。
fn crc32_hex(s: &str) -> String {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in s.as_bytes() {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    format!("{:x}", !crc)
}

/// 公历 since 1970-01-01 的天数 → (年, 月, 日)（Howard Hinnant 算法，避免引入日期库）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (y + i64::from(m <= 2), m, d)
}

/// UTC 时间戳 → Kotlin `%04d%02d%02d%02d%02d`（年 月 日 时 分）。
fn utc_minute(epoch_secs: u64) -> String {
    let secs = epoch_secs as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}{:02}{:02}{:02}{:02}",
        year,
        month,
        day,
        rem / 3_600,
        (rem % 3_600) / 60
    )
}

/// timeSign 明文：UTC `YYYYMMDDHHmm` 的每一位数字按替换表映射。
fn time_sign_key(ts: u64) -> String {
    let minute = utc_minute(ts.saturating_add(SIGN_OFFSET_SECONDS));
    minute
        .bytes()
        .map(|b| SIGN_TABLE[(b - b'0') as usize] as char)
        .collect()
}

/// 递增随机数（不引入 rand：xorshift64*，以时间 / 进程号播种）。
fn next_random_u64() -> u64 {
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut s = STATE.load(Ordering::Relaxed);
    if s == 0 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        s = nanos.rotate_left(17)
            ^ (std::process::id() as u64).wrapping_mul(0x2545_F491_4F6C_DD1D)
            ^ 0xDEAD_BEEF_CAFE_F00D;
        if s == 0 {
            s = 0x9E37_79B9_7F4A_7C15;
        }
    }
    s ^= s >> 12;
    s ^= s << 25;
    s ^= s >> 27;
    STATE.store(s, Ordering::Relaxed);
    s.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

/// 生成签名头（指定时间戳版本，单测用）。
fn make_sign_at(path: &str, ts: u64) -> (String, String) {
    // 1) auth-key (timeSign) = crc32_hex(替换表映射后的 UTC "YYYYMMDDHHmm"，基准 ts + 16h)
    let auth_key = crc32_hex(&time_sign_key(ts));
    // 2) auth-value = "<ts>-<random>-<crc32_hex(ts|random|path|web|3|auth_key)>"
    let random = next_random_u64() % 10_000_000;
    let signature_src = format!("{ts}|{random}|{path}|{SIGN_OS}|{SIGN_VER}|{auth_key}");
    (
        auth_key,
        format!("{ts}-{random}-{}", crc32_hex(&signature_src)),
    )
}

/// 生成 123 签名头（文档 §6.2）：返回 (auth-key, auth-value)。
/// 签名内部固定 OS=web / VER=3，与请求头 platform/app-version 无关。
pub fn make_sign(path: &str) -> (String, String) {
    make_sign_at(path, now_secs())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn md5_hex(s: &str) -> String {
    let digest = md5::Md5::digest(s.as_bytes());
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

// ---------- 设备标识 + 账号密码登录（Pan123DeviceId / Pan123LoginSupport 的移植） ----------

/// 生成 32 位小写十六进制设备标识（Kotlin `Pan123Constants.newLoginUuid`）。
pub fn new_login_uuid() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    md5_hex(&format!(
        "yunx-pan123-{nanos}-{}-{}",
        std::process::id(),
        next_random_u64()
    ))
}

fn is_hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 设备标识的落盘位置：Kotlin 存在 SharedPreferences，桌面端等价为 `~/.yunx/pan123_login_uuid`。
/// 可用 `YUNX_PAN123_DEVICE_FILE` 覆盖路径、`YUNX_PAN123_LOGIN_UUID` 直接指定值。
fn device_file_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("YUNX_PAN123_DEVICE_FILE") {
        return Some(PathBuf::from(path));
    }
    let base = std::env::var_os("YUNX_HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(base).join(".yunx").join("pan123_login_uuid"))
}

/// 设备标识（`loginuuid` 请求头，32 位十六进制）。
///
/// 123 把这个值当设备指纹做风控，账号密码登录也带它；生成一次即长期复用。
/// 未初始化 / 落盘失败时退化为进程内临时值（与 Kotlin 异常路径一致，只影响风控观感）。
pub fn device_id() -> String {
    static VALUE: OnceLock<String> = OnceLock::new();
    VALUE
        .get_or_init(|| {
            if let Ok(from_env) = std::env::var("YUNX_PAN123_LOGIN_UUID") {
                let v = from_env.trim().to_lowercase();
                if is_hex32(&v) {
                    return v;
                }
            }
            if let Some(path) = device_file_path() {
                if let Ok(saved) = std::fs::read_to_string(&path) {
                    let v = saved.trim().to_lowercase();
                    if is_hex32(&v) {
                        return v;
                    }
                }
                // 存进去的必须就是以后要用的那个值，否则「换了设备」的判断会跟着一起飘
                let generated = new_login_uuid();
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if std::fs::write(&path, generated.as_bytes()).is_ok() {
                    return generated;
                }
            }
            new_login_uuid()
        })
        .clone()
}

const MESSAGE_TOO_FREQUENT: &str = "123 登录请求过于频繁，请稍后重试";
/// 兜底文案：**绝不透传服务端原文**（它可能把账号甚至密码回显出来）
const MESSAGE_FALLBACK: &str = "123 登录失败，请检查账号和密码后重试";
const MESSAGE_VERIFY_REQUIRED: &str = "123 要求额外安全验证，请改用网页登录完成验证";
const MESSAGE_ACCOUNT_CHECK: &str = "123 账号暂时不可登录，请先在官方客户端检查账号状态";

/// 频率类关键词（出现即按「太频繁」提示，让用户等一会儿而不是反复试）
const FIFTY_PLUS_KEYWORDS: [&str; 4] = ["频繁", "频率", "次数", "稍后"];
/// 风控 / 验证类关键词
const VERIFY_KEYWORDS: [&str; 6] = [
    "验证码",
    "滑块",
    "安全验证",
    "验证失败",
    "captcha",
    "verify",
];
/// 账号状态类关键词
const FROZEN_KEYWORDS: [&str; 5] = ["冻结", "封禁", "封停", "注销", "禁用"];

/// 登录返回的令牌是否可用：非空、长度合理、不含控制字符（换行 / 空字节混进去会污染请求头）。
pub fn is_valid_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 16_384 && !value.chars().any(|c| c.is_control())
}

/// 把登录失败的响应翻译成一句能给用户看的中文（对齐 Kotlin `Pan123LoginSupport.describeFailure`）。
///
/// 顺序：HTTP 层先判，再看业务码，最后看服务端文案的关键词——文案只用于分类，一个字都不回显。
pub fn describe_login_failure(http_status: u16, code: i64, server_message: &str) -> String {
    let message = server_message.to_lowercase();
    if (300..400).contains(&http_status) {
        return "123 登录接口发生变化，请稍后重试".to_string();
    }
    if http_status == 429 {
        return MESSAGE_TOO_FREQUENT.to_string();
    }
    if http_status >= 500 {
        return "123 登录服务暂时不可用，请稍后重试".to_string();
    }
    if code == 429 {
        return MESSAGE_TOO_FREQUENT.to_string();
    }
    if FIFTY_PLUS_KEYWORDS.iter().any(|k| message.contains(k)) {
        return MESSAGE_TOO_FREQUENT.to_string();
    }
    if VERIFY_KEYWORDS.iter().any(|k| message.contains(k)) {
        return MESSAGE_VERIFY_REQUIRED.to_string();
    }
    if FROZEN_KEYWORDS.iter().any(|k| message.contains(k)) {
        return MESSAGE_ACCOUNT_CHECK.to_string();
    }
    MESSAGE_FALLBACK.to_string()
}

/// 账号密码登录（`POST https://user.123pan.cn/api/user/sign_in`），成功返回 authorToken。
///
/// 三个容易踩的点（与 Kotlin 版一致）：
/// 1. 这是另一个站（user.123pan.cn），个人盘 API 在 yun.123pan.cn，不能混用 host；
/// 2. 成功判定是 `code == 200`，不是其它接口的 `code == 0`；
/// 3. 密码按原值提交（不 trim），账号才 trim；失败文案绝不复述服务端原文。
pub async fn password_login(account: &str, password: &str) -> Result<String> {
    let passport = account.trim();
    if passport.is_empty() || password.is_empty() {
        bail!("请输入账号和密码");
    }
    if passport.chars().count() > 254 || password.chars().count() > 256 {
        bail!("账号或密码过长");
    }
    let body = json!({
        "passport": passport,
        "password": password,
        "remember": false,
    });
    let payload = serde_json::to_string(&body).context("序列化 123 登录请求失败")?;
    let resp = client()?
        .post(SIGN_IN_URL)
        .header("platform", PLATFORM_WEB)
        .header("app-version", APP_VERSION_SIGN_IN)
        .header("loginuuid", device_id())
        .header("Origin", SIGN_IN_ORIGIN)
        .header("Referer", SIGN_IN_REFERER)
        .header("User-Agent", WEB_UA)
        .header("Content-Type", "application/json; charset=utf-8")
        .body(payload)
        .send()
        .await
        // 网络层失败不给用户看底层错误
        .map_err(|_| anyhow::anyhow!("网络异常，无法连接 123 登录服务，请稍后重试"))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    let json: Option<Value> = serde_json::from_str(&text).ok();
    let code = json.as_ref().map(|v| num_of(v, "code")).unwrap_or(-1);
    let token = json
        .as_ref()
        .and_then(data_of)
        .map(|d| text_of(d, "token"))
        .unwrap_or_default();
    let server_message = json
        .as_ref()
        .map(|v| text_of(v, "message"))
        .unwrap_or_default();
    if (200..300).contains(&status) && code == 200 && is_valid_token(&token) {
        return Ok(token);
    }
    bail!("{}", describe_login_failure(status, code, &server_message))
}

// ---------- 登录令牌 / Cookie 兼容 ----------

/// 从统一调用方传进来的凭据里取出 123 的 Bearer 令牌。
///
/// 兼容三种传法：直接传 authorToken、`Bearer xxx`、整段 Cookie（含 `authorToken=xxx`）。
fn token_of(credential: &str) -> Result<String> {
    let raw = credential.trim();
    if raw.is_empty() {
        bail!("请先在账号页登录 123 云盘（缺少 authorToken）");
    }
    // 兼容 `Bearer xxx`
    let stripped = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .unwrap_or(raw);
    // 兼容整段 Cookie：优先 authorToken，其次常见令牌键
    let token = if let Some(idx) = stripped.find("authorToken=") {
        let rest = &stripped[idx + "authorToken=".len()..];
        let end = rest
            .find([';', '&', ' ', '\t', '"', '\r', '\n'])
            .unwrap_or(rest.len());
        rest[..end].trim().to_string()
    } else if stripped.contains(';') {
        // 整段 Cookie 里挑一个像令牌的键（123 正常只会带 authorToken，这里兜底）
        let mut found = String::new();
        for part in stripped.split(';') {
            if let Some((key, value)) = part.split_once('=') {
                let key = key.trim().to_ascii_lowercase();
                if matches!(
                    key.as_str(),
                    "authorization" | "token" | "access_token" | "auth_token"
                ) {
                    found = value.trim().trim_matches('"').to_string();
                    break;
                }
            }
        }
        // 没有任何令牌键时保留原串，交给下面的校验报错
        if found.is_empty() {
            stripped.to_string()
        } else {
            found
        }
    } else {
        stripped.to_string()
    };
    let clean = token.trim();
    if clean.is_empty() {
        bail!("123 登录令牌为空，请重新登录");
    }
    if clean.contains(';') || clean.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("无法从 Cookie 中识别 123 登录令牌（需要 authorToken）");
    }
    Ok(clean.to_string())
}

// ---------- 分享链接解析 ----------

/// 从分享文案里挑第一个 http(s) 链接（与 Kotlin `ShareLinkParser` 的 urlRegex 一致）。
fn find_url(text: &str) -> Option<String> {
    let start = text.find("http")?;
    let rest = &text[start..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let url = rest[..end].trim_end_matches(['。', '，', ',', '；', ';', ')', ']', '}', '"', '\'']);
    if url.is_empty() {
        None
    } else {
        Some(url.to_string())
    }
}

/// 取 `needle` 之后、到下一个分隔符为止的片段。
fn segment_after<'a>(url: &'a str, needle: &str) -> Option<&'a str> {
    let start = url.find(needle)? + needle.len();
    let rest = &url[start..];
    let end = rest
        .find(['?', '&', '/', '#', ' ', '\t', '\r', '\n'])
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

/// URL query 里某个参数的值（不校验字符集，交给服务端判断）。
fn query_param(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    for part in query.split(['&', '#']) {
        if let Some((k, v)) = part.split_once('=') {
            if k.trim() == key {
                let value = v.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// 分享文案里的「提取码：xxxx / 访问码: xxxx / 密码：xxxx」。
fn labelled_code(text: &str) -> Option<String> {
    for label in ["提取码", "访问码", "密码"] {
        if let Some(idx) = text.find(label) {
            let rest = &text[idx + label.len()..];
            let rest = rest.trim_start_matches([':', '：', ' ', '\t', '\u{3000}']);
            let code: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if code.len() >= 2 {
                return Some(code);
            }
        }
    }
    None
}

/// 从 123 分享链接 / 整段分享文案里取出分享码与提取码。
///
/// 支持三种形态（对齐 Kotlin `ShareLinkParser`）：
/// - `https://www.123pan.com/s/<ShareKey>`（123pan.cn / 123865.com / 123684.com / 123912.com 同理）
/// - `https://<UID>.share.123pan.cn/123pan/<ShareKey>`
/// - `https://www.123pan.cn/api/srr?sk=<ShareKey>&st=s`
///
/// 提取码优先 `?pwd=`，其次文案里的「提取码 / 访问码 / 密码：xxxx」。
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let text = input.trim();
    if text.is_empty() {
        bail!("分享链接为空");
    }
    // 允许直接喂整段分享文案：先挑出链接
    let url = find_url(text).unwrap_or_else(|| text.to_string());
    let lower = url.to_lowercase();
    let known_host = lower.contains("123pan.com")
        || lower.contains("123pan.cn")
        || lower.contains("123865.com")
        || lower.contains("123684.com")
        || lower.contains("123912.com");
    if !known_host {
        bail!("不是 123 云盘分享链接");
    }

    let mut pwd_id = String::new();
    // 形态 1：/s/<ShareKey>（含老链接末尾的 .html，按 Kotlin 正则的口径剥掉）
    if let Some(seg) = segment_after(&url, "/s/") {
        pwd_id = seg.trim().to_string();
        if pwd_id.to_lowercase().ends_with(".html") {
            pwd_id.truncate(pwd_id.len() - 5);
        }
    }
    // 形态 2：share.123pan.cn/123pan/<ShareKey>
    if pwd_id.is_empty() {
        if let Some(seg) = segment_after(&url, "/123pan/") {
            pwd_id = seg.trim().to_string();
        }
    }
    // 形态 3：api/srr?sk=<ShareKey>
    if pwd_id.is_empty() {
        pwd_id = query_param(&url, "sk").unwrap_or_default();
    }
    if pwd_id.is_empty() {
        bail!("链接里没有分享码（/s/<ShareKey>）");
    }

    let passcode = query_param(&url, "pwd")
        .or_else(|| query_param(&url, "password"))
        .or_else(|| labelled_code(text))
        .unwrap_or_default();
    Ok(ShareRef { pwd_id, passcode })
}

// ---------- 文件元数据缓存（个人盘取直链 / 删除要用） ----------

fn meta_cache() -> &'static Mutex<HashMap<String, FileMeta>> {
    static CACHE: OnceLock<Mutex<HashMap<String, FileMeta>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_put(meta: FileMeta) {
    if let Ok(mut cache) = meta_cache().lock() {
        if cache.len() > 4_096 {
            cache.clear();
        }
        cache.insert(meta.id.clone(), meta);
    }
}

fn cache_get(fid: &str) -> Option<FileMeta> {
    meta_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(fid).cloned())
}

/// 支持复合 fid（`"<fileId>|<S3KeyFlag>|<Etag>|<文件名>|<字节数>"`）：
/// 调用方若在别处拿到了完整元数据，可以直接拼进来省一次个人盘检索。
fn decode_fid_meta(fid: &str) -> Option<FileMeta> {
    if !fid.contains('|') {
        return None;
    }
    let parts: Vec<&str> = fid.split('|').collect();
    if parts.len() != 5 {
        return None;
    }
    let id = parts[0].trim();
    if id.is_empty() || id.parse::<i64>().is_err() {
        return None;
    }
    Some(FileMeta {
        id: id.to_string(),
        s3_key_flag: parts[1].to_string(),
        etag: parts[2].to_string(),
        name: parts[3].to_string(),
        size: parts[4].trim().parse().unwrap_or(0),
        dir: false,
    })
}

/// 解码 fidToken（"S3KeyFlag|Etag|StorageNode"；旧格式两段时 StorageNode 为空）。
fn decode_token(fid_token: &str) -> (String, String, String) {
    let mut parts = fid_token.split('|');
    (
        parts.next().unwrap_or("").to_string(),
        parts.next().unwrap_or("").to_string(),
        parts.next().unwrap_or("").to_string(),
    )
}

/// 从分享列表项提取数值 ShareId（S3KeyFlag 形如 "1816216065-0"，前缀即 mshare 子域数字）。
fn share_id_of(fid_token: &str) -> String {
    let s3 = fid_token.split('|').next().unwrap_or("");
    s3.split('-').next().unwrap_or("").to_string()
}

// ---------- 响应 → ShareFile ----------

/// 解析响应 InfoList（分享与个人盘结构一致）。
fn parse_info_list(data: &Value) -> Vec<ShareFile> {
    let Some(items) = data.get("InfoList").and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let fid = text_of(item, "FileId");
        if fid.is_empty() {
            continue;
        }
        let dir = num_of(item, "Type") == 1;
        let s3_key_flag = text_of(item, "S3KeyFlag");
        let etag = text_of(item, "Etag");
        let storage_node = text_of(item, "StorageNode");
        let file = ShareFile {
            fid: fid.clone(),
            // 123 下载 / 转存需要 S3KeyFlag + Etag + StorageNode，编码进 fidToken
            share_fid_token: format!("{s3_key_flag}|{etag}|{storage_node}"),
            file_name: text_of(item, "FileName"),
            size: num_of(item, "Size").max(0) as u64,
            dir,
        };
        cache_put(FileMeta {
            id: fid,
            s3_key_flag,
            etag,
            name: file.file_name.clone(),
            size: file.size,
            dir,
        });
        out.push(file);
    }
    out
}

// ---------- 网络请求封装 ----------

/// 鉴权 GET（带 auth-key/auth-value 签名头，对齐 Kotlin `getAuth`）。
async fn get_auth(url: &str, path: &str, token: &str) -> Result<Value> {
    let (auth_key, auth_value) = make_sign(path);
    let resp = client()?
        .get(url)
        .header("platform", PLATFORM_WEB)
        .header("app-version", APP_VERSION_WEB)
        .header("Authorization", format!("Bearer {token}"))
        .header("loginuuid", device_id())
        .header("auth-key", auth_key)
        .header("auth-value", auth_value)
        .header("User-Agent", WEB_UA)
        .header("Accept", "application/json, text/plain, */*")
        .send()
        .await?;
    execute_json(resp).await
}

/// 鉴权 POST（带签名头；签名内部固定 web/3，platform/app-version 只影响请求头）。
async fn post_auth(
    url: &str,
    path: &str,
    body: &Value,
    token: &str,
    platform: &str,
    app_version: &str,
) -> Result<Value> {
    let (auth_key, auth_value) = make_sign(path);
    let payload = serde_json::to_string(body).context("序列化 123 请求体失败")?;
    let resp = client()?
        .post(url)
        .header("platform", platform)
        .header("app-version", app_version)
        .header("Authorization", format!("Bearer {token}"))
        .header("loginuuid", device_id())
        .header("auth-key", auth_key)
        .header("auth-value", auth_value)
        .header("Content-Type", "application/json;charset=UTF-8")
        .header("User-Agent", WEB_UA)
        .body(payload)
        .send()
        .await?;
    execute_json(resp).await
}

// ---------- 分享列表（匿名、无签名） ----------

/// 读一页分享列表，返回 (文件列表, 下一页游标)。
///
/// `next` 参数始终传 "0"、翻页靠 `Page` 递增（alist 实证，`Pan123ResolveRepository` 同款）；
/// `Next == "-1"` 表示末页（对应 Kotlin `takeIf { it != "-1" }`）。
async fn fetch_share_page(
    share: &ShareRef,
    pdir_fid: &str,
    page: u32,
) -> Result<(Vec<ShareFile>, Option<String>)> {
    // 调用方偶尔会传空串表示根目录；123 的根目录固定是 "0"
    let pdir = match pdir_fid.trim() {
        "" => "0",
        value => value,
    };
    let mut url = format!(
        "{SHARE_GET_URL}?limit=100&next=0&orderBy=file_name&orderDirection=asc&shareKey={}&ParentFileId={}&Page={page}",
        urlencoding::encode(share.pwd_id.trim()),
        urlencoding::encode(pdir)
    );
    // 无提取码时不传 SharePwd（传空值会 400 "请输入Next"）
    let passcode = share.passcode.trim();
    if !passcode.is_empty() {
        url.push_str(&format!("&SharePwd={}", urlencoding::encode(passcode)));
    }
    let resp = client()?
        .get(&url)
        .header("User-Agent", DART_UA)
        .send()
        .await?;
    let v = execute_json(resp).await?;
    check_ok(&v, "获取文件列表失败")?;
    let Some(data) = data_of(&v) else {
        return Ok((Vec::new(), None));
    };
    if bool_of(data, "Expired") {
        bail!("分享已失效");
    }
    let files = parse_info_list(data);
    let next_raw = text_of(data, "Next");
    let next = if next_raw == "-1" {
        None
    } else {
        Some(next_raw)
    };
    Ok((files, next))
}

/// 整目录翻页（对齐 `Pan123ResolveRepository.listFiles`：`Next=="-1"` 或列表为空即结束）。
async fn list_share_pages(share: &ShareRef, pdir_fid: &str) -> Result<(Vec<ShareFile>, String)> {
    let mut all = Vec::new();
    let mut title = String::new();
    let mut page = 1u32;
    let mut has_more = true;
    while has_more && page <= 50 {
        let (files, next) = fetch_share_page(share, pdir_fid, page).await?;
        if page == 1 {
            title = files
                .first()
                .map(|f| f.file_name.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| share.pwd_id.clone());
        }
        has_more = !files.is_empty() && next.is_some();
        all.extend(files);
        page += 1;
    }
    Ok((all, title))
}

/// 校验分享 + 取标题（123 没有独立的 token 接口：匿名读一次根目录即可）。
pub async fn share_token(share: &ShareRef, _cookie: &str) -> Result<ShareToken> {
    let (files, _next) = fetch_share_page(share, "0", 1).await?;
    let title = files
        .first()
        .map(|f| f.file_name.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| share.pwd_id.clone());
    Ok(ShareToken {
        // 123 没有 stoken：占位放 ShareKey，便于只拿到 token 的调用方兜底取链
        stoken: share.pwd_id.clone(),
        title,
        first_fid: String::new(),
    })
}

/// 列表 + 配套 token（对 123 来说 token 只承载分享码，并顺带带上标题）。
pub async fn list_share_with_token(
    share: &ShareRef,
    _cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let (files, title) = list_share_pages(share, pdir_fid).await?;
    let token = ShareToken {
        stoken: share.pwd_id.clone(),
        title,
        first_fid: String::new(),
    };
    Ok((token, files))
}

pub async fn list_share(share: &ShareRef, cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
}

// ---------- 下载 URL 解码 + 跟随 redirect_url ----------

/// 宽松 Base64 解码：同时接受标准与 URL-safe 字母表，允许缺省填充。
fn b64_decode(input: &str) -> Option<Vec<u8>> {
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    for ch in input.bytes() {
        let value = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            // 只保留尚未输出的低位，避免高位污染后续字节
            acc &= (1u32 << bits) - 1;
        }
    }
    Some(out)
}

/// 解码 123 下载 URL（兼容两种形态，文档 §5.3.1）：
/// - 形态 1：整段 base64（不含协议头的串）→ 直接解码；
/// - 形态 2：download-v2?params=<base64 URL-safe> → 解码 params。
fn decode_download_url(download_url: &str) -> Option<String> {
    let trimmed = download_url.trim();
    if !trimmed.contains("://") {
        let decoded = String::from_utf8(b64_decode(trimmed)?).ok()?;
        return if decoded.to_lowercase().starts_with("http") {
            Some(decoded)
        } else {
            None
        };
    }
    let params = trimmed.split_once("params=")?.1;
    let params = params.split('&').next().unwrap_or("");
    String::from_utf8(b64_decode(params)?).ok()
}

/// 探测单跳：响应为小 JSON 且含 `data.redirect_url` 时返回新地址，否则 None。
async fn probe_json_redirect(url: &str) -> Option<String> {
    let response = client()
        .ok()?
        .get(url)
        .header("Referer", DOWNLOAD_REFERER)
        .header("User-Agent", DART_UA)
        .send()
        .await
        .ok()?;
    // 只读「小 JSON 跳转页」：大响应就是真实文件流，直接当最终地址
    let len = response
        .headers()
        .get("Content-Length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(-1);
    if !(0..=8_192).contains(&len) {
        return None;
    }
    let body = response.text().await.ok()?;
    if !body.trim_start().starts_with('{') {
        return None;
    }
    let json: Value = serde_json::from_str(&body).ok()?;
    let next = json
        .get("data")?
        .get("redirect_url")?
        .as_str()?
        .trim()
        .to_string();
    if next.is_empty() {
        None
    } else {
        Some(next)
    }
}

/// 循环跟随 123 CDN 的 redirect_url（带 `auto_redirect=0` 时返回 JSON 而非文件），最多 5 跳。
async fn follow_redirect_url(initial_url: &str) -> String {
    let mut url = initial_url.to_string();
    for _ in 0..5 {
        match probe_json_redirect(&url).await {
            Some(next) => url = next,
            None => break,
        }
    }
    url
}

// ---------- 分享下载 / 转存 ----------

/// 分享文件取下载直链（POST /b/api/share/download/info，需登录 + 签名）。
///
/// 分享下载走 android 平台头；签名内部仍固定 web/3（文档 §6.3）。
pub async fn share_download_link(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<String> {
    let bearer = token_of(cookie)?;
    let (s3_key_flag, etag, _storage_node) = decode_token(&file.share_fid_token);
    let share_key = if share.pwd_id.trim().is_empty() {
        token.stoken.trim()
    } else {
        share.pwd_id.trim()
    };
    if share_key.is_empty() {
        bail!("缺少分享 ID（ShareKey）");
    }
    let body = json!({
        "ShareKey": share_key,
        "FileID": &file.fid,
        "S3KeyFlag": &s3_key_flag,
        "Size": file.size,
        "Etag": &etag,
    });
    let v = post_auth(
        SHARE_DOWNLOAD_INFO_URL,
        PATH_SHARE_DOWNLOAD_INFO,
        &body,
        &bearer,
        PLATFORM_ANDROID,
        APP_VERSION_ANDROID,
    )
    .await?;
    check_ok(&v, "获取下载链接失败")?;
    let data = data_of(&v).context("123 没有返回下载信息")?;
    let raw = text_of(data, "DownloadURL");
    if raw.trim().is_empty() {
        bail!("123 没有返回下载地址（可能需要登录或触发风控）");
    }
    let decoded = decode_download_url(&raw).unwrap_or_else(|| raw.trim().to_string());
    Ok(follow_redirect_url(&decoded).await)
}

/// 保存他人分享到个人网盘（copy/save，文档 §4.3），返回 `"<shareId>:<taskID>"` 复合任务号。
///
/// mshare 子域**无需客户端签名**，仅带 Bearer + LoginUuid；转存是异步任务。
/// `src_pdir_fid` 是 123 没有的语义（copy/save 只关心目标目录），保留参数以对齐统一接口。
pub async fn save_share(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    src_pdir_fid: &str,
    to_pdir_fid: &str,
    cookie: &str,
) -> Result<String> {
    let _ = src_pdir_fid; // 123 copy/save 的 parentFileID 就是目标目录，没有「分享内源目录」参数
    let bearer = token_of(cookie)?;
    let (s3_key_flag, etag, storage_node) = decode_token(&file.share_fid_token);
    let share_id = share_id_of(&file.share_fid_token);
    if share_id.is_empty() {
        bail!("无法识别分享 ID（缺少 S3KeyFlag）");
    }
    let share_key = if share.pwd_id.trim().is_empty() {
        token.stoken.trim()
    } else {
        share.pwd_id.trim()
    };
    if share_key.is_empty() {
        bail!("缺少分享 ID（ShareKey）");
    }
    let file_id: i64 = file.fid.trim().parse().unwrap_or(0);
    let parent_id: i64 = to_pdir_fid.trim().parse().unwrap_or(0);
    let body = json!({
        "fileList": [{
            "fileID": file_id,
            "fileId": file_id,
            "size": file.size,
            "etag": &etag,
            "type": if file.dir { 1 } else { 0 },
            "parentFileID": parent_id,
            "parentFileId": parent_id,
            "fileName": &file.file_name,
            "driveID": 0,
            "driveId": 0,
            "s3keyFlag": &s3_key_flag,
            "S3KeyFlag": &s3_key_flag,
            "StorageNode": &storage_node,
        }],
        "shareKey": share_key,
        // 无提取码发空串 ""，不要发 null（文档 §4.3）
        "sharePwd": share.passcode.trim(),
        "currentLevel": 1,
        "superAdmin": Value::Null,
    });
    let url = format!("https://{share_id}.mshare.123pan.cn/b/api/restful/goapi/v1/file/copy/save");
    let payload = serde_json::to_string(&body).context("序列化 123 转存请求失败")?;
    let resp = client()?
        .post(&url)
        .header("Authorization", format!("Bearer {bearer}"))
        .header("LoginUuid", device_id())
        .header("platform", PLATFORM_WEB)
        .header("Content-Type", "application/json;charset=UTF-8")
        .header("User-Agent", DART_UA)
        .body(payload)
        .send()
        .await?;
    let v = execute_json(resp).await?;
    check_ok(&v, "转存失败")?;
    let task_id = data_of(&v).map(|d| num_of(d, "taskID")).unwrap_or(0);
    if task_id == 0 {
        bail!("转存失败：123 未返回 taskID");
    }
    Ok(format!("{share_id}:{task_id}"))
}

/// 从转存任务响应里尽力捡元数据（有的响应会带 S3KeyFlag / Etag / FileName / Size）。
fn cache_from_task_data(id: &str, data: &Value) {
    let s3_key_flag = ["S3KeyFlag", "s3keyFlag", "s3KeyFlag"]
        .iter()
        .map(|k| text_of(data, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let etag = ["Etag", "etag"]
        .iter()
        .map(|k| text_of(data, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    // 没有 S3KeyFlag / Etag 时缓存没意义，反而会让取链带上空字段
    if s3_key_flag.is_empty() && etag.is_empty() {
        return;
    }
    cache_put(FileMeta {
        id: id.to_string(),
        s3_key_flag,
        etag,
        name: ["FileName", "fileName", "name"]
            .iter()
            .map(|k| text_of(data, k))
            .find(|s| !s.is_empty())
            .unwrap_or_default(),
        size: num_of(data, "Size").max(0) as u64,
        dir: num_of(data, "Type") == 1,
    });
}

/// 轮询转存任务直到完成，返回转存后的新 fileId。
///
/// 对齐 Kotlin `pollCopySave`：最多 15 次、每次间隔 1 秒；超时返回 `Ok(None)`。
/// 与 Kotlin 的已知差异：Kotlin 在响应没给新 fileId 时兜底返回 taskID 字符串，
/// 这里改为 `None`，让调用方回退 `find_file_in_dir` 列表查找（把 taskID 当 fileId 必然取链失败）。
pub async fn wait_save_task(task_id: &str, cookie: &str) -> Result<Option<String>> {
    let bearer = token_of(cookie)?;
    let (share_id, task) = match task_id.trim().split_once(':') {
        Some((share_id, task)) if !share_id.is_empty() && !task.is_empty() => {
            (share_id.to_string(), task.to_string())
        }
        _ => bail!("123 转存任务号格式不对（应为 save_share 返回的 shareId:taskID）"),
    };
    let url = format!(
        "https://{share_id}.mshare.123pan.cn/b/api/restful/goapi/v1/file/copy/save/get?taskID={task}"
    );
    for _ in 0..15 {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let resp = client()?
            .get(&url)
            .header("Authorization", format!("Bearer {bearer}"))
            .header("LoginUuid", device_id())
            .header("platform", PLATFORM_WEB)
            .header("User-Agent", DART_UA)
            .send()
            .await?;
        let v = execute_json(resp).await?;
        let code = v.get("code").map(|_| num_of(&v, "code")).unwrap_or(-1);
        if code != 0 {
            // 任务失败 / 异常：读取 message 抛错（若只是进行中则继续轮询）
            let message = text_of(&v, "message");
            if !message.trim().is_empty() {
                bail!("转存失败：{message}");
            }
            continue;
        }
        let Some(data) = data_of(&v) else {
            continue;
        };
        // 完成标志（响应格式未在抓包完整呈现，容错多种形态）
        let status = data
            .get("status")
            .map(|_| num_of(data, "status"))
            .unwrap_or(-1);
        let state = text_of(data, "state").to_lowercase();
        let finished = bool_of(data, "finished")
            || status == 2
            || status == 3
            || matches!(state.as_str(), "success" | "done" | "2")
            || data.get("fileId").is_some()
            || data.get("FileId").is_some()
            || data.get("newFileId").is_some();
        if finished {
            let new_id = ["newFileId", "FileId", "fileId"]
                .iter()
                .map(|key| text_of(data, key).trim().to_string())
                .find(|id| !id.is_empty());
            if let Some(id) = &new_id {
                cache_from_task_data(id, data);
            }
            return Ok(new_id);
        }
    }
    Ok(None)
}

// ---------- 个人盘 ----------

/// 读一页个人盘列表（GET /b/api/file/list/new，需登录 + 签名）。
async fn fetch_personal_page(
    token: &str,
    parent_fid: &str,
    next: &str,
) -> Result<Option<(Vec<ShareFile>, Option<String>)>> {
    // 调用方偶尔会传空串表示根目录；123 的根目录固定是 "0"
    let parent = match parent_fid.trim() {
        "" => "0",
        value => value,
    };
    let url = format!(
        "{FILE_LIST_URL}?driveId=0&limit=100&next={next}&orderBy=update_time&orderDirection=desc&parentFileId={}&trashed=false&SearchData=&Page=1&OnlyLookAbnormalFile=0&event=homeListFile&operateType=1&inDirectSpace=false",
        urlencoding::encode(parent)
    );
    let v = get_auth(&url, PATH_FILE_LIST, token).await?;
    check_ok(&v, "获取文件列表失败")?;
    let Some(data) = data_of(&v) else {
        return Ok(None);
    };
    let files = parse_info_list(data);
    // Next=="-1" 表示末页；空串 / 数字表示还有下一页（文档 §5.4）
    let cursor_raw = text_of(data, "Next");
    let cursor = if cursor_raw == "-1" {
        None
    } else {
        Some(cursor_raw)
    };
    Ok(Some((files, cursor)))
}

/// 个人盘目录列表（自动翻页，返回该目录下全部文件；对齐 Kotlin `listCloudFiles`）。
async fn list_personal_inner(token: &str, parent_fid: &str) -> Result<Vec<ShareFile>> {
    let mut all = Vec::new();
    let mut next = "0".to_string();
    for _ in 0..200 {
        let sent = next.clone();
        let Some((files, cursor)) = fetch_personal_page(token, parent_fid, &sent).await? else {
            break;
        };
        let empty = files.is_empty();
        all.extend(files);
        match cursor {
            None => break,
            Some(cursor) => {
                // 游标没有前进时再请求只会拿到同一页：Kotlin 用 200 页封顶兜底，这里提前收手
                if cursor == sent || (cursor.is_empty() && empty) {
                    break;
                }
                next = cursor;
            }
        }
    }
    Ok(all)
}

/// 个人盘文件列表：GET /b/api/file/list/new（文档 §5.4）。
pub async fn list_my_files(cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    let token = token_of(cookie)?;
    list_personal_inner(&token, pdir_fid).await
}

/// 新建子目录的内部实现：123 没有独立的建目录端点，复用上传预创建接口（type=1）。
async fn create_sub_dir_inner(token: &str, parent_fid: &str, name: &str) -> Result<String> {
    let parent: i64 = parent_fid.trim().parse().unwrap_or(0);
    let body = json!({
        "driveId": 0,
        "parentFileId": parent,
        "fileName": name,
        "size": 0,
        "type": 1,
        "etag": "",
        "duplicate": 1,
        "NotReuse": true,
        "RequestSource": Value::Null,
    });
    let v = post_auth(
        FILE_UPLOAD_REQUEST_URL,
        PATH_FILE_UPLOAD_REQUEST,
        &body,
        token,
        PLATFORM_WEB,
        APP_VERSION_WEB,
    )
    .await?;
    check_ok(&v, "新建文件夹失败")?;
    let data = data_of(&v).context("123 未返回文件夹编号")?;
    // 文档给的取法：data.Info.FileId → data.FileId → data.fileId（大小写三种都出现过）
    let inner = data
        .get("Info")
        .map(|i| text_of(i, "FileId"))
        .unwrap_or_default();
    let id = [inner, text_of(data, "FileId"), text_of(data, "fileId")]
        .into_iter()
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty() && s != "0");
    match id {
        Some(id) => Ok(id),
        None => bail!("123 未返回文件夹编号"),
    }
}

/// 在个人盘指定父目录下建一个子目录（名字应唯一，如 tr_<时间戳>）。
pub async fn create_sub_dir(cookie: &str, parent_fid: &str, name: &str) -> Result<String> {
    let token = token_of(cookie)?;
    create_sub_dir_inner(&token, parent_fid, name).await
}

/// 在个人盘根目录建一个临时目录（已存在则返回同名目录的 fid，避免重复建目录）。
pub async fn ensure_temp_dir(cookie: &str, dir_name: &str) -> Result<String> {
    let token = token_of(cookie)?;
    let name = dir_name.trim();
    if name.is_empty() {
        bail!("临时目录名不能为空");
    }
    let files = list_personal_inner(&token, "0").await?;
    if let Some(found) = files.iter().find(|f| f.dir && f.file_name == name) {
        return Ok(found.fid.clone());
    }
    create_sub_dir_inner(&token, "0", name).await
}

/// 在个人盘里按 fileId 找元数据（个人盘取直链 / 删除需要 S3KeyFlag + Etag）。
///
/// 转存落地的文件通常在 `根/YunX临时转存/tr_xxx/`，所以做有限深度的广度优先搜索；
/// 同样的列表请求也会把结果写进元数据缓存，重复调用不会反复翻页。
async fn find_meta_by_fid(token: &str, target: &str) -> Result<Option<FileMeta>> {
    let mut queue: VecDeque<(String, u8)> = VecDeque::new();
    queue.push_back(("0".to_string(), 0));
    let mut visited = 0usize;
    while let Some((dir_fid, depth)) = queue.pop_front() {
        visited += 1;
        if visited > 96 {
            break;
        }
        let files = list_personal_inner(token, &dir_fid).await?;
        for file in files {
            if file.fid == target {
                return Ok(cache_get(target));
            }
            if file.dir && depth < 3 {
                queue.push_back((file.fid, depth + 1));
            }
        }
    }
    Ok(None)
}

/// 个人盘下载信息（POST /api/file/download_info，注意无 /b/，文档 §5.5）。
async fn request_personal_download_url(
    token: &str,
    fid: &str,
    meta: Option<&FileMeta>,
) -> Result<String> {
    let (file_id, s3_key_flag, etag, file_name, size) = match meta {
        Some(meta) => (
            meta.id.trim().parse::<i64>().unwrap_or(0),
            meta.s3_key_flag.clone(),
            meta.etag.clone(),
            meta.name.clone(),
            meta.size,
        ),
        None => (
            fid.trim().parse::<i64>().unwrap_or(0),
            String::new(),
            String::new(),
            String::new(),
            0,
        ),
    };
    let body = json!({
        "driveId": 0,
        "etag": &etag,
        "fileId": file_id,
        "s3keyFlag": &s3_key_flag,
        "type": 0,
        "fileName": &file_name,
        "size": size,
    });
    let v = post_auth(
        FILE_DOWNLOAD_INFO_URL,
        PATH_FILE_DOWNLOAD_INFO,
        &body,
        token,
        PLATFORM_WEB,
        APP_VERSION_WEB,
    )
    .await?;
    check_ok(&v, "获取下载链接失败")?;
    let data = data_of(&v).context("123 没有返回下载信息")?;
    let raw = text_of(data, "DownloadUrl");
    if raw.trim().is_empty() {
        bail!("123 没有返回下载地址（可能需要会员或本月流量已用尽）");
    }
    // 个人盘同样存在 download-v2?params=<base64> 包装；直链形态解码返回 None 时回退原值
    let decoded = decode_download_url(&raw).unwrap_or_else(|| raw.trim().to_string());
    // 解码直链带 auto_redirect=0 时 CDN 返回 JSON（data.redirect_url）而非直接文件
    Ok(follow_redirect_url(&decoded).await)
}

/// 个人盘文件取直链（转存完成后用）。
///
/// 统一接口只给了 fid，而 123 的 download_info 还需要 S3KeyFlag / Etag / 文件名 / 大小：
/// 先查元数据缓存（列表调用会自动填充），再尝试用最小字段直接请求，最后按 fileId 广度搜索个人盘。
pub async fn personal_download_link(fid: &str, cookie: &str) -> Result<String> {
    let token = token_of(cookie)?;
    let fid = fid.trim();
    if fid.is_empty() {
        bail!("缺少文件 ID");
    }
    let meta = decode_fid_meta(fid).or_else(|| cache_get(fid));
    match request_personal_download_url(&token, fid, meta.as_ref()).await {
        Ok(url) => Ok(url),
        Err(err) => {
            if meta.is_none() {
                if let Some(found) = find_meta_by_fid(&token, fid).await? {
                    return request_personal_download_url(&token, fid, Some(&found)).await;
                }
            }
            Err(err)
        }
    }
}

/// 删除（移入回收站）：POST /b/api/file/trash。
pub async fn delete_file(fid: &str, cookie: &str) -> Result<()> {
    let token = token_of(cookie)?;
    let fid = fid.trim();
    if fid.is_empty() {
        bail!("缺少文件 ID");
    }
    let meta = match decode_fid_meta(fid).or_else(|| cache_get(fid)) {
        Some(meta) => Some(meta),
        None => find_meta_by_fid(&token, fid).await?,
    };
    let (s3_key_flag, etag, file_name, size, dir) = match &meta {
        Some(m) => (
            m.s3_key_flag.clone(),
            m.etag.clone(),
            m.name.clone(),
            m.size,
            m.dir,
        ),
        None => (String::new(), String::new(), String::new(), 0, false),
    };
    let body = json!({
        "driveId": 0,
        "fileTrashInfoList": [{
            "FileId": fid.parse::<i64>().unwrap_or(0),
            "FileName": &file_name,
            "Type": if dir { 1 } else { 0 },
            "Size": size,
            "S3KeyFlag": &s3_key_flag,
            "Etag": &etag,
        }],
        "operation": true,
        "event": "intoRecycle",
        "operatePlace": 1,
        "safeBox": false,
    });
    let v = post_auth(
        FILE_TRASH_URL,
        PATH_FILE_TRASH,
        &body,
        &token,
        PLATFORM_WEB,
        APP_VERSION_WEB,
    )
    .await?;
    check_ok(&v, "删除失败")?;
    if let Ok(mut cache) = meta_cache().lock() {
        cache.remove(fid);
    }
    Ok(())
}

/// 在个人盘某目录里找同名文件（带重试：转存完成后列表有秒级延迟）。
pub async fn find_file_in_dir(
    cookie: &str,
    dir_fid: &str,
    name: &str,
) -> Result<Option<ShareFile>> {
    let token = token_of(cookie)?;
    for _ in 0..6 {
        let files = list_personal_inner(&token, dir_fid).await?;
        if let Some(found) = files.into_iter().find(|f| f.file_name == name) {
            return Ok(Some(found));
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- 签名 / 时间 ----------

    #[test]
    fn crc32_matches_known_vector() {
        // 标准 CRC-32 校验串："123456789" → 0xCBF43926
        assert_eq!(crc32_hex("123456789"), "cbf43926");
        // 与 Kotlin `Long.toHexString` 一致：不补前导零
        assert_eq!(crc32_hex(""), "0");
    }

    #[test]
    fn utc_minute_formats_utc() {
        assert_eq!(utc_minute(0), "197001010000");
        // 2000-02-29 00:00:00 UTC（闰年）
        assert_eq!(utc_minute(951_782_400), "200002290000");
        // epoch + 16h = 1970-01-01 16:00 UTC
        assert_eq!(utc_minute(SIGN_OFFSET_SECONDS), "197001011600");
    }

    #[test]
    fn time_sign_key_substitutes_digits() {
        // ts=0 → UTC 197001011600 → 逐位替换
        assert_eq!(time_sign_key(0), "dimaadaddlaa");
        assert_eq!(crc32_hex(&time_sign_key(0)), "6b61bf1b");
    }

    #[test]
    fn make_sign_at_shapes() {
        let (auth_key, auth_value) = make_sign_at("/b/api/user/info", 0);
        assert_eq!(auth_key, "6b61bf1b");
        let parts: Vec<&str> = auth_value.split('-').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "0");
        assert!(parts[1].parse::<u64>().unwrap() < 10_000_000);
        assert!(!parts[2].is_empty());
        assert!(parts[2].chars().all(|c| c.is_ascii_hexdigit()));
    }

    // ---------- 分享链接解析 ----------

    #[test]
    fn parse_plain_share() {
        let r = parse_share_url("https://www.123pan.com/s/2785Vv-T4Ded").unwrap();
        assert_eq!(r.pwd_id, "2785Vv-T4Ded");
        assert_eq!(r.passcode, "");
    }

    #[test]
    fn parse_share_with_pwd() {
        let r = parse_share_url("https://www.123865.com/s/2785Vv-T4Ded?pwd=x9y8").unwrap();
        assert_eq!(r.pwd_id, "2785Vv-T4Ded");
        assert_eq!(r.passcode, "x9y8");
    }

    #[test]
    fn parse_share_text_with_labelled_code() {
        let text = "「测试文件」https://www.123pan.com/s/AbCdEf-123 提取码：abcd  复制这段内容";
        let r = parse_share_url(text).unwrap();
        assert_eq!(r.pwd_id, "AbCdEf-123");
        assert_eq!(r.passcode, "abcd");
    }

    #[test]
    fn parse_subdomain_and_srr_links() {
        let r = parse_share_url("https://123456.share.123pan.cn/123pan/AbCdEf-123").unwrap();
        assert_eq!(r.pwd_id, "AbCdEf-123");
        assert_eq!(r.passcode, "");

        let r = parse_share_url("https://www.123pan.cn/api/srr?sk=AbCdEf-123&st=s").unwrap();
        assert_eq!(r.pwd_id, "AbCdEf-123");
    }

    #[test]
    fn parse_share_trailing_slash_html_and_fragment() {
        let r = parse_share_url("https://www.123pan.com/s/abc-123/").unwrap();
        assert_eq!(r.pwd_id, "abc-123");
        let r = parse_share_url("https://www.123pan.com/s/abc-123.html?pwd=8x8x").unwrap();
        assert_eq!(r.pwd_id, "abc-123");
        assert_eq!(r.passcode, "8x8x");
    }

    #[test]
    fn parse_rejects_non_123() {
        assert!(parse_share_url("https://pan.quark.cn/s/abc123").is_err());
        assert!(parse_share_url("https://www.123pan.com/not-a-share").is_err());
        assert!(parse_share_url("").is_err());
    }

    // ---------- 内联字段解码 ----------

    #[test]
    fn decode_token_and_share_id() {
        let (s3, etag, node) = decode_token("1816216065-0|\"7b8a9c\"|node-3");
        assert_eq!(s3, "1816216065-0");
        assert_eq!(etag, "\"7b8a9c\"");
        assert_eq!(node, "node-3");
        // 旧格式只有两段时 StorageNode 为空
        let (_, _, node) = decode_token("1816216065-0|etag");
        assert_eq!(node, "");
        assert_eq!(share_id_of("1816216065-0|\"etag\"|node"), "1816216065");
        assert_eq!(share_id_of("|"), "");
    }

    #[test]
    fn decode_fid_meta_composite() {
        let meta = decode_fid_meta("1001|s3-0|etag|文件.bin|2048").unwrap();
        assert_eq!(meta.id, "1001");
        assert_eq!(meta.s3_key_flag, "s3-0");
        assert_eq!(meta.etag, "etag");
        assert_eq!(meta.name, "文件.bin");
        assert_eq!(meta.size, 2048);
        // 普通数字 fid 不按复合解析
        assert!(decode_fid_meta("1001").is_none());
    }

    // ---------- Base64 下载地址解码 ----------

    #[test]
    fn b64_decoding_accepts_standard_and_url_safe() {
        assert_eq!(
            b64_decode("aGVsbG8gd29ybGQ=").unwrap(),
            b"hello world".to_vec()
        );
        // 无填充也能解
        assert_eq!(
            b64_decode("aGVsbG8gd29ybGQ").unwrap(),
            b"hello world".to_vec()
        );
        // '-' / '_' 与 '+' / '/' 等价
        assert_eq!(b64_decode("-_8=").unwrap(), b64_decode("+/8=").unwrap());
    }

    #[test]
    fn decode_download_url_two_shapes() {
        // 形态 1：整段 base64
        let decoded = decode_download_url("aHR0cHM6Ly9leGFtcGxlLmNvbS9maWxlLnppcD94PTE=").unwrap();
        assert_eq!(decoded, "https://example.com/file.zip?x=1");
        // 非 http 开头的 base64 不认
        assert!(decode_download_url("aGVsbG8gd29ybGQ=").is_none());
        // 形态 2：download-v2?params=<base64>
        let wrapped = "https://www.123pan.com/download-v2?params=aHR0cHM6Ly9leGFtcGxlLmNvbS9maWxlLnppcD94PTE&auto_redirect=0";
        assert_eq!(
            decode_download_url(wrapped).unwrap(),
            "https://example.com/file.zip?x=1"
        );
        // 普通直链不处理（返回 None 由调用方回退）
        assert!(decode_download_url("https://cdn.example.com/a.zip").is_none());
    }

    // ---------- 登录支持 ----------

    #[test]
    fn token_of_accepts_three_credential_shapes() {
        assert_eq!(
            token_of("eyJhbGciOiJIUzI1NiJ9.abc.def").unwrap(),
            "eyJhbGciOiJIUzI1NiJ9.abc.def"
        );
        assert_eq!(token_of("Bearer eyJ.tail.sig").unwrap(), "eyJ.tail.sig");
        assert_eq!(
            token_of("authorToken=eyJ.tok.sig; other=1; Path=/").unwrap(),
            "eyJ.tok.sig"
        );
        assert!(token_of("").is_err());
        assert!(token_of("foo=bar; baz=qux").is_err());
    }

    #[test]
    fn login_token_validity() {
        assert!(is_valid_token("eyJhbGciOiJIUzI1NiJ9.payload.sig"));
        assert!(!is_valid_token(""));
        assert!(!is_valid_token("abc\ndef"));
        assert!(!is_valid_token(&"x".repeat(16_385)));
    }

    #[test]
    fn login_failure_messages() {
        assert_eq!(describe_login_failure(429, -1, ""), MESSAGE_TOO_FREQUENT);
        assert_eq!(
            describe_login_failure(302, 0, ""),
            "123 登录接口发生变化，请稍后重试"
        );
        assert_eq!(
            describe_login_failure(500, 0, ""),
            "123 登录服务暂时不可用，请稍后重试"
        );
        assert_eq!(describe_login_failure(200, 429, ""), MESSAGE_TOO_FREQUENT);
        assert_eq!(
            describe_login_failure(200, 0, "请完成滑块验证"),
            MESSAGE_VERIFY_REQUIRED
        );
        assert_eq!(
            describe_login_failure(200, 0, "账号已冻结"),
            MESSAGE_ACCOUNT_CHECK
        );
        assert_eq!(describe_login_failure(200, 0, "密码错误"), MESSAGE_FALLBACK);
    }
}
