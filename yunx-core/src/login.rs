//! 网页登录会话状态机：`login_start` 建会话 → 主 agent 的 WebView2 登录窗口抓 Cookie →
//! `complete` 落定 → 前端用 `login_poll` 轮询。
//!
//! 对应 Kotlin 版：
//! - `desktop/.../ui/CloudScreen.kt` 的 `launchWebLogin`（各平台登录页 URL、localStorage 键、登录态判定）；
//! - `desktop/.../ui/BrowserLogin.kt`（借本机浏览器打开登录页 → 轮询 Cookie → 拿到有效凭证即保存）。
//!
//! Rust 侧把「借浏览器/WebView2 打开窗口」交给主 agent 的 Tauri 壳（`login_start` 负责开窗口、
//! `login_poll` 负责轮询本状态机），本模块只做**纯状态管理**：
//! 开一个等待中的会话 → 拿到 Cookie 调 [`LoginHub::complete`] → 状态变 `LoggedIn`；
//! 窗口被关掉调 [`LoginHub::cancel`] → `Closed`；提取失败调 [`LoginHub::fail`] → `Failed(原因)`。
//!
//! 线程安全：内部 `Arc<Mutex<HashMap<..>>>`，可跨 command/线程共享，`LoginHub` 可廉价 Clone。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// 登录会话状态（对齐契约 `login_poll` 的 `status: waiting|logged_in|failed|closed`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginStatus {
    /// 等待用户在窗口里完成登录
    Waiting,
    /// 已抓到有效 Cookie（凭证在 `LoginSession.cookie`）
    LoggedIn,
    /// 失败，附可直接展示给用户的中文原因
    Failed(String),
    /// 用户主动取消 / 关闭了登录窗口
    Closed,
}

impl LoginStatus {
    /// 是否仍在等待登录结果。
    pub fn is_waiting(&self) -> bool {
        matches!(self, LoginStatus::Waiting)
    }

    /// 是否已到终态（`LoggedIn` / `Failed` / `Closed`）。
    pub fn is_terminal(&self) -> bool {
        !self.is_waiting()
    }

    /// 契约里的状态字符串：`waiting` / `logged_in` / `failed` / `closed`。
    pub fn as_str(&self) -> &'static str {
        match self {
            LoginStatus::Waiting => "waiting",
            LoginStatus::LoggedIn => "logged_in",
            LoginStatus::Failed(_) => "failed",
            LoginStatus::Closed => "closed",
        }
    }

    /// 失败原因（仅 `Failed` 有值）。
    pub fn failed_reason(&self) -> Option<&str> {
        match self {
            LoginStatus::Failed(reason) => Some(reason),
            _ => None,
        }
    }
}

/// 一个登录会话的快照（`poll` 返回副本，调用方改不到内部状态）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginSession {
    /// 会话 id（`login_start` 返回给前端，`login_poll` / `login_cancel` 都按它找会话）
    pub id: String,
    /// 平台名（归一化为大写，如 `QUARK`）
    pub platform: String,
    /// 当前状态
    pub status: LoginStatus,
    /// 已抓到的 Cookie（仅 `LoggedIn` 非空）
    pub cookie: String,
}

/// 登录会话中心。可 Clone（内部共享同一张会话表），适合放进 Tauri `State`。
///
/// 说明：会话表不主动清理已结束的会话（一次运行内的登录次数很少，保留让前端可重复轮询到终态）。
/// 同一平台允许同时开多个会话（不同 `session_id` 互不影响），单窗口限制由 Tauri 壳自己决定。
#[derive(Clone, Default)]
pub struct LoginHub {
    sessions: Arc<Mutex<HashMap<String, LoginSession>>>,
}

impl LoginHub {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 建一个等待中的登录会话，返回 `session_id`（前端凭它轮询）。
    pub fn start(&self, platform: &str) -> String {
        let platform = normalize_platform(platform);
        let id = new_session_id(&platform);
        let session = LoginSession {
            id: id.clone(),
            platform,
            status: LoginStatus::Waiting,
            cookie: String::new(),
        };
        self.lock().insert(id.clone(), session);
        id
    }

