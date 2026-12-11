#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;
use tauri::{Emitter, Manager};

#[derive(Serialize)]
struct QuarkFile {
    fid: String,
    file_name: String,
    size: u64,
    dir: bool,
}

/// 解析夸克分享链接，返回指定目录下的文件列表（pdir_fid="0" 为分享根目录）。
#[tauri::command]
async fn quark_list(share_url: String, cookie: String, pdir_fid: String) -> Result<Vec<QuarkFile>, String> {
    let share = yunx_core::quark::parse_share_url(&share_url).map_err(|e| e.to_string())?;
    let files = yunx_core::quark::list_share(&share, &cookie, &pdir_fid)
        .await
        .map_err(|e| e.to_string())?;
    Ok(files
        .into_iter()
        .map(|f| QuarkFile {
            fid: f.fid,
            file_name: f.file_name,
            size: f.size,
            dir: f.dir,
        })
        .collect())
}

#[derive(Serialize)]
struct GhFile {
    url: String,
    file_name: String,
}

#[tauri::command]
fn github_parse(url: String) -> Result<GhFile, String> {
    let f = yunx_core::github::parse(&url).map_err(|e| e.to_string())?;
    Ok(GhFile { url: f.url, file_name: f.file_name })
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

/// 内置下载（GitHub 直链等）：返回保存路径；进度通过 download-progress 事件推送。
#[tauri::command]
async fn download(
    app: tauri::AppHandle,
    url: String,
    file_name: String,
    headers: Vec<(String, String)>,
) -> Result<String, String> {
    let dir = std::env::temp_dir().join("yunx-rs");
    let path = yunx_core::download::fetch_to_file(&url, &file_name, &dir, &headers, |p| {
        emit_progress(&app, &file_name, p.downloaded, p.total);
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().to_string())
}

/// 夸克转存下载全链路：列表 → 唯一子目录 → 转存 → 轮询 → 取链 → 下载 → 清理。
///
/// `save_dir` 传空串时落到系统临时目录下的 yunx-rs。
/// 夸克转存下载全链路：列表 → 唯一子目录 → 转存 → 轮询 → 取链 → 下载 → 清理。
///
/// `save_dir` 传空串时落到系统临时目录下的 yunx-rs；`use_aria2` 为 true 时用 aria2 引擎下载。
#[tauri::command]
async fn quark_transfer(
    app: tauri::AppHandle,
    share_url: String,
    cookie: String,
    pdir_fid: String,
    file_index: usize,
    save_dir: String,
    use_aria2: bool,
) -> Result<String, String> {
    let share = yunx_core::quark::parse_share_url(&share_url).map_err(|e| e.to_string())?;
    let (token, files) = yunx_core::quark::list_share_with_token(&share, &cookie, &pdir_fid)
        .await
        .map_err(|e| e.to_string())?;
    let file = files.get(file_index).ok_or("文件序号越界")?.clone();
    if file.dir {
        return Err("这是目录，暂不支持整目录转存".into());
    }

    let base = yunx_core::quark::ensure_temp_dir(&cookie, "YunX临时转存")
        .await
        .map_err(|e| e.to_string())?;
    // 唯一子目录：绕开夸克 save 的 to_pdir_fid 去重键（否则二次转存同一文件返回旧 fid → 404）
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let sub = yunx_core::quark::create_sub_dir(&cookie, &base, &format!("tr_{nanos}"))
        .await
        .map_err(|e| e.to_string())?;

    // pdir_fid 必须是文件在分享内所在的目录（与 list 时一致），否则 41020
    let task = yunx_core::quark::save_share(&share, &token, &file, &pdir_fid, &sub, &cookie)
        .await
        .map_err(|e| e.to_string())?;
    let saved = yunx_core::quark::wait_save_task(&task, &cookie)
        .await
        .map_err(|e| e.to_string())?;
    let saved_fid = match saved {
        Some(fid) => fid,
        None => yunx_core::quark::find_file_in_dir(&cookie, &sub, &file.file_name)
            .await
            .map_err(|e| e.to_string())?
            .map(|f| f.fid)
            .ok_or_else(|| format!("转存后在临时目录里没找到 {}", file.file_name))?,
    };
    let url = yunx_core::quark::personal_download_link(&saved_fid, &cookie)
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
            .add_uri(&url, &file.file_name, &[], Some(dir.as_path()))
            .await
            .map_err(|e| e.to_string())?;
        loop {
            let st = aria.tell_status(&gid).await.map_err(|e| e.to_string())?;
            emit_progress(&app, &file.file_name, st.completed, if st.total > 0 { Some(st.total) } else { None });
            match st.status.as_str() {
                "complete" => break dir.join(&file.file_name),
                "error" | "removed" => {
                    return Err(format!("aria2 任务结束（{}）{}", st.status, st.error))
                }
                _ => {}
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    } else {
        yunx_core::download::fetch_to_file(&url, &file.file_name, &dir, &[], |p| {
            emit_progress(&app, &file.file_name, p.downloaded, p.total);
        })
        .await
        .map_err(|e| e.to_string())?
    };

    // 下载完成后清理临时子目录（不阻断；保证下载期间 fid 存活）
    if let Err(e) = yunx_core::quark::delete_file(&sub, &cookie).await {
        eprintln!("清理临时子目录失败（不阻断）：{e}");
    }
    Ok(path.to_string_lossy().to_string())
}

/// 前端联调自检：前端加载后 invoke 一次，后端收到即打印日志，
/// 证明「前端 JS → invoke → Rust command」整条链路通了。
#[tauri::command]
fn ping() -> String {
    eprintln!("[tauri] ping invoked from frontend");
    env!("CARGO_PKG_VERSION").to_string()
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
            // 自测试模式：YUNX_SELFTEST=1 时自动驱动前端走一遍「填链接 → 点解析 → 读渲染结果」，
            // 结果通过 selftest_report 打回日志，用于无 GUI 操作环境下的联调验证。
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
    // 点第一个「进入」按钮，验证子目录导航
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
            quark_list,
            quark_transfer,
            github_parse,
            download,
            ping,
            selftest_report
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
