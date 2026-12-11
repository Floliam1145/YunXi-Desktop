//! 迅雷网盘：分享解析 → 文件列表 → 转存 / 个人盘直链（与 Kotlin 版 XunleiApi 对齐）。
//!
//! 协议来源：`core/src/main/kotlin/com/yunx/app/data/network/XunleiApi.kt`（含
//! XunleiConstants / XunleiWebCredential 的签名与常量）以及 `XunleiResolveRepository.kt`
//! 的取链流程（建临时目录 → 转存 → 文件详情取链 → 删除临时文件）。
//!
//! ★ `cookie` 在这个模块里装的是登录凭据，而不是浏览器 Cookie —— 迅雷云盘只认
//!   `Authorization: Bearer <access_token>`。为与夸克 / UC / 189 模块的统一接口保持一致，
//!   `cookie` 支持三种形态：
//!   1. 裸 access_token（可带 `Bearer ` 前缀，最常见的「已登录」形态）；
//!   2. JSON 对象（网页登录 localStorage 原文或外层包装）：
//!      `{"access_token":"…","refresh_token":"…","device_id":"…","captcha_token":"…","user_id":"…","channel":"web"}`；
//!   3. `k=v; k=v` 形式（从浏览器 Cookie 头 / 抓包复制）：`access_token=…; device_id=…; captcha_token=…`。
//!   缺 device_id 时用 Kotlin 里的官方抓包兜底值；captcha_token 缺失时由 `captcha/init`
//!   （App / 网页双通道签名）按需自动获取，失效后自动换新并重试一次。
//!
//! ★ 迅雷没有「免转存直链」：分享文件必须先转存到个人盘再取文件详情直链。Kotlin 版
//!   `XunleiResolveRepository.getShareDownloadLink` 就是「建临时目录 → restore → 取链 → 删除临时文件」，
//!   本模块 `share_download_link` 按同一流程实现；`save_share` 返回的是转存后的**新文件 id**
//!   （迅雷 restore 同步返回 `params.trace_file_ids` 映射，不是异步 task_id）。
//!
//! 登录族已移植「账号密码 + 短信验证」两步（[`login_with_password`] / [`login_with_sms`]）：
//! `v3/login` 返回 review_panel 时自动调 `v3/sendsms` 发验证码，`v3/smslogin` 成功后
//! `captcha/init` → `signin/token` 换 access_token；产出的凭证串就是上面的形态 3
//! （`access_token=…; device_id=…`），可直接交给本模块其它函数的 `cookie` 参数。
//!
//! 仍未移植：网页登录（webToken 通道）、refresh_token 自动续期（登录态过期需调用方重新登录）、
//! 上传、创建分享、改名 / 移动。
//!
//! 设备指纹：登录请求体里的 `peerID` / `devicesign` 用 XunleiConstants 的官方抓包兜底指纹
//! （与模块既有的 FALLBACK_DEVICE_ID 配套），未移植 Kotlin `XunleiDeviceFingerprint` 的
//! 随机生成 + 持久化（所有安装共用同一设备指纹；同一台机器行为稳定，首次短信验证后算「可信设备」）。

use anyhow::{bail, Context, Result};
use md5::{Digest, Md5};
use reqwest::Method;
use serde_json::{json, Value};

// ---------- 常量（对齐 XunleiConstants / XunleiWebCredential） ----------

/// 验证码盾初始化（登录 / pan 请求的 captcha 都从这里换）
const CAPTCHA_INIT_URL: &str = "https://xluser-ssl.xunlei.com/v1/shield/captcha/init";

/// 文件列表 / 详情 / 建目录
const FILES_URL: &str = "https://api-pan.xunlei.com/drive/v1/files";

/// 分享解析（GET ?share_id=&pass_code=&limit=&page_token=&thumbnail_size=）
const SHARE_URL: &str = "https://api-pan.xunlei.com/drive/v1/share";

/// 分享子目录文件列表（GET ?share_id=&parent_id=&pass_code_token=&limit=&page_token=）
const SHARE_DETAIL_URL: &str = "https://api-pan.xunlei.com/drive/v1/share/detail";

/// 转存（POST，同步返回 trace_file_ids 映射）
const RESTORE_URL: &str = "https://api-pan.xunlei.com/drive/v1/share/restore";

/// 转存临时目录名（XunleiConstants.TEMP_DIR_NAME）
const TEMP_DIR_NAME: &str = "YunX临时转存";

/// App 端凭据（官方 app 抓包；App 通道 captcha_sign / X-Client-Id 用）
const APP_CLIENT_ID: &str = "Xp6vsxz_7IYVw2BB";
const APP_CLIENT_VERSION: &str = "8.31.0.9726";
const APP_PACKAGE_NAME: &str = "com.xunlei.downloadprovider";

/// App UA（官方 app 抓包，App 通道 captcha/init 用）
const APP_UA: &str = concat!(
    "ANDROID-com.xunlei.downloadprovider/8.31.0.9726 netWorkType/5G appid/40 ",
    "deviceName/Xiaomi_M2004j7ac deviceModel/M2004J7AC OSVersion/12 protocolVersion/301 ",
    "platformVersion/10 sdkVersion/512000 Oauth2Client/0.9 (Linux 4_14_186-perf-gddfs8vbb238b) (JAVA 0)"
);

/// 浏览器 UA（网页 pan 请求与网页通道 captcha/init 用）
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";

/// 网页端 client_id / 版本 / 包名（网页登录换来的 token 只能配网页通道的 captcha）
const WEB_CLIENT_ID: &str = "Xqp0kJBXWhwaTpB6";
const WEB_CLIENT_VERSION: &str = "1.93.10";
const WEB_PACKAGE_NAME: &str = "pan.xunlei.com";
const WEB_SIGN_HOST: &str = "pan.xunlei.com";

/// 设备 ID 兜底值（XunleiConstants.DEVICE_ID；裸 token / 未提供设备号时用）
const FALLBACK_DEVICE_ID: &str = "78a70629a2b17d0b4302317ffa94807a";

// ---------- 登录端点 / 登录请求常量（对齐 XunleiConstants 与 XunleiApi 登录族） ----------

/// 账号密码登录（xluser 会话）
const LOGIN_URL: &str = "https://xluser-ssl.xunlei.com/xluser.core.login/v3/login";

/// 发送短信验证码
const SEND_SMS_URL: &str = "https://xluser-ssl.xunlei.com/xluser.core.login/v3/sendsms";

/// 短信验证码登录
const SMS_LOGIN_URL: &str = "https://xluser-ssl.xunlei.com/xluser.core.login/v3/smslogin";

/// 用 v3/smslogin 返回的 sessionID 换 access_token（官方抓包 POST /v1/auth/signin/token）
const TOKEN_URL: &str = "https://xluser-ssl.xunlei.com/v1/auth/signin/token";

/// App 端 OAuth secret（signin/token 换 token 用，XunleiConstants.APP_CLIENT_SECRET）
const APP_CLIENT_SECRET: &str = "Xp6vsy4tN9toTVdMSpomVdXpRmES";

/// 账号密码登录的 SDK UA（官方抓包 v3/login 请求头）
const LOGIN_UA_PASSWORD: &str = "android-ok-http-client/xl-acc-sdk/version-5.1.3.513006";

/// 短信相关接口的 SDK UA（官方抓包 v3/sendsms、v3/smslogin 请求头）
const LOGIN_UA_SMS: &str = "android-ok-http-client/xl-acc-sdk/version-5.0.12.512000";

/// 登录请求体里的 peerID（XunleiConstants.PEER_ID 官方抓包兜底值，与 FALLBACK_DEVICE_ID 配套）
const FALLBACK_PEER_ID: &str = "92df4c42e0926ff55f1c605ebe4c3754";

/// 登录请求体里的 devicesign（XunleiConstants.DEVICE_SIGN，§8 公式针对 FALLBACK_DEVICE_ID 的结果）
const FALLBACK_DEVICE_SIGN: &str =
    "div101.78a70629a2b17d0b4302317ffa94807a31491e163e795b39e798ed33ae58858b";

/// 换 token 前 captcha/init 的 action（Kotlin `initCaptcha` 默认值）
const LOGIN_CAPTCHA_ACTION: &str = "POST:/auth/signin/token";

/// 服务端给不出中文文案时的登录失败兜底提示
const MESSAGE_ACCOUNT_OR_PASSWORD: &str = "账号或密码错误";
const MESSAGE_SMS_CODE: &str = "短信验证码错误";

/// App 通道 captcha 盐（10 个，顺序敏感；alist 源码确认，见 XunleiConstants.CAPTCHA_SALTS）
const APP_CAPTCHA_SALTS: [&str; 10] = [
    "9uJNVj/wLmdwKrJaVj/omlQ",
    "Oz64Lp0GigmChHMf/6TNfxx7O9PyopcczMsnf",
    "Eb+L7Ce+Ej48u",
    "jKY0",
    "ASr0zCl6v8W4aidjPK5KHd1Lq3t+vBFf41dqv5+fnOd",
    "wQlozdg6r1qxh0eRmt3QgNXOvSZO6q/GXK",
    "gmirk+ciAvIgA/cxUUCema47jr/YToixTT+Q6O",
    "5IiCoM9B1/788ntB",
    "P07JH0h6qoM6TSUAK2aL9T5s2QBVeY9JWvalf",
    "+oK0AN",
];

