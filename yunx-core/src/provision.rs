//! 引擎自动部署与检查更新：aria2 / gopeed。
//!
//! 流程与 Kotlin 版 `Aria2Provisioner` / `GopeedProvisioner` 对齐：
//! 查 GitHub Release → 下载 Windows zip → 校验大小 / sha256 → 解压出 exe →
//! 落到 `%LOCALAPPDATA%\yunx-rs\<engine>\` → 写 `version.txt` → 启动 / 停止。
//!
//! # 设计取舍（调用方无需感知，与 Kotlin 的差异集中写在下面）
//!
//! - **启动/停止由本模块自管进程**，pid 标记文件内容为 `<pid>:<port>[:<secret>]`。
//!   `status().running` 用「pid 标记 + 端口 TCP 存活」判定，不做进程列表扫描——
//!   Node/Electron 之外的 GUI 里拉进程列表代价高，端口探活更便宜也更准。
//!   没有直接调用 `aria2.rs` / `gopeed.rs` 的 `start()`：那两处的实例把 `Child`
//!   私有化且 `Drop` 时强杀进程，只能活在一次函数调用里，也拿不到端口写标记；
//!   本模块复用它们的 `find_exe()` 兜底，并沿用了同款启动参数 / 就绪探测语义。
//! - **已安装优先**：先认 `%LOCALAPPDATA%\yunx-rs\<engine>\<exe>`（本模块装的最新版），
//!   再认 Kotlin 版部署的 `~/.yunx-desktop/<engine>/<exe>`，都没有才走 `find_exe()`
//!   的工作区工具目录 / PATH。`install()` 发现本地版本不比最新旧时直接复用，不重复下载。
//! - **下载**走 `crate::download::fetch_to_file` 单流流式写临时文件（zip 只有几 MB，
//!   不做 Kotlin 那种 32 片并行），先直连、失败再退 GitHub 镜像
//!   （`update::mirror_url` + `cdn.gh-proxy.org`，可用环境变量 `YUNX_MIRROR_PREFIX` 覆盖）。
//! - **版本比较**复用 `update::compare_versions`；GitHub Token 可从环境变量
//!   `YUNX_GITHUB_TOKEN` / `GITHUB_TOKEN` 读取，缓解匿名 60 次/小时的限流。
//! - **依赖清单里只有 `md-5`（MD5）没有 `sha2`**，而 GitHub asset 的 digest 字段是
//!   `sha256:<hex>`，所以这里自带一份纯标准库的 SHA-256（见 [`sha256_hex`]），不新增 crate。
//! - **解压**用系统自带命令，不引入 zip crate：Windows 10+ 的 `tar.exe`（bsdtar 支持 zip）
//!   优先，失败再退 `powershell Expand-Archive`；其他平台退 `unzip`。
//!
//! # 公开接口
//!
//! ```ignore
//! provision::latest_release("aria2").await?; // (版本, 资产名, 下载地址, 大小)
//! provision::install("aria2").await?;        // 部署/更新，返回本地 exe 路径
//! provision::status("aria2");                // {engine, installed, version, running}
//! provision::start("aria2").await?;          // 返回引擎版本号
//! provision::stop("aria2").await?;           // 幂等停止（未运行也成功）
//! provision::local_exe("aria2");             // Option<PathBuf>
//! ```

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::update;

/// 引擎数据根目录：`%LOCALAPPDATA%\yunx-rs`
const APP_DATA_DIR: &str = "yunx-rs";
/// Kotlin 版的数据根目录（`~/.yunx-desktop`）：已部署引擎优先复用
const LEGACY_DATA_DIR: &str = ".yunx-desktop";
/// 安装版本号文件名（与 Kotlin 一致）
const VERSION_FILE: &str = "version.txt";
/// 就绪探测间隔（与 Kotlin 的 POLL_INTERVAL_MS 一致）
const POLL_INTERVAL: Duration = Duration::from_millis(400);
/// 启动就绪超时：aria2 与 gopeed 冷启动最多等 30 秒（与 Kotlin 一致）
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// 单次本地 HTTP 探测超时
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// 停止时等端口释放的上限
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// 回环地址：引擎只听本机，不暴露到局域网
const LOOPBACK: &str = "127.0.0.1";
/// aria2 并发任务数（与 Kotlin MAX_CONCURRENT 对齐）
const ARIA2_MAX_CONCURRENT: u32 = 5;
/// aria2 单服务器连接数 / 分片数（与 Kotlin MAX_CONNECTIONS 对齐，aria2 上限 16）
const ARIA2_MAX_CONNECTIONS: u32 = 8;
/// Windows 下隐藏子进程控制台窗口（CREATE_NO_WINDOW）
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 引擎操作的进程内串行锁：前端连点「准备/启动/停止」时会并发进入这些 async 函数，
/// 不加锁可能拉起两个引擎进程或并发写 pid 标记。只锁本模块的部署/启停，status 不受影响。
static ENGINE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 引擎运行状态（对应契约 `engine_status` 的字段）
#[derive(Debug, Clone, serde::Serialize)]
pub struct EngineStatus {
    /// 引擎名：aria2 / gopeed
    pub engine: String,
    /// 本地是否已有可执行文件
    pub installed: bool,
    /// 本地已安装版本（读 version.txt；有 exe 但没版本文件时为空串）
    pub version: String,
    /// 引擎是否在运行（pid 标记 + 端口存活）
    pub running: bool,
}

/// 单引擎的静态描述（仓库、exe 名、目录名等）
struct EngineSpec {
    /// 引擎名，同时是安装子目录名
    name: &'static str,
    /// 展示名（错误信息用）
    display_name: &'static str,
    /// GitHub 仓库（owner/repo）
    repo: &'static str,
    /// 可执行文件名
    exe_name: &'static str,
    /// GitHub API User-Agent（GitHub 要求必填）
    user_agent: &'static str,
}

static ARIA2_SPEC: EngineSpec = EngineSpec {
    name: "aria2",
    display_name: "Aria2",
    repo: "aria2/aria2",
    exe_name: "aria2c.exe",
    user_agent: "YunX-Desktop-Aria2Provisioner",
};

