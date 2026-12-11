//! 云盘（个人网盘）浏览与管理：平台注册表 + 列目录 + 取直链 + 删除 / 重命名。
//!
//! 对齐 Kotlin `CloudDriveController`（个人盘浏览 / 逐文件取链）与 `CloudScreen` 所需的数据，
//! 把 `quark` / `pan_uc` / `pan_baidu` / `pan_c139` / `pan_guangya` / `pan_lanzou` /
//! `pan_115` / `pan_123` / `pan_189` / `pan_xunlei` 各模块的个人盘能力收敛成一组统一函数。
//!
//! 与 Kotlin 版一样，本模块**只负责网络请求与平台差异**：面包屑、筛选 / 排序、递归文件夹
//! 下载、下载任务入队都在调用方（Tauri 命令层 / 前端）完成；递归下载 = 反复
//! [`list_dir`] + [`download_link`] 即可（对齐 Kotlin `collectFolderFiles`）。
//!
//! # 目录 token 约定
//!
//! - 根目录：调用方统一传 `"0"` 即可（[`list_dir`] 内部会归一成各平台真正的根）；
//! - 子目录：把上一次 [`list_dir`] 返回项的 `fid` 原样传回；
//! - 平台差异：
//!   - 夸克 / UC / 115 / 123 / 蓝奏 / 迅雷：目录 id（根 `"0"`）；
//!   - 百度：目录用**绝对路径**（如 `/电影/2024`，根 `/`）；列表返回的目录项
//!     `fid` 已经是绝对路径，文件项 `fid` 才是 `fs_id`（下载 / 删除用）；
//!   - 天翼139：`fileId`（根 `/`）；
//!   - 光鸭：`fileId`（根 `""`，模块内部不归一，故在此转换）；
//!   - 天翼189：个人盘目录浏览尚未移植（`pan_189::list_my_files` 直接报不支持）。
//!
//! # 凭据（`cookie` 参数）语义
//!
//! 参数名沿用契约的 `cookie`，但各平台实际要的东西不同，调用方按账号层原样传入：
//! - 夸克 / UC / 百度 / 蓝奏 / 115：网页 Cookie（115 至少要带 `UID=...`）；
//! - 天翼139：Cookie 里要含 `authorization=Basic ...`（模块自行提取）；
//! - 123 / 光鸭 / 迅雷 / 天翼189：登录后的 access token（迅雷也接受
//!   `access_token=...; device_id=...` 形式，见 `pan_xunlei` 模块头注释）。
//!
//! # 已知简化（与 Kotlin 版的差异）
//!
//! - [`download_link`] 只返回 URL，**不返回下载所需请求头**（Kotlin 版各平台都会附带
//!   Cookie / UA / Referer；115 还需要取链响应里下发的 CDN Cookie）。下载任务层需自行补齐，
//!   否则部分平台（尤其 115）下载会 403。
//! - 115 / 123 的 `personal_download_link` 需要列表阶段缓存的 pickcode / 文件元数据，
//!   本模块依赖调用方「先列目录、再取链」；跨进程拿旧 fid 直接取链时 115 会失败。
//! - 重命名：各网盘模块都尚未移植 rename 接口，[`rename`] 统一返回不支持。
//! - 天翼189 只保留了取直链能力，目录浏览 / 删除均不支持；删除按接口约定返回「该网盘暂不支持」。
//! - 登录态（[`list_platforms`]）只按「凭据非空」判断，真正的有效性由各接口的
//!   401 / 未登录错误体现（对齐 Kotlin `isLoggedIn()` 的简化版）。

use anyhow::{bail, Result};
use serde::Serialize;

/// 平台注册表：(id, 显示名)。id 与 `pan.rs` 的 `PanKind` 对应，顺序即前端展示顺序。
///
/// 天翼在 Kotlin 版拆成 TIANYI（189）与 C139（139）两个平台，这里对应 `pan189` / `c139`；
/// Kotlin 的优享蓝奏（ILANZOU）在 Rust 侧未单独移植，不在注册表内。
const REGISTRY: [(&str, &str); 10] = [
    ("quark", "夸克"),
    ("uc", "UC"),
    ("baidu", "百度"),
    ("c139", "天翼139"),
    ("guangya", "光鸭"),
    ("lanzou", "蓝奏"),
    ("pan115", "115"),
    ("pan123", "123"),
    ("pan189", "天翼189"),
    ("xunlei", "迅雷"),
];

