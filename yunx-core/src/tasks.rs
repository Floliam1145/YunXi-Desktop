//! 下载任务管理（Rust 移植版）。
//!
//! 对齐 Kotlin 版：
//! - `desktop/.../data/download/DownloadManager.kt`：队列 / 并发上限 / 暂停继续 / 取消 / 重试 /
//!   状态机 / 分片规划入口 / 单流回退 / 引擎（aria2、gopeed）分发 / HLS；
//! - `desktop/.../data/download/JsonDownloadTaskStore.kt`：任务 JSON 持久化（内存状态 + 改动即落盘）；
//! - `desktop/.../data/download/DesktopSaver.kt`：保存目录 + 同名自动编号；
//! - `core/.../data/db/DownloadTaskDao.kt`：任务状态字段语义（status/downloaded/total/savePath/error）。
//!
//! 对外 API 见 `docs/api-contract.md` 的「下载任务管理（tasks.rs）」一节：
//! `task_add / task_list / task_pause / task_resume / task_cancel / task_remove / task_retry`，
//! 事件 `task-updated { task: Task }`。
//!
//! # 与 Kotlin 的已知差异
//!
//! 1. **请求头持久化不加密**：Kotlin 用 `CredentialCipher` 加密 `requestHeadersJson`；本模块不新增依赖
//!    （禁用 crate 白名单里没有加密库），headers 以明文随任务 JSON 落盘，仅限本机数据目录。
//! 2. **断点续传简化**：内置分片器 `download::fetch_to_file_parallel` 每次都会 `File::create` 重写分片，
//!    没有「按压盘长度偏移续传」的能力；因此本模块 resume/retry 是**从 0 重新开始**（暂停时仍保留
//!    已下载量用于展示，并保留临时分片目录直到下次启动/删除）。Kotlin 按 `part_*` / `seg_*` 长度续传。
//! 3. **进度粒度**：`download.rs` 的分片器在**每个分片完成后**才回调一次（monitor 累加），大文件高速下载
//!    时进度/速度更新比 Kotlin（每 chunk 回调）粗；小文件走流式回退时按 512KB 回调，正常。
//! 4. **引擎生命周期**：aria2 / gopeed 按任务内联启动（`Aria2::start` / `Gopeed::start`），任务结束、
//!    暂停或删除时随 `Drop` 退出引擎进程；Kotlin 桌面版复用应用级引擎实例。因此本模块没有
//!    `externalTaskId` 字段与「删除时通知引擎取消」的钩子——引擎进程随任务一起没了。
//! 5. **引擎不可用回退内置**：`engine=aria2/gopeed` 但本机没有可执行文件时，回退内置分片下载
//!    （回退只打日志；若内置也失败，错误信息会带上回退原因，成功则任务正常 done）。
//!    Kotlin 在「已启用外部引擎」时是任务直接失败、绝不静默回退——两种行为差异在此显式注明。
//! 6. **HLS 复用 `crate::hls`**：`.m3u8/.m3u` 任务统一交给 `hls::download_hls`（hls.rs 的实现），
//!    它负责 HTTPS 校验、跨源敏感头裁剪、重定向、`EXT-X-MAP` 初始化段与分片并发下载。
//!    因此 **http 的 m3u8 会直接报错**（hls.rs 的安全策略），`EXT-X-KEY` 加密流 /
//!    `EXT-X-BYTERANGE` 也由 hls.rs 明确拒绝，本模块不重复实现。
//!    集成时 `lib.rs` 需要同时声明 `pub mod hls;` 与 `pub mod tasks;`。
//! 7. **remove 不回调 `task-updated`**：任务已从列表删除，没有可序列化的 Task 可发；前端在
//!    `task_remove` 后应重新 `task_list` 刷新（或由 command 层自行 emit 一次列表）。
//!
//! # 线程模型
//!
//! 所有可变状态放在 `Mutex<State>` 里（任务表 + 运行句柄）。下载任务用 `tokio::spawn` 跑，
//! 暂停/取消直接 `JoinHandle::abort()`（阻塞中的 reqwest 流会在下一个 await 点被丢弃，等价于
//! Kotlin 的 `cancelCalls` + 协程取消）。进度回调每 ≥500ms 触发一次（或状态变化/完成时立即触发），
//! **回调在释放状态锁之后调用**，因此回调里可以安全地调用 `list()` 或发 Tauri 事件。

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{aria2, download, gopeed};

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 任务状态（与 `docs/api-contract.md` 的字符串枚举一致）。
const STATUS_QUEUED: &str = "queued";
const STATUS_RUNNING: &str = "running";
const STATUS_PAUSED: &str = "paused";
const STATUS_DONE: &str = "done";
const STATUS_ERROR: &str = "error";
const STATUS_CANCELED: &str = "canceled";

/// 进度回调 / 进度落盘节流：500ms（对齐 Kotlin `progressPersistIntervalMs`，
/// 也满足「每 ≥500ms 回调一次」的契约要求）。
const EMIT_INTERVAL_MS: u64 = 500;

/// 速度滑动窗口：最近 3 秒的字节差（契约要求；Kotlin 是 5 秒）。
const SPEED_WINDOW: Duration = Duration::from_secs(3);

/// 默认最大同时下载任务数（对齐 Kotlin concurrencyProvider 默认值 3）。
const DEFAULT_CONCURRENCY: usize = 3;

/// 单任务内置分片线程数上限（与 `download.rs` / Tauri `pan_download` 的 clamp(1,32) 一致）。
const MAX_THREADS: u32 = 32;

/// 默认下载引擎（未指定 / 未知引擎名时回退到它）。
const DEFAULT_ENGINE: &str = "builtin";

// ---------------------------------------------------------------------------
// 对外任务结构（契约）
// ---------------------------------------------------------------------------

/// 前端可见的下载任务（字段名/顺序对齐 API 契约，serde 默认 snake_case）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: u64,
    pub name: String,
    pub url: String,
    pub engine: String,
    pub status: String,
    pub total: u64,
    pub downloaded: u64,
    pub speed: u64,
    pub save_path: String,
    pub error: String,
    pub created_at: u64,
}

// ---------------------------------------------------------------------------
// 持久化记录（Task + 内部字段，落盘为 JSON 数组）
// ---------------------------------------------------------------------------

/// 落盘记录：Task 的 13 个契约字段 + Rust 版需要的内部字段（保存目录/线程数/请求头）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredTask {
    #[serde(flatten)]
    task: Task,
    /// 保存目录（add 入参）。`save_path` 只在完成后才写最终文件路径，恢复下载需要目录本身。
    #[serde(default)]
    save_dir: String,
    /// 分片线程数（add 入参，恢复时沿用）。
    #[serde(default)]
    threads: u32,
    /// 请求头（Cookie/UA 等），恢复下载必须携带。**明文落盘**，见文件头差异说明 1。
    #[serde(default)]
    headers: Vec<(String, String)>,
}

/// 运行期记录：持久化数据 + 本次运行的序号 / 节流时间 / 速度采样器。
#[derive(Debug, Clone)]
struct TaskRecord {
    data: StoredTask,
    /// 本次运行的序号：暂停→恢复会产生新序号，旧协程/旧回调据此丢弃过期写入。
    run_seq: u64,
    /// 上次进度回调时间（500ms 节流）。
    last_emit: Instant,
    /// 速度滑动窗口采样器。
    meter: SpeedMeter,
}