/// 网页通道 captcha 盐（9 个，顺序敏感；XunleiWebCredential.WEB_CAPTCHA_SALTS）
const WEB_CAPTCHA_SALTS: [&str; 9] = [
    "DVM8BRQfJWDsIE0JbH5GCUM0z0jU1yGymBTj4Eyloazv1F+w0G7ig",
    "T",
    "a1fUxfjOO1/dW++DpGupRgw9P93L",
    "aktKbp+/lQc3MvlMHIupt65LjAgJOL6ttMFvTKK+7+WKubSf9rT",
    "SB/ne9FQUnQmWz4Wuv9KqKfGOBOCUubpHpECxOHfD4hNoMclYA2Yq",
    "sOZFBQ8IMFy3OFjAIf/eA65iqFvS9TIKzLyrhiT6",
    "ZhJdLgL7MGh2GanboB0yk",
    "Osf",
    "v",
];

/// 单目录最多翻页数（对齐 Kotlin getFiles / listFiles 的 100 页封顶）
const MAX_PAGES: usize = 100;

// ---------- 数据结构（与 quark.rs / pan_uc.rs 同名同形） ----------

/// 分享链接解析结果：分享 id + 提取码（可为空）。
#[derive(Debug, Clone)]
pub struct ShareRef {
    pub pwd_id: String,
    pub passcode: String,
}

/// 分享 token：迅雷对应 `pass_code_token`（列子目录 / 转存都要带上它）。
#[derive(Debug, Clone)]
pub struct ShareToken {
    pub stoken: String,
    pub title: String,
    pub first_fid: String,
}

/// 文件 / 目录项（分享列表与个人盘列表共用同一结构）。
#[derive(Debug, Clone)]
pub struct ShareFile {
    pub fid: String,
    /// 迅雷没有夸克那种文件级 token，恒为空；`ShareToken.stoken` 才是 pass_code_token。
    pub share_fid_token: String,
    pub file_name: String,
    pub size: u64,
    pub dir: bool,
}

// ---------- 分享链接解析 ----------

/// 从分享链接 / 整段分享文案里取出 share_id 与提取码。
///
/// 对齐 Kotlin ShareLinkParser 的迅雷规则：`pan.xunlei.com/s/<A-Za-z0-9_-]+`，
/// 提取码支持 `?pwd=<code>` 与文案里的「提取码：<code>」两种写法。
pub fn parse_share_url(input: &str) -> Result<ShareRef> {
    let text = input.trim();
    if !text.to_ascii_lowercase().contains("pan.xunlei.com") {
        bail!("不是迅雷分享链接");
    }
    let pwd_id = find_share_id(text).context("链接里没有分享码（/s/<share_id>）")?;
    let mut passcode = find_query_pwd(text);
    if passcode.is_empty() {
        passcode = find_text_pwd(text);
    }
    Ok(ShareRef { pwd_id, passcode })
}

/// 从任意位置找 `pan.xunlei.com/s/<id>`（id 允许字母 / 数字 / `_` / `-`）。
fn find_share_id(input: &str) -> Option<String> {
    let lowered = input.to_ascii_lowercase();
    let marker = "pan.xunlei.com/s/";
    // to_ascii_lowercase 不改变 UTF-8 字节长度，这里用降序串的偏移切原串是安全的
    let start = lowered.find(marker)? + marker.len();
    let id: String = input[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if id.is_empty() {
        None
    } else {
        Some(id)
    }
}

/// 从 `?pwd=` / `&pwd=` / `#pwd=` 里取提取码。
fn find_query_pwd(input: &str) -> String {
    for sep in ['?', '&', '#'] {
        let marker = format!("{sep}pwd=");
        if let Some(idx) = input.find(marker.as_str()) {
            let code: String = input[idx + marker.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !code.is_empty() {
                return code;
            }
        }
    }
    String::new()
}

/// 从分享文案里取「提取码 / 访问码 / 密码：xxxx」。
fn find_text_pwd(input: &str) -> String {
    for marker in ["提取码", "访问码", "密码"] {
        let Some(idx) = input.find(marker) else {
            continue;
        };
        let rest = &input[idx + marker.len()..];
        let rest = rest.trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, '：' | ':' | '（' | '(' | '【' | '[')
        });
        let code: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if (4..=8).contains(&code.len()) {
            return code;
        }
    }
    String::new()
}

// ---------- 凭据解析 / captcha 签名 ----------

/// captcha 所属通道：App 与网页是两套 client_id / 盐，串用会被服务端判 `client_id not match`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptchaChannel {
    /// 官方 App 通道（APP_CLIENT_ID，10 层盐）
    App,
    /// 网页 pan.xunlei.com 通道（网页 client_id，9 层盐）
    Web,
}

impl CaptchaChannel {
    fn flip(self) -> Self {
        match self {
            CaptchaChannel::App => CaptchaChannel::Web,
            CaptchaChannel::Web => CaptchaChannel::App,
        }
    }
}

/// 从 `cookie` 参数解析出的迅雷登录凭据。
#[derive(Debug, Clone)]
struct XunleiCredential {
    access_token: String,
    device_id: String,
    captcha_token: String,
    user_id: String,
    channel: CaptchaChannel,
}

impl XunleiCredential {
    fn parse(raw: &str) -> Self {
        let text = raw.trim().trim_matches('"').trim();
        if text.is_empty() {
            return Self::blank();
        }
        // 形态 2：JSON（网页登录 localStorage 原文 / 已落库的凭据对象）
        if text.starts_with('{') {
            if let Ok(root) = serde_json::from_str::<Value>(text) {
                let root = unwrap_nested(&root);
                let access_token = pick_str(&root, &["access_token", "accessToken", "token"]);
                let device_id =
                    fallback_device(pick_str(&root, &["device_id", "deviceId", "x_device_id"]));
                let captcha_token = pick_str(&root, &["captcha_token", "captchaToken"]);
                let mut user_id = pick_str(&root, &["user_id", "userId", "sub"]);
                if user_id.is_empty() {
                    user_id = jwt_sub(&access_token);
                }
                return Self {
                    access_token,
                    device_id,
                    captcha_token,
                    user_id,
                    channel: channel_of(&root),
                };
            }
        }
        // 形态 3：`k=v; k=v`（只认已知键，避免把带 '=' 的裸 token 误拆）
        let pairs = parse_pairs(text);
        let is_pair_form = pairs.iter().any(|(key, _)| {
            matches!(
                key.as_str(),
                "access_token"
                    | "accesstoken"
                    | "device_id"
                    | "deviceid"
                    | "captcha_token"
                    | "user_id"
                    | "channel"
                    | "auth_type"
            )
        });
        if is_pair_form {
            let access_token = pair_value(&pairs, &["access_token", "accesstoken"]);
            let device_id = fallback_device(pair_value(&pairs, &["device_id", "deviceid"]));
            let captcha_token = pair_value(&pairs, &["captcha_token", "captchatoken"]);
            let mut user_id = pair_value(&pairs, &["user_id", "userid"]);
            if user_id.is_empty() {
                user_id = jwt_sub(&access_token);
            }
            let channel_hint = pair_value(&pairs, &["channel", "auth_type"]).to_ascii_lowercase();
            return Self {
                access_token,
                device_id,
                captcha_token,
                user_id,
                channel: if channel_hint.contains("web") {
                    CaptchaChannel::Web
                } else {
                    CaptchaChannel::App
                },
            };
        }
        // 形态 1：裸 access_token
        let access_token = strip_bearer(text);
        Self {
            user_id: jwt_sub(&access_token),
            access_token,
            device_id: FALLBACK_DEVICE_ID.to_string(),
            captcha_token: String::new(),
            channel: CaptchaChannel::App,
        }
    }

    fn blank() -> Self {
        Self {
            access_token: String::new(),
            device_id: FALLBACK_DEVICE_ID.to_string(),
            captcha_token: String::new(),
            user_id: String::new(),
            channel: CaptchaChannel::App,
        }
    }
}

fn fallback_device(device_id: String) -> String {
    if device_id.is_empty() {
        FALLBACK_DEVICE_ID.to_string()
    } else {
        device_id
    }
}

/// 兼容嵌套包装：有些版本把凭据包在 `credentials` / `token` / `data` 里（最多向下找 3 层）。
fn unwrap_nested(root: &Value) -> Value {
    let mut current = root.clone();
    for _ in 0..3 {
        let has_token = [
            "access_token",
            "accessToken",
            "refresh_token",
            "refreshToken",
        ]
        .iter()
        .any(|key| current.get(*key).is_some());
        if has_token {
            return current;
        }
        let next = ["credentials", "token", "data"]
            .iter()
            .find_map(|key| current.get(*key).filter(|v| v.is_object()).cloned());
        match next {
            Some(value) => current = value,
            None => return current,
        }
    }
    current
}