static GOPEED_SPEC: EngineSpec = EngineSpec {
    name: "gopeed",
    display_name: "Gopeed",
    repo: "GopeedLab/gopeed",
    exe_name: "gopeed.exe",
    user_agent: "YunX-Desktop-GopeedProvisioner",
};

impl EngineSpec {
    /// `%LOCALAPPDATA%\yunx-rs\<engine>`
    fn install_dir(&self) -> PathBuf {
        app_data_root().join(self.name)
    }

    /// 本模块安装目录里的 exe
    fn own_exe(&self) -> PathBuf {
        self.install_dir().join(self.exe_name)
    }

    /// Kotlin 版部署目录 `~/.yunx-desktop/<engine>`（拿不到用户目录时为 None）
    fn legacy_dir(&self) -> Option<PathBuf> {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|home| home.join(LEGACY_DATA_DIR).join(self.name))
    }

    /// 引擎日志：`<install_dir>/<engine>.log`
    fn log_file(&self) -> PathBuf {
        self.install_dir().join(format!("{}.log", self.name))
    }

    /// 本模块的 pid 标记：`<install_dir>/<engine>.pid`（内容 `<pid>:<port>[:<secret>]`）
    fn pid_file(&self) -> PathBuf {
        self.install_dir().join(format!("{}.pid", self.name))
    }

    /// aria2 需要随机 --rpc-secret；gopeed 不传 -p 时服务端无鉴权
    fn needs_secret(&self) -> bool {
        self.name == "aria2"
    }

    /// 就绪探测用的本地地址（错误信息里展示）
    fn endpoint_hint(&self, port: u16) -> String {
        if self.needs_secret() {
            format!("http://{LOOPBACK}:{port}/jsonrpc")
        } else {
            format!("http://{LOOPBACK}:{port}/api/v1/info")
        }
    }
}

/// 解析引擎名（大小写不敏感）；未知引擎返回可读错误
fn spec(engine: &str) -> Result<&'static EngineSpec> {
    match engine.trim().to_ascii_lowercase().as_str() {
        "aria2" => Ok(&ARIA2_SPEC),
        "gopeed" => Ok(&GOPEED_SPEC),
        other => bail!("未知引擎：{other}（只支持 aria2 / gopeed）"),
    }
}

/// 应用数据根目录：`%LOCALAPPDATA%\yunx-rs`（拿不到环境变量时用相对目录，便于测试）
fn app_data_root() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DATA_DIR)
}

// ============================ 版本 / 下载 / 解压 ============================

/// GitHub Release 里的一个资产（只取用得到的字段）。
///
/// 字段一律用 `Option`：GitHub 对旧版本上传的资产可能返回 `"digest": null`，
/// 普通 `String` + `#[serde(default)]` 只容忍「字段缺失」不容忍「显式 null」。
#[derive(Debug, Clone, Deserialize)]
struct Asset {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    browser_download_url: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    /// 服务端摘要，形如 `sha256:xxxx`；老版本接口可能没有这个字段或为 null
    #[serde(default)]
    digest: Option<String>,
}

impl Asset {
    fn name(&self) -> &str {
        self.name.as_deref().unwrap_or("")
    }

    fn download_url(&self) -> &str {
        self.browser_download_url.as_deref().unwrap_or("")
    }

    fn byte_size(&self) -> u64 {
        self.size.unwrap_or(0)
    }

    fn digest(&self) -> &str {
        self.digest.as_deref().unwrap_or("")
    }
}

/// `GET /repos/<owner>/<repo>/releases/latest` 的响应（只取用得到的字段）
#[derive(Debug, Clone, Deserialize)]
struct ReleaseJson {
    #[serde(default)]
    tag_name: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// 选好资产后的发布信息（内部用；公开接口只要元组）
#[derive(Debug, Clone)]
struct Release {
    /// 安装版本号（aria2: 去掉 `release-` 前缀；gopeed: 去掉 tag 的 `v` 前缀）
    version: String,
    asset_name: String,
    download_url: String,
    size: u64,
    digest: String,
}

/// 查最新 Release 并选出 Windows 资产。
async fn fetch_release(engine: &str) -> Result<Release> {
    let spec = spec(engine)?;
    let url = format!("https://api.github.com/repos/{}/releases/latest", spec.repo);
    let client = reqwest::Client::builder()
        .user_agent(spec.user_agent)
        .timeout(Duration::from_secs(30))
        .build()
        .context("创建 GitHub 请求客户端失败")?;
    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    let token = github_token();
    if let Some(token) = token.as_deref() {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("请求 GitHub API 失败：{url}"))?;
    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        // 未认证的 GitHub 接口 60 次/小时/IP，超额直接 403；Token 才能提到 5000
        let reason = match code {
            403 | 429 => {
                if token.is_none() {
                    "GitHub 接口限流（未认证每小时仅 60 次请求）：请设置环境变量 YUNX_GITHUB_TOKEN 后重试"
                        .to_string()
                } else {
                    format!("GitHub 接口限流（HTTP {code}），请稍后再试")
                }
            }
            404 => format!("{} 仓库还没有正式 Release", spec.display_name),
            _ => format!("查询 {} 最新版本失败（HTTP {code}）", spec.display_name),
        };
        bail!("{reason}");
    }
    let json: ReleaseJson = resp.json().await.context("GitHub Release 响应不是 JSON")?;
    build_release(spec, &json)
}

