//! 内置下载器：流式写文件 + 进度回调。aria2 接管是后续阶段。

use anyhow::{Context, Result};
use futures_util::StreamExt;
use std::path::Path;
use tokio::io::AsyncWriteExt;

pub struct Progress {
    pub downloaded: u64,
    pub total: Option<u64>,
}

pub async fn fetch_to_file<F>(
    url: &str,
    file_name: &str,
    dir: &Path,
    headers: &[(String, String)],
    mut on_progress: F,
) -> Result<std::path::PathBuf>
where
    F: FnMut(Progress) + Send,
{
    tokio::fs::create_dir_all(dir).await.ok();
    let target = dir.join(file_name);

    let client = reqwest::Client::builder()
        .user_agent("YunX-RS/0.1")
        .build()
        .context("build http client")?;

    let mut req = client.get(url);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.send().await.context("send request")?;
    if !resp.status().is_success() {
        anyhow::bail!("HTTP {}", resp.status());
    }

    let total = resp.content_length();
    let mut file = tokio::fs::File::create(&target).await.context("create file")?;
    let mut stream = resp.bytes_stream();
    let mut downloaded: u64 = 0;
    let mut last_report: u64 = 0;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("read chunk")?;
        file.write_all(&chunk).await.context("write chunk")?;
        downloaded += chunk.len() as u64;
        if downloaded - last_report >= 512 * 1024 {
            last_report = downloaded;
            on_progress(Progress { downloaded, total });
        }
    }
    file.flush().await.ok();
    on_progress(Progress { downloaded, total });
    Ok(target)
}