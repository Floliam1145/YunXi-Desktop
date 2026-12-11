//! aria2 引擎：查找本机 aria2c、启动 RPC、建任务与进度查询。
//!
//! 协议（JSON-RPC 2.0，POST 到 http://127.0.0.1:<port>/jsonrpc）：
//! - `aria2.getVersion` [token] → {version}
//! - `aria2.addUri` [token, [url], {dir, out, header}] → gid
//! - `aria2.tellStatus` [token, gid, ["completedLength","totalLength","downloadSpeed","status"]]
//!
//! 与 Kotlin 版行为对齐：零配置随机端口 + 随机 rpc-secret；就绪判定是 RPC 通了。

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

/// Windows：子进程不弹黑色控制台窗口
#[cfg(target_os = "windows")]
fn hide_console(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x08000000) // CREATE_NO_WINDOW
}
use std::time::Duration;

/// 一个正在跑的 aria2 实例（本进程拉起的，drop 时杀掉）。
pub struct Aria2 {
    endpoint: String,
    token: String,
    child: Child,
}

pub struct TaskStatus {
    pub status: String,
    pub completed: u64,
    pub total: u64,
    pub speed: u64,
    pub error: String,
}

/// 查找 aria2c.exe：工作区工具目录 → Kotlin 版数据目录 → 本机数据目录 → PATH。
pub fn find_exe() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from(r"E:\build\_tools\aria2\aria2c.exe"),
        dirs_join(".yunx-desktop", "aria2", "aria2c.exe"),
        data_dir_join("aria2", "aria2c.exe"),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    // PATH 兜底：尝试 `where aria2c`
    if let Ok(out) = Command::new("where").arg("aria2c").output() {
        if out.status.success() {
            let line = String::from_utf8_lossy(&out.stdout);
            let first = line.lines().next().unwrap_or("").trim();
            if !first.is_empty() {
                let p = PathBuf::from(first);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn dirs_join(base: &str, sub1: &str, sub2: &str) -> PathBuf {
    home().join(base).join(sub1).join(sub2)
}

/// 应用自己的数据目录：%LOCALAPPDATA%\yunx-rs。
fn data_dir_join(sub: &str, file: &str) -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(|v| PathBuf::from(v).join("yunx-rs").join(sub).join(file))
        .unwrap_or_else(|| PathBuf::from("yunx-rs").join(sub).join(file))
}

fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").context("bind probe port")?;
    let port = listener.local_addr()?.port();
    Ok(port)
}

fn random_secret() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}{:x}", std::process::id(), nanos)
}

/// 进程内共享的引擎实例：首次使用时启动，之后所有任务复用（省掉每个任务 1~2 秒冷启动）。
static SHARED: std::sync::OnceLock<tokio::sync::Mutex<Option<Arc<Aria2>>>> =
    std::sync::OnceLock::new();

impl Aria2 {
    /// 取共享实例（惰性启动）。
    pub async fn shared() -> anyhow::Result<Arc<Aria2>> {
        let cell = SHARED.get_or_init(|| tokio::sync::Mutex::new(None));
        let mut guard = cell.lock().await;
        if let Some(engine) = guard.as_ref() {
            return Ok(engine.clone());
        }
        let engine = Arc::new(Aria2::start().await?);
        *guard = Some(engine.clone());
        Ok(engine)
    }

    /// 应用退出时关闭共享实例（避免留下孤儿进程）。
    pub async fn shutdown_shared() {
        if let Some(cell) = SHARED.get() {
            let mut guard = cell.lock().await;
            if let Some(engine) = guard.take() {
                // 等待其它任务释放引用后 Drop 会 kill 子进程
                drop(engine);
            }
        }
    }