/// GitHub Token：优先读设置页保存的 token，环境变量兜底。
fn github_token() -> Option<String> {
    let from_settings = crate::settings::Settings::load()
        .github_token
        .trim()
        .to_string();
    if !from_settings.is_empty() {
        return Some(from_settings);
    }
    ["YUNX_GITHUB_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
}

/// 按引擎规则从 Release JSON 里挑出 Windows 资产（纯函数，单测覆盖）
fn build_release(spec: &EngineSpec, json: &ReleaseJson) -> Result<Release> {
    let tag = json.tag_name.as_deref().unwrap_or("").trim().to_string();
    if tag.is_empty() {
        bail!("GitHub Release 缺少 tag_name");
    }
    let (version, asset) = if spec.name == "aria2" {
        // 官方 tag 形如 release-1.37.0，资产名只用后半段版本号
        let version = tag
            .strip_prefix("release-")
            .unwrap_or(tag.as_str())
            .trim()
            .to_string();
        if version.is_empty() {
            bail!("{} 版本号无法解析（tag={tag}）", spec.display_name);
        }
        let wanted = format!("aria2-{version}-win-64bit-build1.zip");
        let asset = pick_aria2_asset(&json.assets, &version)
            .ok_or_else(|| anyhow!("最新版本 {tag} 里没有 Windows 64 位资产（期望 {wanted}）"))?;
        (version, asset)
    } else {
        // Gopeed 的 tag 形如 v1.9.3，版本文件里去掉 v 更整洁；资产名仍用 tag 原文
        let version = tag
            .trim_start_matches(|c: char| c == 'v' || c == 'V')
            .trim()
            .to_string();
        if version.is_empty() {
            bail!("{} 版本号无法解析（tag={tag}）", spec.display_name);
        }
        let arch = gopeed_arch();
        let wanted = format!("gopeed-web-{tag}-windows-{arch}.zip");
        let asset = pick_gopeed_asset(&json.assets, &tag, arch)
            .ok_or_else(|| anyhow!("最新版本 {tag} 里没有 Windows {arch} 资产（期望 {wanted}）"))?;
        (version, asset)
    };
    let asset_name = asset.name().trim().to_string();
    if asset_name.is_empty() {
        bail!("{} 资产缺少文件名", spec.display_name);
    }
    let download_url = asset.download_url().trim().to_string();
    if download_url.is_empty() {
        bail!("{} 资产 {asset_name} 没有下载地址", spec.display_name);
    }
    Ok(Release {
        version,
        asset_name,
        download_url,
        size: asset.byte_size(),
        digest: asset.digest().to_string(),
    })
}

/// aria2：优先精确名 `aria2-<version>-win-64bit-build1.zip`，否则按前缀/后缀兜底
fn pick_aria2_asset<'a>(assets: &'a [Asset], version: &str) -> Option<&'a Asset> {
    let wanted = format!("aria2-{version}-win-64bit-build1.zip");
    assets
        .iter()
        .find(|asset| asset.name().eq_ignore_ascii_case(&wanted))
        .or_else(|| {
            assets.iter().find(|asset| {
                let name = asset.name().to_ascii_lowercase();
                name.starts_with("aria2-")
                    && name.ends_with("-win-64bit-build1.zip")
                    && name.contains("-win-64bit")
            })
        })
}

/// gopeed：优先精确名 `gopeed-web-<tag>-windows-<arch>.zip`，否则按前缀/后缀兜底
fn pick_gopeed_asset<'a>(assets: &'a [Asset], tag: &str, arch: &str) -> Option<&'a Asset> {
    let wanted = format!("gopeed-web-{tag}-windows-{arch}.zip");
    assets
        .iter()
        .find(|asset| asset.name().eq_ignore_ascii_case(&wanted))
        .or_else(|| {
            let arch_marker = format!("windows-{arch}");
            assets.iter().find(|asset| {
                let name = asset.name().to_ascii_lowercase();
                name.starts_with("gopeed-web-")
                    && name.ends_with(".zip")
                    && name.contains(arch_marker.as_str())
            })
        })
}

/// 当前机器的 Gopeed 资产架构名（Rust 交叉编译时按 target_arch 判断，比 JVM os.arch 更可靠）
fn gopeed_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    }
}

