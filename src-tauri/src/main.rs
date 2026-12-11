#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;
use tauri::{Emitter, Manager};

#[derive(Serialize)]
struct PanFileDto {
    fid: String,
    file_name: String,
    size: u64,
    dir: bool,
}

/// 识别网盘类型（前端展示用）。
#[tauri::command]
fn pan_kind(share_url: String) -> Option<String> {
    yunx_core::pan::detect(&share_url).map(|k| k.name().to_string())
}

/// 列分享目录（自动识别网盘，pdir_fid="0" 为根目录）。
#[tauri::command]
async fn pan_list(
    share_url: String,
    cookie: String,
    pdir_fid: String,
) -> Result<Vec<PanFileDto>, String> {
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

/// 解析 GitHub 直链（返回真实下载地址）。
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

/// 下载直链（GitHub 等）：分片引擎，进度通过 download-progress 事件推送。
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

/// 全网盘通用下载：列目录 → 取链（各网盘内部完成转存/清理）→ 下载。
#[tauri::command]
async fn pan_download(
    app: tauri::AppHandle,
    share_url: String,
    cookie: String,
    pdir_fid: String,
    file_index: usize,
    save_dir: String,
    use_aria2: bool,
    threads: u32,
) -> Result<String, String> {
    let (file, url) =
        yunx_core::pan_dispatch::share_link(&share_url, &cookie, &pdir_fid, file_index)
            .await
            .map_err(|e| e.to_string())?;

    let dir = if save_dir.trim().is_empty() {
        std::env::temp_dir().join("yunx-rs")
    } else {
        std::path::PathBuf::from(save_dir.trim())
    };
    let path = if use_aria2 {
        let aria = yunx_core::aria2::Aria2::start()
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
                "error" | "removed" => {
                    return Err(format!("aria2 任务结束（{}）{}", st.status, st.error))
                }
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
            threads.clamp(1, 32) as usize,
            |p| emit_progress(&app, &file.name, p.downloaded, p.total),
        )
        .await
        .map_err(|e| e.to_string())?
    };
    Ok(path.to_string_lossy().to_string())
}

/// 前端联调自检：前端加载后 invoke 一次，后端收到即打印日志。
#[tauri::command]
fn ping() -> String {
    eprintln!("[tauri] ping invoked from frontend");
    env!("CARGO_PKG_VERSION").to_string()
}

/// 更新检查：返回最新版本信息（tag 比当前新才算有更新）。
#[tauri::command]
async fn check_update() -> Result<serde_json::Value, String> {
    let release = yunx_core::update::fetch_latest(false)
        .await
        .map_err(|e| e.to_string())?;
    let current = env!("CARGO_PKG_VERSION");
    Ok(serde_json::json!({
        "tag": release.tag_name,
        "current": current,
        "has_update": yunx_core::update::compare_versions(&release.tag_name, current) > 0,
        "html_url": release.html_url,
        "body": release.body,
    }))
}

/// 自测试报告通道：前端自检脚本把渲染结果回传给后端日志。
#[tauri::command]
fn selftest_report(list: String, err: String) {
    eprintln!("[selftest] list={list}");
    eprintln!("[selftest] err={err}");
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            eprintln!("[tauri] setup complete, window created");
            // 自测试模式：YUNX_SELFTEST=1 时自动驱动前端走一遍「填链接 → 点解析 → 读渲染结果」。
            if std::env::var("YUNX_SELFTEST").is_ok() {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(4));
                    if let Some(win) = handle.get_webview_window("main") {
                        let _ = win.eval(
                            r#"(async () => {
  try {
    document.getElementById('link').value = 'https://pan.quark.cn/s/f8ef6c3ea784';
    document.getElementById('go').click();
    await new Promise(r => setTimeout(r, 5000));
    const firstList = (document.getElementById('list').innerText || '').replace(/\s+/g, ' ').trim();
    const enterBtn = document.querySelector('#list .file button');
    if (enterBtn) {
      enterBtn.click();
      await new Promise(r => setTimeout(r, 5000));
    }
    const secondList = (document.getElementById('list').innerText || '').replace(/\s+/g, ' ').trim();
    const crumb = (document.getElementById('crumb-path')?.textContent || '').trim();
    const err = (document.getElementById('err').textContent || '').trim();
    await window.__TAURI__.core.invoke('selftest_report', { list: ('ROOT[' + firstList + '] SUB[' + secondList + '] CRUMB[' + crumb + ']').slice(0, 800), err: err.slice(0, 300) });
  } catch (e) {
    try { await window.__TAURI__.core.invoke('selftest_report', { list: '', err: 'selftest js error: ' + e }); } catch (_) {}
  }
})();"#,
                        );
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            pan_kind,
            pan_list,
            pan_download,
            github_parse,
            download,
            ping,
            check_update,
            selftest_report
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