/// 个人盘文件 / 目录项（字段与契约 `PanFile` 对齐，前端列表可直接渲染）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloudFile {
    /// 文件 / 目录标识：目录项可直接作为下一次 [`list_dir`] 的 `dir_token`
    /// （百度例外：目录项这里存的是绝对路径）。
    pub fid: String,
    /// 文件 / 目录名。
    pub name: String,
    /// 字节数（目录为 0）。
    pub size: u64,
    /// 是否目录。
    pub dir: bool,
}

/// 平台显示名：给 command 层拼 `cloud_platforms` 的 `label` 字段用（未知平台返回 None）。
pub fn label_of(platform: &str) -> Option<&'static str> {
    let platform = normalize_platform(platform);
    REGISTRY
        .iter()
        .find(|(id, _)| *id == platform)
        .map(|(_, label)| *label)
}

/// 平台 id 归一化：trim + 小写（兼容 Kotlin DriveId 的大写写法，如 `QUARK`）。
fn normalize_platform(platform: &str) -> String {
    platform.trim().to_ascii_lowercase()
}

/// 校验平台 id 是否在注册表内（不支持的平台在发网络请求前就报错）。
fn ensure_supported(platform: &str) -> Result<()> {
    if REGISTRY.iter().any(|(id, _)| *id == platform) {
        Ok(())
    } else {
        bail!("不支持的云盘平台：{platform}")
    }
}

/// 各平台根目录 token（[`list_dir`] 把各种「根」写法统一到这里）。
fn root_token(platform: &str) -> &'static str {
    match platform {
        // 百度 / 天翼139 的目录参数就是绝对路径，根是 "/"
        "baidu" | "c139" => "/",
        // 光鸭接口的根 parentId 是空串（模块内部不归一，必须在这里转换）
        "guangya" => "",
        // 夸克 / UC / 115 / 123 / 蓝奏 / 迅雷 / 天翼189（189 仅占位）都传 "0"
        _ => "0",
    }
}

/// 目录 token 归一化：`""` / `"0"` / `"/"` / `"root"` 都视为「该平台的根」，
/// 其余原样保留（子目录 token 由列表返回，直接透传）。
fn normalize_dir_token(platform: &str, dir_token: &str) -> String {
    let token = dir_token.trim();
    if token.is_empty() || token == "0" || token == "/" || token.eq_ignore_ascii_case("root") {
        root_token(platform).to_string()
    } else {
        token.to_string()
    }
}

/// 平台列表与登录态（契约 `cloud_platforms` 的 id / logged_in 两部分）。
///
/// `cookie_provider` 按平台 id 取该平台当前活跃账号的凭据，拿不到时返回空串。
/// 登录态判定简化为「凭据非空」：与 Kotlin `DriveAccount.isLoggedIn()` 的简化版一致，
/// 真正的失效（过期 / 被踢）由后续接口的未登录错误暴露，避免为了探活多发一轮请求。
pub async fn list_platforms(cookie_provider: &(dyn Fn(&str) -> String + Send + Sync)) -> Vec<(String, bool)> {
    REGISTRY
        .iter()
        .map(|(id, _)| ((*id).to_string(), !cookie_provider(id).trim().is_empty()))
        .collect()
}

