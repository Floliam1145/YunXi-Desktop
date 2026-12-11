#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;
use std::sync::Arc;
use tauri::{Emitter, Manager};

#[derive(Serialize)]
struct PanFileDto {
    fid: String,
    file_name: String,
    size: u64,
    dir: bool,
}

// ---------------- 解析 / 下载 ----------------

/// URL → 账号库平台 id（PanKind → cloud 平台 id）。
fn platform_of_url(url: &str) -> Option<String> {
    yunx_core::pan::detect(url).map(|k| match k {
        yunx_core::pan::PanKind::Quark => "quark",
        yunx_core::pan::PanKind::UC => "uc",
        yunx_core::pan::PanKind::Baidu => "baidu",
        yunx_core::pan::PanKind::C139 => "c139",
        yunx_core::pan::PanKind::GuangYa => "guangya",
        yunx_core::pan::PanKind::Lanzou => "lanzou",
        yunx_core::pan::PanKind::Pan115 => "pan115",
        yunx_core::pan::PanKind::Pan123 => "pan123",
        yunx_core::pan::PanKind::Pan189 => "pan189",
        yunx_core::pan::PanKind::Xunlei => "xunlei",
        yunx_core::pan::PanKind::GitHub => "",
    })
    .filter(|s: &&str| !s.is_empty())
    .map(|s| s.to_string())
}

/// 打开数据目录（资源管理器）。
#[tauri::command]
fn open_data_dir() {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("yunx-rs");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::process::Command::new("explorer").arg(dir).spawn();
}

/// 选择目录（前端 dialog 插件不可用时的后端兜底：用 PowerShell 目录选择框，阻塞）。
#[tauri::command]
fn pick_directory() -> Option<String> {
    let script = r#"Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description='选择下载目录'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.SelectedPath }"#;
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", script])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

#[tauri::command]
fn pan_kind(share_url: String) -> Option<String> {
    yunx_core::pan::detect(&share_url).map(|k| k.name().to_string())
}

#[tauri::command]
async fn pan_list(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    share_url: String,
    cookie: String,
    pdir_fid: String,
) -> Result<Vec<PanFileDto>, String> {
    let cookie = if cookie.trim().is_empty() {
        platform_of_url(&share_url)
            .map(|p| accounts.to_cookie(&p))
            .unwrap_or_default()
    } else {
        cookie
    };
    let files = yunx_core::pan_dispatch::list(&share_url, &cookie, &pdir_fid)
        .await
        .map_err(|e| e.to_string())?;
    Ok(files
        .into_iter()
        .map(|f| PanFileDto {
            fid: f.fid,
            file_name: f.name,
            size: f.size,
            dir: f.dir,
        })
        .collect())
}

#[tauri::command]
fn github_parse(url: String) -> Result<serde_json::Value, String> {
    let f = yunx_core::github::parse(&url).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "url": f.url, "file_name": f.file_name }))
}

fn emit_progress(app: &tauri::AppHandle, file_name: &str, downloaded: u64, total: Option<u64>) {
    let _ = app.emit(
        "download-progress",
        serde_json::json!({
            "file_name": file_name,
            "downloaded": downloaded,
            "total": total,
        }),
    );
}

/// 获取下载直链（解析页进度对话框用）：
/// 夸克默认免转存；设置里关掉免转存时走「转存 → 等任务 → 取链」，
/// 失败时返回 `canRetryNoSave=true` 让前端提示「改用免转存下载」。
#[tauri::command]
async fn pan_prepare_link(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    share_url: String,
    cookie: String,
    pdir_fid: String,
    file_index: usize,
    force_no_save: bool,
) -> Result<serde_json::Value, String> {
    let platform = platform_of_url(&share_url).unwrap_or_default();
    let cookie = if cookie.trim().is_empty() {
        accounts.to_cookie(&platform)
    } else {
        cookie
    };
    let kind = yunx_core::pan::detect(&share_url);
    let is_quark = kind == Some(yunx_core::pan::PanKind::Quark);
    let no_save_setting = yunx_core::settings::Settings::load().quark_no_save_download;

    // 夸克走转存模式（设置关掉免转存，且未强制免转存）
    if is_quark && !force_no_save && !no_save_setting {
        match yunx_core::pan_dispatch::quark_share_link_with_save(
            &share_url, &cookie, &pdir_fid, file_index,
        )
        .await
        {
            Ok((file, url, _cleanup)) => Ok(serde_json::json!({
                "name": file.name,
                "size": file.size,
                "url": url,
                "platform": platform,
                "noSave": false,
            })),
            Err(e) => Err(serde_json::json!({
                "message": format!("{e}"),
                "canRetryNoSave": true,
            })
            .to_string()),
        }
    } else {
        let (file, url) =
            yunx_core::pan_dispatch::share_link(&share_url, &cookie, &pdir_fid, file_index)
                .await
                .map_err(|e| {
                    serde_json::json!({
                        "message": format!("{e:#}"),
                        "canRetryNoSave": is_quark && no_save_setting,
                    })
                    .to_string()
                })?;
        Ok(serde_json::json!({
            "name": file.name,
            "size": file.size,
            "url": url,
            "platform": platform,
            "noSave": is_quark && (force_no_save || no_save_setting),
        }))
    }
}

