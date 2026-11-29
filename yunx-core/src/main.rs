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
            let link = args.get(2).ok_or_else(|| anyhow::anyhow!("usage: yunx quark <share-url> [cookie]"))?;
            let cookie = args.get(3).cloned().unwrap_or_default();
            let share = quark::parse_share_url(link)?;
            let files = quark::list_share(&share, &cookie).await?;
            for f in files.iter().take(20) {
                println!("{:<60} {:>12} {}", f.file_name, f.size, if f.dir { "<DIR>" } else { "" });
            }
            println!("total={}", files.len());
        }
        _ => {
            println!("usage:");
            println!("  yunx github <url>");
            println!("  yunx fetch <url> [name] [outdir]");
            println!("  yunx quark <share-url> [cookie]");
        }
    }
    Ok(())
}