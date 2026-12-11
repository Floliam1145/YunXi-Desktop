//! 网盘账号存储：多平台账号 + 每平台活跃账号，持久化到 `%LOCALAPPDATA%/yunx-rs/`。
//!
//! 对应 Kotlin 版 `desktop/.../app/DriveAccounts.kt`（`DriveAccountStore`）：
//! - `accounts.json`：JSON 数组，字段名 camelCase（`accessToken` / `updatedAt`），与 Kotlin 版同构；
//! - `accounts_active.json`：`{"平台": "账号 id"}` 对象，记录每平台当前选中的账号。
//!
//! 与 Kotlin 版的差异（本模块有意简化）：
//! 1. 每平台只保留一条账号（`set` 按 platform 覆盖），不再有 Kotlin 的 `QUARK#2` 多账号；
//! 2. `Account` 只保留契约要求的 6 个字段，Kotlin 的 refreshToken / deviceId / captchaToken
//!    在读取旧文件时忽略、写回时丢弃；
//! 3. `set` 之后该账号立即成为平台活跃账号（等价于 Kotlin `DriveLogin.saveNew` 的
//!    `store.set()` + `store.setActive()` 两步），保证 `to_cookie` 马上能拿到新 Cookie。
//!
//! 线程安全：内部 `Arc<Mutex<..>>`，可跨 command/线程共享，`AccountStore` 可廉价 Clone。

use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// 一条网盘账号记录（契约 `Account`）。
///
/// 序列化字段名与 Kotlin `DriveAccount` 一致：`id / platform / nickname / cookie /
/// accessToken / updatedAt`；读取旧文件时多出来的字段（refreshToken、deviceId 等）会被忽略。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Account {
    /// 账号 id（Kotlin 首次登录用平台名，如 `QUARK`）
    pub id: String,
    /// 平台名（大写枚举名，如 `QUARK` / `UC` / `BAIDU` / `PAN115`；匹配时不区分大小写）
    pub platform: String,
    /// 昵称（登录时由各网盘接口返回，取不到时用「xx用户」兜底）
    pub nickname: String,
    /// 网页 Cookie（Cookie 型平台的登录态）
    pub cookie: String,
    /// access_token（JWT/token 型平台：123、迅雷、光鸭、天翼等）
    pub access_token: String,
    /// 最后更新时间（Unix 毫秒时间戳）
    pub updated_at: u64,
}

impl Account {
    /// 凭证是否可用（Cookie 或 access_token 至少一项非空）——对齐 Kotlin `DriveAccount.isLoggedIn`。
    pub fn is_logged_in(&self) -> bool {
        !self.cookie.trim().is_empty() || !self.access_token.trim().is_empty()
    }
}

/// 内存态（全部在锁内访问）：账号列表 + 平台 → 活跃账号 id。
struct Inner {
    /// 每平台最多一条，`platform` 已归一化为大写。
    accounts: Vec<Account>,
    /// 平台（大写）→ 账号 id。
    active: BTreeMap<String, String>,
}

/// 账号仓库：线程安全、可 Clone（内部共享同一份数据）。
#[derive(Clone)]
pub struct AccountStore {
    inner: Arc<Mutex<Inner>>,
    accounts_path: PathBuf,
    active_path: PathBuf,
}

impl Default for AccountStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AccountStore {
    /// 使用默认数据目录（`%LOCALAPPDATA%/yunx-rs/`）构造；文件不存在或损坏时视为空仓库。
    pub fn new() -> Self {
        let dir = data_dir();
        Self::from_paths(dir.join("accounts.json"), dir.join("accounts_active.json"))
    }

    /// 指定 json 文件构造（单测 / 自定义数据目录用）。
    pub fn from_paths(accounts_path: PathBuf, active_path: PathBuf) -> Self {
        let (accounts, active) = load(&accounts_path, &active_path);
        Self {
            inner: Arc::new(Mutex::new(Inner { accounts, active })),
            accounts_path,
            active_path,
        }
    }

    /// 某平台的全部账号（对齐 Kotlin `accountsOf`：按 `updatedAt` 降序）。
    ///
    /// 本实现每平台单账号，通常返回 0 或 1 条；`platform` 不区分大小写。
    pub fn list(&self, platform: &str) -> Vec<Account> {
        let key = normalize_platform(platform);
        if key.is_empty() {
            return Vec::new();
        }
        let inner = self.lock();
        let mut out: Vec<Account> = inner
            .accounts
            .iter()
            .filter(|a| a.platform == key)
            .cloned()
            .collect();
        out.sort_by_key(|a| Reverse(a.updated_at));
        out
    }