/// 用已取到的直链开始下载（分片/aria2/gopeed），进度事件推送。
#[tauri::command]
async fn pan_download_url(
    app: tauri::AppHandle,
    url: String,
    file_name: String,
    save_dir: String,
    use_aria2: bool,
    threads: u32,
) -> Result<String, String> {
    let dir = if save_dir.trim().is_empty() {
        std::env::temp_dir().join("yunx-rs")
    } else {
        std::path::PathBuf::from(save_dir.trim())
    };
    let _ = std::fs::create_dir_all(&dir);
    if use_aria2 {
        let aria = yunx_core::aria2::Aria2::shared()
            .await
            .map_err(|e| e.to_string())?;
        let gid = aria
            .add_uri(&url, &file_name, &[], Some(dir.as_path()))
            .await
            .map_err(|e| e.to_string())?;
        loop {
            let st = aria.tell_status(&gid).await.map_err(|e| e.to_string())?;
            emit_progress(&app, &file_name, st.completed, if st.total > 0 { Some(st.total) } else { None });
            match st.status.as_str() {
                "complete" => return Ok(dir.join(&file_name).to_string_lossy().to_string()),
                "error" | "removed" => return Err(format!("aria2 任务结束（{}）{}", st.status, st.error)),
                _ => {}
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    let app2 = app.clone();
    let name2 = file_name.clone();
    let on_progress = move |p: yunx_core::download::Progress| {
        emit_progress(&app2, &name2, p.downloaded, p.total);
    };
    let path = yunx_core::download::fetch_to_file_parallel(
        &url,
        &file_name,
        &dir,
        &[],
        threads as usize,
        on_progress,
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().to_string())
}

/// 立即下载（解析页）：分片引擎，进度事件推送。
#[tauri::command]
async fn pan_download(
    app: tauri::AppHandle,
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    share_url: String,
    cookie: String,
    pdir_fid: String,
    file_index: usize,
    save_dir: String,
    use_aria2: bool,
    threads: u32,
) -> Result<String, String> {
    let cookie = if cookie.trim().is_empty() {
        platform_of_url(&share_url)
            .map(|p| accounts.to_cookie(&p))
            .unwrap_or_default()
    } else {
        cookie
    };
    let (file, url) = yunx_core::pan_dispatch::share_link(&share_url, &cookie, &pdir_fid, file_index)
        .await
        .map_err(|e| e.to_string())?;
    let dir = if save_dir.trim().is_empty() {
        std::env::temp_dir().join("yunx-rs")
    } else {
        std::path::PathBuf::from(save_dir.trim())
    };
    let path = if use_aria2 {
        let aria = yunx_core::aria2::Aria2::shared()
            .await
            .map_err(|e| e.to_string())?;
        let gid = aria
            .add_uri(&url, &file.name, &[], Some(dir.as_path()))
            .await
            .map_err(|e| e.to_string())?;
        loop {
            let st = aria.tell_status(&gid).await.map_err(|e| e.to_string())?;
            emit_progress(
                &app,
                &file.name,
                st.completed,
                if st.total > 0 { Some(st.total) } else { None },
            );
            match st.status.as_str() {
                "complete" => break dir.join(&file.name),
                "error" | "removed" => return Err(format!("aria2 任务结束（{}）{}", st.status, st.error)),
                _ => {}
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    } else {
        yunx_core::download::fetch_to_file_parallel(
            &url,
            &file.name,
            &dir,
            &[],
            threads.clamp(1, 2048) as usize,
            |p| emit_progress(&app, &file.name, p.downloaded, p.total),
        )
        .await
        .map_err(|e| e.to_string())?
    };
    Ok(path.to_string_lossy().to_string())
}

/// 直链下载（GitHub 等）。
#[tauri::command]
async fn download(
    app: tauri::AppHandle,
    url: String,
    file_name: String,
    headers: Vec<(String, String)>,
) -> Result<String, String> {
    let dir = std::env::temp_dir().join("yunx-rs");
    let path = yunx_core::download::fetch_to_file_parallel(&url, &file_name, &dir, &headers, 8, |p| {
        emit_progress(&app, &file_name, p.downloaded, p.total);
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().to_string())
}

/// 各网盘 CDN 直链下载需要的请求头（对齐 Kotlin 每平台 (url, headers)）。
fn download_headers(platform: &str, cookie: &str) -> Vec<(String, String)> {
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
    let mut h = vec![("User-Agent".to_string(), ua.to_string())];
    if !cookie.is_empty() {
        h.push(("Cookie".to_string(), cookie.to_string()));
    }
    let referer = match platform {
        "quark" => "https://pan.quark.cn/",
        "uc" => "https://drive.uc.cn/",
        "baidu" => "https://pan.baidu.com/",
        "c139" => "https://yun.139.com/",
        "guangya" => "https://www.guangyapan.com/",
        "pan115" => "https://115.com/",
        "pan123" => "https://www.123pan.com/",
        "pan189" => "https://cloud.189.cn/",
        "xunlei" => "https://pan.xunlei.com/",
        "lanzou" => "https://www.lanzou.com/",
        _ => "",
    };
    if !referer.is_empty() {
        h.push(("Referer".to_string(), referer.to_string()));
    }
    h
}

// ---------------- 视频平台解析 ----------------

#[tauri::command]
async fn video_parse(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    url: String,
    cookie: String,
) -> Result<serde_json::Value, String> {
    // Cookie 为空时自动取该视频平台已保存的登录态（账号页登录过就用上）
    let cookie = if cookie.trim().is_empty() {
        yunx_core::video::detect(&url)
            .map(|p| accounts.to_cookie(p.name()))
            .unwrap_or_default()
    } else {
        cookie
    };
    let info = yunx_core::video::parse(&url, &cookie)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(info).map_err(|e| e.to_string())
}

#[tauri::command]
fn video_kind(url: String) -> Option<String> {
    yunx_core::video::detect(&url).map(|p| p.label().to_string())
}

/// 视频流下载：m3u8 自动走 HLS，其余走分片；统一进任务队列。
#[tauri::command]
async fn video_download(
    mgr: tauri::State<'_, yunx_core::tasks::TaskManager>,
    url: String,
    file_name: String,
    headers: Vec<(String, String)>,
    save_dir: String,
    engine: String,
    threads: u32,
) -> Result<u64, String> {
    mgr.add(url, file_name, headers, save_dir, engine, threads)
        .await
        .map_err(|e| e.to_string())
}

// ---------------- 任务管理 ----------------

#[tauri::command]
fn task_list(mgr: tauri::State<'_, yunx_core::tasks::TaskManager>) -> Vec<serde_json::Value> {
    mgr.list()
        .into_iter()
        .map(|t| serde_json::to_value(t).unwrap_or_default())
        .collect()
}

#[tauri::command]
async fn task_add(
    mgr: tauri::State<'_, yunx_core::tasks::TaskManager>,
    url: String,
    file_name: String,
    headers: Vec<(String, String)>,
    save_dir: String,
    engine: String,
    threads: u32,
) -> Result<u64, String> {
    mgr.add(url, file_name, headers, save_dir, engine, threads)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn task_pause(mgr: tauri::State<'_, yunx_core::tasks::TaskManager>, id: u64) {
    mgr.pause(id);
}

#[tauri::command]
fn task_resume(mgr: tauri::State<'_, yunx_core::tasks::TaskManager>, id: u64) {
    mgr.resume(id);
}

#[tauri::command]
fn task_cancel(mgr: tauri::State<'_, yunx_core::tasks::TaskManager>, id: u64) {
    mgr.cancel(id);
}

#[tauri::command]
fn task_remove(mgr: tauri::State<'_, yunx_core::tasks::TaskManager>, id: u64, delete_local: bool) {
    mgr.remove(id, delete_local);
}

#[tauri::command]
fn task_retry(mgr: tauri::State<'_, yunx_core::tasks::TaskManager>, id: u64) {
    mgr.retry(id);
}

// ---------------- 云盘 ----------------

#[tauri::command]
async fn cloud_platforms(accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>) -> Result<Vec<serde_json::Value>, String> {
    let store = accounts.inner().clone();
    let list = yunx_core::cloud::list_platforms(&|p: &str| store.to_cookie(p)).await;
    Ok(list
        .into_iter()
        .map(|(id, logged_in)| {
            let label = yunx_core::cloud::label_of(&id).unwrap_or(&id).to_string();
            let nickname = store.active(&id).map(|a| a.nickname).unwrap_or_default();
            serde_json::json!({ "id": id, "label": label, "logged_in": logged_in, "nickname": nickname })
        })
        .collect())
}

#[tauri::command]
async fn cloud_list(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
    dir_token: String,
) -> Result<Vec<PanFileDto>, String> {
    let cookie = accounts.to_cookie(&platform);
    let files = yunx_core::cloud::list_dir(&platform, &cookie, &dir_token)
        .await
        .map_err(|e| e.to_string())?;
    Ok(files
        .into_iter()
        .map(|f| PanFileDto {
            fid: f.fid,
            file_name: f.name,
            size: f.size,
            dir: f.dir,
        })
        .collect())
}

#[tauri::command]
async fn cloud_download(
    mgr: tauri::State<'_, yunx_core::tasks::TaskManager>,
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
    fid: String,
    file_name: String,
    save_dir: String,
    engine: String,
    threads: u32,
) -> Result<u64, String> {
    let cookie = accounts.to_cookie(&platform);
    let url = yunx_core::cloud::download_link(&platform, &cookie, &fid)
        .await
        .map_err(|e| e.to_string())?;
    let headers = download_headers(&platform, &cookie);
    mgr.add(url, file_name, headers, save_dir, engine, threads)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn cloud_delete(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
    fid: String,
) -> Result<(), String> {
    let cookie = accounts.to_cookie(&platform);
    yunx_core::cloud::delete(&platform, &cookie, &fid)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn cloud_rename(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
    fid: String,
    new_name: String,
) -> Result<(), String> {
    let cookie = accounts.to_cookie(&platform);
    yunx_core::cloud::rename(&platform, &cookie, &fid, &new_name)
        .await
        .map_err(|e| e.to_string())
}

// ---------------- 账号 ----------------

#[tauri::command]
fn accounts_list(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
) -> Vec<serde_json::Value> {
    accounts
        .list(&platform)
        .into_iter()
        .map(|a| serde_json::to_value(a).unwrap_or_default())
        .collect()
}

#[tauri::command]
fn account_active(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
) -> Option<serde_json::Value> {
    accounts
        .active(&platform)
        .map(|a| serde_json::to_value(a).unwrap_or_default())
}

#[tauri::command]
fn account_set(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
    account_id: String,
) {
    accounts.set_active(&platform, &account_id);
}

/// 视频平台账号列表（每个平台一条：已登录/昵称）。
#[tauri::command]
fn video_accounts(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
) -> Vec<serde_json::Value> {
    const PLATFORMS: [&str; 7] = ["douyin", "xhs", "bilibili", "pixiv", "kuaishou", "weibo", "acfun"];
    PLATFORMS
        .iter()
        .filter_map(|p| {
            accounts.active(p).map(|acc| {
                serde_json::json!({
                    "platform": p,
                    "nickname": acc.nickname,
                    "updatedAt": acc.updated_at,
                })
            })
        })
        .collect()
}

#[tauri::command]
fn account_remove(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
    account_id: Option<String>,
) {
    accounts.remove(&platform, account_id.as_deref());
}

/// 账号密码登录：光鸭（access_token）/ 蓝奏（cookie）/ 迅雷（密码，可能需要短信验证）。
#[tauri::command]
async fn account_password_login(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
    account: String,
    password: String,
) -> Result<serde_json::Value, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let save = |credential: String| {
        let acc = yunx_core::accounts::Account {
            id: format!("{}-{}", platform.to_lowercase(), now),
            platform: platform.to_lowercase(),
            nickname: account.clone(),
            cookie: credential,
            access_token: String::new(),
            updated_at: now,
        };
        accounts.set(acc);
    };
    match platform.to_lowercase().as_str() {
        "guangya" => {
            let token = yunx_core::pan_guangya::sign_in(&account, &password)
                .await
                .map_err(|e| e.to_string())?;
            save(token);
            Ok(serde_json::json!({ "status": "done" }))
        }
        "lanzou" => {
            let cookie = yunx_core::pan_lanzou::login(&account, &password)
                .await
                .map_err(|e| e.to_string())?;
            save(cookie);
            Ok(serde_json::json!({ "status": "done" }))
        }
        "xunlei" => {
            match yunx_core::pan_xunlei::login_with_password(&account, &password)
                .await
                .map_err(|e| e.to_string())?
            {
                yunx_core::pan_xunlei::XunleiLoginOutcome::Success(cred) => {
                    save(cred);
                    Ok(serde_json::json!({ "status": "done" }))
                }
                yunx_core::pan_xunlei::XunleiLoginOutcome::NeedSms {
                    credit_key,
                    token,
                    mobile,
                } => Ok(serde_json::json!({
                    "status": "need_sms",
                    "creditKey": credit_key,
                    "token": token,
                    "mobile": if mobile.is_empty() { account.clone() } else { mobile },
                })),
            }
        }
        other => Err(format!("{other} 不支持账号密码登录")),
    }
}

/// 短信登录第一步：发送验证码（仅迅雷），返回 credit_key/token 供后续验证。
#[tauri::command]
async fn account_sms_send(
    platform: String,
    mobile: String,
) -> Result<serde_json::Value, String> {
    if platform.to_lowercase() != "xunlei" {
        return Err("该平台不支持短信登录".into());
    }
    let (credit_key, token) = yunx_core::pan_xunlei::send_sms(&mobile)
        .await
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "creditKey": credit_key, "token": token }))
}

/// 迅雷短信验证登录（第二步）。
#[tauri::command]
async fn account_sms_login(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
    mobile: String,
    sms_code: String,
    credit_key: String,
    token: String,
) -> Result<(), String> {
    let cred = yunx_core::pan_xunlei::login_with_sms(&mobile, &sms_code, &credit_key, &token)
        .await
        .map_err(|e| e.to_string())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    accounts.set(yunx_core::accounts::Account {
        id: format!("{}-{}", platform.to_lowercase(), now),
        platform: platform.to_lowercase(),
        nickname: mobile,
        cookie: cred,
        access_token: String::new(),
        updated_at: now,
    });
    Ok(())
}

#[tauri::command]
fn account_save(
    accounts: tauri::State<'_, Arc<yunx_core::accounts::AccountStore>>,
    platform: String,
    nickname: String,
    cookie: String,
    access_token: String,
) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let account = yunx_core::accounts::Account {
        id: format!("{}-{}", platform.to_lowercase(), now),
        platform: platform.to_lowercase(),
        nickname,
        cookie,
        access_token,
        updated_at: now,
    };
    accounts.set(account);
}

// ---------------- 登录（WebView 登录窗口 + Cookie 抓取） ----------------

/// 窗口尺寸过渡动画（同步；调用方放线程里）。窗口左上角固定，ease-out 展开。
fn animate_window_size(
    window: tauri::Window,
    from: tauri::LogicalSize<f64>,
    to: tauri::LogicalSize<f64>,
    total_ms: u64,
) {
    LOGIN_ANIMATING.store(true, std::sync::atomic::Ordering::SeqCst);
    let frames: u32 = 30;
    for i in 0..=frames {
        let t = i as f64 / frames as f64;
        let e = 1.0 - (1.0 - t).powi(3);
        let w = from.width + (to.width - from.width) * e;
        let h = from.height + (to.height - from.height) * e;
        let _ = window.set_size(tauri::LogicalSize::new(w, h));
        if i < frames {
            std::thread::sleep(std::time::Duration::from_millis(total_ms / frames as u64));
        }
    }
    LOGIN_ANIMATING.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// 登录前窗口尺寸（放大/缩回动画用）。
static LOGIN_ORIG_SIZE: std::sync::Mutex<Option<tauri::LogicalSize<f64>>> =
    std::sync::Mutex::new(None);
/// 是否已放大（页面加载完成后触发一次放大）。
static LOGIN_ENLARGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 窗口 resize 序号（防抖：停下 600ms 才保存尺寸）。
static RESIZE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 窗口尺寸动画进行中（期间内嵌视图不跟随 resize，保持预渲染尺寸 → 无重绘黑边）。
static LOGIN_ANIMATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 顶栏滑入：创建登录顶栏（初始高度 0），逐帧展开到目标高度。
fn slide_in_login_bar(app: &tauri::AppHandle, width: f64, bar_h: f64) {
    let Some(win) = app.get_window("main") else { return };
    // 已存在则不重复创建
    if app.get_webview("login-bar").is_some() {
        return;
    }
    let bar_url = tauri::WebviewUrl::App("/login-bar.html".into());
    let bar = tauri::webview::WebviewBuilder::new("login-bar", bar_url)
        .background_color(tauri::window::Color(11, 10, 15, 255));
    if win
        .add_child(bar, tauri::LogicalPosition::new(0.0, 0.0), tauri::LogicalSize::new(width, 1.0))
        .is_err()
    {
        return;
    }
    let Some(bar_wv) = app.get_webview("login-bar") else { return };
    let frames: u32 = 10;
    for i in 1..=frames {
        let h = (bar_h * i as f64 / frames as f64).max(1.0);
        let _ = bar_wv.set_size(tauri::LogicalSize::new(width, h));
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
    let _ = bar_wv.set_size(tauri::LogicalSize::new(width, bar_h));
}

/// 关闭内嵌的登录 webview；如果窗口因登录被放大，先动画缩回（内容被裁剪着收回）再移除视图。
fn close_login_webview(app: &tauri::AppHandle) {
    let has_view = app.get_webview("login-webview").is_some();
    let orig = LOGIN_ORIG_SIZE.lock().ok().and_then(|mut g| g.take());
    if has_view && orig.is_some() {
        let handle = app.clone();
        std::thread::spawn(move || {
            // 退出黑幕：先淡入黑色遮罩（完成/取消都有电影感过渡）
            if let Some(page) = handle.get_webview("login-webview") {
                let _ = page.eval(
                    "var v=document.getElementById('yunx-veil');if(!v){v=document.createElement('div');v.id='yunx-veil';document.documentElement.appendChild(v);}v.style.cssText='position:fixed;inset:0;background:#0b0a0f;z-index:2147483647;opacity:0;transition:opacity .22s ease;pointer-events:none;';requestAnimationFrame(function(){v.style.opacity='1';});",
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(240));
            if let Some(win) = handle.get_window("main") {
                let scale = win.scale_factor().unwrap_or(1.0);
                if let Ok(size) = win.inner_size() {
                    let current = size.to_logical::<f64>(scale);
                    if (current.width - orig.unwrap().width).abs() > 20.0 {
                        animate_window_size(win, current, orig.unwrap(), 260);
                    }
                }
            }
            for label in ["login-webview", "login-bar"] {
                if let Some(wv) = handle.get_webview(label) {
                    let _ = wv.close();
                }
            }
            // 恢复应用界面：黑罩淡出 + 内容淡入
            if let Some(main_wv) = handle.get_webview("main") {
                let _ = main_wv.eval(
                    "(function(){var v=document.getElementById('main-veil');if(v){v.style.transition='opacity .28s ease';v.style.opacity='0';setTimeout(function(){v.remove();},320);}document.body.style.transition='opacity .3s ease';document.body.style.opacity='1';})();",
                );
            }
        });
    } else {
        for label in ["login-webview", "login-bar"] {
            if let Some(wv) = app.get_webview(label) {
                let _ = wv.close();
            }
        }
    }
    // 置 true：阻止关闭过程中迟到的 on_page_load 事件再次放大窗口
    LOGIN_ENLARGED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// 网页登录：在**主窗口内**内嵌一个浏览器视图加载登录页（不是弹窗），
/// 登录完成由 login_poll 读取该 webview 的 Cookie 自动识别并移除视图。
#[tauri::command]
async fn login_start(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Arc<yunx_core::login::LoginHub>>,
    platform: String,
) -> Result<String, String> {
    let up = platform.to_uppercase();
    let url = yunx_core::login::login_url(&up).ok_or("该平台不支持网页登录")?;
    close_login_webview(&app);
    let session_id = hub.start(&platform);
    let window = app.get_window("main").ok_or("主窗口不存在")?;
    // 记录原尺寸（登录结束缩回用）；先按当前尺寸内嵌显示网页，页面加载完成后再放大到 16:9
    let scale = window.scale_factor().unwrap_or(1.0);
    let size = window.inner_size().map_err(|e| e.to_string())?;
    let current = size.to_logical::<f64>(scale);
    if let Ok(mut g) = LOGIN_ORIG_SIZE.lock() {
        if g.is_none() {
            *g = Some(current);
        }
    }
    LOGIN_ENLARGED.store(false, std::sync::atomic::Ordering::SeqCst);
    let logical = current;
    let width = logical.width;
    let height = logical.height;
    const BAR_H: f64 = 44.0;

    // ① 主界面淡出（可见的渐隐动画：内容 opacity 1→0，露出深色窗口底）
    if let Some(main_wv) = app.get_webview("main") {
        let _ = main_wv.eval(
            "document.body.style.transition='opacity .22s ease';document.body.style.opacity='0';",
        );
    }
    std::thread::sleep(std::time::Duration::from_millis(250));
    // ② 淡出完成后盖上纯黑罩（保证后续黑场纯净，不再有任何露出）
    if let Some(main_wv) = app.get_webview("main") {
        let _ = main_wv.eval(
            "(function(){var old=document.getElementById('main-veil');if(old){old.remove();}var v=document.createElement('div');v.id='main-veil';v.style.cssText='position:fixed;inset:0;background:#0b0a0f;z-index:2147483646;opacity:1;pointer-events:none;';document.body.appendChild(v);})();",
        );
    }

    // 登录页（顶栏在窗口展开完成后再滑出）
    let _ = (width, BAR_H);

    // 下方登录网页
    let parsed = url.parse::<tauri::Url>().map_err(|e| e.to_string())?;
    const LOGIN_W: f64 = 1280.0;
    const LOGIN_H: f64 = 720.0;
    let veil_script = r#"(function(){ if (window.top !== window) { return; } function addVeil(){if(document.getElementById('yunx-veil'))return;var v=document.createElement('div');v.id='yunx-veil';v.style.cssText='position:fixed;inset:0;background:#0b0a0f;z-index:2147483647;opacity:1;pointer-events:none;';if(document.documentElement){document.documentElement.appendChild(v);}else{document.addEventListener('DOMContentLoaded',function(){if(!document.getElementById('yunx-veil')){document.documentElement.appendChild(v);}},{once:true});}}addVeil();})();"#;
    let page = tauri::webview::WebviewBuilder::new(
        "login-webview",
        tauri::WebviewUrl::External(parsed),
    )
    .background_color(tauri::window::Color(11, 10, 15, 255))
    .initialization_script(veil_script)
    .on_page_load(|webview, payload| {
        // 每次页面加载完成：首次做展开动画（黑场中进行），之后页面跳转只需淡出黑罩
        if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
            let first = !LOGIN_ENLARGED.swap(true, std::sync::atomic::Ordering::SeqCst);
            let handle = webview.app_handle().clone();
            std::thread::spawn(move || {
                if first {
                    if LOGIN_ORIG_SIZE.lock().ok().and_then(|g| *g).is_some() {
                        let Some(win) = handle.get_window("main") else { return };
                        let scale = win.scale_factor().unwrap_or(1.0);
                        let Ok(size) = win.inner_size() else { return };
                        let current = size.to_logical::<f64>(scale);
                        let needs_grow = current.width < LOGIN_W - 40.0 || current.height < LOGIN_H - 40.0;
                        if needs_grow {
                        // ① 页面已在屏幕外加载完成（加载阶段用户看到的是黑场）。
                        //    在屏幕外把尺寸设为最终值，并确保黑罩在位且不透明。
                        if let Some(page) = handle.get_webview("login-webview") {
                            let _ = page.set_size(tauri::LogicalSize::new(LOGIN_W, LOGIN_H - 44.0));
                            let _ = page.eval(
                                "(function(){var v=document.getElementById('yunx-veil');if(!v){v=document.createElement('div');v.id='yunx-veil';document.documentElement.appendChild(v);}v.style.cssText='position:fixed;inset:0;background:#0b0a0f;z-index:2147483647;opacity:1;pointer-events:none;';})();",
                            );
                        }
                        std::thread::sleep(std::time::Duration::from_millis(40));
                        // ② 窗口在黑场中展开（ease-out，约 340ms）
                        let _ = win.set_background_color(Some(tauri::window::Color(11, 10, 15, 255)));
                        animate_window_size(
                            win.clone(),
                            current,
                            tauri::LogicalSize::new(LOGIN_W, LOGIN_H),
                            340,
                        );
                        let _ = win.set_background_color(None);
                        // ③ 登录页移回就位（尺寸已在屏幕外设好，这里只移动位置 → 无 resize 重绘）
                        if let Some(page) = handle.get_webview("login-webview") {
                            let _ = page.set_position(tauri::LogicalPosition::new(0.0, 44.0));
                        }
                        // 给 WebView2 合成器留出换位后的首帧时间，再淡出黑罩，避免旧帧闪现
                        std::thread::sleep(std::time::Duration::from_millis(180));
                        // ④ 黑场淡出 + 顶栏从上方滑出（高度 0 → 44 逐帧展开）
                        if let Some(page_wv) = handle.get_webview("login-webview") {
                            let _ = page_wv.eval(
                                "var v=document.getElementById('yunx-veil');if(v){v.style.transition='opacity .5s ease';v.style.opacity='0';setTimeout(function(){v.remove();},560);}",
                            );
                        }
                        slide_in_login_bar(&handle, LOGIN_W, 44.0);
                    } else {
                        // 不需要放大：页面从屏幕外移回并就位，再淡出黑罩
                        if let Some(page) = handle.get_webview("login-webview") {
                            let _ = page.set_position(tauri::LogicalPosition::new(0.0, 44.0));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        if let Some(page_wv) = handle.get_webview("login-webview") {
                            let _ = page_wv.eval(
                                "var v=document.getElementById('yunx-veil');if(v){v.style.transition='opacity .45s ease';v.style.opacity='0';setTimeout(function(){v.remove();},500);}",
                            );
                        }
                    }
                    }
                } else {
                    // 后续页面跳转（如登录重定向）：淡出黑罩，避免黑屏
                    if let Some(page_wv) = handle.get_webview("login-webview") {
                        let _ = page_wv.eval(
                            "var v=document.getElementById('yunx-veil');if(v){v.style.transition='opacity .45s ease';v.style.opacity='0';setTimeout(function(){v.remove();},500);}",
                        );
                    }
                }
            });
        }
    });
    // 登录页加载期间放在屏幕外：用户看到的是主界面黑罩（黑场），
    // 页面首次渲染的白底完全不可见；展开完成后再移入。
    window
        .add_child(
            page,
            tauri::LogicalPosition::new(-20000.0, BAR_H),
            tauri::LogicalSize::new(width, height - BAR_H),
        )
        .map_err(|e| e.to_string())?;
    Ok(session_id)
}

#[tauri::command]
async fn login_poll(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Arc<yunx_core::login::LoginHub>>,
    platform: String,
    session_id: String,
) -> Result<serde_json::Value, String> {
    // 1) hub 终态优先
    if let Some(s) = hub.poll(&session_id) {
        if !s.status.is_waiting() {
            close_login_webview(&app);
            return Ok(serde_json::json!({ "status": s.status.as_str(), "cookie": s.cookie }));
        }
    }
    // 2) 内嵌 webview 存在：cookie 型平台按「该平台域」的 Cookie 自动判定；
    //    token 型平台（123/光鸭/迅雷）凭证在 localStorage，等用户点「已完成登录」；
    //    视频平台（抖音/小红书/B站）按任意非空 Cookie 判定。
    if let Some(wv) = app.get_webview("login-webview") {
        let up = platform.to_uppercase();
        if yunx_core::login::is_video_platform(&up) {
            // 视频平台：抓该平台登录域的全部 cookie
            let login_url = yunx_core::login::login_url(&up)
                .and_then(|u| u.parse::<tauri::Url>().ok());
            let cookies = match login_url {
                Some(url) => wv.cookies_for_url(url).unwrap_or_default(),
                None => Vec::new(),
            };
            let cookie_str = cookies
                .iter()
                .map(|c| format!("{}={}", c.name(), c.value()))
                .collect::<Vec<_>>()
                .join("; ");
            if yunx_core::login::is_video_logged_in(&up, &cookie_str) {
                hub.complete(&session_id, cookie_str.clone());
                close_login_webview(&app);
                return Ok(serde_json::json!({ "status": "logged_in", "cookie": cookie_str }));
            }
            return Ok(serde_json::json!({ "status": "waiting", "cookie": "" }));
        }
        if !yunx_core::login::is_token_platform(&up) {
            // 只取登录域自身的 cookie（避免其它已登录网盘的 cookie 造成误判）
            let login_url = yunx_core::login::login_url(&up)
                .and_then(|u| u.parse::<tauri::Url>().ok());
            let cookies = match login_url {
                Some(url) => wv.cookies_for_url(url).unwrap_or_default(),
                None => Vec::new(),
            };
            let cookie_str = cookies
                .iter()
                .map(|c| format!("{}={}", c.name(), c.value()))
                .collect::<Vec<_>>()
                .join("; ");
            if yunx_core::login::is_logged_in_cookie(&up, &cookie_str) {
                hub.complete(&session_id, cookie_str.clone());
                close_login_webview(&app);
                return Ok(serde_json::json!({ "status": "logged_in", "cookie": cookie_str }));
            }
        }
        return Ok(serde_json::json!({ "status": "waiting", "cookie": "" }));
    }
    // 3) webview 已不在 = 已关闭
    hub.cancel(&session_id);
    Ok(serde_json::json!({ "status": "closed", "cookie": "" }))
}

/// 顶栏「取消登录」：关闭内嵌视图并取消所有等待中的登录会话。
/// 顶栏「已完成登录」：抓取登录视图里的 localStorage 凭证与 cookie，回传保存。
#[tauri::command]
async fn login_complete(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Arc<yunx_core::login::LoginHub>>,
) -> Result<(), String> {
    let sid = hub
        .waiting_session_id()
        .ok_or("没有进行中的登录会话")?;
    let page = app
        .get_webview("login-webview")
        .ok_or("登录视图不存在")?;
    let script = format!(
        r#"(function(){{
  var d = {{ cookie: '' }};
  try {{ d.cookie = document.cookie || ''; }} catch(e) {{}}
  try {{
    ['authorToken','access_token','accessToken','token','__access_token','API_TOKEN'].forEach(function(k) {{
      try {{ var v = localStorage.getItem(k); if (v) d[k] = v; }} catch(e) {{}}
    }});
  }} catch(e) {{}}
  window.__TAURI__.core.invoke('login_storage_report', {{ sessionId: '{sid}', data: JSON.stringify(d) }});
}})();"#
    );
    page.eval(script).map_err(|e| e.to_string())?;
    Ok(())
}

/// 登录视图回传的凭证（localStorage token + document.cookie）。
#[tauri::command]
async fn login_storage_report(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Arc<yunx_core::login::LoginHub>>,
    session_id: String,
    data: String,
) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_str(&data).unwrap_or_default();
    let cookie = v.get("cookie").and_then(|x| x.as_str()).unwrap_or("").to_string();
    // localStorage token 拼进凭证串
    let mut parts: Vec<String> = Vec::new();
    for key in ["authorToken", "access_token", "accessToken", "token", "__access_token", "API_TOKEN"] {
        if let Some(val) = v.get(key).and_then(|x| x.as_str()) {
            if !val.is_empty() {
                parts.push(format!("{key}={val}"));
            }
        }
    }
    if !cookie.is_empty() {
        parts.push(cookie);
    }
    let credential = parts.join("; ");
    if credential.is_empty() {
        return Err("没有取到凭证：请确认已在网页中完成登录".into());
    }
    hub.complete(&session_id, credential);
    close_login_webview(&app);
    Ok(())
}

#[tauri::command]
async fn login_cancel_view(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Arc<yunx_core::login::LoginHub>>,
) -> Result<(), String> {
    close_login_webview(&app);
    hub.cancel_all_waiting();
    Ok(())
}

#[tauri::command]
async fn login_cancel(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Arc<yunx_core::login::LoginHub>>,
    session_id: String,
) -> Result<(), String> {
    close_login_webview(&app);
    hub.cancel(&session_id);
    Ok(())
}

// ---------------- 引擎 ----------------

#[tauri::command]
fn engine_status() -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for engine in ["aria2", "gopeed"] {
        let st = yunx_core::provision::status(engine);
        let path = yunx_core::provision::local_exe(engine)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        out.insert(
            engine.to_string(),
            serde_json::json!({
                "installed": st.installed,
                "version": st.version,
                "running": st.running,
                "path": path,
            }),
        );
    }
    serde_json::Value::Object(out)
}

#[tauri::command]
async fn engine_prepare(engine: String) -> Result<String, String> {
    yunx_core::provision::install(&engine)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn engine_start(engine: String) -> Result<String, String> {
    yunx_core::provision::start(&engine)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn engine_stop(engine: String) {
    yunx_core::provision::stop(&engine).await.ok();
}

// ---------------- 设置 ----------------

#[tauri::command]
fn settings_get() -> serde_json::Value {
    serde_json::to_value(yunx_core::settings::Settings::load()).unwrap_or_default()
}

#[tauri::command]
fn settings_set(key: String, value: String) -> serde_json::Value {
    let mut s = yunx_core::settings::Settings::load();
    let updated = s.set_key(&key, &value);
    serde_json::to_value(updated).unwrap_or_default()
}

// ---------------- 更新 / 系统 ----------------

#[tauri::command]
async fn check_update() -> Result<serde_json::Value, String> {
    let settings = yunx_core::settings::Settings::load();
    let token = settings.github_token.trim().to_string();
    let release = yunx_core::update::fetch_latest_with_token(
        false,
        if token.is_empty() { None } else { Some(token.as_str()) },
    )
    .await
    .map_err(|e| e.to_string())?;
    let current = env!("CARGO_PKG_VERSION");
    // 找自动升级用的安装包资产（NSIS setup.exe）；没有则退化为打开发布页
    let setup = release
        .assets
        .iter()
        .find(|a| a.name.to_lowercase().ends_with(".exe") && a.name.to_lowercase().contains("setup"))
        .or_else(|| release.assets.iter().find(|a| a.name.to_lowercase().ends_with(".exe")))
        .map(|a| a.browser_download_url.clone())
        .unwrap_or_default();
    Ok(serde_json::json!({
        "tag": release.tag_name,
        "current": current,
        "has_update": yunx_core::update::compare_versions(&release.tag_name, current) > 0,
        "html_url": release.html_url,
        "body": release.body,
        "setup_url": setup,
    }))
}

/// 自动升级：下载最新安装包 → NSIS 静默安装（currentUser，无 UAC）→ 启动新版本 → 退出当前进程。
#[tauri::command]
async fn update_apply(app: tauri::AppHandle, url: String) -> Result<(), String> {
    if url.trim().is_empty() {
        return Err("没有可用的安装包地址".into());
    }
    let tmp_dir = std::env::temp_dir().join("yunxi-update");
    std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let setup = tmp_dir.join("YunXi-setup.exe");
    eprintln!("[update] downloading {url}");
    // 下载（curl.exe：系统自带，支持进度简单）
    let mut curl = std::process::Command::new("curl.exe");
    #[cfg(target_os = "windows")]
    no_window(&mut curl);
    let status = curl
        .args(["-L", "-s", "-o", setup.to_string_lossy().as_ref(), &url])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() || !setup.is_file() {
        return Err("下载安装包失败，请检查网络后重试".into());
    }
    eprintln!("[update] installing (silent)...");
    // NSIS 静默安装（/S）；currentUser 模式不需要管理员
    let status = std::process::Command::new(&setup)
        .arg("/S")
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("安装包执行失败，请从发布页手动更新".into());
    }
    // 找到安装后的新版本 exe 并启动（默认 currentUser 安装到 %LOCALAPPDATA%\YunXi）
    let candidates = [
        std::env::var_os("LOCALAPPDATA")
            .map(|p| std::path::PathBuf::from(p).join("YunXi").join("YunXi.exe")),
        std::env::var_os("LOCALAPPDATA")
            .map(|p| std::path::PathBuf::from(p).join("YunXi").join("yunx-desktop.exe")),
        std::env::current_exe().ok(),
    ];
    let new_exe = candidates
        .into_iter()
        .flatten()
        .find(|c| c.is_file())
        .ok_or("找不到安装后的程序文件")?;
    // 延迟启动脚本：等当前进程退出后再启动新版本，避免文件占用/竞态
    let script = tmp_dir.join("restart.cmd");
    let _ = std::fs::write(
        &script,
        format!(
            "@echo off\r\ntimeout /t 2 /nobreak >nul\r\nstart \"\" \"{}\"\r\ndel /f /q \"%~f0\"\r\n",
            new_exe.display()
        ),
    );
    let mut cmd = std::process::Command::new("cmd");
    #[cfg(target_os = "windows")]
    no_window(&mut cmd);
    let _ = cmd.args(["/c", script.to_string_lossy().as_ref()]).spawn();
    let _ = std::fs::remove_file(&setup);
    // 稍等脚本就绪后退出当前进程
    std::thread::sleep(std::time::Duration::from_millis(400));
    app.exit(0);
    Ok(())
}

#[tauri::command]
fn open_url(url: String) {
    // explorer.exe 打开链接不会闪控制台窗口
    let mut cmd = std::process::Command::new("explorer.exe");
    #[cfg(target_os = "windows")]
    no_window(&mut cmd);
    let _ = cmd.arg(&url).spawn();
}

#[tauri::command]
fn ping() -> String {
    eprintln!("[tauri] ping invoked from frontend");
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
fn selftest_report(list: String, err: String) {
    eprintln!("[selftest] list={list}");
    eprintln!("[selftest] err={err}");
}

/// Windows：为子进程加 CREATE_NO_WINDOW，避免弹出/闪烁控制台窗口。
#[cfg(target_os = "windows")]
fn no_window(cmd: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x08000000)
}

/// 检测 WebView2 Runtime 是否已安装（注册表 + 安装目录双保险）。
fn webview2_installed() -> bool {
    const GUID: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
    let keys = [
        format!(r"HKLM\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{GUID}"),
        format!(r"HKLM\SOFTWARE\Microsoft\EdgeUpdate\Clients\{GUID}"),
        format!(r"HKCU\Software\Microsoft\EdgeUpdate\Clients\{GUID}"),
    ];
    for key in keys {
        let mut cmd = std::process::Command::new("reg");
        #[cfg(target_os = "windows")]
        no_window(&mut cmd);
        if let Ok(out) = cmd.args(["query", &key, "/v", "pv"]).output() {
            if out.status.success() && !out.stdout.is_empty() {
                return true;
            }
        }
    }
    // 目录兜底（有些安装方式不写注册表）
    let dirs = [
        r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application",
        r"C:\Program Files\Microsoft\EdgeWebView\Application",
    ];
    for dir in dirs {
        let path = std::path::Path::new(dir);
        if path.join("msedgewebview2.exe").exists() {
            return true;
        }
        if let Ok(rd) = std::fs::read_dir(path) {
            if rd.flatten().any(|e| e.path().join("msedgewebview2.exe").exists()) {
                return true;
            }
        }
    }
    false
}

/// PowerShell 弹窗（Tauri 启动前无法用 webview，用系统原生对话框）。
fn ps_message(title: &str, text: &str) {
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.MessageBox]::Show('{}','{}',[System.Windows.Forms.MessageBoxButtons]::OK,[System.Windows.Forms.MessageBoxIcon]::Information) | Out-Null",
        text.replace('\'', "''"),
        title.replace('\'', "''")
    );
    let mut ps = std::process::Command::new("powershell");
    #[cfg(target_os = "windows")]
    no_window(&mut ps);
    let _ = ps
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
        .status();
}

/// 美化安装窗口脚本：深色品牌风格 + 进度条，后台下载并静默安装 WebView2。
const WEBVIEW2_UI_SCRIPT: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

Add-Type -AssemblyName System.Drawing.Drawing2D
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class DragWin {
  [DllImport("user32.dll")] public static extern bool ReleaseCapture();
  [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr hWnd, int msg, int wParam, int lParam);
}
'@

$form = New-Object System.Windows.Forms.Form
$form.Text = 'YunXi'
$form.ClientSize = New-Object System.Drawing.Size(540, 168)
$form.StartPosition = 'CenterScreen'
$form.BackColor = [System.Drawing.Color]::FromArgb(32, 32, 32)
$form.ForeColor = [System.Drawing.Color]::White
$form.FormBorderStyle = 'None'
$form.TopMost = $true

# Win11 原生圆角（DWM，自带抗锯齿与阴影）
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class DwmRound {
  [DllImport("dwmapi.dll")]
  public static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int value, int size);
}
'@
$form.Add_Shown({
  try {
    $pref = 2  # DWMWCP_ROUND
    [void][DwmRound]::DwmSetWindowAttribute($form.Handle, 33, [ref]$pref, 4)
  } catch {}
})

$iconPath = Join-Path $PSScriptRoot 'app.ico'
if (Test-Path $iconPath) { try { $form.Icon = New-Object System.Drawing.Icon($iconPath) } catch {} }

$sub = New-Object System.Windows.Forms.Label
$sub.Text = '正在准备运行环境：正在自动安装 WebView2 组件（约 2MB），请稍候…'
$sub.Font = New-Object System.Drawing.Font('Microsoft YaHei UI', 9.5)
$sub.ForeColor = [System.Drawing.Color]::FromArgb(196, 190, 208)
$sub.AutoSize = $false
$sub.Size = New-Object System.Drawing.Size(448, 44)
$pic = New-Object System.Windows.Forms.PictureBox
$pic.Size = New-Object System.Drawing.Size(26, 26)
$pic.Location = New-Object System.Drawing.Point(30, 26)
$pic.SizeMode = 'Zoom'
if (Test-Path $iconPath) {
  try { $pic.Image = (New-Object System.Drawing.Icon($iconPath, 32, 32)).ToBitmap() } catch {}
}
$form.Controls.Add($pic)

$sub.Location = New-Object System.Drawing.Point(66, 30)
$form.Controls.Add($sub)

$bar = New-Object System.Windows.Forms.ProgressBar
$bar.Style = 'Marquee'
$bar.MarqueeAnimationSpeed = 24
$bar.Location = New-Object System.Drawing.Point(30, 108)
$bar.Size = New-Object System.Drawing.Size(480, 12)
$form.Controls.Add($bar)

$hint = New-Object System.Windows.Forms.Label
$hint.Text = '如弹出权限确认窗口，请点击「是」以完成安装'
$hint.Font = New-Object System.Drawing.Font('Microsoft YaHei UI', 8.5)
$hint.ForeColor = [System.Drawing.Color]::FromArgb(150, 145, 165)
$hint.AutoSize = $true
$hint.Location = New-Object System.Drawing.Point(30, 136)
$form.Controls.Add($hint)

$installJob = Start-Job -ScriptBlock {
  try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $tmp = Join-Path $env:TEMP 'MicrosoftEdgeWebview2Setup.exe'
    (New-Object Net.WebClient).DownloadFile('https://go.microsoft.com/fwlink/p/?LinkId=2124703', $tmp)
    Start-Process -FilePath $tmp -ArgumentList '/silent','/install' -Verb RunAs -Wait | Out-Null
  } catch { }
}