impl TaskRecord {
    fn from_stored(data: StoredTask) -> Self {
        TaskRecord {
            data,
            run_seq: 0,
            last_emit: Instant::now(),
            meter: SpeedMeter::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// 速度采样器（最近 3 秒滑动窗口）
// ---------------------------------------------------------------------------

/// 速度采样器：保存 `(时间, 累计字节)` 样本，返回最近 [`SPEED_WINDOW`] 内的平均字节/秒。
///
/// 多线程/多分片下瞬时速率抖动大，用窗口均值更稳（Kotlin 用 5 秒窗口，这里按契约用 3 秒）。
#[derive(Debug, Clone)]
struct SpeedMeter {
    samples: VecDeque<(Instant, u64)>,
    last_speed: u64,
}

impl SpeedMeter {
    fn new() -> Self {
        SpeedMeter {
            samples: VecDeque::new(),
            last_speed: 0,
        }
    }

    /// 记录一次累计字节数，返回当前估算速度（字节/秒）。
    ///
    /// `now` 由调用方传入（便于单测构造虚拟时间）。
    fn sample(&mut self, now: Instant, bytes: u64) -> u64 {
        self.samples.push_back((now, bytes));
        // 剔除窗口外的旧样本，但至少保留 2 个（起步阶段窗口本来就很短）
        while self.samples.len() > 2 {
            let (front_time, _) = self.samples[0];
            if now.duration_since(front_time) > SPEED_WINDOW {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        // 窗口里只剩当前这一个样本：说明中间长时间没有新字节（或刚开始），视为停速
        if self.samples.len() <= 1 {
            self.last_speed = 0;
            return 0;
        }
        let (first_time, first_bytes) = self.samples[0];
        let elapsed_ms = now.duration_since(first_time).as_millis() as u64;
        // 窗口刚起步（<200ms）时样本太少，速率噪声大，沿用上一次结果
        if elapsed_ms >= 200 {
            let delta = bytes.saturating_sub(first_bytes);
            self.last_speed = delta.saturating_mul(1000) / elapsed_ms;
        }
        self.last_speed
    }
}

// ---------------------------------------------------------------------------
// 内部状态
// ---------------------------------------------------------------------------

/// 状态机动作（暂停 / 继续 / 取消 / 重试）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Pause,
    Resume,
    Cancel,
    Retry,
}

/// 一次运行登记的句柄（`seq` 用于识别「这次运行」）。
struct RunSlot {
    seq: u64,
    handle: tokio::task::JoinHandle<()>,
}

/// 任务表 + 运行句柄（同一把锁保护，避免任务状态与句柄不一致的 TOCTOU）。
struct State {
    tasks: BTreeMap<u64, TaskRecord>,
    next_id: u64,
    runs: HashMap<u64, RunSlot>,
    /// 运行序号发生器（每启动一次任务 +1）。
    seq: u64,
}

struct Inner {
    state: Mutex<State>,
    /// 持久化文件：`%LOCALAPPDATA%\yunx-rs\tasks.json`。
    tasks_path: PathBuf,
    /// 最大同时下载任务数（env `YUNX_CONCURRENCY` 覆盖，默认 3）。
    concurrency: usize,
    /// 进度回调（主 agent 用它发 tauri event）；回调在锁外调用。
    progress_cb: Mutex<Option<Arc<dyn Fn(&Task) + Send + Sync>>>,
    /// 首次进入 tokio 运行时后缓存 Handle，供同步方法（pause/resume 等）调度使用。
    runtime: Mutex<Option<tokio::runtime::Handle>>,
}

/// 下载任务管理器（内部 `Arc`，可 clone 后放进 Tauri `manage` 状态）。
#[derive(Clone)]
pub struct TaskManager {
    inner: Arc<Inner>,
}

impl Default for TaskManager {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// TaskManager：对外接口
// ---------------------------------------------------------------------------

impl TaskManager {
    /// 创建管理器并加载持久化任务（`%LOCALAPPDATA%\yunx-rs\tasks.json`）。
    ///
    /// 上次退出时处于 `running` / `queued` 的任务会统一转为 `paused`
    /// （对齐 Kotlin `markInterruptedAsPaused()`），不会自动开始下载。
    pub fn new() -> Self {
        Self::new_with_path(tasks_file_path())
    }

    fn new_with_path(tasks_path: PathBuf) -> Self {
        let state = load_state(&tasks_path);
        let inner = Arc::new(Inner {
            state: Mutex::new(state),
            tasks_path,
            concurrency: concurrency_from_env(),
            progress_cb: Mutex::new(None),
            runtime: Mutex::new(None),
        });
        let manager = TaskManager { inner };
        // 把「加载时被改为 paused」的修正落盘一次，避免下次启动重复处理
        {
            let st = lock(&manager.inner.state);
            persist(&manager.inner.tasks_path, &st);
        }
        manager
    }

    /// 任务列表：按创建时间倒序（新任务在前），对齐桌面版 UI。
    pub fn list(&self) -> Vec<Task> {
        let st = lock(&self.inner.state);
        let mut tasks: Vec<Task> = st.tasks.values().map(|r| r.data.task.clone()).collect();
        tasks.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        tasks
    }

    /// 入队一个下载任务（立即返回任务 id；由调度器按并发上限启动）。
    ///
    /// - `file_name` 为空时从 URL 推导（对齐 Kotlin 的兜底逻辑）；
    /// - `save_dir` 为空时保存到 `%USERPROFILE%\Downloads`；
    /// - `engine` 支持 `builtin`（默认）/ `aria2` / `gopeed`，未知值回退 builtin；
    /// - `threads` 会 clamp 到 1..=32。
    pub async fn add(
        &self,
        url: String,
        file_name: String,
        headers: Vec<(String, String)>,
        save_dir: String,
        engine: String,
        threads: u32,
    ) -> Result<u64> {
        let url = url.trim().to_string();
        if url.is_empty() {
            bail!("下载链接为空");
        }
        // 缓存当前运行时：后续同步方法（pause/resume）也能拿到 Handle 去调度
        self.cache_runtime();

        let name = normalize_task_name(&file_name, &url);
        let engine = normalize_engine(&engine);
        let save_dir = if save_dir.trim().is_empty() {
            default_save_dir().to_string_lossy().into_owned()
        } else {
            save_dir.trim().to_string()
        };
        let headers: Vec<(String, String)> = headers
            .into_iter()
            .filter(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty())
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();

        let id = {
            let mut st = lock(&self.inner.state);
            let id = st.next_id;
            st.next_id = st.next_id.saturating_add(1);
            let data = StoredTask {
                task: Task {
                    id,
                    name,
                    url,
                    engine,
                    status: STATUS_QUEUED.to_string(),
                    total: 0,
                    downloaded: 0,
                    speed: 0,
                    save_path: String::new(),
                    error: String::new(),
                    created_at: now_millis(),
                },
                save_dir,
                threads: threads.clamp(1, 16384),
                headers,
            };
            st.tasks.insert(id, TaskRecord::from_stored(data));
            persist(&self.inner.tasks_path, &st);
            id
        };
        self.emit_id(id);
        self.pump();
        Ok(id)
    }

    /// 暂停：中断网络请求，状态 running/queued → paused；保留已下载量（对齐 Kotlin pause）。
    pub fn pause(&self, id: u64) {
        if self.transition(id, Action::Pause, true) {
            self.pump();
        }
    }

    /// 继续（恢复）：paused/error/canceled → queued，由调度器按并发上限重新启动。
    pub fn resume(&self, id: u64) {
        if self.transition(id, Action::Resume, false) {
            self.pump();
        }
    }

    /// 取消：中断下载，状态改为 canceled（已下载的临时分片保留，删除任务时再清）。
    pub fn cancel(&self, id: u64) {
        if self.transition(id, Action::Cancel, true) {
            self.pump();
        }
    }

    /// 删除任务：中断下载 + 清临时分片目录 +（可选）删除已保存的本地文件。
    ///
    /// 注意：不会触发 `task-updated` 回调（任务已不存在）；前端应重新 `task_list`。
    pub fn remove(&self, id: u64, delete_local: bool) {
        let removed = {
            let mut st = lock(&self.inner.state);
            if let Some(slot) = st.runs.remove(&id) {
                slot.handle.abort();
            }
            let removed = st.tasks.remove(&id).map(|r| r.data);
            if removed.is_some() {
                persist(&self.inner.tasks_path, &st);
            }
            removed
        };
        if let Some(data) = removed {
            // 内置下载的临时分片目录（`.yunx_rs_<id>.tmp`）
            cleanup_staging(&data);
            // 已完成保存的文件按需删除
            if delete_local && !data.task.save_path.is_empty() {
                match std::fs::remove_file(&data.task.save_path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => eprintln!(
                        "[tasks] 删除本地文件失败 {}：{e}",
                        data.task.save_path
                    ),
                }
            }
        }
        self.pump();
    }

    /// 重试：error/canceled → queued（进度归零，重新下载），对齐契约 `task_retry`。
    pub fn retry(&self, id: u64) {
        if self.transition(id, Action::Retry, false) {
            self.pump();
        }
    }

    /// 注册进度回调（每个任务状态变化时立即回调，下载中每 ≥500ms 回调一次）。
    ///
    /// 回调在状态锁外调用，可以安全地在里面调用 `list()` 或发 tauri 事件。
    pub fn set_progress_callback(&self, cb: Box<dyn Fn(&Task) + Send + Sync>) {
        *lock(&self.inner.progress_cb) = Some(Arc::from(cb));
    }

    // ---------------- 内部辅助 ----------------

    /// 缓存当前 tokio Handle（异步入口处调用，供之后的同步方法使用）。
    fn cache_runtime(&self) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            *lock(&self.inner.runtime) = Some(handle);
        }
    }

    fn pump(&self) {
        pump(&self.inner);
    }

    /// 执行状态机动作 + 落盘 + 回调；`abort` 为 true 时顺带中断正在运行的下载。
    ///
    /// 返回是否发生了状态变化。
    fn transition(&self, id: u64, action: Action, abort: bool) -> bool {
        let mut emit_task = None;
        let changed = {
            let mut st = lock(&self.inner.state);
            let changed_now = if let Some(rec) = st.tasks.get_mut(&id) {
                if apply_action(&mut rec.data.task, action) {
                    rec.data.task.speed = 0;
                    rec.last_emit = Instant::now();
                    emit_task = Some(rec.data.task.clone());
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed_now {
                if abort {
                    if let Some(slot) = st.runs.remove(&id) {
                        slot.handle.abort();
                    }
                }
                persist(&self.inner.tasks_path, &st);
            }
            changed_now
        };
        if changed {
            if let Some(task) = emit_task {
                emit(&self.inner, task);
            }
        }
        changed
    }

    /// 按 id 取一条任务并发回调。
    fn emit_id(&self, id: u64) {
        emit_id(&self.inner, id);
    }

    /// 下载进度上报（由下载器/引擎轮询调用）：更新 downloaded/total/速度，按 500ms 节流回调 + 落盘。
    ///
    /// 只有「任务仍处于本次运行（seq 匹配）且状态 running」时才写入，避免暂停/取消后的旧回调污染状态。
    fn report_progress(&self, id: u64, seq: u64, downloaded: u64, total: u64) {
        let now = Instant::now();
        let mut emit_task = None;
        {
            let mut st = lock(&self.inner.state);
            let mut dirty = false;
            if let Some(rec) = st.tasks.get_mut(&id) {
                if rec.run_seq == seq && rec.data.task.status == STATUS_RUNNING {
                    if total > 0 {
                        rec.data.task.total = total;
                    }
                    let mut downloaded = downloaded;
                    if rec.data.task.total > 0 {
                        // 钳制：任何竞态都不让「已下载」超过总大小（对齐 Kotlin 的 minOf 做法）
                        downloaded = downloaded.min(rec.data.task.total);
                    }
                    rec.data.task.downloaded = downloaded;
                    rec.data.task.speed = rec.meter.sample(now, downloaded);
                    if now.duration_since(rec.last_emit) >= Duration::from_millis(EMIT_INTERVAL_MS) {
                        rec.last_emit = now;
                        emit_task = Some(rec.data.task.clone());
                        dirty = true;
                    }
                }
            }
            if dirty {
                persist(&self.inner.tasks_path, &st);
            }
        }
        if let Some(task) = emit_task {
            emit(&self.inner, task);
        }
    }

    /// 下载成功：running → done，写回 save_path / 最终大小 / 清空 error。
    fn finish_ok(&self, id: u64, seq: u64, path: &Path) {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let mut emit_task = None;
        {
            let mut st = lock(&self.inner.state);
            let mut dirty = false;
            if let Some(rec) = st.tasks.get_mut(&id) {
                if rec.run_seq == seq && rec.data.task.status == STATUS_RUNNING {
                    rec.data.task.status = STATUS_DONE.to_string();
                    rec.data.task.save_path = path.to_string_lossy().into_owned();
                    if rec.data.task.total == 0 {
                        // 大小未知（HLS / 流式下载）：用最终文件大小补齐，让 UI 能显示 100%
                        rec.data.task.total = size;
                    }
                    rec.data.task.downloaded = rec.data.task.total;
                    rec.data.task.speed = 0;
                    rec.data.task.error.clear();
                    rec.last_emit = Instant::now();
                    emit_task = Some(rec.data.task.clone());
                    dirty = true;
                }
            }
            if dirty {
                persist(&self.inner.tasks_path, &st);
            }
        }
        if let Some(task) = emit_task {
            emit(&self.inner, task);
        }
    }

    /// 取任务快照（数据 + 本次运行序号）。
    fn snapshot(&self, id: u64) -> Option<(TaskRecord, u64)> {
        let st = lock(&self.inner.state);
        st.tasks.get(&id).map(|r| (r.clone(), r.run_seq))
    }
}

// ---------------------------------------------------------------------------
// 对外下载执行函数（调度器内部使用；也可由外部手动驱动）
// ---------------------------------------------------------------------------

/// 执行单个任务的下载：按 engine 分发（HLS / builtin 分片 / aria2 / gopeed），
/// 过程中更新 downloaded/total/speed 并回调，成功时把任务置为 `done` 并返回保存路径。
///
/// 调用约定：调用方应先把任务置为 `running`（`TaskManager::pump` 会自动完成）。
/// 失败时**不**修改任务状态，由调度器 `drive` 统一写成 `error`（避免与 pause/cancel 抢状态）。
pub async fn run_download(mgr: &TaskManager, id: u64) -> Result<PathBuf> {
    let (rec, seq) = mgr
        .snapshot(id)
        .ok_or_else(|| anyhow!("下载任务 {id} 不存在"))?;
    let url = rec.data.task.url.trim().to_string();
    if url.is_empty() {
        bail!("任务 {id} 没有下载链接");
    }

    // HLS（.m3u8/.m3u 转码流）交给 `crate::hls` 走播放列表下载，不做 Range 分片
    if is_hls_url(&url) {
        let path = hls_transfer(mgr, &rec, seq).await?;
        mgr.finish_ok(id, seq, &path);
        return Ok(path);
    }

    let path = match rec.data.task.engine.as_str() {
        "aria2" => match aria2_transfer(mgr, &rec, seq).await {
            Ok(path) => path,
            Err(e) if e.downcast_ref::<EngineUnavailable>().is_some() => {
                // 找不到 aria2c → 回退内置（差异 5，文件头已注明）
                let reason = format!("{e:#}");
                eprintln!("[tasks] 任务 {id}：{reason}，回退内置分片下载");
                builtin_transfer(mgr, &rec, seq).await.map_err(|e2| {
                    anyhow!("{reason}；回退内置分片下载也失败：{e2:#}")
                })?
            }
            Err(e) => return Err(e),
        },
        "gopeed" => match gopeed_transfer(mgr, &rec, seq).await {
            Ok(path) => path,
            Err(e) if e.downcast_ref::<EngineUnavailable>().is_some() => {
                let reason = format!("{e:#}");
                eprintln!("[tasks] 任务 {id}：{reason}，回退内置分片下载");
                builtin_transfer(mgr, &rec, seq).await.map_err(|e2| {
                    anyhow!("{reason}；回退内置分片下载也失败：{e2:#}")
                })?
            }
            Err(e) => return Err(e),
        },
        // builtin / 未知引擎（normalize 已兜底，这里再兜一次）
        _ => builtin_transfer(mgr, &rec, seq).await?,
    };
    mgr.finish_ok(id, seq, &path);
    Ok(path)
}

// ---------------------------------------------------------------------------
// 调度器：并发槽 + 队列
// ---------------------------------------------------------------------------

/// 启动排队任务直到达到并发上限。
///
/// 没有 tokio 运行时上下文时直接返回（同步上下文里调用 pause/resume 的极端情况：
/// 新任务保持 queued，等下一次异步入口 `add`/任务结束时的 pump 再启动）。
fn pump(inner: &Arc<Inner>) {
    let Some(handle) = runtime_handle(inner) else {
        return;
    };
    loop {
        // ---- 1. 在锁内挑一个 queued 任务、置 running、分配运行序号 ----
        let (id, seq) = {
            let mut st = lock(&inner.state);
            let running = st
                .tasks
                .values()
                .filter(|r| r.data.task.status == STATUS_RUNNING)
                .count();
            if running >= inner.concurrency {
                break;
            }
            let next = st
                .tasks
                .values()
                .filter(|r| r.data.task.status == STATUS_QUEUED)
                .min_by_key(|r| (r.data.task.created_at, r.data.task.id))
                .map(|r| r.data.task.id);
            let Some(id) = next else {
                break;
            };
            st.seq = st.seq.saturating_add(1);
            let seq = st.seq;
            if let Some(rec) = st.tasks.get_mut(&id) {
                rec.run_seq = seq;
                rec.data.task.status = STATUS_RUNNING.to_string();
                rec.data.task.speed = 0;
                rec.data.task.error.clear();
                rec.last_emit = Instant::now();
                rec.meter = SpeedMeter::new();
            }
            persist(&inner.tasks_path, &st);
            (id, seq)
        };

        // ---- 2. 锁外 spawn，避免下载任务启动时反抢状态锁 ----
        let task_inner = inner.clone();
        let join = handle.spawn(async move {
            drive(task_inner, id, seq).await;
        });

        // ---- 3. 登记运行句柄；若 spawn 间隙里任务已被暂停/取消，则立刻掐掉 ----
        {
            let mut st = lock(&inner.state);
            let still_running = st
                .tasks
                .get(&id)
                .map(|r| r.run_seq == seq && r.data.task.status == STATUS_RUNNING)
                .unwrap_or(false);
            if still_running {
                st.runs.insert(id, RunSlot { seq, handle: join });
            } else {
                join.abort();
            }
        }
        emit_id(inner, id);
    }
}

/// 一次运行的外壳：执行下载 →（失败时）写 error → 清运行句柄 → 继续调度队列。
async fn drive(inner: Arc<Inner>, id: u64, seq: u64) {
    let mgr = TaskManager {
        inner: inner.clone(),
    };
    let result = run_download(&mgr, id).await;
    let mut fail_msg: Option<String> = None;
    {
        let mut st = lock(&inner.state);
        // 只清理「自己这次运行」的句柄（暂停后立即恢复会有新 seq/新句柄）
        let same_run = st.tasks.get(&id).map(|r| r.run_seq == seq).unwrap_or(false);
        if same_run {
            // 只清理「本次运行」登记的句柄：暂停后立即恢复会登记新 seq 的句柄，别误删
            let slot_matches = st
                .runs
                .get(&id)
                .map(|slot| slot.seq == seq)
                .unwrap_or(false);
            if slot_matches {
                st.runs.remove(&id);
            }
        }
        if let Err(e) = &result {
            // 协程可能因暂停/删除被 abort：只有任务仍是本次运行且 running 时才记失败，
            // 绝不覆盖 PAUSED / CANCELED 状态（对齐 Kotlin `if (isTaskActive())` 判断）
            let current = st
                .tasks
                .get(&id)
                .map(|r| r.run_seq == seq && r.data.task.status == STATUS_RUNNING)
                .unwrap_or(false);
            if current {
                fail_msg = Some(format!("{e:#}"));
                if let Some(rec) = st.tasks.get_mut(&id) {
                    rec.data.task.status = STATUS_ERROR.to_string();
                    rec.data.task.error = fail_msg.clone().unwrap_or_default();
                    rec.data.task.speed = 0;
                    rec.last_emit = Instant::now();
                }
                persist(&inner.tasks_path, &st);
            }
        }
    }
    if fail_msg.is_some() {
        emit_id(&inner, id);
    }
    pump(&inner);
}

/// 取 tokio Handle：优先当前上下文，其次 new() 之后缓存过的，最后退路自建后台运行时。
///
/// 退路用于「同步上下文」调用（例如 Tauri 同步 command 里调 `resume`/`retry`：
/// 既没有当前运行时，也还没经过任何异步入口）：自建一个 2 线程运行时来跑下载，
/// 保证「恢复」在任何调用方式下都能真正启动任务。正常 async 调用不会创建它。
fn runtime_handle(inner: &Arc<Inner>) -> Option<tokio::runtime::Handle> {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        *lock(&inner.runtime) = Some(handle.clone());
        return Some(handle);
    }
    if let Some(handle) = lock(&inner.runtime).clone() {
        return Some(handle);
    }
    fallback_runtime().cloned()
}

/// 进程级后台运行时（惰性创建；只在同步上下文调度任务时用到）。
fn fallback_runtime() -> Option<&'static tokio::runtime::Handle> {
    static RUNTIME: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("yunx-tasks")
                .enable_all()
                .build()
                .ok()
        })
        .as_ref()
        .map(tokio::runtime::Runtime::handle)
}

// ---------------------------------------------------------------------------
// builtin：复用 download.rs 的分片下载器
// ---------------------------------------------------------------------------

/// 内置分片下载：先下到保存目录下的临时 staging 目录，完成后移动到「同名自动编号」的最终路径。
///
/// 用 staging 目录的原因：`download.rs` 的分片文件按 `.{file_name}.part{i}` 命名，
/// 若文件名带子目录（文件夹下载保持目录结构）会和 part 命名拼歪；staging 内用扁平文件名最稳。
/// 断点续传差异见文件头第 2 条（每次从 0 重下）。
async fn builtin_transfer(mgr: &TaskManager, rec: &TaskRecord, seq: u64) -> Result<PathBuf> {
    let id = rec.data.task.id;
    let dir = save_dir_path(&rec.data.save_dir);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建保存目录失败：{}", dir.display()))?;

    let staging = staging_path(id, &dir);
    // 上次中断留下的分片不参与续传（差异 2），清掉重新开始，避免半截 part 混入
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)
        .with_context(|| format!("创建临时目录失败：{}", staging.display()))?;