    /// 某平台当前活跃账号：优先 `accounts_active.json` 里记录的 id，其次该平台最新一条。
    /// 对齐 Kotlin `DriveAccountStore.active`（活跃账号被删后回退到平台第一条）。
    pub fn active(&self, platform: &str) -> Option<Account> {
        let key = normalize_platform(platform);
        if key.is_empty() {
            return None;
        }
        let inner = self.lock();
        let mut candidates: Vec<&Account> = inner
            .accounts
            .iter()
            .filter(|a| a.platform == key)
            .collect();
        if candidates.is_empty() {
            return None;
        }
        if let Some(id) = inner.active.get(&key) {
            if let Some(found) = candidates.iter().find(|a| &a.id == id) {
                return Some((*found).clone());
            }
        }
        // 活跃指针缺失 / 陈旧：回退到该平台最新一条
        candidates.sort_by_key(|a| Reverse(a.updated_at));
        candidates.first().map(|a| (*a).clone())
    }

    /// 保存账号（多账号模型）：同一平台下**按昵称去重**——
    /// 昵称相同视为同一账号，更新其凭证与 `updated_at`（保留原 id，不会重复）；
    /// 昵称不同则新增为另一个账号。保存后自动设为该平台活跃账号。
    pub fn set(&self, account: Account) {
        let platform = normalize_platform(&account.platform);
        if platform.is_empty() {
            return;
        }
        let mut account = account;
        account.platform = platform.clone();
        if account.id.trim().is_empty() {
            account.id = platform.clone();
        }
        account.updated_at = now_ms();
        let nickname_key = account.nickname.trim().to_string();

        let mut inner = self.lock();
        // 同平台 + 同昵称 → 视为同一账号：更新凭证、保留 id
        let mut matched_id: Option<String> = None;
        for existing in inner.accounts.iter_mut() {
            if existing.platform == platform && existing.nickname.trim() == nickname_key {
                account.id = existing.id.clone();
                existing.cookie = account.cookie.clone();
                existing.access_token = account.access_token.clone();
                existing.updated_at = account.updated_at;
                matched_id = Some(existing.id.clone());
                break;
            }
        }
        if matched_id.is_none() {
            // 昵称为空时兜底用平台名（防止空键导致每条都新增）
            if account.nickname.trim().is_empty() {
                account.nickname = platform.clone();
            }
            // 新增账号：id 若与同平台已有账号冲突，改用「平台#昵称」保证唯一，
            // 否则活跃指针会指向错误的账号（同名 id 无法区分）。
            let id_taken = inner
                .accounts
                .iter()
                .any(|a| a.platform == platform && a.id == account.id);
            if id_taken {
                account.id = format!("{}#{}", platform, account.nickname.trim());
            }
            inner.accounts.push(account.clone());
            matched_id = Some(account.id.clone());
        }
        if let Some(id) = matched_id {
            inner.active.insert(platform, id);
        }
        persist_accounts(&self.accounts_path, &inner.accounts);
        persist_active(&self.active_path, &inner.active);
    }