$dragHandler = {
  [void][DragWin]::ReleaseCapture()
  [void][DragWin]::SendMessage($form.Handle, 0xA1, 0x2, 0)
}

$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 400
$timer.Add_Tick({
  if (($installJob.State -eq 'Completed') -or ($installJob.State -eq 'Failed')) {
    $timer.Stop()
    $form.Close()
  }
})
$timer.Start()
$form.Add_MouseDown($dragHandler)
$sub.Add_MouseDown($dragHandler)
$hint.Add_MouseDown($dragHandler)
$bar.Add_MouseDown($dragHandler)
[void]$form.ShowDialog()
"#;

/// 未安装时自动下载并静默安装 WebView2 Runtime；返回是否安装成功。
fn ensure_webview2() -> bool {
    if std::env::var("YUNX_FAKE_WEBVIEW2_MISSING").is_ok() {
        eprintln!("[webview2] fake missing");
    } else if webview2_installed() {
        eprintln!("[webview2] installed");
        return true;
    }

    // 用美化窗口脚本完成下载与安装（失败时回退到命令行方式）
    let script_path = std::env::temp_dir().join("yunxi-webview2-setup.ps1");
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    let script = WEBVIEW2_UI_SCRIPT.replace(
        "Join-Path $PSScriptRoot 'app.ico'",
        &format!("'{}'", exe_dir.join("app.ico").to_string_lossy().replace('\\', "\\\\")),
    );
    let mut script_bytes = vec![0xEF, 0xBB, 0xBF]; // UTF-8 BOM：PowerShell 5.1 识别中文必需
    script_bytes.extend_from_slice(script.as_bytes());
    if std::fs::write(&script_path, script_bytes).is_ok() {
        eprintln!("[webview2] showing install window...");
        let mut pswin = std::process::Command::new("powershell");
        #[cfg(target_os = "windows")]
        no_window(&mut pswin);
        let _ = pswin
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                script_path.to_string_lossy().as_ref(),
            ])
            .status();
        let _ = std::fs::remove_file(&script_path);
    } else {
        // 回退：无脚本时用 curl + 静默安装
        let tmp = std::env::temp_dir().join("MicrosoftEdgeWebview2Setup.exe");
        let mut curl = std::process::Command::new("curl.exe");
        #[cfg(target_os = "windows")]
        no_window(&mut curl);
        let _ = curl
            .args(["-L", "-s", "-o", tmp.to_string_lossy().as_ref(), "https://go.microsoft.com/fwlink/p/?LinkId=2124703"])
            .status();
        let ps = format!(
            "Start-Process -FilePath '{}' -ArgumentList '/silent','/install' -Verb RunAs -Wait",
            tmp.display()
        );
        let mut pscmd = std::process::Command::new("powershell");
        #[cfg(target_os = "windows")]
        no_window(&mut pscmd);
        let _ = pscmd
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
            .status();
    }

    if webview2_installed() {
        eprintln!("[webview2] installed after setup");
        true
    } else {
        eprintln!("[webview2] still missing");
        ps_message(
            "YunXi",
            "WebView2 安装未完成（可能取消了权限确认）。请重试或手动安装：\nhttps://developer.microsoft.com/microsoft-edge/webview2/",
        );
        false
    }
}

