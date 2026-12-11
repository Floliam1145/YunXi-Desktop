//! 内置下载器：流式写文件 + 进度回调；另有 Range 多线程分片下载。

use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use std::path::{Path, PathBuf};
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

fn build_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent("YunX-RS/0.1")
        .build()
        .context("build http client")?)
}

/// 探测总大小：先 Range: bytes=0-0 看 206 + Content-Range，失败退 Content-Length。
async fn probe_size(url: &str, headers: &[(String, String)]) -> Result<Option<u64>> {
    let client = build_client()?;
    let mut req = client.get(url).header("Range", "bytes=0-0");
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(_) => return Ok(None),
    };
    if resp.status().as_u16() == 206 {
        if let Some(cr) = resp.headers().get("content-range") {
            if let Ok(s) = cr.to_str() {
                if let Some(total) = s.rsplit('/').next().and_then(|x| x.trim().parse::<u64>().ok()) {
                    return Ok(Some(total));
                }
            }
        }
    } else if resp.status().is_success() {
        return Ok(resp.content_length());
    }
    Ok(None)
}

/// 下载一个分片（Range）到临时文件；校验写入字节数。
async fn download_part(
    url: &str,
    headers: &[(String, String)],
    start: u64,
    end: u64,
    path: &Path,
    tx: tokio::sync::mpsc::UnboundedSender<u64>,
) -> Result<()> {
    let expected = end - start + 1;
    let client = build_client()?;
    for attempt in 0..=3 {
        let mut req = client
            .get(url)
            .header("Range", format!("bytes={start}-{end}"));
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req.send().await.context("分片请求失败")?;
        if resp.status().as_u16() == 200 {
            bail!("服务器忽略 Range（返回 200 整文件）：应回退单流下载");
        }
        if resp.status().as_u16() != 206 {
            bail!("分片 [{}..{}] 请求失败 HTTP {}", start, end, resp.status());
        }
        let mut file = tokio::fs::File::create(path)
            .await
            .context("create part file")?;
        let mut stream = resp.bytes_stream();
        let mut written: u64 = 0;
        let mut ok = true;
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(c) => c,
                Err(_) => {
                    ok = false;
                    break;
                }
            };
            if file.write_all(&chunk).await.is_err() {
                ok = false;
                break;
            }
            written += chunk.len() as u64;
        }
        file.flush().await.ok();
        if ok && written == expected {
            let _ = tx.send(written);
            return Ok(());
        }
        if attempt == 3 {
            bail!("分片 [{}..{}] 写入字节不足（{} / {}）", start, end, written, expected);
        }
        tokio::time::sleep(std::time::Duration::from_millis(500 * (attempt + 1) as u64)).await;
    }
    unreachable!()
}

/// 多线程分片下载：Range 分片 + 写后校验 + 进度聚合。
///
/// 探测不到大小、文件过小或服务器忽略 Range 时回退单流 `fetch_to_file`。
pub async fn fetch_to_file_parallel<F>(
    url: &str,
    file_name: &str,
    dir: &Path,
    headers: &[(String, String)],
    threads: usize,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(Progress) + Send,
{
    let total = match probe_size(url, headers).await? {
        Some(t) if t >= 2 * 1024 * 1024 => t,
        _ => {
            return fetch_to_file(url, file_name, dir, headers, on_progress).await;
        }
    };
    tokio::fs::create_dir_all(dir).await.ok();
    let target = dir.join(file_name);
    // 分片数取「线程数」与「文件大小 / 最小分片」的较小值：
    // 线程数设很大时（如 4096），若真按一线程一请求会产生海量微小 Range 请求，
    // 导致连接/文件句柄耗尽、服务器拒绝而整体失败。每片至少 512KB。
    const MIN_CHUNK: u64 = 512 * 1024;
    const MAX_PARTS: u64 = 4096;
    let requested = threads.clamp(1, 16384) as u64;
    let parts = requested.min((total / MIN_CHUNK).max(1)).min(MAX_PARTS);
    let chunk = total.div_ceil(parts);
    // 并发上限：同时在飞的 HTTP 请求数（避免瞬时打满连接）
    let permits = parts.min(128).max(1) as usize;
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(permits));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<u64>();

    let mut handles = Vec::new();
    for i in 0..parts {
        let start = i * chunk;
        if start >= total {
            break;
        }
        let end = ((i + 1) * chunk).min(total) - 1;
        let part = dir.join(format!(".{file_name}.part{i}"));
        let url = url.to_string();
        let headers = headers.to_vec();
        let tx = tx.clone();
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire().await;
            download_part(&url, &headers, start, end, &part, tx).await
        }));
    }
    drop(tx);

    let monitor = async {
        let mut downloaded: u64 = 0;
        while let Some(n) = rx.recv().await {
            downloaded += n;
            on_progress(Progress {
                downloaded,
                total: Some(total),
            });
        }
    };
    let (results, _) = tokio::join!(futures_util::future::join_all(handles), monitor);
    for r in results {
        let inner = r.context("分片任务崩溃")?;
        if let Err(e) = inner {
            // 清理分片临时文件
            for i in 0..parts {
                let _ = tokio::fs::remove_file(dir.join(format!(".{file_name}.part{i}"))).await;
            }
            return Err(e);
        }
    }

    // 合并分片
    let mut out = tokio::fs::File::create(&target).await.context("create target")?;
    for i in 0..parts {
        let part = dir.join(format!(".{file_name}.part{i}"));
        if !part.is_file() {
            continue;
        }
        let mut f = tokio::fs::File::open(&part).await.context("open part")?;
        tokio::io::copy(&mut f, &mut out).await.context("merge part")?;
        let _ = tokio::fs::remove_file(&part).await;
    }
    out.flush().await.ok();
    on_progress(Progress {
        downloaded: total,
        total: Some(total),
    });
    Ok(target)
}

#[cfg(test)]
mod parallel_tests {
    /// 网络测试（默认忽略）：高线程数下载大文件应正常完成（分片数受最小分片约束）。
    #[tokio::test]
    #[ignore]
    async fn parallel_download_with_huge_thread_count() {
        let url = std::env::var("YUNX_TEST_URL")
            .unwrap_or_else(|_| "https://github.com/Floliam1145/YunXi-Desktop/releases/download/v1.0.0/YunXi_1.0.0_x64-setup.exe".to_string());
        let expected: u64 = std::env::var("YUNX_TEST_SIZE").ok().and_then(|v| v.parse().ok()).unwrap_or(4_000_000);
        let dir = std::env::temp_dir().join("yunx-test-parallel");
        let _ = std::fs::create_dir_all(&dir);
        let path = super::fetch_to_file_parallel(&url, "test-setup.exe", &dir, &[], 16384, |_| {})
            .await
            .expect("parallel download failed");
        let size = std::fs::metadata(&path).expect("missing file").len();
        println!("downloaded size = {size}");
        assert!(size >= expected, "size too small: {size} < {expected}");
        let _ = std::fs::remove_file(&path);
    }
}