    /// 删除某平台账号：`account_id` 为空时删除该平台全部账号；
    /// 否则只删指定 id（若删的是活跃账号，活跃指针回退到同平台其它账号）。
    pub fn remove(&self, platform: &str, account_id: Option<&str>) {
        let key = normalize_platform(platform);
        if key.is_empty() {
            return;
        }
        let mut inner = self.lock();
        match account_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => {
                inner.accounts.retain(|a| !(a.platform == key && a.id == id));
                if inner.active.get(&key).map(|s| s == id).unwrap_or(false) {
                    // 活跃指针失效：回退到同平台最新一条
                    let fallback = inner
                        .accounts
                        .iter()
                        .filter(|a| a.platform == key)
                        .max_by_key(|a| a.updated_at)
                        .map(|a| a.id.clone());
                    match fallback {
                        Some(fid) => {
                            inner.active.insert(key, fid);
                        }
                        None => {
                            inner.active.remove(&key);
                        }
                    }
                }
            }
            None => {
                inner.accounts.retain(|a| a.platform != key);
                inner.active.remove(&key);
            }
        }
        persist_accounts(&self.accounts_path, &inner.accounts);
        persist_active(&self.active_path, &inner.active);
    }

    /// 切换某平台的活跃账号（按账号 id）。id 不存在 / 不属于该平台时忽略。
    pub fn set_active(&self, platform: &str, id: &str) {
        let key = normalize_platform(platform);
        let id = id.trim();
        if key.is_empty() || id.is_empty() {
            return;
        }
        let mut inner = self.lock();
        if !inner
            .accounts
            .iter()
            .any(|a| a.platform == key && a.id == id)
        {
            return;
        }
        inner.active.insert(key, id.to_string());
        persist_active(&self.active_path, &inner.active);
    }

    /// 活跃账号的 Cookie（无账号 / 账号无 Cookie 时返回空串）。
    ///
    /// token 型平台（123 / 迅雷等）的凭证在 `access_token` 上，需要 token 的调用方
    /// 应改用 [`AccountStore::active`] 取 `access_token`，不要依赖本方法。
    pub fn to_cookie(&self, platform: &str) -> String {
        self.active(platform).map(|a| a.cookie).unwrap_or_default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // 锁中毒（持锁线程 panic）时继续用内部数据，不让一次 panic 拖垮整个账号模块
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

// ---------------------------------------------------------------- 内部工具

/// 平台名归一化：去首尾空白 + 转大写（Kotlin 用 DriveId 枚举名，全大写）。
fn normalize_platform(platform: &str) -> String {
    platform.trim().to_ascii_uppercase()
}

/// 应用自己的数据目录：`%LOCALAPPDATA%\yunx-rs`（与 aria2/gopeed/settings 模块一致）。
fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yunx-rs")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 读取两个文件并归一化：平台名大写、每平台保留 `updatedAt` 最新一条、清掉陈旧活跃指针。
fn load(accounts_path: &Path, active_path: &Path) -> (Vec<Account>, BTreeMap<String, String>) {
    let raw: Vec<Account> = std::fs::read_to_string(accounts_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();

    // 多账号：全量保留；同平台同昵称视为同一账号，只留最新一条（去重）
    let mut dedup: BTreeMap<(String, String), Account> = BTreeMap::new();
    for mut account in raw {
        let platform = normalize_platform(&account.platform);
        if platform.is_empty() || account.id.trim().is_empty() {
            continue; // 坏记录直接跳过（对齐 Kotlin load：id 为空则丢弃）
        }
        account.platform = platform.clone();
        let key = (platform.clone(), account.nickname.trim().to_string());
        match dedup.get(&key) {
            Some(existing) if existing.updated_at > account.updated_at => {}
            _ => {
                dedup.insert(key, account);
            }
        }
    }
    let accounts: Vec<Account> = dedup.into_values().collect();

    // 活跃表：键统一大写；值只保留仍然存在的账号 id（陈旧指针交给 active() 兜底前先清掉）
    let mut active: BTreeMap<String, String> = BTreeMap::new();
    if let Ok(text) = std::fs::read_to_string(active_path) {
        if let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(&text) {
            for (platform, id) in map {
                let platform = normalize_platform(&platform);
                let id = id.trim();
                if platform.is_empty() || id.is_empty() {
                    continue;
                }
                if accounts
                    .iter()
                    .any(|a| a.platform == platform && a.id == id)
                {
                    active.insert(platform, id.to_string());
                }
            }
        }
    }
    (accounts, active)
}

fn persist_accounts(path: &Path, accounts: &[Account]) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(accounts) {
        let _ = std::fs::write(path, text);
    }
}

fn persist_active(path: &Path, active: &BTreeMap<String, String>) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(active) {
        let _ = std::fs::write(path, text);
    }
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    /// 每个用例一个独立临时目录，避免并行跑测试时互相踩文件。
    fn temp_store() -> (AccountStore, PathBuf) {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "yunx-rs-accounts-test-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store =
            AccountStore::from_paths(dir.join("accounts.json"), dir.join("accounts_active.json"));
        (store, dir)
    }

    fn account(platform: &str, nickname: &str, cookie: &str) -> Account {
        Account {
            platform: platform.to_string(),
            nickname: nickname.to_string(),
            cookie: cookie.to_string(),
            ..Default::default()
        }
    }

    /// 保存 → 列表 / 活跃 / to_cookie 立即可读；平台名大小写不敏感。
    #[test]
    fn set_then_read_back() {
        let (store, dir) = temp_store();
        assert!(store.list("QUARK").is_empty());
        assert_eq!(store.to_cookie("QUARK"), "");

        store.set(account("quark", "夸克用户", "__pus=a; __puus=b"));

        let list = store.list("Quark");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "QUARK", "id 为空时用平台名兜底");
        assert_eq!(list[0].platform, "QUARK", "平台名归一化为大写");
        assert_eq!(list[0].nickname, "夸克用户");
        assert!(list[0].updated_at > 0);
        assert!(list[0].is_logged_in());

        assert_eq!(store.to_cookie("QUARK"), "__pus=a; __puus=b");
        assert_eq!(store.active("QUARK").unwrap().cookie, "__pus=a; __puus=b");
        assert_eq!(store.to_cookie("UC"), "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 覆盖保存：同平台第二次保存替换第一条，字段/JSON 都是 camelCase，重新打开可读回。
    #[test]
    fn set_dedupes_by_nickname_and_persists() {
        let (store, dir) = temp_store();
        store.set(account("BAIDU", "旧昵称", "BDUSS=old"));
        store.set(account("BAIDU", "新昵称", "BDUSS=new"));
        store.set(account("UC", "UC用户", "__pus=1; __puus=2"));

        // 多账号：不同昵称视为不同账号 → BAIDU 应有两条
        let baidu = store.list("BAIDU");
        assert_eq!(baidu.len(), 2, "不同昵称应视为不同账号");
        assert!(baidu.iter().any(|a| a.nickname == "新昵称" && a.cookie == "BDUSS=new"));
        // 活跃账号是最后保存的
        assert_eq!(store.to_cookie("BAIDU"), "BDUSS=new");
        assert_eq!(store.list("UC").len(), 1, "其它平台不受影响");

        // 文件结构对齐 Kotlin：JSON 数组 + camelCase 字段
        let text = std::fs::read_to_string(dir.join("accounts.json")).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(json.is_array());
        let first = json[0].as_object().unwrap();
        assert!(first.contains_key("accessToken"));
        assert!(first.contains_key("updatedAt"));
        assert_eq!(first["platform"], "BAIDU");

        // 重新打开：内存与文件一致
        let reopened =
            AccountStore::from_paths(dir.join("accounts.json"), dir.join("accounts_active.json"));
        assert_eq!(reopened.to_cookie("BAIDU"), "BDUSS=new");
        assert_eq!(reopened.list("BAIDU")[0].nickname, "新昵称");
        assert_eq!(reopened.to_cookie("UC"), "__pus=1; __puus=2");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 活跃账号：陈旧指针回退到平台第一条；set_active 合法/非法 id；remove 清空账号与活跃指针。
    #[test]
    fn active_switch_remove_and_stale_pointer() {
        let (_store, dir) = temp_store();
        // 手工写一份 Kotlin 风格数据：活跃指针指向的 id 已不存在
        std::fs::write(
            dir.join("accounts.json"),
            r#"[{"id":"QUARK","platform":"QUARK","nickname":"夸克用户","cookie":"__pus=a; __puus=b","accessToken":"","updatedAt":100}]"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("accounts_active.json"),
            r#"{"QUARK":"已删除的账号"}"#,
        )
        .unwrap();

        let store =
            AccountStore::from_paths(dir.join("accounts.json"), dir.join("accounts_active.json"));
        // 指针陈旧 → 回退到该平台第一条
        assert_eq!(store.active("QUARK").unwrap().id, "QUARK");
        assert_eq!(store.to_cookie("QUARK"), "__pus=a; __puus=b");

        // 非法 id 不改变活跃账号
        store.set_active("QUARK", "不存在");
        assert_eq!(store.active("QUARK").unwrap().id, "QUARK");
        assert_eq!(store.to_cookie("QUARK"), "__pus=a; __puus=b");

        // 合法 id 写入 accounts_active.json
        store.set_active("QUARK", "QUARK");
        let active_text = std::fs::read_to_string(dir.join("accounts_active.json")).unwrap();
        let active_json: serde_json::Value = serde_json::from_str(&active_text).unwrap();
        assert_eq!(active_json["QUARK"], "QUARK");

        // 删除平台账号 → 列表/活跃/Cookie 全空
        store.remove("QUARK", None);
        assert!(store.list("QUARK").is_empty());
        assert!(store.active("QUARK").is_none());
        assert_eq!(store.to_cookie("QUARK"), "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 读取 Kotlin 版旧文件：忽略多余字段、同平台多条只留最新、坏记录跳过。
    #[test]
    fn loads_kotlin_style_file() {
        let (_store, dir) = temp_store();
        std::fs::write(
            dir.join("accounts.json"),
            r#"[
                {"id":"QUARK","platform":"QUARK","nickname":"旧号","cookie":"old","accessToken":"","refreshToken":"r1","deviceId":"d1","captchaToken":"c1","updatedAt":100},
                {"id":"QUARK#2","platform":"QUARK","nickname":"新号","cookie":"new","updatedAt":200},
                {"id":"UC","platform":"UC","nickname":"UC用户","cookie":"uc-cookie","updatedAt":150},
                {"id":"","platform":"C139","nickname":"无 id","cookie":"x","updatedAt":300}
            ]"#,
        )
        .unwrap();
        std::fs::write(dir.join("accounts_active.json"), r#"{"QUARK":"QUARK#2"}"#).unwrap();

        let store =
            AccountStore::from_paths(dir.join("accounts.json"), dir.join("accounts_active.json"));

        let quark = store.list("QUARK");
        assert_eq!(quark.len(), 2, "多账号：同平台不同昵称全部保留");
        let active = store.to_cookie("QUARK");
        assert_eq!(active, "new", "活跃指针指向 QUARK#2");
        assert!(store.active("QUARK").map(|a| a.id == "QUARK#2").unwrap_or(false));

        assert_eq!(store.list("UC").len(), 1);
        assert_eq!(store.to_cookie("UC"), "uc-cookie");
        assert!(store.list("C139").is_empty(), "id 为空的坏记录被跳过");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