/// 镜像前缀覆盖（空 = 用 update.rs 内置的 cdn.gh-proxy.org）
fn mirror_prefix() -> Option<String> {
    std::env::var("YUNX_MIRROR_PREFIX")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 下载资产 zip 到临时文件：直连优先，失败再试镜像；每个地址下载后都做大小/digest 校验。
async fn download_asset(spec: &EngineSpec, release: &Release, tmp: &Path) -> Result<PathBuf> {
    let dir = tmp.parent().context("临时文件没有父目录")?;
    let file_name = tmp
        .file_name()
        .and_then(|name| name.to_str())
        .context("临时文件名无效")?
        .to_string();
    let direct = release.download_url.trim();
    if direct.is_empty() {
        bail!("{} 资产没有下载地址", spec.display_name);
    }
    let mirror = update::mirror_url(direct, mirror_prefix().as_deref());
    let mut urls = vec![direct.to_string()];
    if !mirror.eq_ignore_ascii_case(direct) {
        urls.push(mirror);
    }
    let mut errors: Vec<String> = Vec::new();
    for url in urls {
        let _ = tokio::fs::remove_file(tmp).await;
        match crate::download::fetch_to_file(&url, &file_name, dir, &[], |_| {}).await {
            Ok(path) => match verify_package(&path, release) {
                Ok(()) => return Ok(path),
                Err(err) => {
                    let _ = tokio::fs::remove_file(&path).await;
                    errors.push(format!("{url} → 校验失败：{err}"));
                }
            },
            Err(err) => errors.push(format!("{url} → {err:#}")),
        }
    }
    // 直连与镜像都失败：别把下了一半的临时包留在数据目录里
    let _ = tokio::fs::remove_file(tmp).await;
    bail!(
        "下载 {} 失败（已尝试直连与镜像）：{}",
        release.asset_name,
        errors.join("；")
    )
}

/// 校验下载包：大小必须等于 GitHub 给的 size；digest 是 sha256 且格式合法时再校验 sha256。
///
/// digest 形如 `sha256:<64 hex>`；长度不是 64（服务端没给/不是 sha256）时跳过，
/// 与 Kotlin 版 verifyDigest 行为一致，避免无谓拦截。
fn verify_package(path: &Path, release: &Release) -> Result<()> {
    let size = fs::metadata(path)
        .with_context(|| format!("读取下载文件信息失败：{}", path.display()))?
        .len();
    if release.size > 0 && size != release.size {
        bail!(
            "包大小不匹配（收到 {size} 字节，期望 {} 字节）",
            release.size
        );
    }
    let hex = release
        .digest
        .rsplit(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(());
    }
    let bytes = fs::read(path).with_context(|| format!("读取下载文件失败：{}", path.display()))?;
    let actual = sha256_hex(&bytes);
    if actual != hex {
        bail!("引擎包校验失败（sha256 不匹配），已丢弃损坏的包");
    }
    Ok(())
}

/// 解压 zip → 找 exe → 拷到安装目录 → 写 version.txt。同步实现，由调用方丢进阻塞线程池。
fn install_from_zip(
    spec: &EngineSpec,
    release: &Release,
    zip: &Path,
    dir: &Path,
) -> Result<PathBuf> {
    let work = dir.join(format!(".extract-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)
        .with_context(|| format!("创建解压临时目录失败：{}", work.display()))?;
    let outcome = (|| -> Result<PathBuf> {
        extract_zip(zip, &work)?;
        let found = find_file(&work, spec.exe_name)
            .with_context(|| format!("引擎包里没有 {}", spec.exe_name))?;
        let target = spec.own_exe();
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建安装目录失败：{}", parent.display()))?;
        }
        fs::copy(&found, &target).with_context(|| format!("引擎落地失败：{}", target.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(metadata) = fs::metadata(&target) {
                let mut permissions = metadata.permissions();
                permissions.set_mode(0o755);
                let _ = fs::set_permissions(&target, permissions);
            }
        }
        // 版本文件：install() 判断「已是最新」、status() 展示版本都要读它
        fs::write(dir.join(VERSION_FILE), &release.version)
            .with_context(|| format!("写版本文件失败：{}", dir.join(VERSION_FILE).display()))?;
        Ok(target)
    })();
    // 无论成败都清理解压临时目录（zip 本身由调用方清理）
    let _ = fs::remove_dir_all(&work);
    outcome
}

/// 解压 zip：不引入 zip crate，优先系统自带命令。
///
/// Windows 10+ 自带 `tar.exe`（bsdtar 支持读 zip），失败再退 `powershell Expand-Archive`；
/// 其他平台退 `unzip`。
fn extract_zip(zip: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest).with_context(|| format!("创建解压目录失败：{}", dest.display()))?;
    if let Ok(status) = run_hidden(
        "tar",
        &["-xf", &zip.to_string_lossy(), "-C", &dest.to_string_lossy()],
    ) {
        if status.success() {
            return Ok(());
        }
    }
    #[cfg(windows)]
    {
        let script = format!(
            "Expand-Archive -LiteralPath {} -DestinationPath {} -Force",
            ps_quote(zip),
            ps_quote(dest)
        );
        let status = run_hidden(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
        )
        .context("调用 PowerShell 解压失败")?;
        if !status.success() {
            bail!("Expand-Archive 解压失败（退出码 {:?}）", status.code());
        }
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let status = run_hidden(
            "unzip",
            &["-o", &zip.to_string_lossy(), "-d", &dest.to_string_lossy()],
        )
        .context("调用 unzip 解压失败")?;
        if !status.success() {
            bail!("unzip 解压失败（退出码 {:?}）", status.code());
        }
        Ok(())
    }
}

/// PowerShell 单引号字符串转义（路径里可能有空格/单引号）
#[cfg(windows)]
fn ps_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "''"))
}

/// 在目录树里按文件名（大小写不敏感）查找第一个匹配的文件
fn find_file(root: &Path, file_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let matched = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.eq_ignore_ascii_case(file_name))
                .unwrap_or(false);
            if matched {
                return Some(path);
            }
        } else if path.is_dir() {
            dirs.push(path);
        }
    }
    for dir in dirs {
        if let Some(found) = find_file(&dir, file_name) {
            return Some(found);
        }
    }
    None
}

// ============================ 本地安装状态 ============================

/// 查找引擎可执行文件：本模块安装目录 → Kotlin 版部署目录 → 工作区工具目录 / PATH。
///
/// 顺序说明：先认本模块装的最新版（`install()` 更新到这里），再复用 Kotlin 版已有部署，
/// 都不存在时才让引擎模块自己的 find_exe 去工具目录 / PATH 里找。
pub fn local_exe(engine: &str) -> Option<PathBuf> {
    let spec = spec(engine).ok()?;
    let own = spec.own_exe();
    if own.is_file() {
        return Some(own);
    }
    if let Some(legacy) = spec.legacy_dir() {
        let exe = legacy.join(spec.exe_name);
        if exe.is_file() {
            return Some(exe);
        }
    }
    // 兜底复用现成引擎模块的查找（工作区工具目录 / PATH）
    match spec.name {
        "aria2" => crate::aria2::find_exe(),
        _ => crate::gopeed::find_exe(),
    }
}

/// 本地已安装版本（读 exe 同目录的 version.txt；有 exe 但没版本文件时返回 None）
pub fn local_version(engine: &str) -> Option<String> {
    let exe = local_exe(engine)?;
    let version_file = exe.parent()?.join(VERSION_FILE);
    let text = fs::read_to_string(version_file).ok()?;
    let text = text.trim().trim_start_matches(['v', 'V']);
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// 查询引擎状态：安装与否、版本、是否运行。
pub fn status(engine: &str) -> EngineStatus {
    let normalized = spec(engine)
        .map(|spec| spec.name)
        .unwrap_or_else(|_| engine.trim());
    EngineStatus {
        engine: normalized.to_string(),
        installed: local_exe(engine).is_some(),
        version: local_version(engine).unwrap_or_default(),
        running: is_running(engine),
    }
}

// ============================ 部署 / 更新 ============================

/// 查最新版本（GitHub API）：aria2 用 `aria2/aria2`，gopeed 用 `GopeedLab/gopeed`。
///
/// 返回 `(版本号, 资产名, 下载地址, 字节大小)`；失败时返回可读中文错误
/// （403/429 会提示配置 `YUNX_GITHUB_TOKEN`）。
pub async fn latest_release(engine: &str) -> Result<(String, String, String, u64)> {
    let release = fetch_release(engine).await?;
    Ok((
        release.version,
        release.asset_name,
        release.download_url,
        release.size,
    ))
}

/// 下载 zip 并解压出可执行文件到 `%LOCALAPPDATA%/yunx-rs/<engine>/`：
/// - aria2: 解压任意层级找 aria2c.exe
/// - gopeed: 解压 gopeed.exe
///
/// 已安装且不比最新旧时直接返回现有 exe（不重复下载）；引擎正在运行时拒绝更新
/// （Windows 上运行中的 exe 无法被覆盖）。成功后写 `version.txt` 并返回本地 exe 路径。
pub async fn install(engine: &str) -> Result<String> {
    let spec = spec(engine)?;
    let _guard = ENGINE_LOCK.lock().await;
    let release = fetch_release(engine).await?;
    // 已安装优先：每次点「准备引擎」都先走到这里，版本不比最新旧就复用，省一次下载
    if let Some(current) = local_exe(engine) {
        if let Some(local) = local_version(engine) {
            if update::compare_versions(&release.version, &local) <= 0 {
                return Ok(current.display().to_string());
            }
        }
    }
    // 运行中的 exe 在 Windows 上无法被覆盖：先停旧引擎再落地
    if is_running(engine) {
        bail!("{} 正在运行，请先停止引擎再更新", spec.display_name);
    }
    let dir = spec.install_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .with_context(|| format!("创建引擎目录失败：{}", dir.display()))?;
    let tmp = dir.join(format!("{}.tmp", release.asset_name));
    let downloaded = download_asset(spec, &release, &tmp).await?;
    // 解压 / 落地是同步文件操作（还要等 tar 子进程），丢到阻塞线程池
    let work_dir = dir.clone();
    let release_for_task = release.clone();
    let zip_for_task = downloaded.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        install_from_zip(spec, &release_for_task, &zip_for_task, &work_dir)
    })
    .await;
    // 无论解压成败都删掉临时 zip，避免在数据目录里留几十 MB 垃圾
    let _ = tokio::fs::remove_file(&downloaded).await;
    let installed = outcome.context("解压/落地任务崩溃")??;
    Ok(installed.display().to_string())
}