    let flat = flat_file_name(&rec.data.task.name);
    let url = rec.data.task.url.clone();
    let headers = rec.data.headers.clone();
    let threads = rec.data.threads.clamp(1, 16384) as usize;

    let result = download::fetch_to_file_parallel(
        &url,
        &flat,
        &staging,
        &headers,
        threads,
        |progress| {
            mgr.report_progress(id, seq, progress.downloaded, progress.total.unwrap_or(0));
        },
    )
    .await;

    let produced = match result {
        Ok(path) => path,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e.context("内置分片下载失败"));
        }
    };

    let target = prepare_save_target(&dir, &rec.data.task.name)?;
    let target = move_file(&produced, &target)?;
    let _ = std::fs::remove_dir_all(&staging);
    Ok(target)
}

// ---------------------------------------------------------------------------
// aria2 / gopeed 引擎
// ---------------------------------------------------------------------------

/// 「引擎不可用」的专用错误：只有这类错误才回退内置下载（网络/任务失败不回退）。
#[derive(Debug)]
struct EngineUnavailable(String);

impl std::fmt::Display for EngineUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for EngineUnavailable {}

/// aria2 引擎：启动本机 aria2c（随机端口 RPC）→ addUri → 轮询 tellStatus → 移动到最终路径。
///
/// 与 Kotlin 差异：引擎按任务内联启动，任务结束/暂停即退出（文件头差异 4）。
async fn aria2_transfer(mgr: &TaskManager, rec: &TaskRecord, seq: u64) -> Result<PathBuf> {
    let id = rec.data.task.id;
    let dir = save_dir_path(&rec.data.save_dir);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建保存目录失败：{}", dir.display()))?;
    let flat = flat_file_name(&rec.data.task.name);

    let engine = aria2::Aria2::shared().await.map_err(|e| {
        anyhow::Error::new(EngineUnavailable(format!("aria2 引擎不可用：{e:#}")))
    })?;
    let gid = engine
        .add_uri_with_threads(
            &rec.data.task.url,
            &flat,
            &rec.data.headers,
            Some(&dir),
            rec.data.threads,
        )
        .await
        .context("提交任务到 aria2 失败")?;
    eprintln!("[tasks] 任务 {id} 已提交 aria2 gid={gid}");

    loop {
        let status = engine
            .tell_status(&gid)
            .await
            .context("查询 aria2 任务状态失败")?;
        mgr.report_progress(id, seq, status.completed, status.total);
        match status.status.as_str() {
            "complete" => break,
            "error" | "removed" => {
                bail!("aria2 任务结束（{}）：{}", status.status, status.error)
            }
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    let produced = dir.join(&flat);
    if !produced.is_file() {
        bail!("aria2 报告完成但找不到文件：{}", produced.display());
    }
    let target = prepare_save_target(&dir, &rec.data.task.name)?;
    let target = move_file(&produced, &target)?;
    Ok(target)
}

/// gopeed 引擎：启动本机 gopeed（随机端口 REST）→ 建任务 → 轮询进度 → 移动到最终路径。
///
/// 与 Kotlin 差异：引擎按任务内联启动，任务结束/暂停即退出（文件头差异 4）。
async fn gopeed_transfer(mgr: &TaskManager, rec: &TaskRecord, seq: u64) -> Result<PathBuf> {
    let id = rec.data.task.id;
    let dir = save_dir_path(&rec.data.save_dir);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建保存目录失败：{}", dir.display()))?;
    let flat = flat_file_name(&rec.data.task.name);

    let engine = gopeed::Gopeed::shared().await.map_err(|e| {
        anyhow::Error::new(EngineUnavailable(format!("gopeed 引擎不可用：{e:#}")))
    })?;
    let external_id = engine
        .add_task_with_threads(
            &rec.data.task.url,
            &flat,
            &rec.data.headers,
            Some(&dir),
            rec.data.threads,
        )
        .await
        .context("提交任务到 gopeed 失败")?;
    eprintln!("[tasks] 任务 {id} 已提交 gopeed taskId={external_id}");

    loop {
        let status = engine
            .tell_task(&external_id)
            .await
            .context("查询 gopeed 任务状态失败")?;
        mgr.report_progress(id, seq, status.downloaded, status.total);
        match status.status.as_str() {
            "done" | "complete" | "finished" => break,
            "error" | "failed" => bail!("gopeed 任务失败（{}）", status.status),
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let produced = dir.join(&flat);
    if !produced.is_file() {
        bail!("gopeed 报告完成但找不到文件：{}", produced.display());
    }
    let target = prepare_save_target(&dir, &rec.data.task.name)?;
    let target = move_file(&produced, &target)?;
    Ok(target)
}

// ---------------------------------------------------------------------------
// HLS（复用 `crate::hls`，见文件头差异 6）
// ---------------------------------------------------------------------------

/// 判断是否 HLS 播放列表 URL（对齐 Kotlin `contains(".m3u8") || contains(".m3u")`）。
fn is_hls_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains(".m3u8") || lower.contains(".m3u")
}

/// HLS 下载：交给 `crate::hls::download_hls`（解析播放列表 → 分片并发下载 → 合并）。
///
/// - 先下到保存目录下的临时 staging，完成后移动到「同名自动编号」的最终路径；
/// - HTTPS 校验、跨源敏感头裁剪、重定向、`EXT-X-MAP`、加密流/BYTERANGE 拒绝都在 hls.rs 里；
/// - `hls.rs` 的进度回调是 `(已下载, 预计总量)`，直接接进任务的 downloaded/total/速度体系。
async fn hls_transfer(mgr: &TaskManager, rec: &TaskRecord, seq: u64) -> Result<PathBuf> {
    let id = rec.data.task.id;
    let dir = save_dir_path(&rec.data.save_dir);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建保存目录失败：{}", dir.display()))?;
    let staging = staging_path(id, &dir);
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)
        .with_context(|| format!("创建临时目录失败：{}", staging.display()))?;

    let flat = flat_file_name(&rec.data.task.name);
    // hls.rs 内部会把并发数夹到 1..=16
    let concurrency = rec.data.threads.clamp(1, 16) as usize;
    let result = crate::hls::download_hls(
        &rec.data.task.url,
        &flat,
        &staging,
        &rec.data.headers,
        concurrency,
        |downloaded, total| {
            mgr.report_progress(id, seq, downloaded, total);
        },
    )
    .await;

    let produced = match result {
        Ok(path) => path,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e.context("HLS 下载失败"));
        }
    };
    let target = prepare_save_target(&dir, &rec.data.task.name)?;
    let target = move_file(&produced, &target)?;
    let _ = std::fs::remove_dir_all(&staging);
    Ok(target)
}