/// 取第一个非空字符串字段（数字也接受）。
fn pick_str(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        let Some(field) = value.get(*key) else {
            continue;
        };
        let text = match field {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        let text = text.trim().to_string();
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

/// `k=v; k=v` 形式的键值对（key 统一小写）。
fn parse_pairs(text: &str) -> Vec<(String, String)> {
    text.split(';')
        .filter_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            Some((
                key.trim().to_ascii_lowercase(),
                value.trim().trim_matches('"').to_string(),
            ))
        })
        .collect()
}

fn pair_value(pairs: &[(String, String)], keys: &[&str]) -> String {
    for key in keys {
        if let Some((_, value)) = pairs.iter().find(|(k, _)| k == key) {
            if !value.is_empty() {
                return value.clone();
            }
        }
    }
    String::new()
}

/// 从显式字段推断 captcha 通道；未声明时按 App 通道（与 Kotlin initPanCaptcha 一致）。
fn channel_of(value: &Value) -> CaptchaChannel {
    let hint =
        pick_str(value, &["channel", "auth_type", "authType", "client_id"]).to_ascii_lowercase();
    if hint.contains("web") || hint.contains("xqp0kjbxwhwatpb6") {
        CaptchaChannel::Web
    } else {
        CaptchaChannel::App
    }
}

/// 去掉 `Bearer ` 前缀（大小写不敏感）。
fn strip_bearer(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.to_ascii_lowercase().starts_with("bearer ") {
        trimmed["bearer ".len()..].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

/// 从 JWT 的 payload 里解析 `sub`（用户 id；captcha/init 的 meta 需要它，空值会拿到降级 token）。
fn jwt_sub(token: &str) -> String {
    let Some(payload) = token.split('.').nth(1) else {
        return String::new();
    };
    let Some(bytes) = b64url_decode(payload) else {
        return String::new();
    };
    let Ok(json) = serde_json::from_slice::<Value>(&bytes) else {
        return String::new();
    };
    pick_str(&json, &["sub", "user_id", "userId"])
}

/// base64url 解码（JWT payload 用；不引入额外 crate）。
fn b64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4 + 3);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1u32 << bits) - 1;
        }
    }
    Some(out)
}