// ============================ 启动 / 停止 ============================

/// 启动引擎（若已在运行则直接复用），返回引擎版本号（aria2 RPC / gopeed /info 探测）。
///
/// 启动方式与 Kotlin 版一致：只听 `127.0.0.1`、随机空闲端口、aria2 再配随机
/// `--rpc-secret`；pid/端口/secret 写入 `<install_dir>/<engine>.pid`，
/// 所以 `status().running`、`stop()` 跨调用都拿得到。
pub async fn start(engine: &str) -> Result<String> {
    let spec = spec(engine)?;
    let _guard = ENGINE_LOCK.lock().await;
    let exe = local_exe(engine).with_context(|| {
        format!(
            "还没有 {} 引擎，请先调用 provision::install(\"{}\") 部署",
            spec.display_name, spec.name
        )
    })?;
    // 1) 已经在跑：复用（本模块的 pid 标记或 Kotlin 版留下的 pid 标记都认）
    if let Some(version) = adopt_running(spec).await {
        return Ok(version);
    }
    // 2) 清掉上次被强杀留下的孤儿引擎：它还占着端口/文件锁，新进程会起不来
    kill_stale(spec).await;
    fs::create_dir_all(spec.install_dir())
        .with_context(|| format!("创建引擎目录失败：{}", spec.install_dir().display()))?;
    let port = free_port()?;
    let secret = if spec.needs_secret() {
        random_secret()
    } else {
        String::new()
    };
    let mut child = spawn_engine(spec, &exe, port, &secret)?;
    let pid = child.id();
    write_marker(spec, pid, port, &secret)?;
    match await_ready(spec, port, &secret, &mut child).await {
        Ok(version) => Ok(version),
        Err(err) => {
            // 启动失败：收掉半启动的进程与标记，避免下次误判「运行中」
            kill_stale(spec).await;
            Err(err)
        }
    }
}