fn main() {
    // 首次启动自动检测 WebView2 运行环境：缺失则提示并自动安装（必须在 Tauri 初始化前）
    let _ = ensure_webview2();
    // WebView2 兼容参数（必须在 WebView 初始化前设置）：
    // - --disable-gpu：规避部分网盘登录页的 canvas/二维码在 GPU 合成下渲染成黑块
    // - --disable-features=CalculateNativeWinOcclusion：规避窗口遮挡后恢复时的白屏/闪白
    std::env::set_var(
        "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
        "--disable-gpu --disable-accelerated-2d-canvas --disable-features=CalculateNativeWinOcclusion",
    );
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            eprintln!("[tauri] setup complete, window created");
            // 任务管理器：进度/状态变化通过 task-updated 事件推给前端
            let mgr = yunx_core::tasks::TaskManager::new();
            let handle = app.handle().clone();
            mgr.set_progress_callback(Box::new(move |t| {
                let _ = handle.emit("task-updated", serde_json::json!({ "task": t }));
            }));
            app.manage(mgr);
            app.manage(Arc::new(yunx_core::accounts::AccountStore::new()));
            app.manage(Arc::new(yunx_core::login::LoginHub::new()));

            // 启动时恢复上次记住的窗口尺寸（首次启动用配置文件默认 480x900）
            {
                let cfg = yunx_core::settings::Settings::load();
                let settings_path = yunx_core::settings::settings_path();
                if settings_path.is_file() {
                    if let Some(win) = app.get_window("main") {
                        let _ = win.set_size(tauri::LogicalSize::new(
                            cfg.window_width,
                            cfg.window_height,
                        ));
                    }
                }
                // 作废启动瞬间可能排队中的 resize 防抖任务（避免用初始配置尺寸覆盖记忆值）
                RESIZE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // 尺寸恢复完成后再显示窗口：用户看不到从默认尺寸跳到记忆尺寸的过程
                if let Some(win) = app.get_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }



            // 主窗口尺寸变化时：内嵌登录视图跟随 + 记忆尺寸（防抖）
            if let Some(main_win) = app.get_window("main") {
                let handle = app.handle().clone();
                main_win.on_window_event(move |event| {
                    // 关闭窗口：立即落盘当前尺寸（防抖任务可能还没执行）
                    if let tauri::WindowEvent::CloseRequested { .. } = event {
                        if let Some(win) = handle.get_window("main") {
                            let scale = win.scale_factor().unwrap_or(1.0);
                            if let Ok(size) = win.inner_size() {
                                let logical = size.to_logical::<f64>(scale);
                                // 登录放大态下不记录（窗口尺寸是登录临时状态）
                                let logging_in = LOGIN_ANIMATING
                                    .load(std::sync::atomic::Ordering::SeqCst)
                                    || LOGIN_ORIG_SIZE.lock().map(|g| g.is_some()).unwrap_or(false);
                                if !logging_in {
                                    let mut cfg = yunx_core::settings::Settings::load();
                                    cfg.window_width = logical.width;
                                    cfg.window_height = logical.height;
                                    let _ = cfg.save();
                                }
                            }
                        }
                        // 点 X 关闭窗口 = 退出应用（不留后台实例，避免再次打开出现多实例互相覆盖尺寸）
                        handle.exit(0);
                        return;
                    }
                    if let tauri::WindowEvent::Resized(size) = event {
                        // 记忆窗口尺寸：登录过程（展开/缩回）不记录；防抖 600ms 后写入
                        let logging_in = LOGIN_ANIMATING.load(std::sync::atomic::Ordering::SeqCst)
                            || LOGIN_ORIG_SIZE.lock().map(|g| g.is_some()).unwrap_or(false);
                        if !logging_in {
                            let seq = RESIZE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                            let scale = handle
                                .get_window("main")
                                .map(|w| w.scale_factor().unwrap_or(1.0))
                                .unwrap_or(1.0);
                            let logical = size.to_logical::<f64>(scale);
                            std::thread::spawn(move || {
                                std::thread::sleep(std::time::Duration::from_millis(600));
                                if RESIZE_SEQ.load(std::sync::atomic::Ordering::SeqCst) == seq {
                                    let mut cfg = yunx_core::settings::Settings::load();
                                    cfg.window_width = logical.width;
                                    cfg.window_height = logical.height;
                                    let _ = cfg.save();
                                }
                            });
                        }
                        // 动画进行中：内嵌视图已按最终尺寸预渲染，跳过跟随（否则逐帧 resize 会重绘出黑边）
                        if LOGIN_ANIMATING.load(std::sync::atomic::Ordering::SeqCst) {
                            return;
                        }
                        if let Some(bar) = handle.get_webview("login-bar") {
                            let scale = handle
                                .get_window("main")
                                .map(|w| w.scale_factor().unwrap_or(1.0))
                                .unwrap_or(1.0);
                            let logical = size.to_logical::<f64>(scale);
                            let _ = bar.set_size(tauri::LogicalSize::new(logical.width, 44.0));
                            if let Some(page) = handle.get_webview("login-webview") {
                                let _ = page.set_size(tauri::LogicalSize::new(
                                    logical.width,
                                    logical.height - 44.0,
                                ));
                            }
                        }
                    }
                });
            }

            // 系统托盘：左键显示窗口，菜单可退出
            let show_item = tauri::menu::MenuItem::with_id(app, "show", "显示窗口", true, None::<&str>)?;
            let quit_item = tauri::menu::MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = tauri::menu::Menu::with_items(app, &[&show_item, &quit_item])?;
            let tick = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.ico"))?;
            tauri::tray::TrayIconBuilder::new()
                .icon(tick)
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                    }
                    "quit" => {
                        // 退出前保存窗口尺寸（托盘退出不经过窗口 CloseRequested）
                        if let Some(w) = app.get_webview_window("main") {
                            let scale = w.scale_factor().unwrap_or(1.0);
                            if let Ok(size) = w.inner_size() {
                                let logical = size.to_logical::<f64>(scale);
                                let mut cfg = yunx_core::settings::Settings::load();
                                cfg.window_width = logical.width;
                                cfg.window_height = logical.height;
                                let _ = cfg.save();
                            }
                        }
                        app.exit(0)
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let tauri::tray::TrayIconEvent::Click { .. } = event {
                        if let Some(w) = tray.app_handle().get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                    }
                })
                .build(app)?;


            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            pan_kind,
            video_kind,
            video_parse,
            video_download,
            pan_list,
            pan_download,
            pan_prepare_link,
            pan_download_url,
            github_parse,
            download,
            task_list,
            task_add,
            task_pause,
            task_resume,
            task_cancel,
            task_remove,
            task_retry,
            cloud_platforms,
            cloud_list,
            cloud_download,
            cloud_delete,
            cloud_rename,
            accounts_list,
            account_active,
            account_set,
            account_password_login,
            account_sms_send,
            video_accounts,
            account_sms_login,
            account_remove,
            account_save,
            login_start,
            login_poll,
            login_cancel,
            login_cancel_view,
            login_complete,
            login_storage_report,
            engine_status,
            engine_prepare,
            engine_start,
            engine_stop,
            settings_get,
            settings_set,
            open_data_dir,
            pick_directory,
            check_update,
            update_apply,
            open_url,
            ping,
            selftest_report
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_, event| {
            // 退出时关闭常驻引擎，避免留下孤儿进程
            if let tauri::RunEvent::Exit = event {
                tauri::async_runtime::block_on(async {
                    yunx_core::aria2::Aria2::shutdown_shared().await;
                    yunx_core::gopeed::Gopeed::shutdown_shared().await;
                });
            }
        });
}