/// 去掉 URL 的 query / fragment（推导文件名用）。
fn strip_query(url: &str) -> &str {
    url.split(|c| c == '?' || c == '#').next().unwrap_or(url)
}

// ---------------------------------------------------------------------------
// 文件名 / 保存路径工具（对齐 DesktopSaver + DownloadFileNames 的核心行为）
// ---------------------------------------------------------------------------

/// 任务文件名：空白时从 URL 推导；统一分隔符并清洗 Windows 非法字符；保留相对子目录。
fn normalize_task_name(file_name: &str, url: &str) -> String {
    let raw = if file_name.trim().is_empty() {
        guess_name_from_url(url).unwrap_or_else(|| format!("download_{}", now_millis()))
    } else {
        file_name.trim().to_string()
    };
    let sanitized = sanitize_relative_path(&raw);
    if sanitized.is_empty() {
        format!("download_{}", now_millis())
    } else {
        sanitized
    }
}

/// 从 URL 推导文件名（去 query/fragment，URL 解码，清洗非法字符）。
fn guess_name_from_url(url: &str) -> Option<String> {
    let no_query = strip_query(url);
    let segment = no_query.rsplit('/').next().unwrap_or("");
    if segment.is_empty() {
        return None;
    }
    let decoded = urlencoding::decode(segment)
        .map(|cow| cow.into_owned())
        .unwrap_or_else(|_| segment.to_string());
    let cleaned = sanitize_component(&decoded);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// 清洗相对路径：`\` → `/`，逐段清洗，丢弃空段 / `.` / `..`。
fn sanitize_relative_path(raw: &str) -> String {
    let normalized = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        let cleaned = sanitize_component(part);
        if cleaned.is_empty() {
            continue;
        }
        parts.push(cleaned);
    }
    parts.join("/")
}