/// 列个人盘目录。`dir_token` 语义见模块头注释：根传 `"0"`，子目录传列表项的 `fid`。
pub async fn list_dir(platform: &str, cookie: &str, dir_token: &str) -> Result<Vec<CloudFile>> {
    let platform = normalize_platform(platform);
    ensure_supported(&platform)?;
    let token = normalize_dir_token(&platform, dir_token);
    match platform.as_str() {
        "quark" => {
            let files = crate::quark::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| CloudFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        "uc" => {
            let files = crate::pan_uc::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| CloudFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        "baidu" => {
            let files = crate::pan_baidu::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| {
                    // 百度目录靠绝对路径导航（share_fid_token 即 path）；文件取链 / 删除用 fs_id
                    let fid = if f.dir && !f.share_fid_token.is_empty() {
                        f.share_fid_token
                    } else {
                        f.fid
                    };
                    CloudFile {
                        fid,
                        name: f.file_name,
                        size: f.size,
                        dir: f.dir,
                    }
                })
                .collect())
        }
        "c139" => {
            let files = crate::pan_c139::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| CloudFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        "guangya" => {
            let files = crate::pan_guangya::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| CloudFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        "lanzou" => {
            let files = crate::pan_lanzou::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| CloudFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        "pan115" => {
            let files = crate::pan_115::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| CloudFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        "pan123" => {
            let files = crate::pan_123::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| CloudFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        "pan189" => {
            // 模块目前只有分享解析与个人盘取直链；个人盘目录浏览未移植（模块直接 bail），
            // 与 Kotlin 版对 TIANYI 的处理一致：明确报错而不是返回空列表。
            let files = crate::pan_189::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| CloudFile {
                    fid: f.fid,
                    name: f.name,
                    size: f.size,
                    dir: f.isdir,
                })
                .collect())
        }
        "xunlei" => {
            let files = crate::pan_xunlei::list_my_files(cookie, &token).await?;
            Ok(files
                .into_iter()
                .map(|f| CloudFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        other => bail!("不支持的云盘平台：{other}"),
    }
}

/// 取个人盘文件直链。
///
/// 只返回 URL；下载所需请求头不在这里（见模块头「已知简化」）。115 / 123 建议紧接
/// [`list_dir`] 调用，以复用列表阶段缓存的 pickcode / 文件元数据。
pub async fn download_link(platform: &str, cookie: &str, fid: &str) -> Result<String> {
    let platform = normalize_platform(platform);
    ensure_supported(&platform)?;
    let fid = fid.trim();
    if fid.is_empty() {
        bail!("缺少文件 id");
    }
    match platform.as_str() {
        "quark" => crate::quark::personal_download_link(fid, cookie).await,
        "uc" => crate::pan_uc::personal_download_link(fid, cookie).await,
        "baidu" => crate::pan_baidu::personal_download_link(fid, cookie).await,
        "c139" => crate::pan_c139::personal_download_link(fid, cookie).await,
        "guangya" => crate::pan_guangya::personal_download_link(fid, cookie).await,
        "lanzou" => crate::pan_lanzou::personal_download_link(fid, cookie).await,
        "pan115" => crate::pan_115::personal_download_link(fid, cookie).await,
        "pan123" => crate::pan_123::personal_download_link(fid, cookie).await,
        "pan189" => crate::pan_189::personal_download_link(fid, cookie).await,
        "xunlei" => crate::pan_xunlei::personal_download_link(fid, cookie).await,
        other => bail!("不支持的云盘平台：{other}"),
    }
}

/// 删除个人盘文件 / 目录（多数平台是移入回收站）。
///
/// 只接通了各模块已实现的 `delete_file`。注意 115 的删除接口还需要父目录 `pid`，
/// 模块按「临时转存目录 / 根目录」推断；删除用户自己任意目录下的文件可能被服务端拒绝。
pub async fn delete(platform: &str, cookie: &str, fid: &str) -> Result<()> {
    let platform = normalize_platform(platform);
    ensure_supported(&platform)?;
    let fid = fid.trim();
    if fid.is_empty() {
        bail!("缺少文件 id");
    }
    match platform.as_str() {
        "quark" => crate::quark::delete_file(fid, cookie).await,
        "uc" => crate::pan_uc::delete_file(fid, cookie).await,
        "baidu" => crate::pan_baidu::delete_file(fid, cookie).await,
        "c139" => crate::pan_c139::delete_file(fid, cookie).await,
        "guangya" => crate::pan_guangya::delete_file(fid, cookie).await,
        "lanzou" => crate::pan_lanzou::delete_file(fid, cookie).await,
        "pan115" => crate::pan_115::delete_file(fid, cookie).await,
        "pan123" => crate::pan_123::delete_file(fid, cookie).await,
        "xunlei" => crate::pan_xunlei::delete_file(fid, cookie).await,
        // 天翼189 模块的 delete_file 是空实现（直接 bail），按本模块接口约定统一报不支持
        "pan189" => bail!("该网盘暂不支持"),
        other => bail!("不支持的云盘平台：{other}"),
    }
}

/// 重命名文件 / 目录。
///
/// 现有各网盘模块都还没移植 rename 接口（`pan_115` 模块头注释也明确「重命名不在这组统一
/// 接口里」），这里统一返回不支持；后续某个模块补齐 rename 后，再在对应分支接通。
pub async fn rename(platform: &str, _cookie: &str, _fid: &str, new_name: &str) -> Result<()> {
    let platform = normalize_platform(platform);
    ensure_supported(&platform)?;
    if new_name.trim().is_empty() {
        bail!("新文件名不能为空");
    }
    bail!("该网盘暂不支持重命名")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_registry_matches_expected_ids() {
        let ids: Vec<&str> = REGISTRY.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            ids,
            vec![
                "quark", "uc", "baidu", "c139", "guangya", "lanzou", "pan115", "pan123", "pan189",
                "xunlei"
            ]
        );
        // id 全小写、唯一；每个平台都有非空中文显示名
        let mut seen = std::collections::HashSet::new();
        for (id, label) in REGISTRY {
            assert_eq!(id.to_ascii_lowercase(), id, "平台 id 必须小写：{id}");
            assert!(seen.insert(id), "平台 id 重复：{id}");
            assert!(!label.trim().is_empty(), "平台 {id} 缺少显示名");
            assert_eq!(label_of(id), Some(label));
        }
        assert_eq!(label_of("QUARK"), Some("夸克")); // 兼容 Kotlin 的大写 id
        assert_eq!(label_of("github"), None);
    }

    #[test]
    fn dir_token_normalizes_to_platform_root() {
        // 根目录的多种写法都归一：前端统一传 "0" 也能被各平台接受
        for platform in [
            "quark", "uc", "lanzou", "pan115", "pan123", "xunlei", "pan189",
        ] {
            assert_eq!(normalize_dir_token(platform, ""), "0");
            assert_eq!(normalize_dir_token(platform, " 0 "), "0");
            assert_eq!(normalize_dir_token(platform, "/"), "0");
            assert_eq!(normalize_dir_token(platform, "ROOT"), "0");
        }
        assert_eq!(normalize_dir_token("baidu", ""), "/");
        assert_eq!(normalize_dir_token("baidu", "0"), "/");
        assert_eq!(normalize_dir_token("baidu", "/"), "/");
        assert_eq!(normalize_dir_token("c139", "0"), "/");
        assert_eq!(normalize_dir_token("guangya", "0"), "");
        assert_eq!(normalize_dir_token("guangya", ""), "");
        // 子目录 token 原样透传（只去掉首尾空白）
        assert_eq!(normalize_dir_token("quark", " f_abc123 "), "f_abc123");
        assert_eq!(normalize_dir_token("baidu", "/电影/2024"), "/电影/2024");
        assert_eq!(normalize_dir_token("c139", "file-9"), "file-9");
        assert_eq!(normalize_dir_token("lanzou", "d:83421"), "d:83421");
        assert_eq!(normalize_dir_token("pan123", "1720000001"), "1720000001");
    }

    #[tokio::test]
    async fn list_platforms_reflects_cookie_presence() {
        // 模拟账号层：只有夸克 / 迅雷有凭据，百度是空白串（应算未登录）
        let provider = |platform: &str| -> String {
            match platform {
                "quark" => "a=1".to_string(),
                "xunlei" => "access_token=t".to_string(),
                "baidu" => "   ".to_string(),
                _ => String::new(),
            }
        };
        let platforms = list_platforms(&provider).await;
        assert_eq!(platforms.len(), REGISTRY.len());
        let logged = |id: &str| {
            platforms
                .iter()
                .find(|(p, _)| p == id)
                .map(|(_, v)| *v)
                .unwrap()
        };
        assert!(logged("quark"));
        assert!(logged("xunlei"));
        assert!(!logged("baidu"));
        assert!(!logged("uc"));
    }

    #[tokio::test]
    async fn unsupported_operations_fail_before_network() {
        // 未知平台：不会发请求，直接报错
        assert!(list_dir("github", "cookie", "0").await.is_err());
        assert!(download_link("unknown", "cookie", "fid").await.is_err());
        // 重命名所有平台都未实现
        let err = rename("quark", "cookie", "fid", "new.zip")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("暂不支持重命名"));
        // 天翼189 删除按接口约定返回统一文案
        let err = delete("pan189", "cookie", "fid").await.unwrap_err();
        assert_eq!(err.to_string(), "该网盘暂不支持");
    }
}