/// 停止引擎（幂等：没在运行也返回成功）。
///
/// 只杀 pid 标记里记录的进程；标记可能来自本模块，也可能是 Kotlin 版留下的。
pub async fn stop(engine: &str) -> Result<()> {
    let spec = spec(engine)?;
    let _guard = ENGINE_LOCK.lock().await;
    let Some(marker) = read_marker(spec) else {
        return Ok(());
    };
    kill_pid(marker.pid);
    // 等端口释放，避免调用方紧接着 start 时误判「还在运行」而跳过启动
    let deadline = Instant::now() + STOP_TIMEOUT;
    while Instant::now() < deadline {
        if !port_alive(marker.port) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // 先删读到的那份标记（可能是 Kotlin 目录里的），再统一清所有候选位置
    let _ = fs::remove_file(&marker.path);
    clear_markers(spec);
    Ok(())
}

/// 是否在运行：pid 标记存在且端口可连（不扫进程列表，见模块头注释）
fn is_running(engine: &str) -> bool {
    let Ok(spec) = spec(engine) else {
        return false;
    };
    read_marker(spec)
        .map(|marker| port_alive(marker.port))
        .unwrap_or(false)
}

/// 尝试接管已在运行的引擎并返回版本号；端口活着但 RPC 一直不通时返回 None（交给 kill_stale）
async fn adopt_running(spec: &EngineSpec) -> Option<String> {
    let marker = read_marker(spec)?;
    if !port_alive(marker.port) {
        return None;
    }
    // 可能是别的进程刚拉起、还没就绪：给最多约 3 秒重试
    for _ in 0..8 {
        if let Ok(version) = probe_version(spec, marker.port, &marker.secret).await {
            return Some(version);
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    None
}

/// 清掉上次留下的孤儿引擎（标记里的 pid）并删标记
async fn kill_stale(spec: &EngineSpec) {
    if let Some(marker) = read_marker(spec) {
        kill_pid(marker.pid);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !port_alive(marker.port) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    clear_markers(spec);
}

/// 拉起引擎子进程（脱离父进程：Child 被 drop 不会杀进程，Windows 上进程继续跑）
fn spawn_engine(spec: &EngineSpec, exe: &Path, port: u16, secret: &str) -> Result<Child> {
    let dir = spec.install_dir();
    fs::create_dir_all(&dir).with_context(|| format!("创建引擎目录失败：{}", dir.display()))?;
    let mut args: Vec<String> = Vec::new();
    if spec.needs_secret() {
        let downloads = dir.join("downloads");
        fs::create_dir_all(&downloads).ok();
        args.extend([
            "--enable-rpc".to_string(),
            "--rpc-listen-all=false".to_string(),
            format!("--rpc-listen-port={port}"),
            format!("--rpc-secret={secret}"),
            format!("--dir={}", downloads.display()),
            "--continue=true".to_string(),
            format!("--max-concurrent-downloads={ARIA2_MAX_CONCURRENT}"),
            format!("--max-connection-per-server={ARIA2_MAX_CONNECTIONS}"),
            format!("--split={ARIA2_MAX_CONNECTIONS}"),
            // 预分配在部分磁盘（网络盘/非 NTFS）上会卡住整条下载，直接关掉
            "--file-allocation=none".to_string(),
            "--console-log-level=warn".to_string(),
        ]);
    } else {
        // -A 只听回环；-P 随机端口（不抢用户自装的 9999）；-d 私有存储目录
        let storage = dir.join("storage");
        fs::create_dir_all(&storage).ok();
        args.extend([
            "-A".to_string(),
            LOOPBACK.to_string(),
            "-P".to_string(),
            port.to_string(),
            "-d".to_string(),
            storage.display().to_string(),
        ]);
    }
    let mut cmd = Command::new(exe);
    cmd.args(&args)
        .current_dir(exe.parent().unwrap_or_else(|| Path::new(".")));
    // 引擎日志追加到 <install>/<engine>.log（启动失败时把路径带进错误信息）
    let log = spec.log_file();
    let stdout = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .with_context(|| format!("打开引擎日志失败：{}", log.display()))?;
    let stderr = stdout.try_clone().context("克隆日志句柄失败")?;
    cmd.stdout(Stdio::from(stdout)).stderr(Stdio::from(stderr));
    hide_console(&mut cmd);
    cmd.spawn()
        .with_context(|| format!("启动 {} 失败：{}", spec.display_name, exe.display()))
}

/// 轮询就绪探测，直到拿到版本号；进程提前退出或超时给出带日志路径的可读错误
async fn await_ready(
    spec: &EngineSpec,
    port: u16,
    secret: &str,
    child: &mut Child,
) -> Result<String> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Ok(version) = probe_version(spec, port, secret).await {
            return Ok(version);
        }
        match child.try_wait() {
            Ok(Some(status)) => bail!(
                "{} 进程提前退出（{status}）：{}",
                spec.display_name,
                start_failure_hint(spec)
            ),
            Ok(None) => {}
            Err(err) => bail!("检查 {} 进程状态失败：{err}", spec.display_name),
        }
        if Instant::now() >= deadline {
            bail!(
                "启动 {} 超时（{} 秒内 {} 无响应）：{}",
                spec.display_name,
                READY_TIMEOUT.as_secs(),
                spec.endpoint_hint(port),
                start_failure_hint(spec)
            );
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// 启动失败提示：带日志路径，方便用户排查（对齐 Kotlin 的 startFailureMessage）
fn start_failure_hint(spec: &EngineSpec) -> String {
    format!(
        "引擎日志：{}；若端口被占用可检查是否有残留 {} 进程",
        spec.log_file().display(),
        spec.exe_name
    )
}

/// 探测引擎版本：aria2 走 JSON-RPC `aria2.getVersion`，gopeed 走 `GET /api/v1/info`。
///
/// 本地回环请求显式 `.no_proxy()`：用户开着的系统代理不能把 127.0.0.1 劫走。
async fn probe_version(spec: &EngineSpec, port: u16, secret: &str) -> Result<String> {
    let client = reqwest::Client::builder()
        .user_agent(spec.user_agent)
        .no_proxy()
        .timeout(PROBE_TIMEOUT)
        .build()
        .context("创建本地探测客户端失败")?;
    if spec.needs_secret() {
        let mut params: Vec<Value> = Vec::new();
        if !secret.is_empty() {
            params.push(json!(format!("token:{secret}")));
        }
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "aria2.getVersion",
            "params": params,
        });
        let resp = client
            .post(format!("http://{LOOPBACK}:{port}/jsonrpc"))
            .json(&body)
            .send()
            .await
            .context("aria2 RPC 请求失败")?;
        if !resp.status().is_success() {
            bail!("aria2 RPC 返回 HTTP {}", resp.status());
        }
        let value: Value = resp.json().await.context("aria2 RPC 响应不是 JSON")?;
        if let Some(error) = value.get("error") {
            bail!("aria2 RPC 返回错误：{error}");
        }
        let version = value
            .get("result")
            .and_then(|result| result.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if version.is_empty() {
            bail!("aria2 没有返回版本号");
        }
        Ok(version.to_string())
    } else {
        let resp = client
            .get(format!("http://{LOOPBACK}:{port}/api/v1/info"))
            .send()
            .await
            .context("gopeed 请求失败")?;
        if !resp.status().is_success() {
            bail!("gopeed 返回 HTTP {}", resp.status());
        }
        let value: Value = resp.json().await.context("gopeed 响应不是 JSON")?;
        if value.get("code").and_then(Value::as_i64) != Some(0) {
            bail!("gopeed 返回异常：{value}");
        }
        // 版本号拿不到也算就绪（与 Kotlin health() 行为一致）
        Ok(value
            .get("data")
            .and_then(|data| data.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string())
    }
}

// ============================ pid 标记 / 进程 / 端口 ============================

/// pid 标记：本模块启动引擎后写盘，status/stop/start 都靠它定位进程与端口
#[derive(Debug, Clone)]
struct Marker {
    pid: u32,
    port: u16,
    secret: String,
    /// 标记文件实际路径（读的是本模块目录或 Kotlin 目录，stop 时清掉）
    path: PathBuf,
}

/// 可能的 pid 标记位置：本模块安装目录优先，其次 Kotlin 版部署目录
fn marker_paths(spec: &EngineSpec) -> Vec<PathBuf> {
    let mut paths = vec![spec.pid_file()];
    if let Some(legacy) = spec.legacy_dir() {
        paths.push(legacy.join(format!("{}.pid", spec.name)));
    }
    paths
}

/// 解析 `pid:port[:secret]`（gopeed 没有 secret 段）
fn parse_marker(text: &str, path: PathBuf) -> Option<Marker> {
    let mut parts = text.trim().split(':');
    let pid: u32 = parts.next()?.trim().parse().ok()?;
    let port: u16 = parts.next()?.trim().parse().ok()?;
    let secret = parts.next().unwrap_or("").trim().to_string();
    if pid == 0 || port == 0 {
        return None;
    }
    Some(Marker {
        pid,
        port,
        secret,
        path,
    })
}

/// 读 pid 标记：多个标记都存在时优先挑端口还活着的那份
fn read_marker(spec: &EngineSpec) -> Option<Marker> {
    let markers: Vec<Marker> = marker_paths(spec)
        .into_iter()
        .filter_map(|path| {
            let text = fs::read_to_string(&path).ok()?;
            parse_marker(&text, path)
        })
        .collect();
    markers
        .iter()
        .find(|marker| port_alive(marker.port))
        .cloned()
        .or_else(|| markers.into_iter().next())
}

/// 写 pid 标记（`pid:port` 或 `pid:port:secret`）
fn write_marker(spec: &EngineSpec, pid: u32, port: u16, secret: &str) -> Result<()> {
    let path = spec.pid_file();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建引擎目录失败：{}", parent.display()))?;
    }
    let content = if secret.is_empty() {
        format!("{pid}:{port}")
    } else {
        format!("{pid}:{port}:{secret}")
    };
    fs::write(&path, content).with_context(|| format!("写引擎 pid 标记失败：{}", path.display()))
}

/// 删掉所有候选位置的 pid 标记（本模块 + Kotlin 版）
fn clear_markers(spec: &EngineSpec) {
    for path in marker_paths(spec) {
        let _ = fs::remove_file(path);
    }
}

/// 杀掉指定 pid：Windows 用 taskkill /F，其他平台 kill -9；进程不存在时静默忽略
fn kill_pid(pid: u32) {
    let pid_text = pid.to_string();
    #[cfg(windows)]
    {
        let _ = run_hidden("taskkill", &["/PID", &pid_text, "/F"]);
    }
    #[cfg(not(windows))]
    {
        let _ = run_hidden("kill", &["-9", &pid_text]);
    }
}

/// 端口是否可连（引擎存活探测）
fn port_alive(port: u16) -> bool {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&address, Duration::from_millis(800)).is_ok()
}

/// 让系统分配一个空闲端口（监听后立刻释放，交给引擎进程绑定）
fn free_port() -> Result<u16> {
    let listener = TcpListener::bind((LOOPBACK, 0)).context("绑定本地探活端口失败")?;
    Ok(listener.local_addr()?.port())
}

/// 随机 RPC secret（与随机端口配套，挡住同机其他程序借用我们的 aria2 RPC）
fn random_secret() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{:x}{:x}", std::process::id(), nanos)
}

/// 跑一条命令并丢掉输出（解压/杀进程用，避免污染 GUI 控制台）
fn run_hidden(program: &str, args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdout(Stdio::null()).stderr(Stdio::null());
    hide_console(&mut cmd);
    cmd.status()
}

/// Windows 下隐藏子进程控制台窗口；其他平台空实现
fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

// ============================ SHA-256（纯标准库，无新增依赖） ============================

/// SHA-256 常量（FIPS 180-4）
const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// SHA-256 初始哈希值（FIPS 180-4）
const SHA256_IV: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// 计算 SHA-256，返回 64 位小写十六进制。
///
/// 为什么自备：依赖清单里只有 `md-5`（MD5），没有 `sha2`，而 GitHub Release asset
/// 的 digest 是 `sha256:<hex>`。这里用标准库实现，避免为一次校验新增 crate。
fn sha256_hex(data: &[u8]) -> String {
    let mut state = SHA256_IV;
    // 补位：0x80 + 若干 0，直到长度 ≡ 56 (mod 64)，最后 8 字节写原始比特长度（大端）
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = Vec::with_capacity(data.len() + 72);
    message.extend_from_slice(data);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (i, word) in words.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = words[i - 15].rotate_right(7)
                ^ words[i - 15].rotate_right(18)
                ^ (words[i - 15] >> 3);
            let s1 = words[i - 2].rotate_right(17)
                ^ words[i - 2].rotate_right(19)
                ^ (words[i - 2] >> 10);
            words[i] = words[i - 16]
                .wrapping_add(s0)
                .wrapping_add(words[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let sigma1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(sigma1)
                .wrapping_add(choose)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(words[i]);
            let sigma0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = sigma0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let working = [a, b, c, d, e, f, g, h];
        for (slot, value) in state.iter_mut().zip(working) {
            *slot = slot.wrapping_add(value);
        }
    }

    let mut hex = String::with_capacity(64);
    for word in state {
        hex.push_str(&format!("{word:08x}"));
    }
    hex
}

// ============================ 单测 ============================

#[cfg(test)]
mod tests {
    use super::*;

    fn release_json(text: &str) -> ReleaseJson {
        serde_json::from_str(text).expect("测试用 Release JSON 不合法")
    }

    #[test]
    fn sha256_known_vectors() {
        // FIPS 180-4 / NIST 标准测试向量
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"The quick brown fox jumps over the lazy dog"),
            "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592"
        );
        // 长度跨过 64 字节分块边界后仍要正确（512 位长度字段）
        assert_eq!(
            sha256_hex("a".repeat(80).as_bytes()),
            "0f45e858fbc4176cdf4e411f88281edefc390ae5afe7df0f44cd9297f0a64580"
        );
    }

    #[test]
    fn aria2_asset_selection() {
        let json = release_json(
            r#"{
                "tag_name": "release-1.37.0",
                "assets": [
                    {"name": "aria2-1.37.0.tar.gz", "browser_download_url": "https://example.com/aria2.tar.gz", "size": 11, "digest": null},
                    {"name": "aria2-1.37.0-win-64bit-build1.zip", "browser_download_url": "https://example.com/aria2.zip", "size": 2456789, "digest": "sha256:0123"}
                ]
            }"#,
        );
        let release = build_release(spec("aria2").unwrap(), &json).unwrap();
        assert_eq!(release.version, "1.37.0");
        assert_eq!(release.asset_name, "aria2-1.37.0-win-64bit-build1.zip");
        assert_eq!(release.download_url, "https://example.com/aria2.zip");
        assert_eq!(release.size, 2_456_789);
        assert_eq!(release.digest, "sha256:0123");

        // tag 不带 release- 前缀也能解析
        let json = release_json(
            r#"{"tag_name":"1.36.0","assets":[{"name":"aria2-1.36.0-win-64bit-build1.zip","browser_download_url":"https://example.com/a.zip","size":1}]}"#,
        );
        let release = build_release(spec("aria2").unwrap(), &json).unwrap();
        assert_eq!(release.version, "1.36.0");

        // 没有 Windows 64 位资产时给出可读错误
        let json = release_json(
            r#"{"tag_name":"release-1.37.0","assets":[{"name":"aria2-1.37.0.tar.gz","browser_download_url":"https://example.com/a.tar.gz","size":1}]}"#,
        );
        assert!(build_release(spec("aria2").unwrap(), &json).is_err());
    }

    #[test]
    fn gopeed_asset_selection_by_arch() {
        let arch = gopeed_arch();
        let json = release_json(&format!(
            r#"{{"tag_name":"v1.9.3","assets":[
                {{"name":"gopeed-web-v1.9.3-windows-{arch}.zip","browser_download_url":"https://example.com/g.zip","size":123}},
                {{"name":"gopeed-web-v1.9.3-linux-amd64.zip","browser_download_url":"https://example.com/l.zip","size":1}}
            ]}}"#
        ));
        let release = build_release(spec("gopeed").unwrap(), &json).unwrap();
        assert_eq!(release.version, "1.9.3"); // 版本文件去掉 tag 的 v 前缀
        assert_eq!(
            release.asset_name,
            format!("gopeed-web-v1.9.3-windows-{arch}.zip")
        );
        assert_eq!(release.download_url, "https://example.com/g.zip");

        // 只有别的架构的包时：必须报错，不能乱装
        let other = if arch == "amd64" { "arm64" } else { "amd64" };
        let json = release_json(&format!(
            r#"{{"tag_name":"v1.9.3","assets":[{{"name":"gopeed-web-v1.9.3-windows-{other}.zip","browser_download_url":"https://example.com/a.zip","size":1}}]}}"#
        ));
        assert!(build_release(spec("gopeed").unwrap(), &json).is_err());
    }

    #[test]
    fn version_and_engine_validation() {
        // 版本比较复用 update::compare_versions：最新 > 本地 → 需要更新
        assert!(update::compare_versions("1.37.0", "1.36.0") > 0);
        assert_eq!(update::compare_versions("1.37.0", "1.37.0"), 0);
        assert_eq!(update::compare_versions("v1.9.3", "1.9.3"), 0);
        // 引擎名解析：大小写不敏感，未知引擎报错
        assert_eq!(spec("ARIA2").unwrap().name, "aria2");
        assert_eq!(spec(" gopeed ").unwrap().name, "gopeed");
        assert!(spec("qbittorrent").is_err());
        assert!(spec("").is_err());
    }

    #[test]
    fn verify_package_checks_size_and_digest() {
        let dir =
            std::env::temp_dir().join(format!("yunx-provision-verify-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pkg.bin");
        fs::write(&path, b"abc").unwrap();
        let base = Release {
            version: "1.0.0".to_string(),
            asset_name: "pkg.zip".to_string(),
            download_url: "https://example.com/pkg.zip".to_string(),
            size: 3,
            digest: "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                .to_string(),
        };
        assert!(verify_package(&path, &base).is_ok());

        // 大小不符：拦截
        let mut wrong_size = base.clone();
        wrong_size.size = 4;
        assert!(verify_package(&path, &wrong_size).is_err());

        // sha256 不符：拦截
        let mut wrong_digest = base.clone();
        wrong_digest.digest = format!("sha256:{}", "0".repeat(64));
        assert!(verify_package(&path, &wrong_digest).is_err());

        // digest 不是 sha256（长度/格式不对）时跳过校验，与 Kotlin 一致
        let mut digest_skipped = base.clone();
        digest_skipped.digest = "md5:abc".to_string();
        assert!(verify_package(&path, &digest_skipped).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    /// 解压链路自测：用 PowerShell 现造一个带子目录的 zip，再走系统 tar / Expand-Archive 解压。
    /// 机器上缺 Compress-Archive 时跳过（不把环境问题报成测试失败）。
    #[cfg(windows)]
    #[test]
    fn extract_zip_finds_nested_exe() {
        let root =
            std::env::temp_dir().join(format!("yunx-provision-extract-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let input = root.join("input");
        let nested = input.join("aria2-1.37.0-win-64bit-build1");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("aria2c.exe"), b"fake-exe").unwrap();
        fs::write(input.join("README.txt"), b"hello").unwrap();
        let zip = root.join("pkg.zip");
        let script = format!(
            "Compress-Archive -Path {} -DestinationPath {} -Force",
            ps_quote(&nested),
            ps_quote(&zip)
        );
        let created = run_hidden(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
        )
        .map(|status| status.success())
        .unwrap_or(false);
        if !created || !zip.is_file() {
            let _ = fs::remove_dir_all(&root);
            return;
        }
        let out = root.join("out");
        let result = extract_zip(&zip, &out);
        assert!(result.is_ok(), "解压失败：{:?}", result.err());
        let found = find_file(&out, "aria2c.exe").expect("解压后应能在任意层级找到 aria2c.exe");
        assert_eq!(fs::read(&found).unwrap(), b"fake-exe");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pid_marker_roundtrip() {
        let marker = parse_marker("12345:6800:abcd1234", PathBuf::from("x.pid")).unwrap();
        assert_eq!(marker.pid, 12_345);
        assert_eq!(marker.port, 6800);
        assert_eq!(marker.secret, "abcd1234");

        // gopeed 标记没有 secret 段
        let marker = parse_marker("777:9999", PathBuf::from("x.pid")).unwrap();
        assert_eq!(marker.pid, 777);
        assert_eq!(marker.port, 9999);
        assert!(marker.secret.is_empty());

        assert!(parse_marker("坏数据", PathBuf::from("x.pid")).is_none());
        assert!(parse_marker("0:6800", PathBuf::from("x.pid")).is_none());
        assert!(parse_marker("1:70000", PathBuf::from("x.pid")).is_none());
        assert!(parse_marker("", PathBuf::from("x.pid")).is_none());
    }
}