/// 清洗单个路径分量：替换 Windows 非法字符，去掉首尾空白 / 末尾点，处理保留设备名。
fn sanitize_component(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let invalid = ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*');
        cleaned.push(if invalid { '_' } else { ch });
    }
    let trimmed = cleaned.trim().trim_end_matches('.').trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Windows 保留设备名（CON/PRN/AUX/NUL/COM1..LPT9）：加下划线前缀，避免创建失败
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let reserved = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    );
    if reserved {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// 扁平文件名（staging / 引擎 out 选项用）：只取最后一段。
fn flat_file_name(name: &str) -> String {
    let flat = name
        .replace('\\', "/")
        .rsplit('/')
        .find(|part| !part.trim().is_empty())
        .map(sanitize_component)
        .unwrap_or_default();
    if flat.is_empty() {
        format!("download_{}", now_millis())
    } else {
        flat
    }
}

/// 解析最终保存路径：清洗文件名 → 需要时创建子目录（文件夹下载保持目录结构）→ 同名自动编号。
fn prepare_save_target(dir: &Path, file_name: &str) -> Result<PathBuf> {
    let relative = sanitize_relative_path(file_name);
    let relative = if relative.is_empty() {
        format!("download_{}", now_millis())
    } else {
        relative
    };
    let parts: Vec<&str> = relative.split('/').collect();
    let mut parent = dir.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        parent = parent.join(part);
    }
    std::fs::create_dir_all(&parent)
        .with_context(|| format!("创建保存目录失败：{}", parent.display()))?;
    let name = parts.last().copied().unwrap_or("download.bin");
    Ok(unique_target(&parent, name))
}

/// 同名自动编号（对齐 `DesktopSaver.uniqueFile`）：`a.mp4` → `a (1).mp4` → `a (2).mp4`。
fn unique_target(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index + 1..]),
        _ => (name, ""),
    };
    for index in 1..10_000u32 {
        let candidate = if ext.is_empty() {
            dir.join(format!("{stem} ({index})"))
        } else {
            dir.join(format!("{stem} ({index}).{ext}"))
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}.{ext}", now_millis()))
}

/// 把下载好的临时文件移动到最终路径（同卷 rename 优先；跨卷回落 copy + remove）。
///
/// 返回实际使用的目标路径：若目标名被并发任务抢先占用，会按同名编号再取一个
/// （`DesktopSaver.uniqueFile` 的 exists → rename 之间仍有极小竞态窗口，这里兜住）。
fn move_file(source: &Path, target: &Path) -> Result<PathBuf> {
    let mut target = target.to_path_buf();
    for _ in 0..64 {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        match std::fs::rename(source, &target) {
            Ok(()) => return Ok(target),
            Err(_) if target.exists() => {
                // 目标文件已被别人创建：换一个编号再试
                let parent = target
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "download.bin".to_string());
                target = unique_target(&parent, &name);
            }
            Err(_) => {
                // 跨卷 / 文件系统不支持 rename：复制后删除源文件
                std::fs::copy(source, &target)
                    .with_context(|| format!("保存文件失败：{}", target.display()))?;
                let _ = std::fs::remove_file(source);
                return Ok(target);
            }
        }
    }
    bail!(
        "保存文件失败：重名冲突过多（{}）",
        target.display()
    )
}

// ---------------------------------------------------------------------------
// 持久化
// ---------------------------------------------------------------------------

/// 应用数据目录：`%LOCALAPPDATA%\yunx-rs`（与 aria2.rs / gopeed.rs 的约定一致）。
fn data_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(base) => PathBuf::from(base).join("yunx-rs"),
        None => PathBuf::from("yunx-rs"),
    }
}

/// 任务持久化文件路径：`%LOCALAPPDATA%\yunx-rs\tasks.json`。
fn tasks_file_path() -> PathBuf {
    data_dir().join("tasks.json")
}

/// 默认保存目录：`%USERPROFILE%\Downloads`（对齐 `DesktopSaver.defaultDir()`）。
fn default_save_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let dir = PathBuf::from(home).join("Downloads");
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    std::env::temp_dir()
}

/// 并发上限：env `YUNX_CONCURRENCY` 覆盖，默认 3（clamp 1..=32）。
fn concurrency_from_env() -> usize {
    std::env::var("YUNX_CONCURRENCY")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .map(|value| value.clamp(1, MAX_THREADS as usize))
        .unwrap_or(DEFAULT_CONCURRENCY)
}

/// 保存目录参数 → PathBuf（空值回落到默认目录）。
fn save_dir_path(save_dir: &str) -> PathBuf {
    let trimmed = save_dir.trim();
    if trimmed.is_empty() {
        default_save_dir()
    } else {
        PathBuf::from(trimmed)
    }
}

/// 任务临时分片目录：`<保存目录>/.yunx_rs_<id>.tmp`。
fn staging_path(id: u64, save_dir: &Path) -> PathBuf {
    save_dir.join(format!(".yunx_rs_{id}.tmp"))
}

/// 删除任务时清理临时分片目录。
fn cleanup_staging(data: &StoredTask) {
    let dir = save_dir_path(&data.save_dir);
    let staging = staging_path(data.task.id, &dir);
    if staging.exists() {
        if let Err(e) = std::fs::remove_dir_all(&staging) {
            eprintln!("[tasks] 清理临时目录失败 {}：{e}", staging.display());
        }
    }
}

/// 从磁盘加载任务；损坏的单条记录跳过，不拖垮整个列表（对齐 JsonDownloadTaskStore 的容错）。
fn read_tasks_json(path: &Path) -> Vec<StoredTask> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!("[tasks] 读取任务文件失败 {}：{e}", path.display());
            return Vec::new();
        }
    };
    if text.trim().is_empty() {
        return Vec::new();
    }
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(e) => {
            eprintln!("[tasks] 解析任务文件失败 {}：{e}", path.display());
            return Vec::new();
        }
    };
    let Some(items) = value.as_array() else {
        eprintln!("[tasks] 任务文件不是 JSON 数组：{}", path.display());
        return Vec::new();
    };
    let mut tasks = Vec::with_capacity(items.len());
    for item in items {
        match serde_json::from_value::<StoredTask>(item.clone()) {
            Ok(task) => tasks.push(task),
            Err(e) => eprintln!("[tasks] 跳过损坏的任务记录：{e}"),
        }
    }
    tasks
}

fn write_tasks_json(path: &Path, records: &[&StoredTask]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建任务目录失败：{}", parent.display()))?;
        }
    }
    let json = serde_json::to_string_pretty(records).context("序列化任务列表失败")?;
    std::fs::write(path, json)
        .with_context(|| format!("写入任务文件失败：{}", path.display()))?;
    Ok(())
}

/// 落盘当前状态（持有状态锁时调用；文件很小，同步写可接受）。
///
/// 持久化失败只记日志、不阻断下载（内存状态仍然正确，下次变更再写）。
fn persist(tasks_path: &Path, state: &State) {
    let records: Vec<&StoredTask> = state.tasks.values().map(|r| &r.data).collect();
    if let Err(e) = write_tasks_json(tasks_path, &records) {
        eprintln!("[tasks] 持久化失败（忽略）：{e:#}");
    }
}

