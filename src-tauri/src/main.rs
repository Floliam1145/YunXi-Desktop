#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;

#[derive(Serialize)]
struct QuarkFile {
    fid: String,
    file_name: String,
    size: u64,
    dir: bool,
}

/// 解析夸克分享链接，返回文件列表（第一版闭环：只读列表，不含转存）。
#[tauri::command]
async fn quark_list(share_url: String, cookie: String) -> Result<Vec<QuarkFile>, String> {
    let share = yunx_core::quark::parse_share_url(&share_url).map_err(|e| e.to_string())?;
    let files = yunx_core::quark::list_share(&share, &cookie, "0")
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

/// 内置下载：返回保存路径；进度通过日志输出，事件流是下一步。
#[tauri::command]
async fn download(url: String, file_name: String, headers: Vec<(String, String)>) -> Result<String, String> {
    let dir = std::env::temp_dir().join("yunx-rs");
    let path = yunx_core::download::fetch_to_file(&url, &file_name, &dir, &headers, |_p| {})
        .await
        .map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().to_string())
}

/// 前端联调自检：前端加载后 invoke 一次，后端收到即打印日志，
/// 证明「前端 JS → invoke → Rust command」整条链路通了。
#[tauri::command]
fn ping() -> String {
    eprintln!("[tauri] ping invoked from frontend");
    env!("CARGO_PKG_VERSION").to_string()
}

fn main() {
    tauri::Builder::default()
        .setup(|_app| {
            eprintln!("[tauri] setup complete, window created");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![quark_list, github_parse, download, ping])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}