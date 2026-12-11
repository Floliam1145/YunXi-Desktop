//! Gopeed 引擎：查找本机 gopeed.exe、启动 REST 服务、建任务与进度查询。
//!
//! 协议（对齐 Kotlin 版 GopeedClient / GopeedProvisioner）：
//! - POST {base}/api/v1/tasks  Header: X-Api-Token
//!   body: {"req":{"url":"...","extra":{"method":"GET","header":{...}}},"opts":{"name":"文件","path":"目录"}}
//! - GET {base}/api/v1/info → data.version
//! - GET {base}/api/v1/tasks → data[]（id/status/name/progress.speed）
//! - 启动参数：gopeed.exe -A <监听地址> -P <端口> -d <存储目录>

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

/// Windows：子进程不弹黑色控制台窗口
#[cfg(target_os = "windows")]
fn hide_console(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x08000000) // CREATE_NO_WINDOW
}
use std::time::Duration;

pub struct Gopeed {
    base_url: String,
    child: Child,
}

pub struct TaskStatus {
    pub status: String,
    pub downloaded: u64,
    pub total: u64,
    pub speed: u64,
}

/// 查找 gopeed.exe：Kotlin 版数据目录 → 本机数据目录 → PATH。
pub fn find_exe() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let candidates = [
        home.join(".yunx-desktop").join("gopeed").join("gopeed.exe"),
        local.join("yunx-rs").join("gopeed").join("gopeed.exe"),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    if let Ok(out) = Command::new("where").arg("gopeed").output() {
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

fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").context("bind probe port")?;
    Ok(listener.local_addr()?.port())
}

/// 进程内共享的引擎实例：首次使用时启动，之后所有任务复用。
static SHARED: std::sync::OnceLock<tokio::sync::Mutex<Option<Arc<Gopeed>>>> =
    std::sync::OnceLock::new();

impl Gopeed {
    /// 取共享实例（惰性启动）。
    pub async fn shared() -> anyhow::Result<Arc<Gopeed>> {
        let cell = SHARED.get_or_init(|| tokio::sync::Mutex::new(None));
        let mut guard = cell.lock().await;
        if let Some(engine) = guard.as_ref() {
            return Ok(engine.clone());
        }
        let engine = Arc::new(Gopeed::start().await?);
        *guard = Some(engine.clone());
        Ok(engine)
    }

    /// 应用退出时关闭共享实例。
    pub async fn shutdown_shared() {
        if let Some(cell) = SHARED.get() {
            let mut guard = cell.lock().await;
            if let Some(engine) = guard.take() {
                drop(engine);
            }
        }
    }

    /// 启动本机 Gopeed（随机端口 + 独立存储目录），等待 REST 就绪（最多约 30 秒）。
    pub async fn start() -> Result<Gopeed> {
        let exe = find_exe().context(
            "本机没有 gopeed.exe：先装一个 Gopeed 或运行 Kotlin 版让它自动部署（~/.yunx-desktop/gopeed/）",
        )?;
        let port = free_port()?;
        let storage = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("yunx-rs")
            .join("gopeed")
            .join("storage");
        std::fs::create_dir_all(&storage).ok();
        let mut cmd = Command::new(&exe);
        #[cfg(target_os = "windows")]
        hide_console(&mut cmd);
        let child = cmd
            .args([
                "-A",
                "127.0.0.1",
                "-P",
                &port.to_string(),
                "-d",
                &storage.to_string_lossy(),
            ])
            .current_dir(exe.parent().unwrap_or(std::path::Path::new(".")))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("启动 gopeed 失败：{}", exe.display()))?;
        let client = Gopeed {
            base_url: format!("http://127.0.0.1:{port}"),
            child,
        };
        for _ in 0..75 {
            if client.health().await.is_ok() {
                return Ok(client);
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        bail!("Gopeed REST 未就绪（端口 {port}）：引擎可能启动失败")
    }

    /// 连接测试：返回 Gopeed 版本号。
    pub async fn health(&self) -> Result<String> {
        let v: Value = reqwest::Client::new()
            .get(format!("{}/api/v1/info", self.base_url))
            .send()
            .await
            .context("gopeed 请求失败")?
            .json()
            .await
            .context("gopeed 响应不是 JSON")?;
        if v.get("code").and_then(|x| x.as_i64()) != Some(0) {
            bail!("gopeed 返回异常：{}", v);
        }
        Ok(v.get("data")
            .and_then(|d| d.get("version"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string())
    }

    /// 建任务（直接下载），返回 task id。
    pub async fn add_task(
        &self,
        url: &str,
        file_name: &str,
        headers: &[(String, String)],
        dir: Option<&std::path::Path>,
    ) -> Result<String> {
        self.add_task_with_threads(url, file_name, headers, dir, 0).await
    }

    /// 同 add_task，但带线程数（gopeed 的 opts.threads，范围 1~256）。
    pub async fn add_task_with_threads(
        &self,
        url: &str,
        file_name: &str,
        headers: &[(String, String)],
        dir: Option<&std::path::Path>,
        threads: u32,
    ) -> Result<String> {
        let mut header_map = serde_json::Map::new();
        // 默认浏览器 UA（部分网盘 CDN 对非浏览器 UA 限速）
        header_map.insert(
            "User-Agent".into(),
            json!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"),
        );
        for (k, v) in headers {
            header_map.insert(k.clone(), json!(v));
        }
        let mut opts = serde_json::Map::new();
        if !file_name.is_empty() {
            opts.insert("name".into(), json!(file_name));
        }
        if let Some(dir) = dir {
            opts.insert("path".into(), json!(dir.to_string_lossy()));
        }
        if threads > 0 {
            opts.insert("threads".into(), json!(threads.clamp(1, 16384)));
        }
        let body = json!({
            "req": { "url": url, "extra": { "method": "GET", "header": header_map } },
            "opts": opts,
        });
        let v: Value = reqwest::Client::new()
            .post(format!("{}/api/v1/tasks", self.base_url))
            .json(&body)
            .send()
            .await
            .context("gopeed 建任务请求失败")?
            .json()
            .await
            .context("gopeed 响应不是 JSON")?;
        if v.get("code").and_then(|x| x.as_i64()) != Some(0) {
            bail!("gopeed 建任务失败：{}", v.get("msg").and_then(|x| x.as_str()).unwrap_or(""));
        }
        let id = v
            .get("data")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            bail!("gopeed 没有返回任务 id");
        }
        Ok(id)
    }

    /// 查询任务状态（按 id 在任务列表里找）。
    pub async fn tell_task(&self, id: &str) -> Result<TaskStatus> {
        let v: Value = reqwest::Client::new()
            .get(format!("{}/api/v1/tasks", self.base_url))
            .send()
            .await
            .context("gopeed 查询失败")?
            .json()
            .await
            .context("gopeed 响应不是 JSON")?;
        let tasks = v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
        let task = tasks.iter().find(|t| {
            t.get("id").and_then(|x| x.as_str()) == Some(id)
        });
        let Some(t) = task else {
            bail!("gopeed 任务列表里找不到 {id}");
        };
        Ok(TaskStatus {
            status: t.get("status").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            downloaded: t
                .get("progress")
                .and_then(|p| p.get("downloaded"))
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            total: t
                .get("progress")
                .and_then(|p| p.get("total"))
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            speed: t
                .get("progress")
                .and_then(|p| p.get("speed"))
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
        })
    }
}

impl Drop for Gopeed {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