/// 加载状态并修正在途任务：running/queued → paused（对齐 `markInterruptedAsPaused`）。
fn load_state(tasks_path: &Path) -> State {
    let stored = read_tasks_json(tasks_path);
    let mut tasks = BTreeMap::new();
    let mut max_id = 0u64;
    for mut data in stored {
        if data.task.id == 0 {
            eprintln!("[tasks] 跳过 id=0 的损坏记录");
            continue;
        }
        if !is_known_status(&data.task.status) {
            eprintln!(
                "[tasks] 任务 {} 状态未知（{}），按 paused 处理",
                data.task.id, data.task.status
            );
            data.task.status = STATUS_PAUSED.to_string();
        }
        if data.task.status == STATUS_RUNNING || data.task.status == STATUS_QUEUED {
            data.task.status = STATUS_PAUSED.to_string();
        }
        data.task.speed = 0;
        if data.threads == 0 {
            data.threads = 8;
        }
        if data.save_dir.trim().is_empty() {
            data.save_dir = default_save_dir().to_string_lossy().into_owned();
        }
        max_id = max_id.max(data.task.id);
        tasks.insert(data.task.id, TaskRecord::from_stored(data));
    }
    State {
        tasks,
        next_id: max_id.saturating_add(1).max(1),
        runs: HashMap::new(),
        seq: 0,
    }
}

fn is_known_status(status: &str) -> bool {
    matches!(
        status,
        STATUS_QUEUED | STATUS_RUNNING | STATUS_PAUSED | STATUS_DONE | STATUS_ERROR | STATUS_CANCELED
    )
}

// ---------------------------------------------------------------------------
// 状态机
// ---------------------------------------------------------------------------

/// 对任务应用状态机动作，返回是否发生变化（纯函数，便于单测）。
///
/// 状态流转（对齐契约）：
/// - pause：queued/running → paused
/// - resume：paused/error/canceled → queued（进度归零，内置分片器从头下，见文件头差异 2）
/// - cancel：queued/running/paused/error → canceled
/// - retry：error/canceled → queued（进度归零）
fn apply_action(task: &mut Task, action: Action) -> bool {
    match action {
        Action::Pause => match task.status.as_str() {
            STATUS_QUEUED | STATUS_RUNNING => {
                task.status = STATUS_PAUSED.to_string();
                true
            }
            _ => false,
        },
        Action::Resume => match task.status.as_str() {
            STATUS_PAUSED | STATUS_ERROR | STATUS_CANCELED => {
                task.status = STATUS_QUEUED.to_string();
                task.downloaded = 0;
                task.speed = 0;
                task.error.clear();
                true
            }
            _ => false,
        },
        Action::Cancel => match task.status.as_str() {
            STATUS_QUEUED | STATUS_RUNNING | STATUS_PAUSED | STATUS_ERROR => {
                task.status = STATUS_CANCELED.to_string();
                task.speed = 0;
                true
            }
            _ => false,
        },
        Action::Retry => match task.status.as_str() {
            STATUS_ERROR | STATUS_CANCELED => {
                task.status = STATUS_QUEUED.to_string();
                task.downloaded = 0;
                task.speed = 0;
                task.error.clear();
                task.save_path.clear();
                true
            }
            _ => false,
        },
    }
}

/// 引擎名归一化：未知引擎回退 builtin（并打日志，便于排查前端传错值）。
fn normalize_engine(engine: &str) -> String {
    let normalized = engine.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "builtin" | "built-in" | "internal" | "内建" | "内置" => DEFAULT_ENGINE.to_string(),
        "aria2" => "aria2".to_string(),
        "gopeed" => "gopeed".to_string(),
        other => {
            eprintln!("[tasks] 未知下载引擎 `{other}`，回退 builtin");
            DEFAULT_ENGINE.to_string()
        }
    }
}

// ---------------------------------------------------------------------------
// 杂项
// ---------------------------------------------------------------------------

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 发一次进度回调（释放状态锁之后调用；回调 panic 不影响下载任务）。
fn emit(inner: &Inner, task: Task) {
    let callback = lock(&inner.progress_cb).clone();
    if let Some(callback) = callback {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(&task)));
        if result.is_err() {
            eprintln!("[tasks] 进度回调 panic（已忽略），任务 id={}", task.id);
        }
    }
}

/// 按 id 发回调（任务不存在时静默）。
fn emit_id(inner: &Inner, id: u64) {
    let task = {
        let st = lock(&inner.state);
        st.tasks.get(&id).map(|r| r.data.task.clone())
    };
    if let Some(task) = task {
        emit(inner, task);
    }
}