fn md5_hex(input: &str) -> String {
    let digest = Md5::digest(input.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// App 通道 captcha_sign：
/// `client_id+client_version+package_name+device_id+timestamp_ms` → 10 层 `md5(raw+salt)`，前缀 `1.`。
fn app_captcha_sign(device_id: &str, timestamp: &str) -> String {
    let mut hash =
        format!("{APP_CLIENT_ID}{APP_CLIENT_VERSION}{APP_PACKAGE_NAME}{device_id}{timestamp}");
    for salt in APP_CAPTCHA_SALTS {
        hash = md5_hex(&format!("{hash}{salt}"));
    }
    format!("1.{hash}")
}

/// 网页通道 captcha_sign：
/// `client_id+version+host+device_id+timestamp_ms` → 9 层 `md5(raw+salt)`，前缀 `1.`。
fn web_captcha_sign(device_id: &str, timestamp_ms: u128) -> String {
    let mut hash =
        format!("{WEB_CLIENT_ID}{WEB_CLIENT_VERSION}{WEB_SIGN_HOST}{device_id}{timestamp_ms}");
    for salt in WEB_CAPTCHA_SALTS {
        hash = md5_hex(&format!("{hash}{salt}"));
    }
    format!("1.{hash}")
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

// ---------- HTTP 会话 ----------

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?)
}

/// 一次迅雷 API 调用链的会话：持有一份凭据 + 当前 captcha_token。
///
/// captcha 有通道绑定（App / 网页的 client_id 不同），串用会被服务端判
/// `client_id not match`：这里在缺少通道信息时先按 App 取，撞到不匹配就换通道再试一次。
struct XunleiSession {
    http: reqwest::Client,
    cred: XunleiCredential,
    captcha: String,
}

impl XunleiSession {
    fn new(cookie: &str) -> Result<Self> {
        let cred = XunleiCredential::parse(cookie);
        let captcha = cred.captcha_token.clone();
        Ok(Self {
            http: client()?,
            cred,
            captcha,
        })
    }

    fn is_guest(&self) -> bool {
        self.cred.access_token.is_empty()
    }

    fn require_login(&self) -> Result<()> {
        if self.is_guest() {
            bail!("请先登录迅雷网盘（缺少 access_token）");
        }
        Ok(())
    }

    /// pan 请求公共头（对齐 Kotlin panRequest：Bearer + 设备 + captcha，无 x-signature）。
    async fn send_raw(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<(u16, String)> {
        let mut req = self
            .http
            .request(method, url)
            .header("User-Agent", WEB_UA)
            .header("X-Device-Id", self.cred.device_id.as_str())
            .header("X-Client-Version", APP_CLIENT_VERSION)
            .header("Content-Type", "application/json")
            .header("Origin", "https://pan.xunlei.com")
            .header("Referer", "https://pan.xunlei.com/");
        // 游客模式（access_token 为空）不写 Authorization —— 迅雷分享接口允许匿名访问，
        // 带上失效的 `Bearer ` 反而会被服务端判成 unauthenticated（Kotlin 版同款处理）。
        if !self.cred.access_token.is_empty() {
            req = req.header(
                "Authorization",
                format!("Bearer {}", self.cred.access_token),
            );
        }
        if !self.captcha.is_empty() {
            req = req.header("X-Captcha-Token", self.captcha.as_str());
        }
        if let Some(body) = body {
            req = req.body(serde_json::to_string(body)?);
        }
        let resp = req.send().await.context("迅雷请求发送失败")?;
        let status = resp.status().as_u16();
        let text = resp.text().await.context("迅雷响应读取失败")?;
        Ok((status, text))
    }

    /// 用当前通道的签名换一个 captcha_token（失败返回 None，由调用方决定是否继续裸请求）。
    async fn captcha_init(&self, action: &str) -> Option<String> {
        let timestamp_ms = now_millis();
        let device_id = self.cred.device_id.as_str();
        let old_token = self.captcha.as_str();
        let user_id = self.cred.user_id.as_str();
        let mut req = self.http.post(CAPTCHA_INIT_URL);
        let body = match self.cred.channel {
            CaptchaChannel::App => {
                let timestamp = timestamp_ms.to_string();
                let sign = app_captcha_sign(device_id, &timestamp);
                req = req
                    .header("User-Agent", APP_UA)
                    .header("Accept", "application/json;charset=UTF-8")
                    .header("Content-Type", "application/json")
                    .header("X-Client-Id", APP_CLIENT_ID)
                    .header("X-Device-Id", device_id)
                    .header("X-Client-Version", APP_CLIENT_VERSION);
                json!({
                    "action": action,
                    "captcha_token": old_token,
                    "client_id": APP_CLIENT_ID,
                    "device_id": device_id,
                    "meta": {
                        "client_version": APP_CLIENT_VERSION,
                        "package_name": APP_PACKAGE_NAME,
                        "timestamp": timestamp,
                        "captcha_sign": sign,
                        "user_id": user_id,
                    },
                    "redirect_uri": "xlaccsdk01://xunlei.com/callback?state=harbor",
                })
            }
            CaptchaChannel::Web => {
                let sign = web_captcha_sign(device_id, timestamp_ms);
                req = req
                    .header("Accept", "*/*")
                    .header("Content-Type", "text/plain;charset=UTF-8")
                    .header("Origin", "https://pan.xunlei.com")
                    .header("Referer", "https://pan.xunlei.com/")
                    .header("User-Agent", WEB_UA);
                json!({
                    "client_id": WEB_CLIENT_ID,
                    "action": action,
                    "device_id": device_id,
                    "meta": {
                        "username": "",
                        "phone_number": "",
                        "email": "",
                        "package_name": WEB_PACKAGE_NAME,
                        "client_version": WEB_CLIENT_VERSION,
                        "captcha_sign": sign,
                        "timestamp": timestamp_ms.to_string(),
                        "user_id": user_id,
                    },
                })
            }
        };
        let body_text = serde_json::to_string(&body).ok()?;
        let text = req.body(body_text).send().await.ok()?.text().await.ok()?;
        let json: Value = serde_json::from_str(&text).ok()?;
        let token = json
            .get("captcha_token")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim();
        if token.is_empty() {
            None
        } else {
            Some(token.to_string())
        }
    }

    /// pan 请求：解析 `data` 对象；错误 / 验证码失效按 Kotlin panCall 的方式处理。
    async fn request(
        &mut self,
        method: Method,
        url: &str,
        body: Option<&Value>,
        action: &str,
    ) -> Result<Value> {
        // POST 类接口（建目录 / 转存 / 删除）默认要带验证码；GET 等它报 captcha_invalid 再换。
        if method == Method::POST && self.captcha.is_empty() {
            if let Some(token) = self.captcha_init(action).await {
                self.captcha = token;
            }
        }
        let mut captcha_refreshes = 0u8;
        loop {
            let (status, text) = self.send_raw(method.clone(), url, body).await?;
            let parsed = serde_json::from_str::<Value>(&text);
            let success_http = (200..300).contains(&status);
            if success_http && parsed.is_err() {
                bail!("迅雷响应解析失败（HTTP {status}，响应不是 JSON）");
            }
            let json = parsed.unwrap_or(Value::Null);
            let error = json.get("error").and_then(|x| x.as_str()).unwrap_or("");
            if success_http && error.is_empty() {
                return Ok(data_of(json));
            }
            // 验证码失效 / 通道选错：同通道换新 token 重试；第二次仍失败就换通道（App ↔ 网页）。
            if captcha_refreshes < 2 && is_captcha_error(error, &text) {
                captcha_refreshes += 1;
                if text.contains("client_id not match") || captcha_refreshes == 2 {
                    self.cred.channel = self.cred.channel.flip();
                }
                self.captcha = self.captcha_init(action).await.unwrap_or_default();
                continue;
            }
            let message = server_message(&json);
            bail!("{}", friendly_error(status, error, &message, &text));
        }
    }
}

/// Kotlin `parse(json.optJSONObject("data") ?: json)` 的等价实现。
fn data_of(value: Value) -> Value {
    match value.get("data") {
        Some(data) if data.is_object() => data.clone(),
        _ => value,
    }
}

fn is_captcha_error(error: &str, raw: &str) -> bool {
    let lower = format!("{error} {raw}").to_ascii_lowercase();
    lower.contains("captcha_invalid")
        || lower.contains("captcha_expired")
        || lower.contains("client_id not match")
}

fn server_message(value: &Value) -> String {
    for key in ["error_description", "error_details", "message", "error"] {
        if let Some(text) = value.get(key).and_then(|x| x.as_str()) {
            let text = text.trim();
            if !text.is_empty() {
                return text.to_string();
            }
        }
    }
    String::new()
}

/// 把服务端错误翻译成用户能看懂的提示（登录失效 / 验证码 / 分享失效等）。
fn friendly_error(status: u16, error: &str, message: &str, raw: &str) -> String {
    if raw.contains("client_id not match") {
        return "迅雷验证码与当前登录方式不匹配，请重新登录迅雷网页版后再试".to_string();
    }
    let lower = error.to_ascii_lowercase();
    if status == 401
        || lower.contains("unauthenticated")
        || lower.contains("invalid_grant")
        || lower.contains("invalid_token")
        || lower.contains("not_login")
    {
        return "迅雷登录已失效，请重新登录".to_string();
    }
    if lower.contains("captcha") {
        return format!("迅雷验证码校验失败（{message}）");
    }
    if lower.contains("not_found") || lower.contains("not found") || lower.contains("not_exist") {
        return format!("迅雷资源不存在或分享已失效（{message}）");
    }
    if !message.is_empty() {
        return format!("迅雷接口返回 HTTP {status}：{message}");
    }
    let brief: String = raw.chars().take(200).collect();
    format!("迅雷接口返回 HTTP {status}：{brief}")
}

// ---------- 值解析小工具 ----------

fn enc(value: &str) -> String {
    urlencoding::encode(value).to_string()
}

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn json_u64(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_i64().map(|n| n.max(0) as u64))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        .unwrap_or(0)
}

/// 迅雷文件项：`id` / `name` / `size` / `kind=drive#folder`。
fn file_from_json(value: &Value) -> Option<ShareFile> {
    let fid = str_field(value, "id");
    if fid.is_empty() {
        return None;
    }
    Some(ShareFile {
        fid,
        share_fid_token: String::new(),
        file_name: value
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        size: value.get("size").map(json_u64).unwrap_or(0),
        dir: value.get("kind").and_then(|x| x.as_str()) == Some("drive#folder"),
    })
}

fn parse_files(data: &Value) -> Vec<ShareFile> {
    data.get("files")
        .and_then(|x| x.as_array())
        .map(|array| array.iter().filter_map(file_from_json).collect())
        .unwrap_or_default()
}

/// 根目录对外统一传 "0"（与夸克 / UC 模块一致），迅雷接口里根目录是空串。
fn normalize_parent(pdir_fid: &str) -> String {
    let parent = pdir_fid.trim();
    if parent.is_empty() || parent == "0" {
        String::new()
    } else {
        parent.to_string()
    }
}

/// 分享详情一页（root 与 detail 共用）。
struct SharePage {
    title: String,
    pass_code_token: String,
    files: Vec<ShareFile>,
    next_page_token: String,
}

/// 提取码状态检查：PASS_CODE_EMPTY / PASS_CODE_ERROR / PASS_CODE_NEED 三种情况下
/// 接口同样回 HTTP 200 且 files 为空，不识别会被误判成「此目录为空」（Kotlin 同款处理）。
fn check_share_status(data: &Value) -> Result<()> {
    match str_field(data, "share_status").as_str() {
        "PASS_CODE_EMPTY" => bail!("请输入提取码"),
        "PASS_CODE_ERROR" => bail!("提取码错误"),
        "PASS_CODE_NEED" => bail!("该分享需要提取码"),
        _ => Ok(()),
    }
}

// ---------- 分享解析 ----------

async fn fetch_share_root(
    session: &mut XunleiSession,
    share: &ShareRef,
    page_token: &str,
) -> Result<SharePage> {
    let url = format!(
        "{SHARE_URL}?share_id={}&pass_code={}&limit=100&page_token={}&thumbnail_size=SIZE_SMALL",
        enc(&share.pwd_id),
        enc(&share.passcode),
        enc(page_token),
    );
    let data = session
        .request(Method::GET, &url, None, "GET:/drive/v1/share")
        .await?;
    check_share_status(&data)?;
    Ok(SharePage {
        title: str_field(&data, "title"),
        pass_code_token: str_field(&data, "pass_code_token"),
        files: parse_files(&data),
        next_page_token: str_field(&data, "next_page_token"),
    })
}

async fn fetch_share_detail(
    session: &mut XunleiSession,
    share: &ShareRef,
    parent_id: &str,
    pass_code_token: &str,
    page_token: &str,
) -> Result<SharePage> {
    let url = format!(
        "{SHARE_DETAIL_URL}?share_id={}&parent_id={}&pass_code_token={}&limit=100&page_token={}&thumbnail_size=SIZE_SMALL",
        enc(&share.pwd_id),
        enc(parent_id),
        enc(pass_code_token),
        enc(page_token),
    );
    let data = session
        .request(Method::GET, &url, None, "GET:/drive/v1/share/detail")
        .await?;
    check_share_status(&data)?;
    Ok(SharePage {
        title: String::new(),
        pass_code_token: pass_code_token.to_string(),
        files: parse_files(&data),
        next_page_token: str_field(&data, "next_page_token"),
    })
}

fn token_from_page(page: &SharePage) -> ShareToken {
    ShareToken {
        stoken: page.pass_code_token.clone(),
        title: page.title.clone(),
        first_fid: page
            .files
            .first()
            .map(|f| f.fid.clone())
            .unwrap_or_default(),
    }
}

/// 分享 token（迅雷对应 `pass_code_token` + 标题）：root 列表接口顺带返回。
pub async fn share_token(share: &ShareRef, cookie: &str) -> Result<ShareToken> {
    let mut session = XunleiSession::new(cookie)?;
    let page = fetch_share_root(&mut session, share, "").await?;
    Ok(token_from_page(&page))
}

/// 列表 + 配套 token（子目录列表必须用「列 root 时拿到的 pass_code_token」，与 Kotlin 一致）。
///
/// 根目录（pdir_fid 为空 / "0"）走 `drive/v1/share`；子目录走 `drive/v1/share/detail`
/// （share_id + parent_id + pass_code_token），两者都自动翻页到末页。
pub async fn list_share_with_token(
    share: &ShareRef,
    cookie: &str,
    pdir_fid: &str,
) -> Result<(ShareToken, Vec<ShareFile>)> {
    let mut session = XunleiSession::new(cookie)?;
    // 无论列哪一层，都要先拿 root 的 pass_code_token / 标题（Kotlin 的 ShareSession 同款来源）
    let first = fetch_share_root(&mut session, share, "").await?;
    let token = token_from_page(&first);
    let mut files;
    if pdir_fid.trim().is_empty() || pdir_fid.trim() == "0" {
        files = first.files;
        let mut next = first.next_page_token;
        let mut pages = 1usize;
        while !next.is_empty() && pages < MAX_PAGES {
            let page = fetch_share_root(&mut session, share, &next).await?;
            files.extend(page.files);
            next = page.next_page_token;
            pages += 1;
        }
    } else {
        files = Vec::new();
        let mut cursor = String::new();
        for _ in 0..MAX_PAGES {
            let page =
                fetch_share_detail(&mut session, share, pdir_fid, &token.stoken, &cursor).await?;
            files.extend(page.files);
            if page.next_page_token.is_empty() {
                break;
            }
            cursor = page.next_page_token;
        }
    }
    Ok((token, files))
}

/// 只取列表（丢弃 token，用于「看一眼有什么文件」）。
pub async fn list_share(share: &ShareRef, cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    Ok(list_share_with_token(share, cookie, pdir_fid).await?.1)
}

// ---------- 转存 / 个人盘 ----------

/// 分享文件取直链。
///
/// 迅雷**没有免转存直链**：对齐 Kotlin `XunleiResolveRepository.getShareDownloadLink` 的做法，
/// 内部先转存到临时目录 `YunX临时转存`，再用文件详情取直链，最后永久删除临时文件
/// （直链自带签名，删除不影响下载；清理失败不阻断，与 Kotlin runCatching 一致）。
pub async fn share_download_link(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    cookie: &str,
) -> Result<String> {
    let mut session = XunleiSession::new(cookie)?;
    session.require_login()?;
    let temp_dir = ensure_temp_dir_with(&mut session, TEMP_DIR_NAME).await?;
    let saved_fid = restore_file(&mut session, share, token, file, &temp_dir).await?;
    let link = personal_download_link_with(&mut session, &saved_fid).await?;
    if let Err(err) = batch_delete_files(&mut session, &[saved_fid.as_str()]).await {
        if std::env::var("YUNX_DEBUG").is_ok() {
            println!("[debug] 清理迅雷临时转存文件失败（不阻断）：{err}");
        }
    }
    Ok(link)
}

/// 分享文件转存到个人盘，返回**转存后的新文件 id**。
///
/// 迅雷 restore 是同步接口（返回 `params.trace_file_ids` 映射），不是夸克那种 task_id；
/// 调用方拿到新 id 后直接 `personal_download_link` 即可，通常不需要 `wait_save_task`。
/// `src_pdir_fid` 仅为对齐统一接口保留 —— 迅雷 restore 不区分分享内的源目录（Kotlin 同样不传）。
pub async fn save_share(
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    src_pdir_fid: &str,
    to_pdir_fid: &str,
    cookie: &str,
) -> Result<String> {
    let _ = src_pdir_fid;
    let mut session = XunleiSession::new(cookie)?;
    session.require_login()?;
    restore_file(&mut session, share, token, file, to_pdir_fid).await
}

/// 转存「任务」收尾：迅雷 restore 同步完成，入参就是 `save_share` 返回的新文件 id，
/// 这里原样回传（与 pan_baidu 的同步转存约定一致，调用方无需为迅雷分支）。
///
/// Kotlin 版 `XunleiApi.pollTask` 是对 `GET /drive/v1/tasks/{id}?type=share` 的轮询，
/// 但生产链路（`XunleiResolveRepository.transferFile`）走的是同步 restore，从不产生 task_id，
/// 统一接口也没有「只报状态、不回新 id」的异步输入来源，故这里不发起网络请求。
pub async fn wait_save_task(task_id: &str, cookie: &str) -> Result<Option<String>> {
    let _ = cookie;
    let fid = task_id.trim();
    if fid.is_empty() {
        bail!("迅雷转存任务标识为空");
    }
    Ok(Some(fid.to_string()))
}

/// 个人盘文件取直链（`links.application/octet-stream.url`，回退 `web_content_link`）。
pub async fn personal_download_link(fid: &str, cookie: &str) -> Result<String> {
    let mut session = XunleiSession::new(cookie)?;
    session.require_login()?;
    personal_download_link_with(&mut session, fid).await
}

/// 个人盘目录列表（自动翻页；parent 为空 / "0" 表示根目录）。
pub async fn list_my_files(cookie: &str, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    let mut session = XunleiSession::new(cookie)?;
    session.require_login()?;
    list_my_files_with(&mut session, pdir_fid).await
}

/// 确保「临时转存」目录存在（根目录同名目录已存在则复用），返回目录 id。
pub async fn ensure_temp_dir(cookie: &str, dir_name: &str) -> Result<String> {
    let mut session = XunleiSession::new(cookie)?;
    session.require_login()?;
    ensure_temp_dir_with(&mut session, dir_name).await
}

/// 在个人盘指定父目录下建子目录（名字应唯一，如 tr_<时间戳>），返回新目录 id。
pub async fn create_sub_dir(cookie: &str, parent_fid: &str, name: &str) -> Result<String> {
    let mut session = XunleiSession::new(cookie)?;
    session.require_login()?;
    create_folder_with(&mut session, parent_fid, name).await
}

/// 删除文件 / 目录（`files:batchTrash` 进回收站，对齐 Kotlin deleteFiles）。
pub async fn delete_file(fid: &str, cookie: &str) -> Result<()> {
    let mut session = XunleiSession::new(cookie)?;
    session.require_login()?;
    let body = json!({ "ids": [fid], "space": "" });
    session
        .request(
            Method::POST,
            &format!("{FILES_URL}:batchTrash"),
            Some(&body),
            "POST:/drive/v1/files:batchTrash",
        )
        .await?;
    Ok(())
}

/// 在个人盘某目录里找同名文件（带重试：转存完成后列表有秒级延迟）。
pub async fn find_file_in_dir(
    cookie: &str,
    dir_fid: &str,
    name: &str,
) -> Result<Option<ShareFile>> {
    let mut session = XunleiSession::new(cookie)?;
    session.require_login()?;
    for _ in 0..6 {
        let files = list_my_files_with(&mut session, dir_fid).await?;
        if let Some(file) = files.into_iter().find(|f| f.file_name == name) {
            return Ok(Some(file));
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    Ok(None)
}

// ---------- 内部实现：转存 / 个人盘 ----------

/// 同步转存：返回转存后的新文件 id（迅雷 restore 的 trace_file_ids 映射）。
async fn restore_file(
    session: &mut XunleiSession,
    share: &ShareRef,
    token: &ShareToken,
    file: &ShareFile,
    to_pdir_fid: &str,
) -> Result<String> {
    let body = json!({
        "share_id": share.pwd_id,
        "pass_code_token": token.stoken,
        "parent_id": to_pdir_fid,
        "ancestor_ids": [],
        "file_ids": [file.fid],
        "specify_parent_id": true,
    });
    let data = session
        .request(
            Method::POST,
            RESTORE_URL,
            Some(&body),
            "POST:/drive/v1/share/restore",
        )
        .await?;
    // params.trace_file_ids 是 {"分享文件id":"转存后新id"}：字符串或对象两种形态都兼容
    let mapped = match data.get("params").and_then(|p| p.get("trace_file_ids")) {
        Some(Value::String(trace)) => serde_json::from_str::<Value>(trace)
            .ok()
            .and_then(|map| trace_lookup(&map, &file.fid)),
        Some(trace) => trace_lookup(trace, &file.fid),
        None => None,
    };
    if let Some(fid) = mapped {
        return Ok(fid);
    }
    let fallback = str_field(&data, "file_id");
    if !fallback.is_empty() {
        return Ok(fallback);
    }
    bail!("迅雷转存失败：接口没有返回转存后的文件 id")
}

fn trace_lookup(map: &Value, source_fid: &str) -> Option<String> {
    map.get(source_fid)
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn personal_download_link_with(session: &mut XunleiSession, fid: &str) -> Result<String> {
    let url = format!(
        "{FILES_URL}/{fid}?_magic=2021&usage=PLAY&thumbnail_size=SIZE_LARGE&with=hdr10&with=subtitle_files&with=task&with=public_share_tag"
    );
    let action = format!("GET:/drive/v1/files/{fid}");
    let data = session.request(Method::GET, &url, None, &action).await?;
    let link = data
        .get("links")
        .and_then(|links| links.get("application/octet-stream"))
        .and_then(|item| item.get("url"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| data.get("web_content_link").and_then(|x| x.as_str()))
        .unwrap_or("");
    if link.is_empty() {
        bail!("迅雷没有返回下载地址（可能需要登录或触发风控）");
    }
    Ok(link.to_string())
}

async fn list_my_files_with(session: &mut XunleiSession, pdir_fid: &str) -> Result<Vec<ShareFile>> {
    let parent = normalize_parent(pdir_fid);
    // filters 必须整体 URL 编码（含花括号），否则服务端解析失败
    let filters = enc("{\"trashed\":{\"eq\":false}}");
    let mut files = Vec::new();
    let mut cursor = String::new();
    for _ in 0..MAX_PAGES {
        let url = format!(
            "{FILES_URL}?parent_id={}&page_token={}&limit=100&with_audit=true&filters={}&thumbnail_size=SIZE_SMALL",
            enc(&parent),
            enc(&cursor),
            filters,
        );
        let data = session
            .request(Method::GET, &url, None, "GET:/drive/v1/files")
            .await?;
        files.extend(parse_files(&data));
        let next = str_field(&data, "next_page_token");
        if next.is_empty() {
            break;
        }
        cursor = next;
    }
    Ok(files)
}

async fn ensure_temp_dir_with(session: &mut XunleiSession, dir_name: &str) -> Result<String> {
    let files = list_my_files_with(session, "").await?;
    if let Some(dir) = files.into_iter().find(|f| f.dir && f.file_name == dir_name) {
        return Ok(dir.fid);
    }
    create_folder_with(session, "", dir_name).await
}

async fn create_folder_with(
    session: &mut XunleiSession,
    parent_fid: &str,
    name: &str,
) -> Result<String> {
    let parent = normalize_parent(parent_fid);
    let body = json!({
        "kind": "drive#folder",
        "name": name,
        "parent_id": parent,
        "space": "",
    });
    let data = session
        .request(Method::POST, FILES_URL, Some(&body), "POST:/drive/v1/files")
        .await?;
    let id = str_field(&data, "id");
    if id.is_empty() {
        bail!("迅雷创建文件夹失败（{name}）：接口没有返回目录 id");
    }
    Ok(id)
}

/// 永久删除（`files:batchDelete`）：只用于清理转存后的临时文件，对齐 Kotlin batchDelete。
async fn batch_delete_files(session: &mut XunleiSession, ids: &[&str]) -> Result<()> {
    let body = json!({ "ids": ids, "space": "" });
    session
        .request(
            Method::POST,
            &format!("{FILES_URL}:batchDelete"),
            Some(&body),
            "POST:/drive/v1/files:batchDelete",
        )
        .await?;
    Ok(())
}

// ---------- 登录（账号密码 + 短信验证，对齐 Kotlin XunleiApi 登录族） ----------

/// 密码登录结果。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum XunleiLoginOutcome {
    /// 登录成功：可直接当 `cookie` 用的凭证串（形如 `access_token=...; device_id=...`）
    Success(String),
    /// 需要短信验证：`credit_key` / `token` 原样带回，前端提示输入验证码后再调 [`login_with_sms`]
    NeedSms {
        credit_key: String,
        token: String,
        mobile: String,
    },
}

/// 步 1：账号密码登录（内部先做 captcha 初始化，按 Kotlin 逻辑）。
///
/// 流程对齐 Kotlin `XunleiApi.loginWithPassword` 与 `XunleiAccountViewModel.login`：
/// 1. `v3/login`（sdk UA；按官方抓包**不填** creditkey / captcha）；
/// 2. 直接登录成功 → `captcha/init` 拿 captcha_token → `signin/token` 换 access_token
///    （即 `XunleiAccountRepository.finishLogin`），返回 [`XunleiLoginOutcome::Success`]；
/// 3. 返回 `review_panel`（新设备首次登录必然触发）→ 调 `v3/sendsms` 发出短信验证码，
///    返回 [`XunleiLoginOutcome::NeedSms`]（Kotlin 由 UI 另调 `sendSms`；Rust 接口只有两步，
///    这里合并为自动发码，否则验证码永远不会发到手机上）。
///
/// 已知差异：Kotlin ViewModel 在 `reviewurl` 自带 creditkey 时不再发码；本实现统一以
/// `sendsms` 返回的 creditkey/token 为准（`smslogin` 要的就是这一对），保证调用方提示输入
/// 验证码时手机上确实收到了短信。
pub async fn login_with_password(account: &str, password: &str) -> Result<XunleiLoginOutcome> {
    let account = account.trim();
    // 密码不 trim：首尾空格可能是密码的一部分（Kotlin ViewModel 同样只 trim 用户名）
    if account.is_empty() || password.is_empty() {
        bail!("请填写迅雷账号与密码");
    }
    let http = client()?;
    let (status, json) = post_login_json(
        &http,
        LOGIN_URL,
        LOGIN_UA_PASSWORD,
        &password_login_body(account, password),
    )
    .await?;
    let step = parse_login_response(&json);
    if step.success {
        if step.session_id.is_empty() {
            bail!("迅雷登录失败：接口没有返回会话 ID");
        }
        let access_token = finish_login(&http, account, &step.user_id, &step.session_id).await?;
        return Ok(XunleiLoginOutcome::Success(credential_cookie(
            &access_token,
        )));
    }
    if step.need_sms {
        let challenge = send_sms_code(&http, account).await?;
        return Ok(XunleiLoginOutcome::NeedSms {
            credit_key: challenge.credit_key,
            token: challenge.token,
            mobile: account.to_string(),
        });
    }
    bail!("{}", login_failure_message(&step, status));
}

/// 步 2：短信验证码登录（输入手机验证码后调用），返回可直接当 `cookie` 用的凭证串。
///
/// 流程对齐 Kotlin `XunleiApi.smsLogin` → `initCaptcha` → `exchangeToken`
/// （`XunleiAccountRepository.loginWithSms`）：`credit_key` / `sms_token` 必须用
/// [`login_with_password`] 返回的那一对，`mobile` 传同一账号。
pub async fn login_with_sms(
    mobile: &str,
    sms_code: &str,
    credit_key: &str,
    sms_token: &str,
) -> Result<String> {
    let mobile = mobile.trim();
    let sms_code = sms_code.trim();
    if mobile.is_empty() || sms_code.is_empty() {
        bail!("请填写手机号与短信验证码");
    }
    let http = client()?;
    let (status, json) = post_login_json(
        &http,
        SMS_LOGIN_URL,
        LOGIN_UA_SMS,
        &sms_login_body(mobile, sms_code, credit_key.trim(), sms_token.trim()),
    )
    .await?;
    let step = parse_login_response(&json);
    if !step.success {
        bail!("{}", sms_failure_message(&step, status));
    }
    if step.session_id.is_empty() {
        bail!("{}", MESSAGE_SMS_CODE);
    }
    let access_token = finish_login(&http, mobile, &step.user_id, &step.session_id).await?;
    Ok(credential_cookie(&access_token))
}

/// 登录响应（v3/login / v3/smslogin）解析结果，对齐 Kotlin `parseLoginResponse`。
///
/// 只保留本接口用得到的字段：昵称 / loginKey / reviewurl 对「返回凭证串 / 短信两步」没有用处。
#[derive(Debug, Default)]
struct LoginStep {
    /// `errorCode == "0"` 或 `error == "success"`
    success: bool,
    /// `error == "review_panel"` / `errorCode == "1007"` / 带 verifyType
    need_sms: bool,
    /// 换 token 用的 sessionID（signin_token）
    session_id: String,
    /// 用户 ID（captcha/init 的 meta 需要，空值会拿到降级 captcha_token）
    user_id: String,
    /// 服务端错误文案（errorDesc / error_description）
    message: String,
}

/// 对齐 Kotlin `parseLoginResponse`：
/// - `errorCode == "0"` 或 `error == "success"` → 成功；
/// - 否则 `error == "review_panel"`、`errorCode == "1007"` 或带 `verifyType` → 需要短信验证。
fn parse_login_response(json: &Value) -> LoginStep {
    let error_code = pick_str(json, &["errorCode", "error_code"]);
    let error = pick_str(json, &["error"]);
    let success = error_code == "0" || error == "success";
    // verifyType 非空即代表走验证（Kotlin 里 MEA 是常见值，但不止这一种）
    let verify_type = pick_str(json, &["verifyType", "verify_type"]);
    let need_sms = !success
        && (error == "review_panel"
            || error_code == "1007"
            || verify_type == "MEA"
            || !verify_type.is_empty());
    LoginStep {
        success,
        need_sms,
        session_id: pick_str(json, &["sessionID", "sessionId", "session_id"]),
        user_id: pick_str(json, &["userID", "userId", "user_id"]),
        message: pick_str(
            json,
            &["errorDesc", "error_description", "errorDescription"],
        ),
    }
}

/// 登录成功后换 access_token：`captcha/init`（App 通道 10 层盐签名）→ `signin/token`。
///
/// 对齐 Kotlin `XunleiAccountRepository.finishLogin` / `loginWithSms`：captcha 初始化失败
/// 不阻断（Kotlin `?: ""`），换 token 失败才报错。`user_id` 传登录响应里的 userID ——
/// captcha/init 的 meta 缺它会拿到降级 token，`signin/token` 会被拒
/// （Kotlin 桌面版 `initCaptcha` 的 `userId` 参数就是为此加的）。
async fn finish_login(
    http: &reqwest::Client,
    username: &str,
    user_id: &str,
    session_id: &str,
) -> Result<String> {
    let captcha_token = init_login_captcha(http, username, user_id)
        .await
        .unwrap_or_default();
    exchange_login_token(http, session_id, &captcha_token).await
}

/// captcha/init（App 通道）：10 层盐签名换 captcha_token，失败返回 `None`（对齐 Kotlin runCatching）。
async fn init_login_captcha(
    http: &reqwest::Client,
    username: &str,
    user_id: &str,
) -> Option<String> {
    let timestamp = now_millis().to_string();
    let sign = app_captcha_sign(FALLBACK_DEVICE_ID, &timestamp);
    let body = json!({
        "action": LOGIN_CAPTCHA_ACTION,
        "captcha_token": "",
        "client_id": APP_CLIENT_ID,
        "device_id": FALLBACK_DEVICE_ID,
        "meta": {
            "username": username,
            "client_version": APP_CLIENT_VERSION,
            "package_name": APP_PACKAGE_NAME,
            "timestamp": timestamp,
            "captcha_sign": sign,
            "user_id": user_id,
        },
        "redirect_uri": "xlaccsdk01://xunlei.com/callback?state=harbor",
    });
    let response = http
        .post(CAPTCHA_INIT_URL)
        .header("User-Agent", APP_UA)
        .header("Accept", "application/json;charset=UTF-8")
        .header("Content-Type", "application/json")
        .header("X-Client-Id", APP_CLIENT_ID)
        .header("X-Device-Id", FALLBACK_DEVICE_ID)
        .header("X-Client-Version", APP_CLIENT_VERSION)
        .body(serde_json::to_string(&body).ok()?)
        .send()
        .await
        .ok()?;
    let text = response.text().await.ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    let token = pick_str(&json, &["captcha_token"]);
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

/// `POST /v1/auth/signin/token`：用 v3/smslogin（或 v3/login）返回的 sessionID 换 access_token。
async fn exchange_login_token(
    http: &reqwest::Client,
    session_id: &str,
    captcha_token: &str,
) -> Result<String> {
    let body = json!({
        "client_id": APP_CLIENT_ID,
        "client_secret": APP_CLIENT_SECRET,
        "provider": "access_end_point_token",
        "signin_token": session_id,
    });
    let mut request = http
        .post(TOKEN_URL)
        .header("User-Agent", APP_UA)
        .header("Accept", "application/json;charset=UTF-8")
        .header("Content-Type", "application/json")
        .header("X-Client-Id", APP_CLIENT_ID)
        .header("X-Device-Id", FALLBACK_DEVICE_ID)
        .header("X-Client-Version", APP_CLIENT_VERSION);
    if !captcha_token.is_empty() {
        request = request.header("X-Captcha-Token", captcha_token);
    }
    let response = request
        .body(serde_json::to_string(&body)?)
        .send()
        .await
        .context("迅雷换取访问令牌请求发送失败")?;
    let status = response.status().as_u16();
    let text = response
        .text()
        .await
        .context("迅雷换取访问令牌响应读取失败")?;
    let json: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let access_token = pick_str(&json, &["access_token", "accessToken"]);
    if !access_token.is_empty() {
        return Ok(access_token);
    }
    if !(200..300).contains(&status) {
        bail!("换取访问令牌失败（HTTP {status}），请稍后重试");
    }
    let message = pick_str(&json, &["error_description", "message", "error"]);
    if message.chars().any(|c| !c.is_ascii()) {
        bail!("换取访问令牌失败：{message}");
    }
    bail!("换取访问令牌失败，请重试")
}

/// `v3/sendsms` 结果（对齐 Kotlin `sendSms` 返回的 smsCreditKey / smsToken）。
struct SmsChallenge {
    credit_key: String,
    token: String,
}

/// 独立发送短信验证码（短信登录第一步）：返回 (credit_key, token)，随后把验证码交给
/// [`login_with_sms`]。成功条件与内部流程一致（拿到 creditkey 才算成功）。
pub async fn send_sms(mobile: &str) -> Result<(String, String)> {
    if mobile.trim().is_empty() {
        bail!("请输入手机号");
    }
    let http = client()?;
    let challenge = send_sms_code(&http, mobile.trim()).await?;
    Ok((challenge.credit_key, challenge.token))
}

/// 发送短信验证码：拿到 creditkey 才算成功（Android ViewModel 同款判定），否则按失败处理。
async fn send_sms_code(http: &reqwest::Client, mobile: &str) -> Result<SmsChallenge> {
    let (status, json) =
        post_login_json(http, SEND_SMS_URL, LOGIN_UA_SMS, &send_sms_body(mobile)).await?;
    let challenge = SmsChallenge {
        credit_key: pick_str(&json, &["creditkey", "creditKey"]),
        token: pick_str(&json, &["token"]),
    };
    if !challenge.credit_key.is_empty() {
        return Ok(challenge);
    }
    if !(200..300).contains(&status) {
        bail!("短信验证码发送失败（HTTP {status}），请稍后重试");
    }
    let message = pick_str(&json, &["errorDesc", "error_description"]);
    if message.chars().any(|c| !c.is_ascii()) {
        bail!("短信验证码发送失败：{message}");
    }
    bail!("短信验证码发送失败，请稍后重试")
}

/// 登录类 POST：Kotlin 只看响应体、不看 HTTP 状态；这里把状态码带回去只为把错误提示说清楚。
async fn post_login_json(
    http: &reqwest::Client,
    url: &str,
    user_agent: &str,
    body: &Value,
) -> Result<(u16, Value)> {
    let payload = serde_json::to_string(body)?;
    let response = http
        .post(url)
        .header("User-Agent", user_agent)
        .header("Content-Type", "application/json")
        .body(payload)
        .send()
        .await
        .context("迅雷登录请求发送失败")?;
    let status = response.status().as_u16();
    let text = response.text().await.context("迅雷登录响应读取失败")?;
    // Kotlin 是 `resp.body?.string() ?: "{}"`：空响应体按空对象处理
    if text.trim().is_empty() {
        return Ok((status, json!({})));
    }
    let json: Value = serde_json::from_str(&text)
        .with_context(|| format!("迅雷登录响应解析失败（HTTP {status}）"))?;
    Ok((status, json))
}

/// 登录请求公共体（对齐 Kotlin `baseLoginBody`）。
///
/// Kotlin 的 `deviceId` 形参在 v3 登录系请求体里并没有用到（设备身份靠 peerID/devicesign，
/// 设备 ID 只出现在 captcha/init 与 signin/token 的请求头），所以这里不接收设备 ID。
fn base_login_body(client_version: &str, sdk_version: &str, credit_key: &str) -> Value {
    json!({
        "protocolVersion": "301",
        "sequenceNo": random_sequence_no(),
        "platformVersion": "10",
        "isCompressed": "0",
        "appid": "40",
        "clientVersion": client_version,
        "peerID": FALLBACK_PEER_ID,
        "appName": "ANDROID-com.xunlei.downloadprovider",
        "sdkVersion": sdk_version,
        "devicesign": FALLBACK_DEVICE_SIGN,
        "netWorkType": "WIFI",
        "providerName": "NONE",
        "deviceModel": "M2004J7AC",
        "deviceName": "Xiaomi_M2004j7ac",
        "OSVersion": "12",
        "creditkey": credit_key,
        "hl": "zh-CN",
    })
}

/// 往登录公共体上补字段（Kotlin JSONObject.put 的等价写法）。
fn with_fields(mut body: Value, fields: &[(&str, &str)]) -> Value {
    if let Some(map) = body.as_object_mut() {
        for (key, value) in fields {
            map.insert((*key).to_string(), json!(value));
        }
    }
    body
}

/// 账号密码登录请求体（对齐 Kotlin `loginWithPassword`：creditkey 为空、不填 captcha）。
fn password_login_body(account: &str, password: &str) -> Value {
    with_fields(
        base_login_body("25.0.5.25", "513006", ""),
        &[
            ("userName", account),
            ("passWord", password),
            ("verifyKey", ""),
            ("verifyCode", ""),
            ("isMd5Pwd", "0"),
        ],
    )
}

/// 发送短信验证码请求体（对齐 Kotlin `sendSms`：creditkey 为空）。
fn send_sms_body(mobile: &str) -> Value {
    with_fields(
        base_login_body(APP_CLIENT_VERSION, "231500", ""),
        &[("mobile", mobile), ("register", "0")],
    )
}

/// 短信验证码登录请求体（对齐 Kotlin `smsLogin`：body 带 creditkey / token）。
fn sms_login_body(mobile: &str, sms_code: &str, credit_key: &str, sms_token: &str) -> Value {
    with_fields(
        base_login_body(APP_CLIENT_VERSION, "231500", credit_key),
        &[
            ("mobile", mobile),
            ("smsCode", sms_code),
            ("token", sms_token),
            ("register", "0"),
        ],
    )
}

/// 登录成功的凭证串：本模块 `cookie` 参数的形态 3（`k=v; k=v`），可直接交给其它函数。
fn credential_cookie(access_token: &str) -> String {
    format!("access_token={access_token}; device_id={FALLBACK_DEVICE_ID}")
}

/// 密码登录失败提示：服务端中文文案优先（如「账号或密码错误」），英文 / 空文案统一成中文兜底。
fn login_failure_message(step: &LoginStep, status: u16) -> String {
    if !(200..300).contains(&status) {
        return format!("迅雷登录服务暂时不可用（HTTP {status}），请稍后重试");
    }
    let message = step.message.trim();
    if message.chars().any(|c| !c.is_ascii()) {
        return message.to_string();
    }
    MESSAGE_ACCOUNT_OR_PASSWORD.to_string()
}

/// 短信验证码登录失败提示（同上：中文文案优先，否则「短信验证码错误」）。
fn sms_failure_message(step: &LoginStep, status: u16) -> String {
    if !(200..300).contains(&status) {
        return format!("迅雷短信验证服务暂时不可用（HTTP {status}），请稍后重试");
    }
    let message = step.message.trim();
    if message.chars().any(|c| !c.is_ascii()) {
        return message.to_string();
    }
    MESSAGE_SMS_CODE.to_string()
}

/// 8 位随机序号（对齐 Kotlin `Random.nextLong(10_000_000, 99_999_999).toString()`）。
///
/// 不引入 rand crate：xorshift64 以时间戳 + 进程 id 播种（与 pan_guangya 的随机串同款做法）。
fn random_sequence_no() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut state = STATE.load(Ordering::Relaxed);
    if state == 0 {
        state = now_millis() as u64 ^ ((std::process::id() as u64) << 32);
        if state == 0 {
            state = 0x9e37_79b9_7f4a_7c15;
        }
    }
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    STATE.store(state, Ordering::Relaxed);
    (10_000_000 + state % 89_999_999).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plain_share() {
        let r = parse_share_url("https://pan.xunlei.com/s/VMabc123").unwrap();
        assert_eq!(r.pwd_id, "VMabc123");
        assert_eq!(r.passcode, "");
    }

    #[test]
    fn parse_share_with_pwd_in_query() {
        let r = parse_share_url("https://pan.xunlei.com/s/Abc_123-xy?pwd=9k2x&entry=copy").unwrap();
        assert_eq!(r.pwd_id, "Abc_123-xy");
        assert_eq!(r.passcode, "9k2x");
    }

    #[test]
    fn parse_share_from_copy_text() {
        let text = "分享链接：https://pan.xunlei.com/s/VMxyz789?pwd=abcd 提取码：abcd。";
        let r = parse_share_url(text).unwrap();
        assert_eq!(r.pwd_id, "VMxyz789");
        assert_eq!(r.passcode, "abcd");

        // 链接不带 pwd 时从文案里取提取码
        let r = parse_share_url("迅雷云盘 https://pan.xunlei.com/s/VMxyz789 提取码：7m2n").unwrap();
        assert_eq!(r.pwd_id, "VMxyz789");
        assert_eq!(r.passcode, "7m2n");
    }

    #[test]
    fn parse_rejects_non_xunlei() {
        assert!(parse_share_url("https://pan.quark.cn/s/abc").is_err());
        assert!(parse_share_url("https://pan.xunlei.com/not-a-share").is_err());
    }

    #[test]
    fn md5_and_captcha_sign_shapes() {
        assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");

        let app = app_captcha_sign("device", "1700000000000");
        assert!(app.starts_with("1."));
        assert_eq!(app.len(), 34); // "1." + 32 位 md5
        assert_eq!(app, app_captcha_sign("device", "1700000000000"));

        let web = web_captcha_sign("device", 1700000000000);
        assert!(web.starts_with("1."));
        assert_eq!(web.len(), 34);
    }

    #[test]
    fn jwt_sub_and_base64url() {
        // {"sub":"12345"} 的 base64url 编码（JWT payload 不带 padding）
        assert_eq!(
            b64url_decode("eyJzdWIiOiIxMjM0NSJ9"),
            Some(br#"{"sub":"12345"}"#.to_vec())
        );
        assert_eq!(jwt_sub("header.eyJzdWIiOiIxMjM0NSJ9.signature"), "12345");
        assert_eq!(jwt_sub("not-a-jwt"), "");
        // base64url 的 `-` / `_` 与 padding 都要能解
        assert_eq!(b64url_decode("-_8="), Some(vec![0xfb, 0xff]));
    }

    #[test]
    fn credential_from_json_and_bare_token() {
        let cred = XunleiCredential::parse(
            r#"{"access_token":"tok123","device_id":"dev42","channel":"web","user_id":"u1"}"#,
        );
        assert_eq!(cred.access_token, "tok123");
        assert_eq!(cred.device_id, "dev42");
        assert_eq!(cred.user_id, "u1");
        assert_eq!(cred.channel, CaptchaChannel::Web);

        let cred = XunleiCredential::parse("Bearer tok-abc");
        assert_eq!(cred.access_token, "tok-abc");
        assert_eq!(cred.device_id, FALLBACK_DEVICE_ID);
        assert_eq!(cred.channel, CaptchaChannel::App);

        let cred = XunleiCredential::parse("access_token=tok-kv; device_id=dev9");
        assert_eq!(cred.access_token, "tok-kv");
        assert_eq!(cred.device_id, "dev9");

        assert!(XunleiCredential::parse("").access_token.is_empty());
    }

    #[test]
    fn login_response_success() {
        let step = parse_login_response(&json!({
            "errorCode": "0",
            "loginKey": "lk",
            "sessionID": "sess-1",
            "nickName": "迅雷用户",
            "userID": "12345",
        }));
        assert!(step.success);
        assert!(!step.need_sms);
        assert_eq!(step.session_id, "sess-1");
        assert_eq!(step.user_id, "12345");

        // errorCode 是数字 0 时也算成功（等价 org.json optString 的行为）
        let step = parse_login_response(&json!({ "errorCode": 0, "sessionID": "sess-2" }));
        assert!(step.success);
        assert_eq!(step.session_id, "sess-2");
    }

    #[test]
    fn login_response_review_panel() {
        let step = parse_login_response(&json!({
            "error": "review_panel",
            "errorCode": "1007",
            "verifyType": "MEA",
            "reviewurl": "https://xluser-ssl.xunlei.com/verify?creditkey=ck&token=tk",
            "errorDesc": "请完成安全验证",
        }));
        assert!(!step.success);
        assert!(step.need_sms);
        assert_eq!(step.message, "请完成安全验证");

        // 只带 verifyType（没有 review_panel / 1007）也要识别为需要短信验证
        let step = parse_login_response(&json!({ "verifyType": "MEA" }));
        assert!(step.need_sms);

        // 明确的错误码不是 1007 且无 verifyType → 不需要短信验证
        let step = parse_login_response(&json!({ "errorCode": "55", "error": "invalid_password" }));
        assert!(!step.success);
        assert!(!step.need_sms);
    }

    #[test]
    fn login_failure_messages_are_chinese() {
        // 服务端中文文案原样展示（如「账号或密码错误」）
        let step = parse_login_response(&json!({
            "error": "invalid_password",
            "errorDesc": "账号或密码错误",
        }));
        assert_eq!(login_failure_message(&step, 200), "账号或密码错误");

        // 空 / 英文文案统一兜底成中文
        let step = parse_login_response(&json!({ "error": "invalid_password" }));
        assert_eq!(login_failure_message(&step, 200), "账号或密码错误");
        assert_eq!(sms_failure_message(&step, 200), "短信验证码错误");

        // HTTP 层异常单独提示，不误报成账号密码错误
        assert!(login_failure_message(&step, 502).contains("502"));
        assert!(sms_failure_message(&step, 502).contains("502"));
    }

    #[test]
    fn login_bodies_match_kotlin_fields() {
        let body = base_login_body("25.0.5.25", "513006", "credit-key");
        assert_eq!(str_field(&body, "protocolVersion"), "301");
        assert_eq!(str_field(&body, "platformVersion"), "10");
        assert_eq!(str_field(&body, "appid"), "40");
        assert_eq!(str_field(&body, "clientVersion"), "25.0.5.25");
        assert_eq!(str_field(&body, "sdkVersion"), "513006");
        assert_eq!(str_field(&body, "peerID"), FALLBACK_PEER_ID);
        assert_eq!(str_field(&body, "devicesign"), FALLBACK_DEVICE_SIGN);
        assert_eq!(str_field(&body, "creditkey"), "credit-key");
        assert_eq!(
            str_field(&body, "appName"),
            "ANDROID-com.xunlei.downloadprovider"
        );
        let sequence = str_field(&body, "sequenceNo");
        assert_eq!(sequence.len(), 8);
        assert!(sequence.chars().all(|c| c.is_ascii_digit()));

        // 账号密码登录：不填 creditkey / captcha，带 userName/passWord/isMd5Pwd
        let body = password_login_body("13800000000", "p@ss word");
        assert_eq!(str_field(&body, "userName"), "13800000000");
        assert_eq!(str_field(&body, "passWord"), "p@ss word");
        assert_eq!(str_field(&body, "isMd5Pwd"), "0");
        assert_eq!(str_field(&body, "creditkey"), "");
        assert_eq!(str_field(&body, "clientVersion"), "25.0.5.25");

        // 短信验证码登录：body 带 creditkey / token / mobile / smsCode
        let body = sms_login_body("13800000000", "123456", "ck", "tk");
        assert_eq!(str_field(&body, "mobile"), "13800000000");
        assert_eq!(str_field(&body, "smsCode"), "123456");
        assert_eq!(str_field(&body, "token"), "tk");
        assert_eq!(str_field(&body, "creditkey"), "ck");
        assert_eq!(str_field(&body, "clientVersion"), APP_CLIENT_VERSION);
    }

    #[test]
    fn login_credential_cookie_parses_back() {
        let cookie = credential_cookie("tok-abc");
        assert_eq!(
            cookie,
            format!("access_token=tok-abc; device_id={FALLBACK_DEVICE_ID}")
        );
        // 产出的凭证串必须能被本模块自己的 cookie 解析逻辑（形态 3）读回来
        let cred = XunleiCredential::parse(&cookie);
        assert_eq!(cred.access_token, "tok-abc");
        assert_eq!(cred.device_id, FALLBACK_DEVICE_ID);
        assert_eq!(cred.channel, CaptchaChannel::App);
    }

    #[tokio::test]
    async fn login_rejects_empty_input_before_network() {
        assert!(login_with_password("  ", "password").await.is_err());
        assert!(login_with_password("user", "").await.is_err());
        assert!(login_with_sms("", "123456", "ck", "tk").await.is_err());
        assert!(login_with_sms("13800000000", " ", "ck", "tk")
            .await
            .is_err());
    }
}