    /// 启动本机 aria2c（随机端口 + 随机 secret），等待 RPC 就绪（最多约 10 秒）。
    pub async fn start() -> Result<Aria2> {
        let exe = find_exe().context(
            "本机没有 aria2c.exe：先装一个 aria2 或运行 Kotlin 版让它自动部署（~/.yunx-desktop/aria2/）",
        )?;
        let port = free_port()?;
        let secret = random_secret();
        let download_dir = data_dir_join("aria2", "downloads");
        std::fs::create_dir_all(&download_dir).ok();

        let mut cmd = Command::new(&exe);
        #[cfg(target_os = "windows")]
        hide_console(&mut cmd);
        let child = cmd
            .args([
                "--enable-rpc",
                "--rpc-listen-all=false",
                &format!("--rpc-listen-port={port}"),
                &format!("--rpc-secret={secret}"),
                "--console-log-level=warn",
                "--allow-overwrite=true",
                "--auto-file-renaming=false",
                "--file-allocation=none",
                "--disk-cache=64M",
                "--max-overall-download-limit=0",
                "--summary-interval=0",
                &format!("--dir={}", download_dir.display()),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("启动 aria2c 失败：{}", exe.display()))?;

        let client = Aria2 {
            endpoint: format!("http://127.0.0.1:{port}/jsonrpc"),
            token: secret,
            child,
        };
        for _ in 0..50 {
            if client.version().await.is_ok() {
                return Ok(client);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        bail!("aria2 RPC 未就绪（端口 {port}）：引擎可能启动失败，看 aria2c.exe 是否可运行");
    }

    async fn rpc(&self, method: &str, mut params: Vec<Value>) -> Result<Value> {
        if !self.token.is_empty() {
            params.insert(0, json!(format!("token:{}", self.token)));
        }
        let body = json!({ "id": 1, "jsonrpc": "2.0", "method": method, "params": params });
        let resp: Value = reqwest::Client::new()
            .post(&self.endpoint)
            .json(&body)
            .send()
            .await
            .context("aria2 RPC 请求失败")?
            .json()
            .await
            .context("aria2 RPC 响应不是 JSON")?;
        if let Some(err) = resp.get("error") {
            let msg = err.get("message").and_then(|m| m.as_str()).unwrap_or("未知错误");
            bail!("aria2 {method} 失败：{msg}");
        }
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    /// 连接测试：返回版本号。
    pub async fn version(&self) -> Result<String> {
        let v = self.rpc("aria2.getVersion", vec![]).await?;
        let ver = v.get("version").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if ver.is_empty() {
            bail!("aria2 没有返回版本号");
        }
        Ok(ver)
    }

    /// 建任务（addUri）。headers 里的 Referer/User-Agent 走专用选项，其余转 "Name: value"。
    pub async fn add_uri(
        &self,
        url: &str,
        file_name: &str,
        headers: &[(String, String)],
        dir: Option<&Path>,
    ) -> Result<String> {
        self.add_uri_with_threads(url, file_name, headers, dir, 0).await
    }

    /// 同 add_uri，但带线程数：映射为 aria2 的 `split`（aria2 仅支持 1~16）。
    pub async fn add_uri_with_threads(
        &self,
        url: &str,
        file_name: &str,
        headers: &[(String, String)],
        dir: Option<&Path>,
        threads: u32,
    ) -> Result<String> {
        let mut options = serde_json::Map::new();
        if let Some(dir) = dir {
            options.insert("dir".into(), json!(dir.to_string_lossy()));
        }
        if !file_name.is_empty() {
            options.insert("out".into(), json!(file_name));
        }
        if threads > 0 {
            let split = threads.clamp(1, 16);
            options.insert("split".into(), json!(split));
            options.insert("max-connection-per-server".into(), json!(split));
            options.insert("min-split-size".into(), json!("1M"));
        }
        // 默认浏览器 UA：网盘 CDN 对 aria2/1.x UA 常降速，浏览器 UA 才能走满速节点
        let default_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
        options.insert("user-agent".into(), json!(default_ua));
        let mut header_lines: Vec<Value> = Vec::new();
        for (raw_name, raw_value) in headers {
            let name = raw_name.trim();
            let value = raw_value.trim();
            if name.is_empty() || value.is_empty() {
                continue;
            }
            if name.eq_ignore_ascii_case("Referer") {
                options.insert("referer".into(), json!(value));
            } else if name.eq_ignore_ascii_case("User-Agent") {
                options.insert("user-agent".into(), json!(value));
            } else {
                header_lines.push(json!(format!("{name}: {value}")));
            }
        }
        if !header_lines.is_empty() {
            options.insert("header".into(), json!(header_lines));
        }
        let result = self
            .rpc(
                "aria2.addUri",
                vec![json!([url]), Value::Object(options)],
            )
            .await?;
        let gid = result.as_str().unwrap_or("").to_string();
        if gid.is_empty() {
            bail!("提交下载任务到 aria2 失败：没有返回 gid");
        }
        Ok(gid)
    }

    /// 查询任务状态。
    pub async fn tell_status(&self, gid: &str) -> Result<TaskStatus> {
        let result = self
            .rpc(
                "aria2.tellStatus",
                vec![
                    json!(gid),
                    json!(["status", "completedLength", "totalLength", "downloadSpeed", "errorMessage"]),
                ],
            )
            .await?;
        Ok(TaskStatus {
            status: result.get("status").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            completed: result
                .get("completedLength")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            total: result
                .get("totalLength")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            speed: result
                .get("downloadSpeed")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            error: result
                .get("errorMessage")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        })
    }
}

impl Drop for Aria2 {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