    /// 轮询会话；未知 `session_id` 返回 `None`（前端可据此提示会话已失效）。
    pub fn poll(&self, session_id: &str) -> Option<LoginSession> {
        self.lock().get(session_id).cloned()
    }

    /// 登录窗口抓到 Cookie 后调用：置为 `LoggedIn` 并保存 Cookie。
    ///
    /// 只有仍在 `Waiting` 的会话会被采纳；对已结束会话的迟到回调直接忽略（不覆盖已有结果）。
    /// Cookie 会去首尾空白；空 Cookie 视为失败（防止把空串当登录成功写进账号库）。
    pub fn complete(&self, session_id: &str, cookie: String) {
        let cookie = cookie.trim().to_string();
        let mut sessions = self.lock();
        let Some(session) = sessions.get_mut(session_id) else {
            return;
        };
        if !session.status.is_waiting() {
            return;
        }
        if cookie.is_empty() {
            session.cookie.clear();
            session.status = LoginStatus::Failed("登录凭据为空".to_string());
            return;
        }
        session.cookie = cookie;
        session.status = LoginStatus::LoggedIn;
    }

    /// 登录窗口提取失败（没装浏览器、端口被占、抓不到凭证等）时调用。
    ///
    /// 只对 `Waiting` 会话生效；`reason` 为空时兜底为「登录失败」。
    pub fn fail(&self, session_id: &str, reason: String) {
        let mut sessions = self.lock();
        let Some(session) = sessions.get_mut(session_id) else {
            return;
        };
        if !session.status.is_waiting() {
            return;
        }
        let reason = reason.trim();
        session.cookie.clear();
        session.status = LoginStatus::Failed(if reason.is_empty() {
            "登录失败".to_string()
        } else {
            reason.to_string()
        });
    }

    /// 用户取消 / 关闭登录窗口时调用：等待中的会话置为 `Closed`。
    ///
    /// 已出结果（`LoggedIn` 等）的会话保持原状态，避免前端关窗动作把成功结果冲掉。
    /// 取当前仍在等待的会话 id（顶栏「已完成登录」用）。
    pub fn waiting_session_id(&self) -> Option<String> {
        let sessions = self.lock();
        sessions
            .values()
            .find(|s| s.status.is_waiting())
            .map(|s| s.id.clone())
    }

    /// 取消所有仍在等待中的登录会话（内嵌登录视图的「取消登录」按钮用）。
    pub fn cancel_all_waiting(&self) {
        let mut sessions = self.lock();
        for session in sessions.values_mut() {
            if session.status.is_waiting() {
                session.cookie.clear();
                session.status = LoginStatus::Closed;
            }
        }
    }

