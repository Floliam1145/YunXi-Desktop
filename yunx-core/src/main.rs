mod download;
mod github;
mod quark;

use anyhow::Result;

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
            let token = quark::share_token(&share, cookie).await?;
            let files = quark::list_share(&share, cookie, &dir).await?;
            let file = files.get(idx).ok_or_else(|| anyhow::anyhow!("index out of range"))?;
            println!("file={} size={}", file.file_name, file.size);
            let url = quark::share_download_link(&share, &token, file, cookie).await?;
            println!("url_len={} url_head={}", url.len(), &url[..url.len().min(80)]);
        }
        Some("transfer") => {
            let link = args.get(2).ok_or_else(|| anyhow::anyhow!("usage: yunx transfer <share-url> <cookie> <subdir_fid> <file_index>"))?;
            let cookie = args.get(3).ok_or_else(|| anyhow::anyhow!("missing cookie"))?;
            let dir = args.get(4).cloned().unwrap_or_else(|| "0".to_string());
            let idx: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(0);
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
            let mine = quark::list_my_files(cookie, &temp).await?;
            let saved = mine
                .iter()
                .find(|f| f.file_name == file.file_name)
                .ok_or_else(|| anyhow::anyhow!("转存后在临时目录里没找到 {}", file.file_name))?;
            let url = quark::personal_download_link(&saved.fid, cookie).await?;
            println!("saved_fid={} url_len={} url_head={}", saved.fid, url.len(), &url[..url.len().min(90)]);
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
        }
    }
    Ok(())
}