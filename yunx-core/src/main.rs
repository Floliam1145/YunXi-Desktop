use anyhow::Result;
use yunx_core::{download, github, quark};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("github") => {
            let url = args.get(2).ok_or_else(|| anyhow::anyhow!("usage: yunx github <url>"))?;
            let f = github::parse(url)?;
            println!("file={} url={}", f.file_name, f.url);
        }
        Some("fetch") => {
            let url = args.get(2).ok_or_else(|| anyhow::anyhow!("usage: yunx fetch <url> [name] [outdir]"))?;
            let name = args
                .get(3)
                .cloned()
                .unwrap_or_else(|| url.rsplit('/').next().unwrap_or("download.bin").to_string());
            let dir = args
                .get(4)
                .cloned()
                .unwrap_or_else(|| "target/downloads".to_string());
            let path = download::fetch_to_file(url, &name, std::path::Path::new(&dir), &[], |p| {
                let pct = p
                    .total
                    .map(|t| format!(" {:.1}%", p.downloaded as f64 * 100.0 / t as f64))
                    .unwrap_or_default();
                println!("{} bytes{}", p.downloaded, pct);
            })
            .await?;
            println!("saved={}", path.display());
        }
        Some("quark") => {
            let link = args.get(2).ok_or_else(|| anyhow::anyhow!("usage: yunx quark <share-url> [cookie] [pdir_fid]"))?;
            let cookie = args.get(3).cloned().unwrap_or_default();
            let dir = args.get(4).cloned().unwrap_or_else(|| "0".to_string());
            let share = quark::parse_share_url(link)?;
            let files = quark::list_share(&share, &cookie, &dir).await?;
            for f in files.iter().take(50) {
                println!("{:<56} {:>12} fid={} {}", f.file_name, f.size, f.fid, if f.dir { "<DIR>" } else { "" });
            }
            println!("total={}", files.len());
        }
        Some("link") => {
            let link = args.get(2).ok_or_else(|| anyhow::anyhow!("usage: yunx link <share-url> <cookie> <subdir_fid> <file_index>"))?;
            let cookie = args.get(3).ok_or_else(|| anyhow::anyhow!("missing cookie"))?;
            let dir = args.get(4).cloned().unwrap_or_else(|| "0".to_string());
            let idx: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(0);
            let share = quark::parse_share_url(link)?;
            // 必须用 list_share_with_token 拿回「列这份列表时用的 stoken」：
            // 文件 token 只与它配对，另取一个 stoken 取链必回 41020（坑 #3）。
            let (token, files) = quark::list_share_with_token(&share, cookie, &dir).await?;
            let file = files.get(idx).ok_or_else(|| anyhow::anyhow!("index out of range"))?;
            println!("file={} size={}", file.file_name, file.size);
            let url = quark::share_download_link(&share, &token, file, cookie).await?;
            println!("url_len={} url_head={}", url.len(), &url[..url.len().min(80)]);
        }
        Some("transfer") => {
            let link = args.get(2).ok_or_else(|| anyhow::anyhow!("usage: yunx transfer <share-url> <cookie> <subdir_fid> <file_index> [save_dir]"))?;
            let cookie = args.get(3).ok_or_else(|| anyhow::anyhow!("missing cookie"))?;
            let dir = args.get(4).cloned().unwrap_or_else(|| "0".to_string());
            let idx: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(0);
            let save_dir = args.get(6).cloned();
            let share = quark::parse_share_url(link)?;
            let (token, files) = quark::list_share_with_token(&share, cookie, &dir).await?;
            let file = files.get(idx).ok_or_else(|| anyhow::anyhow!("index out of range"))?;
            println!("file={} size={}", file.file_name, file.size);
            println!("1/4 建立临时目录…");
            let temp = quark::ensure_temp_dir(cookie, "YunX临时转存").await?;
            println!("    dir_fid={temp}");
            println!("2/4 转存…");
            let task = quark::save_share(&share, &token, file, &dir, &temp, cookie).await?;
            println!("    task={task}");
            println!("3/4 等待完成…");
            quark::wait_save_task(&task, cookie).await?;
            println!("4/4 个人盘取链…");
            // 任务完成后列表可能有秒级延迟：重试几次再判定
            let saved = find_saved(cookie, &temp, &file.file_name).await?;
            let url = quark::personal_download_link(&saved.fid, cookie).await?;
            println!("saved_fid={} url_len={} url_head={}", saved.fid, url.len(), &url[..url.len().min(90)]);
            if let Some(save_dir) = save_dir {
                println!("5/5 下载到 {save_dir}…");
                let path = download::fetch_to_file(&url, &file.file_name, std::path::Path::new(&save_dir), &[], |p| {
                    let pct = p
                        .total
                        .map(|t| format!(" {:.1}%", p.downloaded as f64 * 100.0 / t as f64))
                        .unwrap_or_default();
                    println!("{} bytes{}", p.downloaded, pct);
                })
                .await?;
                println!("saved={}", path.display());
            }
        }
        Some("lsmine") => {
            let cookie = args.get(2).ok_or_else(|| anyhow::anyhow!("usage: yunx lsmine <cookie> [dir_fid]"))?;
            let dir = args.get(3).cloned().unwrap_or_else(|| "0".to_string());
            let files = quark::list_my_files(cookie, &dir).await?;
            for f in files.iter().take(30) {
                println!("{:<50} {:>14} fid={} {}", f.file_name, f.size, f.fid, if f.dir { "<DIR>" } else { "" });
            }
            println!("total={}", files.len());
        }
        _ => {
            println!("usage:");
            println!("  yunx github <url>");
            println!("  yunx fetch <url> [name] [outdir]");
            println!("  yunx quark <share-url> [cookie] [pdir_fid]");
            println!("  yunx link <share-url> <cookie> <subdir_fid> <file_index>");
            println!("  yunx transfer <share-url> <cookie> <subdir_fid> <file_index> [save_dir]");
            println!("  yunx lsmine <cookie> [dir_fid]");
        }
    }
    Ok(())
}

/// 转存任务完成后，个人盘列表可能有秒级延迟：找不到就重试（最多 6 次 / 约 6 秒）。
async fn find_saved(cookie: &str, dir_fid: &str, name: &str) -> anyhow::Result<quark::ShareFile> {
    let mut last_err: Option<anyhow::Error> = None;
    for _ in 0..6 {
        match quark::list_my_files(cookie, dir_fid).await {
            Ok(files) => {
                if let Some(f) = files.into_iter().find(|f| f.file_name == name) {
                    return Ok(f);
                }
            }
            Err(e) => last_err = Some(e),
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    if let Some(e) = last_err {
        return Err(anyhow::anyhow!("查找转存结果失败（{e}）"));
    }
    anyhow::bail!("转存后在临时目录里没找到 {name}")
}