    pub fn cancel(&self, session_id: &str) {
        let mut sessions = self.lock();
        if let Some(session) = sessions.get_mut(session_id) {
            if session.status.is_waiting() {
                session.cookie.clear();
                session.status = LoginStatus::Closed;
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, LoginSession>> {
        // 锁中毒时继续用内部数据（状态机本身不持有外部资源，panic 后仍可安全使用）
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 会话 id 自增序号：同一毫秒内连续 start 也不会撞 id。
static SESSION_SEQ: AtomicU64 = AtomicU64::new(0);

fn new_session_id(platform: &str) -> String {
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    format!("login-{}-{}-{seq}", platform.to_ascii_lowercase(), now_ms())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 平台名归一化：去首尾空白 + 转大写（Kotlin 用 DriveId 枚举名，全大写）。
fn normalize_platform(platform: &str) -> String {
    platform.trim().to_ascii_uppercase()
}

/// 各平台网页登录页 URL（对齐 Kotlin `Constants.LOGIN_URL` / `CloudScreen.launchWebLogin`）。
///
/// | 平台 | 来源 |
/// |---|---|
/// | QUARK | `QuarkConstants.LOGIN_URL` |
/// | UC | `UCConstants.LOGIN_URL` |
/// | BAIDU | `BaiduConstants.LOGIN_URL` |
/// | C139 | `C139Constants.LOGIN_URL` |
/// | PAN123 | `Pan123Constants.WEB_LOGIN_URL`（凭证是 localStorage 的 `authorToken`） |
/// | PAN115 | `Pan115Constants.WEB_LOGIN_URL` |
/// | XUNLEI | `XunleiWebCredential.LOGIN_URL`（凭证是 localStorage 的 `credentials_<clientId>`） |
/// | TIANYI | `CloudScreen.launchWebLogin` 内联的 189 登录页 |
///
/// 光鸭 / 蓝奏 / 蓝奏优享桌面版走账号密码登录（或公开分享无需登录），Kotlin 没有网页登录
/// 常量，这里返回 `None`，调用方应回退到手动粘贴 / 账号密码方式。
pub fn login_url(platform: &str) -> Option<&'static str> {
    match normalize_platform(platform).as_str() {
        "QUARK" => Some("https://pan.quark.cn/?fr=pc&platform=pc"),
        "UC" => Some("https://drive.uc.cn/"),
        "BAIDU" => Some("https://pan.baidu.com/"),
        "C139" => Some("https://yun.139.com/m/#/login"),
        "PAN123" => Some("https://yun.123pan.cn/"),
        "PAN115" => Some("https://115.com/"),
        "XUNLEI" => Some("https://pan.xunlei.com/"),
        "TIANYI" => Some("https://cloud.189.cn/web/login.html"),
        // —— 视频平台（Cookie 型，登录后解析带 Cookie 提升清晰度/可解析性）——
        "DOUYIN" => Some("https://www.douyin.com/"),
        "XHS" => Some("https://www.xiaohongshu.com/login"),
        "BILIBILI" => Some("https://passport.bilibili.com/login"),
        _ => None,
    }
}

/// 视频平台登录成功判定（简化：非空即算；真实有效性由解析接口兜底）。
pub fn is_video_platform(platform: &str) -> bool {
    matches!(
        normalize_platform(platform).as_str(),
        "DOUYIN" | "XHS" | "KUAISHOU" | "WEIBO" | "ACFUN" | "BILIBILI" | "PIXIV"
    )
}

/// 视频平台是否为「手动填 Cookie」型（Pixiv：网页登录必然被风控拒绝）。
pub fn is_video_manual_cookie(platform: &str) -> bool {
    normalize_platform(platform) == "PIXIV"
}

/// 视频平台登录成功判定（严格）：必须出现该平台「登录后才会下发」的会话 Cookie。
///
/// 不能只看非空——登录页/首页在未登录时也会下发一堆匿名 Cookie（buvid3/ttwid/a1 等），
/// 非空判定会在用户还没登录时就误报成功。
///
/// | 平台 | 登录标识 |
/// |---|---|
/// | BILIBILI | `SESSDATA` |
/// | DOUYIN | `sessionid` / `sid_guard` |
/// | XHS | `web_session` |
/// | PIXIV | `PHPSESSID` |
/// | KUAISHOU / WEIBO / ACFUN | 免登录平台（真值仅用于手动填 Cookie 保存） |
pub fn is_video_logged_in(platform: &str, cookie: &str) -> bool {
    if !is_video_platform(platform) || cookie.trim().is_empty() {
        return false;
    }
    match normalize_platform(platform).as_str() {
        "BILIBILI" => has_cookie_value(cookie, "SESSDATA"),
        "DOUYIN" => has_cookie_value(cookie, "sessionid") || has_cookie_value(cookie, "sid_guard"),
        "XHS" => has_cookie_value(cookie, "web_session"),
        "PIXIV" => has_cookie_value(cookie, "PHPSESSID"),
        // 免登录平台：解析不依赖登录态，手动填 Cookie 时视为有效
        "KUAISHOU" | "WEIBO" | "ACFUN" => true,
        _ => false,
    }
}

/// 从 Cookie 串判定登录成功（对齐 Kotlin 各 `isValidCookie` / BrowserLogin 的判定条件）。
///
/// 只做纯字符串判断、绝不发网络请求（BrowserLogin 的硬约束：轮询里不能做网络校验），
/// 真正的凭证有效性仍交给后续云盘接口（如 `fetchNickname`）兜底。
///
/// | 平台 | 判定条件 |
/// |---|---|
/// | QUARK / UC | 含 `__pus=` 与 `__puus=` |
/// | BAIDU | 含 `BDUSS=` |
/// | C139 | 非空 `authorization=`，或 `Os_SSo_Sid` + `RMKEY` 双字段均非空 |
/// | PAN123 | 非空（传入的是 localStorage 的 `authorToken`） |
/// | XUNLEI | 含 `access_token`（localStorage JSON）或形如 JWT |
/// | PAN115 | `UID` 与 `SEID` 均非空 |
/// | TIANYI | 含 `COOKIE_LOGIN_USER` 或 `SESSION_KEY` |
/// | GUANGYA / ILANZOU | 非空（token 型，无独立 Cookie 判定） |
/// | LANZOU | 含 `ylogin` 与 `phpdisk_info` |
/// | 其它 | `false`（未知平台不猜） |
pub fn is_logged_in_cookie(platform: &str, cookie: &str) -> bool {
    if cookie.trim().is_empty() {
        return false;
    }
    match normalize_platform(platform).as_str() {
        "QUARK" | "UC" => cookie.contains("__pus=") && cookie.contains("__puus="),
        "BAIDU" => cookie.contains("BDUSS="),
        "C139" => c139_has_login_cookie(cookie),
        "PAN123" => true, // token 型：非空即视为有凭证（BrowserLogin: c.isNotBlank()）
        "XUNLEI" => {
            let value = cookie.trim();
            value.contains("access_token") || looks_like_jwt(value)
        }
        "PAN115" => has_cookie_value(cookie, "UID") && has_cookie_value(cookie, "SEID"),
        "TIANYI" => cookie.contains("COOKIE_LOGIN_USER") || cookie.contains("SESSION_KEY"),
        "GUANGYA" | "ILANZOU" => true, // token 型：非空即视为有凭证
        "LANZOU" => cookie.contains("ylogin") && cookie.contains("phpdisk_info"),
        _ => false,
    }
}

/// token 型平台（登录凭证在 localStorage，cookie 不可靠）：需用户点「已完成登录」后抓取。
pub fn is_token_platform(platform: &str) -> bool {
    matches!(
        normalize_platform(platform).as_str(),
        "PAN123" | "GUANGYA" | "XUNLEI"
    )
}

/// C139 两种登录态路径（对齐 `C139Constants.isValidCookie`）：
/// 路径 B 非空 `authorization=`，或路径 A fast login 双字段 `Os_SSo_Sid` + `RMKEY` 都非空。
fn c139_has_login_cookie(cookie: &str) -> bool {
    let has_authorization = cookie.split(';').any(|kv| {
        let kv = kv.trim();
        kv.starts_with("authorization=") && kv.len() > "authorization=".len()
    });
    if has_authorization {
        return true;
    }
    ["Os_SSo_Sid", "RMKEY"].iter().all(|key| {
        cookie.split(';').any(|kv| {
            let kv = kv.trim();
            kv.starts_with(key) && kv.len() > key.len() + 1 && kv.as_bytes()[key.len()] == b'='
        })
    })
}

/// Cookie 串里是否存在值非空的 `name=...`（名字精确匹配，避免 `__pus` 误命中 `__puus`）。
fn has_cookie_value(cookie: &str, name: &str) -> bool {
    cookie.split(';').any(|pair| {
        let pair = pair.trim();
        match pair.split_once('=') {
            Some((key, value)) => key.trim().eq_ignore_ascii_case(name) && !value.trim().is_empty(),
            None => false,
        }
    })
}

/// 形如 `header.payload.signature` 的 JWT（迅雷手动粘贴的 access_token 常见形态）。
fn looks_like_jwt(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty())
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;

    /// 登录页 URL 映射：覆盖 Kotlin 有常量的平台，大小写不敏感，未知/无网页登录平台返回 None。
    #[test]
    fn login_url_mapping() {
        assert_eq!(
            login_url("QUARK"),
            Some("https://pan.quark.cn/?fr=pc&platform=pc")
        );
        assert_eq!(login_url("quark"), login_url("QUARK"), "平台名不区分大小写");
        assert_eq!(login_url(" UC "), Some("https://drive.uc.cn/"));
        assert_eq!(login_url("BAIDU"), Some("https://pan.baidu.com/"));
        assert_eq!(login_url("C139"), Some("https://yun.139.com/m/#/login"));
        assert_eq!(login_url("PAN123"), Some("https://yun.123pan.cn/"));
        assert_eq!(login_url("PAN115"), Some("https://115.com/"));
        assert_eq!(login_url("XUNLEI"), Some("https://pan.xunlei.com/"));
        assert_eq!(
            login_url("TIANYI"),
            Some("https://cloud.189.cn/web/login.html")
        );

        // 光鸭 / 蓝奏系没有网页登录常量（桌面版走账号密码 / 公开分享）
        assert_eq!(login_url("GUANGYA"), None);
        assert_eq!(login_url("LANZOU"), None);
        assert_eq!(login_url("ILANZOU"), None);
        assert_eq!(login_url(""), None);
        assert_eq!(login_url("未知平台"), None);
    }

    /// Cookie 判定：逐平台对齐 Kotlin Constants 的 isValidCookie（含反例）。
    #[test]
    fn cookie_validation_matches_constants() {
        // 夸克 / UC：__pus + __puus 双字段
        assert!(is_logged_in_cookie("QUARK", "__pus=a; __puus=b"));
        assert!(is_logged_in_cookie("uc", "__pus=a; __puus=b"));
        assert!(!is_logged_in_cookie("QUARK", "__pus=a"));
        assert!(!is_logged_in_cookie("UC", "__puus=b"));

        // 百度：BDUSS
        assert!(is_logged_in_cookie(
            "BAIDU",
            "BAIDUID=x; BDUSS=abc; STOKEN=y"
        ));
        assert!(!is_logged_in_cookie("BAIDU", "BAIDUID=x"));

        // 139：路径 B（authorization）或路径 A（Os_SSo_Sid + RMKEY 均非空）
        assert!(is_logged_in_cookie("C139", "authorization=Basic cGM6"));
        assert!(is_logged_in_cookie("C139", "Os_SSo_Sid=s; RMKEY=r"));
        assert!(!is_logged_in_cookie("C139", "Os_SSo_Sid=s"));
        assert!(!is_logged_in_cookie("C139", "Os_SSo_Sid=; RMKEY=r"));

        // 123：token 型，非空即可
        assert!(is_logged_in_cookie("PAN123", "eyJhbGciOiJIUzI1NiJ9.x.y"));

        // 115：UID + SEID 都必须有值
        assert!(is_logged_in_cookie(
            "PAN115",
            "UID=103616022_A1_1; SEID=abc; CID=c"
        ));
        assert!(!is_logged_in_cookie("PAN115", "UID=1"));

        // 迅雷：localStorage JSON 或 JWT
        assert!(is_logged_in_cookie(
            "XUNLEI",
            r#"{"access_token":"a","refresh_token":"r"}"#
        ));
        assert!(is_logged_in_cookie("XUNLEI", "a.b.c"));
        assert!(!is_logged_in_cookie("XUNLEI", "deviceid=xxx"));

        // 天翼：COOKIE_LOGIN_USER / SESSION_KEY
        assert!(is_logged_in_cookie("TIANYI", "COOKIE_LOGIN_USER=u"));
        assert!(is_logged_in_cookie("TIANYI", "SESSION_KEY=s"));
        assert!(!is_logged_in_cookie("TIANYI", "other=1"));

        // 蓝奏：ylogin + phpdisk_info
        assert!(is_logged_in_cookie("LANZOU", "ylogin=1; phpdisk_info=x"));
        assert!(!is_logged_in_cookie("LANZOU", "ylogin=1"));

        // token 型 / 空值 / 未知平台
        assert!(is_logged_in_cookie("GUANGYA", "access_token=abc"));
        assert!(is_logged_in_cookie("ILANZOU", "appToken=abc"));
        assert!(!is_logged_in_cookie("QUARK", ""));
        assert!(!is_logged_in_cookie("QUARK", "   "));
        assert!(!is_logged_in_cookie("UNKNOWN", "__pus=a; __puus=b"));
    }

    /// 会话全流程：start → poll(waiting) → complete(logged_in) → 结果不可被迟到回调覆盖；
    /// 另覆盖 fail / cancel / 空 Cookie / 未知会话。
    #[test]
    fn hub_lifecycle() {
        let hub = LoginHub::new();
        let sid = hub.start("quark");
        let waiting = hub.poll(&sid).unwrap();
        assert_eq!(waiting.id, sid);
        assert_eq!(waiting.platform, "QUARK", "平台名归一化为大写");
        assert_eq!(waiting.status, LoginStatus::Waiting);
        assert!(waiting.cookie.is_empty());

        // 抓到 Cookie → 登录成功，Cookie 去首尾空白
        hub.complete(&sid, "  __pus=a; __puus=b  ".to_string());
        let done = hub.poll(&sid).unwrap();
        assert_eq!(done.status, LoginStatus::LoggedIn);
        assert_eq!(done.cookie, "__pus=a; __puus=b");

        // 已成功的结果不被迟到的 fail / cancel 覆盖
        hub.fail(&sid, "迟到的失败".to_string());
        hub.cancel(&sid);
        assert_eq!(hub.poll(&sid).unwrap().status, LoginStatus::LoggedIn);

        // 失败：原因去空白；空原因兜底「登录失败」
        let failed = hub.start("BAIDU");
        hub.fail(&failed, "  无法连接调试端口  ".to_string());
        assert_eq!(
            hub.poll(&failed).unwrap().status,
            LoginStatus::Failed("无法连接调试端口".to_string())
        );
        let failed_empty = hub.start("UC");
        hub.fail(&failed_empty, "   ".to_string());
        assert_eq!(
            hub.poll(&failed_empty).unwrap().status,
            LoginStatus::Failed("登录失败".to_string())
        );

        // 取消等待中的会话 → Closed，且清空 Cookie
        let canceled = hub.start("C139");
        hub.cancel(&canceled);
        let closed = hub.poll(&canceled).unwrap();
        assert_eq!(closed.status, LoginStatus::Closed);
        assert!(closed.cookie.is_empty());

        // complete 空 Cookie 视为失败（避免把空串当凭证写进账号库）
        let empty = hub.start("PAN123");
        hub.complete(&empty, "   ".to_string());
        assert!(matches!(
            hub.poll(&empty).unwrap().status,
            LoginStatus::Failed(_)
        ));

        // 未知会话：poll 返回 None，complete/fail/cancel 均不 panic、也不凭空建会话
        assert!(hub.poll("login-unknown").is_none());
        hub.complete("login-unknown", "x".to_string());
        hub.fail("login-unknown", "x".to_string());
        hub.cancel("login-unknown");
        assert!(hub.poll("login-unknown").is_none());
    }

    /// 并发/连续 start 的会话 id 唯一；不同会话状态互不影响。
    #[test]
    fn session_ids_unique_and_independent() {
        let hub = LoginHub::new();
        let a = hub.start("QUARK");
        let b = hub.start("QUARK");
        assert_ne!(a, b);
        assert!(a.starts_with("login-quark-"));

        hub.complete(&a, "__pus=1; __puus=2".to_string());
        assert_eq!(hub.poll(&a).unwrap().status, LoginStatus::LoggedIn);
        assert_eq!(
            hub.poll(&b).unwrap().status,
            LoginStatus::Waiting,
            "另一个会话不受影响"
        );
    }

    /// 状态字符串与契约对齐（waiting / logged_in / failed / closed），兼验 serde 命名。
    #[test]
    fn status_strings_match_contract() {
        assert_eq!(LoginStatus::Waiting.as_str(), "waiting");
        assert_eq!(LoginStatus::LoggedIn.as_str(), "logged_in");
        assert_eq!(LoginStatus::Failed("x".to_string()).as_str(), "failed");
        assert_eq!(LoginStatus::Closed.as_str(), "closed");

        assert_eq!(
            LoginStatus::Failed("x".to_string()).failed_reason(),
            Some("x")
        );
        assert_eq!(LoginStatus::Waiting.failed_reason(), None);
        assert!(LoginStatus::Waiting.is_waiting());
        assert!(!LoginStatus::Waiting.is_terminal());
        assert!(LoginStatus::Closed.is_terminal());
        assert_eq!(
            serde_json::to_string(&LoginStatus::LoggedIn).unwrap(),
            "\"logged_in\""
        );
    }
}