// ---------------------------------------------------------------------------
// 单测：状态机 / 序列化与持久化 / 速度窗口 / 文件名与保存路径 / HLS 解析
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    // -----------------------------------------------------------------
    // 本地 HTTP 测试服务器（支持 Range / 按路径路由 / 固定延迟）
    // -----------------------------------------------------------------

    #[derive(Clone)]
    struct TestRoute {
        path: String,
        body: Vec<u8>,
        delay: Duration,
    }

    impl TestRoute {
        fn new(path: &str, body: Vec<u8>) -> Self {
            TestRoute {
                path: path.to_string(),
                body,
                delay: Duration::ZERO,
            }
        }

        fn with_delay(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }
    }

    /// 启动一个极简 HTTP/1.1 服务器，返回 `http://127.0.0.1:<port>`。
    ///
    /// 支持 `Range: bytes=s-e`（返回 206 + Content-Range，供分片下载器探测/下片），
    /// 无 Range 时返回 200 全量。连接头带 `Connection: close`，每个连接一个线程。
    fn spawn_http_server(routes: Vec<TestRoute>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let addr = listener.local_addr().expect("test server addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let routes = routes.clone();
                std::thread::spawn(move || {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    loop {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                request.extend_from_slice(&chunk[..n]);
                                if request.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                        }
                    }
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let mut lines = text.lines();
                    let Some(request_line) = lines.next() else { return };
                    let path = request_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let Some(route) = routes.iter().find(|route| route.path == path) else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        return;
                    };
                    if !route.delay.is_zero() {
                        std::thread::sleep(route.delay);
                    }
                    let payload = &route.body;
                    let total = payload.len() as u64;

                    // 解析 Range 头
                    let mut range: Option<(u64, u64)> = None;
                    for line in lines {
                        let Some((name, value)) = line.split_once(':') else {
                            continue;
                        };
                        if !name.trim().eq_ignore_ascii_case("range") {
                            continue;
                        }
                        let Some(spec) = value.trim().strip_prefix("bytes=") else {
                            continue;
                        };
                        let mut parts = spec.split('-');
                        let start = parts
                            .next()
                            .and_then(|s| s.trim().parse::<u64>().ok());
                        let end = parts
                            .next()
                            .and_then(|s| s.trim().parse::<u64>().ok());
                        if let Some(start) = start {
                            let end = end
                                .unwrap_or(total.saturating_sub(1))
                                .min(total.saturating_sub(1));
                            if start <= end {
                                range = Some((start, end));
                            }
                        }
                    }

                    let (status, body) = match range {
                        Some((start, end)) => (
                            "206 Partial Content",
                            payload[start as usize..=end as usize].to_vec(),
                        ),
                        None => ("200 OK", payload.clone()),
                    };
                    let content_range = match range {
                        Some((start, end)) => {
                            format!("Content-Range: bytes {start}-{end}/{total}\r\n")
                        }
                        None => String::new(),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n{content_range}Connection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                });
            }
        });
        format!("http://{addr}")
    }

    /// 构造可校验内容的确定性字节流。
    fn test_payload(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| seed.wrapping_add((i % 251) as u8))
            .collect()
    }

    /// 轮询等待所有任务结束（done / error / canceled），超时 panic。
    async fn wait_until_settled(manager: &TaskManager, timeout: Duration) -> Vec<Task> {
        let deadline = Instant::now() + timeout;
        loop {
            let tasks = manager.list();
            if tasks
                .iter()
                .all(|t| matches!(t.status.as_str(), STATUS_DONE | STATUS_ERROR | STATUS_CANCELED))
            {
                return tasks;
            }
            if Instant::now() >= deadline {
                panic!("等待下载任务结束超时：{tasks:#?}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn sample_task() -> Task {
        Task {
            id: 1,
            name: "a.mp4".to_string(),
            url: "https://example.com/a.mp4".to_string(),
            engine: "builtin".to_string(),
            status: STATUS_QUEUED.to_string(),
            total: 0,
            downloaded: 0,
            speed: 0,
            save_path: String::new(),
            error: String::new(),
            created_at: 1,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "yunx-rs-tasks-test-{}-{}-{tag}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// 状态机矩阵：暂停/继续/取消/重试的合法与非法迁移。
    #[test]
    fn state_machine_matrix() {
        let mut task = sample_task();

        // queued：可以暂停、可以取消；不能重试（没有失败）
        assert!(apply_action(&mut task, Action::Pause));
        assert_eq!(task.status, STATUS_PAUSED);
        assert!(!apply_action(&mut task, Action::Retry), "paused 不能直接重试");

        // paused：继续 → queued，且进度归零
        task.downloaded = 123;
        assert!(apply_action(&mut task, Action::Resume));
        assert_eq!(task.status, STATUS_QUEUED);
        assert_eq!(task.downloaded, 0);

        // queued：继续/暂停重复调用不再变化
        assert!(!apply_action(&mut task, Action::Resume));

        // error：可以重试 → queued，清 error/save_path
        task.status = STATUS_ERROR.to_string();
        task.error = "boom".to_string();
        task.save_path = "C:/x".to_string();
        task.downloaded = 10;
        assert!(!apply_action(&mut task, Action::Pause), "error 不能暂停");
        assert!(apply_action(&mut task, Action::Retry));
        assert_eq!(task.status, STATUS_QUEUED);
        assert!(task.error.is_empty());
        assert!(task.save_path.is_empty());
        assert_eq!(task.downloaded, 0);

        // running：取消 → canceled；done 不能取消
        task.status = STATUS_RUNNING.to_string();
        assert!(apply_action(&mut task, Action::Cancel));
        assert_eq!(task.status, STATUS_CANCELED);
        assert!(apply_action(&mut task, Action::Resume), "canceled 可以继续");

        task.status = STATUS_DONE.to_string();
        assert!(!apply_action(&mut task, Action::Cancel));
        assert!(!apply_action(&mut task, Action::Pause));
        assert_eq!(task.status, STATUS_DONE);
    }

    /// 序列化：Task 字段名符合前端契约；应用重启（running → paused）后能正确回读。
    #[test]
    fn serialize_and_reload() {
        let dir = temp_dir("persist");
        let path = dir.join("tasks.json");

        // 1) Task 的 JSON 字段名必须与 api-contract.md 一致
        let value = serde_json::to_value(sample_task()).unwrap();
        for key in [
            "id",
            "name",
            "url",
            "engine",
            "status",
            "total",
            "downloaded",
            "speed",
            "save_path",
            "error",
            "created_at",
        ] {
            assert!(value.get(key).is_some(), "Task JSON 缺字段 {key}");
        }
        assert_eq!(value["status"], "queued");

        // 2) StoredTask 落盘 + 回读
        let mut running = sample_task();
        running.id = 7;
        running.status = STATUS_RUNNING.to_string();
        running.created_at = 100;
        let stored = StoredTask {
            task: running,
            save_dir: "C:/Downloads".to_string(),
            threads: 8,
            headers: vec![("Cookie".to_string(), "k=v".to_string())],
        };
        write_tasks_json(&path, &[&stored]).expect("write tasks json");
        let loaded = read_tasks_json(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], stored, "StoredTask JSON 往返应保持一致");

        // 3) 进程重启：running 任务转 paused，next_id = max(id)+1
        let state = load_state(&path);
        let task = &state.tasks.get(&7).expect("task 7 应存在").data.task;
        assert_eq!(task.status, STATUS_PAUSED);
        assert_eq!(task.speed, 0);
        assert_eq!(state.next_id, 8);
        assert_eq!(state.tasks.len(), 1);

        // 4) 损坏记录不拖垮整体（写一条缺字段的垃圾 + 一条正常记录）
        let bad = serde_json::json!([{ "hello": 1 }, {
            "id": 9, "name": "n", "url": "u", "engine": "builtin",
            "status": "done", "total": 1, "downloaded": 1, "speed": 0,
            "save_path": "C:/n", "error": "", "created_at": 2
        }]);
        std::fs::write(&path, serde_json::to_string_pretty(&bad).unwrap()).unwrap();
        let reloaded = read_tasks_json(&path);
        assert_eq!(reloaded.len(), 1, "应跳过损坏记录、保留正常记录");
        assert_eq!(reloaded[0].task.id, 9);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 速度：最近 3 秒滑动窗口的字节差 / 秒。
    #[test]
    fn speed_meter_sliding_window() {
        let base = Instant::now();
        let mut meter = SpeedMeter::new();

        // 首个样本没有时间差 → 速度 0
        assert_eq!(meter.sample(base, 0), 0);
        // 每秒涨 1000 字节 → 稳定 1000 B/s
        assert_eq!(meter.sample(base + Duration::from_millis(1000), 1000), 1000);
        assert_eq!(meter.sample(base + Duration::from_millis(2000), 2000), 1000);
        // 恰好 3 秒：首样本仍在窗口内（窗口是「3 秒内」）→ 1000 B/s
        assert_eq!(meter.sample(base + Duration::from_millis(3000), 3000), 1000);
        // 4 秒：首样本被逐出，窗口基准前移到 1s → 仍是 1000 B/s
        assert_eq!(meter.sample(base + Duration::from_millis(4000), 4000), 1000);
        // 停滞 1.5 秒：窗口内字节差 1000 / 2500ms → 400 B/s（不会为负）
        assert_eq!(meter.sample(base + Duration::from_millis(5500), 4000), 400);
        // 长时间没有新字节：样本全部滑出窗口 → 0
        assert_eq!(meter.sample(base + Duration::from_millis(20000), 4000), 0);
    }

    /// 文件名清洗 / URL 推导 / 保存路径同名编号（对齐 DesktopSaver）。
    #[test]
    fn file_names_and_unique_target() {
        // URL 推导：去 query、URL 解码、清洗非法字符
        assert_eq!(
            guess_name_from_url("https://x.com/a/%E4%B8%AD%E6%96%87.mp4?token=1#frag"),
            Some("中文.mp4".to_string())
        );
        assert_eq!(
            guess_name_from_url("https://x.com/dir/bad:name?.bin"),
            Some("bad_name".to_string())
        );
        // 空白文件名兜底 → 从 URL 推导
        assert_eq!(
            normalize_task_name("   ", "https://x.com/f/report.pdf?sign=2"),
            "report.pdf"
        );
        // 子目录保留（文件夹下载保持目录结构）；非法路径段被丢弃
        assert_eq!(
            normalize_task_name("folder/sub/a.mp4", "https://x.com/z"),
            "folder/sub/a.mp4"
        );
        assert!(normalize_task_name("../..", "https://x.com/z").starts_with("download_"));

        // 同名自动编号
        let dir = temp_dir("unique");
        let first = prepare_save_target(&dir, "a.mp4").unwrap();
        assert_eq!(first.file_name().unwrap(), "a.mp4");
        std::fs::write(&first, b"x").unwrap();
        let second = prepare_save_target(&dir, "a.mp4").unwrap();
        assert_eq!(second.file_name().unwrap(), "a (1).mp4");
        // 子目录下载会自动建目录
        let nested = prepare_save_target(&dir, "sub/dir/b.bin").unwrap();
        assert!(nested.parent().unwrap().is_dir());
        assert_eq!(nested.file_name().unwrap(), "b.bin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// HLS URL 识别（.m3u8/.m3u，大小写不敏感）与 URL 去 query 的文件名推导。
    #[test]
    fn hls_url_detection() {
        assert!(is_hls_url("https://a.com/x/index.m3u8?t=1"));
        assert!(is_hls_url("https://a.com/x/PLAY.M3U"));
        assert!(!is_hls_url("https://a.com/x/file.mp4"));
        assert_eq!(
            strip_query("https://a.com/x/index.m3u8?token=1#frag"),
            "https://a.com/x/index.m3u8"
        );
        // 文件名推导时 query 不能混进文件名
        assert_eq!(
            guess_name_from_url("https://a.com/hls/play.m3u8?token=secret"),
            Some("play.m3u8".to_string())
        );
    }

    /// 端到端：队列 + 并发上限 + 分片下载 + 进度回调 + 持久化 + 删除本地文件。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queue_download_persist_remove_end_to_end() {
        let dir = temp_dir("e2e-queue");
        let tasks_path = dir.join("tasks.json");
        let payload = test_payload(3 * 1024 * 1024 + 12345, 7);
        let server = spawn_http_server(vec![TestRoute::new("/file.bin", payload.clone())]);
        let manager = TaskManager::new_with_path(tasks_path.clone());

        // 收集进度事件，验证「每 ≥500ms 或状态变化时回调」
        let events = Arc::new(Mutex::new(Vec::<Task>::new()));
        {
            let events = events.clone();
            manager.set_progress_callback(Box::new(move |task| {
                lock(&events).push(task.clone());
            }));
        }

        // 连加 4 个任务：默认并发 3，运行中的任务数绝不能超过并发上限
        let save_dir = dir.join("out").to_string_lossy().into_owned();
        let mut ids = Vec::new();
        for index in 0..4u32 {
            let id = manager
                .add(
                    format!("{server}/file.bin"),
                    format!("t{index}.bin"),
                    vec![("X-Test".to_string(), "1".to_string())],
                    save_dir.clone(),
                    "builtin".to_string(),
                    2,
                )
                .await
                .expect("add task");
            ids.push(id);
        }
        assert_eq!(manager.list().len(), 4);
        let running = manager
            .list()
            .iter()
            .filter(|t| t.status == STATUS_RUNNING)
            .count();
        assert!(
            running <= manager.inner.concurrency,
            "运行数 {running} 超过并发上限 {}",
            manager.inner.concurrency
        );

        let settled = wait_until_settled(&manager, Duration::from_secs(30)).await;
        for task in &settled {
            assert_eq!(task.status, STATUS_DONE, "任务失败：{task:?}");
            assert!(task.error.is_empty(), "成功任务不应有 error：{task:?}");
            let saved = Path::new(&task.save_path);
            assert!(saved.is_file(), "保存文件不存在：{}", task.save_path);
            assert_eq!(std::fs::read(saved).unwrap(), payload, "文件内容应一致");
            assert_eq!(task.total as usize, payload.len());
            assert_eq!(task.downloaded, task.total);
            assert!(
                saved.starts_with(dir.join("out")),
                "应按 save_dir 保存：{}",
                task.save_path
            );
        }
        // 每个任务都应收到 running 与 done 事件
        {
            let events = lock(&events);
            assert!(!events.is_empty(), "应触发进度回调");
            for id in &ids {
                let for_id: Vec<&Task> = events.iter().filter(|task| task.id == *id).collect();
                assert!(!for_id.is_empty(), "任务 {id} 没有进度事件");
                assert!(for_id.iter().any(|t| t.status == STATUS_RUNNING));
                assert!(for_id.iter().any(|t| t.status == STATUS_DONE));
            }
        }
        // 持久化：重新加载应看到 4 条 done 任务，内部字段（headers/线程数/保存目录）也在
        {
            let state = load_state(&tasks_path);
            assert_eq!(state.tasks.len(), 4);
            assert_eq!(state.next_id, 5);
            let record = state.tasks.get(&ids[0]).expect("持久化记录");
            assert_eq!(record.data.task.status, STATUS_DONE);
            assert_eq!(record.data.threads, 2);
            assert_eq!(
                record.data.headers,
                vec![("X-Test".to_string(), "1".to_string())]
            );
            assert!(record.data.save_dir.contains("out"));
        }
        // 删除任务：delete_local=false 只删记录；true 同时删本地文件
        let saved0 = settled
            .iter()
            .find(|t| t.id == ids[0])
            .unwrap()
            .save_path
            .clone();
        manager.remove(ids[0], false);
        assert_eq!(manager.list().len(), 3);
        assert!(Path::new(&saved0).is_file(), "delete_local=false 不应删文件");
        manager.remove(ids[1], true);
        let saved1 = settled
            .iter()
            .find(|t| t.id == ids[1])
            .unwrap()
            .save_path
            .clone();
        assert!(!Path::new(&saved1).exists(), "delete_local=true 应删文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 端到端：暂停（中断网络）→ 恢复（重新开始）→ 完成；取消与重试的状态流转。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_resume_cancel_retry_end_to_end() {
        let dir = temp_dir("e2e-pause");
        let payload = test_payload(2 * 1024 * 1024 + 999, 11);
        // 每个请求延迟 400ms：保证 pause 一定落在下载过程中（不会整任务已经下完）
        let server = spawn_http_server(vec![
            TestRoute::new("/slow.bin", payload.clone()).with_delay(Duration::from_millis(400))
        ]);
        let manager = TaskManager::new_with_path(dir.join("tasks.json"));
        let save_dir = dir.to_string_lossy().into_owned();

        let id = manager
            .add(
                format!("{server}/slow.bin"),
                "slow.bin".to_string(),
                vec![],
                save_dir.clone(),
                "builtin".to_string(),
                2,
            )
            .await
            .expect("add slow task");
        // pump 在 add 返回前已把状态置 running
        assert_eq!(manager.list()[0].status, STATUS_RUNNING);
        manager.pause(id);
        let paused = manager
            .list()
            .into_iter()
            .find(|t| t.id == id)
            .expect("paused task");
        assert_eq!(paused.status, STATUS_PAUSED);
        // 暂停后等待一会：abort 应已生效，状态与进度都不应再变
        tokio::time::sleep(Duration::from_millis(300)).await;
        let still_paused = manager
            .list()
            .into_iter()
            .find(|t| t.id == id)
            .expect("paused task");
        assert_eq!(still_paused.status, STATUS_PAUSED);
        assert_eq!(still_paused.downloaded, paused.downloaded);

        // 恢复（差异 2：内置分片器从头重下）→ 最终完成
        manager.resume(id);
        let settled = wait_until_settled(&manager, Duration::from_secs(30)).await;
        let task = settled.iter().find(|t| t.id == id).expect("resumed task");
        assert_eq!(task.status, STATUS_DONE, "恢复后应完成：{task:?}");
        assert_eq!(std::fs::read(&task.save_path).unwrap(), payload);

        // 取消：canceled 后不应再自动跑
        let id2 = manager
            .add(
                format!("{server}/slow.bin"),
                "slow2.bin".to_string(),
                vec![],
                save_dir.clone(),
                "builtin".to_string(),
                2,
            )
            .await
            .expect("add cancel task");
        manager.cancel(id2);
        let canceled = manager
            .list()
            .into_iter()
            .find(|t| t.id == id2)
            .expect("canceled task");
        assert_eq!(canceled.status, STATUS_CANCELED);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            manager
                .list()
                .into_iter()
                .find(|t| t.id == id2)
                .unwrap()
                .status,
            STATUS_CANCELED
        );

        // 重试 canceled → queued → 最终 done
        manager.retry(id2);
        let settled = wait_until_settled(&manager, Duration::from_secs(30)).await;
        let retried = settled.iter().find(|t| t.id == id2).expect("retried task");
        assert_eq!(retried.status, STATUS_DONE, "重试后应完成：{retried:?}");
        assert_eq!(std::fs::read(&retried.save_path).unwrap(), payload);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// HLS 分发：.m3u8 任务交给 `crate::hls`；hls.rs 的安全策略会拒绝明文 http，
    /// 这里验证「HLS 分支确实被走到」且错误被正确落到任务 error（不产出本地文件）。
    ///
    /// 正向 HLS 下载（https 播放列表 → 分片合并）的端到端验证在 hls.rs 自己的单测覆盖，
    /// 本地测试服务器没有 TLS 证书，无法构造合法的 https 播放列表。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hls_dispatch_rejects_plain_http_end_to_end() {
        let dir = temp_dir("e2e-hls");
        let master =
            b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000\nmedia.m3u8\n".to_vec();
        let server = spawn_http_server(vec![TestRoute::new("/hls/master.m3u8", master)]);
        let manager = TaskManager::new_with_path(dir.join("tasks.json"));
        let id = manager
            .add(
                format!("{server}/hls/master.m3u8"),
                "video.mp4".to_string(),
                vec![],
                dir.to_string_lossy().into_owned(),
                "builtin".to_string(),
                4,
            )
            .await
            .expect("add hls task");
        let settled = wait_until_settled(&manager, Duration::from_secs(30)).await;
        let task = settled.iter().find(|t| t.id == id).expect("hls task");
        assert_eq!(task.status, STATUS_ERROR, "http 的 HLS 应报错：{task:?}");
        assert!(
            task.error.contains("HTTPS"),
            "错误信息应说明只接受 HTTPS：{}",
            task.error
        );
        assert!(!Path::new(&task.save_path).exists(), "失败不应留下输出文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 同步上下文（无 tokio 运行时）调用 resume：退路运行时也能启动下载任务。
    ///
    /// 覆盖 Tauri「同步 command」场景：没有当前运行时上下文时 pump 会自建后台运行时，
    /// 保证「恢复」不会被静默吞掉（任务停在 queued 永远不跑）。
    #[test]
    fn sync_context_resume_uses_fallback_runtime() {
        let dir = temp_dir("sync-fallback");
        let payload = test_payload(2 * 1024 * 1024 + 1, 5);
        let server = spawn_http_server(vec![TestRoute::new("/f.bin", payload.clone())]);
        let tasks_path = dir.join("tasks.json");
        // 直接落一条 paused 任务（模拟上次退出时被标记为中断的任务）
        let stored = StoredTask {
            task: Task {
                id: 1,
                name: "f.bin".to_string(),
                url: format!("{server}/f.bin"),
                engine: "builtin".to_string(),
                status: STATUS_PAUSED.to_string(),
                total: 0,
                downloaded: 0,
                speed: 0,
                save_path: String::new(),
                error: String::new(),
                created_at: 1,
            },
            save_dir: dir.join("out").to_string_lossy().into_owned(),
            threads: 2,
            headers: vec![],
        };
        write_tasks_json(&tasks_path, &[&stored]).expect("seed tasks json");
        let manager = TaskManager::new_with_path(tasks_path);
        assert!(
            tokio::runtime::Handle::try_current().is_err(),
            "普通 #[test] 里不应有 tokio 运行时上下文"
        );

        manager.resume(1);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let task = manager.list().into_iter().next().expect("task");
            if task.status == STATUS_DONE {
                assert_eq!(std::fs::read(&task.save_path).unwrap(), payload);
                break;
            }
            assert_ne!(task.status, STATUS_ERROR, "同步上下文恢复失败：{task:?}");
            assert!(Instant::now() < deadline, "同步上下文恢复超时：{task:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
