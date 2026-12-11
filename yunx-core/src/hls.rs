//! HLS(m3u8) 下载：解析 master/media playlist → 分片并发下载 → 按顺序合并。
//!
//! 移植自 Kotlin 版 `HlsDownloader` + `HlsRequestPolicy`（桌面端自用），行为对齐点：
//! - 只接受 HTTPS；跨源（scheme/host/port 任一不同）请求自动摘掉 Cookie / Authorization /
//!   Referer / Origin 等敏感头，避免把网盘凭据带到第三方 CDN；
//! - 手动跟随重定向（最多 5 跳），每一跳都重新套用上面的头部策略；
//! - 播放列表（1 MiB）、单分片（512 MiB）、分片数（20000）、总下载量（100 GiB）都有上限；
//! - 支持 `#EXT-X-MAP` 初始化段（fMP4，如 `init.mp4`）：先写初始化段，再按顺序写分片；
//! - master playlist 里选 **BANDWIDTH 最高** 的清晰度（Kotlin 取第一个，见文末差异说明）；
//! - 分片先并发落到隐藏临时文件，最后按序合并成单个 `.ts` / `.mp4`，失败时清理临时文件与半成品。
//!
//! 加密流（`#EXT-X-KEY`，AES-128）暂不支持：依赖白名单里没有 aes / cbc crate，无法解密，
//! 这里明确返回错误而不是悄悄产出损坏文件。将来允许新增 crate 时，可在
//! `download_segment` 里按 KEY URI 取密钥、按 `IV`（缺省用序列号）做 CBC 解密后再落盘。
//! `#EXT-X-BYTERANGE` 同样明确拒绝（Kotlin 版行为一致）。

use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use reqwest::Url;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

/// 单个请求最多跟随的重定向次数（对齐 Kotlin MAX_REDIRECTS）。
const MAX_REDIRECTS: usize = 5;
/// 播放列表最大 1 MiB（对齐 Kotlin MAX_PLAYLIST_BYTES）。
const MAX_PLAYLIST_BYTES: usize = 1024 * 1024;
/// 分片数量上限（对齐 Kotlin MAX_SEGMENTS）。
const MAX_SEGMENTS: usize = 20_000;
/// 单个分片最大 512 MiB（对齐 Kotlin MAX_SEGMENT_BYTES）。
const MAX_SEGMENT_BYTES: u64 = 512 * 1024 * 1024;
/// 整次 HLS 下载最大 100 GiB（对齐 Kotlin MAX_TOTAL_BYTES）。
const MAX_TOTAL_BYTES: u64 = 100 * 1024 * 1024 * 1024;
/// 默认 UA（与 download.rs 保持一致）。
const USER_AGENT: &str = "YunX-RS/0.1";

/// 跨源请求要摘掉的敏感头（对齐 Kotlin HlsRequestPolicy.sensitiveHeaders）。
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "cookie",
    "origin",
    "proxy-authorization",
    "referer",
];

/// 进度消息：分片的 Content-Length（用于估算总量）与已写字节数。
enum ProgressMsg {
    /// 某分片声明的长度：累加后作为「预计总量」回报给调用方。
    Total(u64),
    /// 某分片本次新写入的字节数。
    Bytes(u64),
}

/// 解析出来的 media playlist。
#[derive(Debug)]
struct MediaPlaylist {
    /// `#EXT-X-MAP` 初始化段（fMP4 才有）。
    init: Option<Url>,
    /// 按播放顺序排列的分片地址。
    segments: Vec<Url>,
}

/// HLS 下载主入口：解析 playlist → 并发下载分片 → 按顺序合并到 `dir/file_name`。
///
/// - `headers`：取播放列表/分片时附带的请求头（通常是从网盘取直链时的 Cookie / UA / Referer），
///   只在同源请求上原样携带，跨源自动过滤敏感头；
/// - `concurrency`：分片并发数（1~16，超出按边界夹取）；
/// - `on_progress(已下载字节, 预计总量)`：预计总量是「已收到 Content-Length 的分片之和」，
///   `0` 表示服务器没给长度（chunked）；全部合并完成后会再回报一次 `(总字节, 总字节)`。
pub async fn download_hls<F>(
    url: &str,
    file_name: &str,
    dir: &Path,
    headers: &[(String, String)],
    concurrency: usize,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, u64) + Send,
{
    if file_name.trim().is_empty() {
        bail!("HLS 输出文件名不能为空");
    }
    let start = Url::parse(url.trim()).with_context(|| format!("HLS 地址无效：{url}"))?;
    if start.scheme() != "https" {
        // 对齐 HlsRequestPolicy.initialUrl：只接受 HTTPS（防止凭据走明文）
        bail!("HLS 地址必须是 HTTPS");
    }
    // 凭据的「源」固定为最初请求的地址；后续每个目标都按它判断是否同源
    let credential_origin = origin_key(&start);
    let client = hls_client()?;

    // 1. 拉播放列表：可能是 media playlist，也可能先 master 再 media（最多再嵌 3 层）
    let (mut playlist_url, mut text) =
        fetch_playlist(&client, &start, &credential_origin, headers).await?;
    for _ in 0..3 {
        if !is_master(&text) {
            break;
        }
        let variant = select_variant(&text, &playlist_url)?
            .context("master playlist 里没有可用的清晰度（#EXT-X-STREAM-INF）")?;
        let (next_url, next_text) =
            fetch_playlist(&client, &variant, &credential_origin, headers).await?;
        playlist_url = next_url;
        text = next_text;
    }
    if is_master(&text) {
        bail!("HLS master playlist 嵌套层数超过上限");
    }

    // 2. 解析 media playlist（分片地址全部解析成受支持的 HTTPS 绝对地址）
    let playlist = parse_media_playlist(&text, &playlist_url)?;
    let total_parts = playlist.segments.len() + playlist.init.is_some() as usize;
    if total_parts == 0 {
        bail!("HLS 播放列表里没有分片（media playlist 为空）");
    }

    // 3. 输出目录与隐藏临时分片文件（同一目录，合并完成即删）
    tokio::fs::create_dir_all(dir)
        .await
        .with_context(|| format!("创建下载目录失败：{}", dir.display()))?;
    let target = dir.join(file_name);
    let base_name = Path::new(file_name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "hls".to_string());
    let stamp = unique_stamp();

    // 初始化段排在最前面，保证合并顺序 = 播放顺序
    let mut parts_urls: Vec<Url> = Vec::with_capacity(total_parts);
    if let Some(init) = playlist.init {
        parts_urls.push(init);
    }
    parts_urls.extend(playlist.segments);

    // 4. 并发下载：进度消息走 mpsc，一边等分片完成一边回报进度
    let concurrency = concurrency.clamp(1, 16);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ProgressMsg>();
    let jobs: Vec<(
        Url,
        PathBuf,
        tokio::sync::mpsc::UnboundedSender<ProgressMsg>,
    )> = parts_urls
        .into_iter()
        .enumerate()
        .map(|(index, segment)| {
            let part = part_path(dir, &base_name, stamp, index);
            (segment, part, tx.clone())
        })
        .collect();
    // 主线程不再持有发送端：全部分片任务结束（成功或失败被丢弃）后通道才会关闭，
    // monitor 才能结束
    drop(tx);

    let downloads = async {
        let client_ref = &client;
        let origin_ref = &credential_origin;
        let stream =
            futures_util::stream::iter(jobs.into_iter().map(|(segment, part, tx)| async move {
                download_segment(client_ref, &segment, origin_ref, headers, &part, &tx).await
            }))
            .buffer_unordered(concurrency);
        let mut stream = Box::pin(stream);
        let mut finished = 0usize;
        while let Some(result) = stream.next().await {
            result?;
            finished += 1;
            if std::env::var("YUNX_DEBUG").is_ok() {
                println!("[debug] HLS 分片 {finished}/{total_parts}");
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    let monitor = async {
        let mut downloaded: u64 = 0;
        let mut total_known: u64 = 0;
        while let Some(msg) = rx.recv().await {
            match msg {
                ProgressMsg::Total(len) => {
                    total_known = total_known.saturating_add(len);
                    on_progress(downloaded, total_known);
                }
                ProgressMsg::Bytes(count) => {
                    downloaded = downloaded.saturating_add(count);
                    if downloaded > MAX_TOTAL_BYTES {
                        bail!("HLS 总下载量超过限制（100 GiB）");
                    }
                    on_progress(downloaded, total_known);
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    let (download_result, monitor_result) = tokio::join!(downloads, monitor);
    if let Err(err) = download_result {
        cleanup_parts(dir, &base_name, stamp, total_parts).await;
        return Err(err);
    }
    if let Err(err) = monitor_result {
        cleanup_parts(dir, &base_name, stamp, total_parts).await;
        return Err(err);
    }

    // 5. 按顺序合并；中途失败不留下半成品
    let merged = async {
        let mut out = tokio::fs::File::create(&target)
            .await
            .with_context(|| format!("创建输出文件失败：{}", target.display()))?;
        let mut written: u64 = 0;
        for index in 0..total_parts {
            let part = part_path(dir, &base_name, stamp, index);
            let mut file = tokio::fs::File::open(&part)
                .await
                .with_context(|| format!("打开 HLS 分片临时文件失败：{}", part.display()))?;
            written += tokio::io::copy(&mut file, &mut out)
                .await
                .with_context(|| format!("合并 HLS 分片失败：{}", part.display()))?;
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
        }
        out.flush().await.context("刷新输出文件失败")?;
        Ok::<u64, anyhow::Error>(written)
    }
    .await;
    let written = match merged {
        Ok(written) => written,
        Err(err) => {
            cleanup_parts(dir, &base_name, stamp, total_parts).await;
            let _ = tokio::fs::remove_file(&target).await;
            return Err(err);
        }
    };

    // 合并完成后总量就等于实际字节数，再回报一次最终进度
    on_progress(written, written);
    Ok(target)
}

/// 创建 HLS 专用客户端：禁用自动重定向（跨源跳转要重新套头部策略）。
///
/// 连接/读超时防止 CDN 半死不活时任务永久挂起（Kotlin OkHttp 默认 10s；这里放宽到
/// 15s / 60s，避免慢速大分片被误杀）。
fn hls_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .context("创建 HLS HTTP 客户端失败")
}

/// `(scheme, host, port)` 三元组，用于判断请求目标是否与凭据源同源。
type OriginKey = (String, String, u16);

fn origin_key(url: &Url) -> OriginKey {
    (
        url.scheme().to_string(),
        url.host_str().unwrap_or("").to_ascii_lowercase(),
        url.port_or_known_default().unwrap_or(0),
    )
}

fn same_origin(url: &Url, origin: &OriginKey) -> bool {
    origin_key(url) == *origin
}

/// 按同源策略挑选要发的请求头：跨源时摘掉敏感头（Cookie / Authorization / Referer / Origin ...）。
fn headers_for(
    target: &Url,
    credential_origin: &OriginKey,
    headers: &[(String, String)],
) -> Vec<(String, String)> {
    if same_origin(target, credential_origin) {
        headers.to_vec()
    } else {
        headers
            .iter()
            .filter(|(name, _)| {
                let lower = name.to_ascii_lowercase();
                !SENSITIVE_HEADERS
                    .iter()
                    .any(|sensitive| lower == *sensitive)
            })
            .cloned()
            .collect()
    }
}

/// 错误信息里只带 `scheme://host/path`，不带查询串（直链 token 常放在 query 里，不能进日志）。
fn url_label(url: &Url) -> String {
    format!(
        "{}://{}{}",
        url.scheme(),
        url.host_str().unwrap_or(""),
        url.path()
    )
}

/// 拉取播放列表文本：手动跟随 3xx，逐跳套用头部策略，并限制响应体大小。
async fn fetch_playlist(
    client: &reqwest::Client,
    start: &Url,
    credential_origin: &OriginKey,
    headers: &[(String, String)],
) -> Result<(Url, String)> {
    let mut current = start.clone();
    for redirects in 0..=MAX_REDIRECTS {
        let mut request = client.get(current.clone());
        for (name, value) in headers_for(&current, credential_origin, headers) {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("请求 HLS 播放列表失败：{}", url_label(&current)))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .context("HLS 播放列表重定向缺少 Location")?;
            let next = resolve_url(&current, location)?;
            if redirects == MAX_REDIRECTS {
                bail!("HLS 重定向次数超过上限（{MAX_REDIRECTS}）");
            }
            current = next;
            continue;
        }
        if !status.is_success() {
            bail!(
                "HLS 播放列表请求失败：HTTP {status}（{}）",
                url_label(&current)
            );
        }
        if let Some(len) = response.content_length() {
            if len > MAX_PLAYLIST_BYTES as u64 {
                bail!("HLS 播放列表超过大小限制（1 MiB）");
            }
        }
        let mut body: Vec<u8> = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("读取 HLS 播放列表失败")?;
            if body.len() + chunk.len() > MAX_PLAYLIST_BYTES {
                bail!("HLS 播放列表超过大小限制（1 MiB）");
            }
            body.extend_from_slice(&chunk);
        }
        return Ok((current, String::from_utf8_lossy(&body).into_owned()));
    }
    bail!("HLS 重定向次数超过上限（{MAX_REDIRECTS}）")
}

/// 下载单个分片到隐藏临时文件；返回前不校验内容，只保证写满。
async fn download_segment(
    client: &reqwest::Client,
    start: &Url,
    credential_origin: &OriginKey,
    headers: &[(String, String)],
    part: &Path,
    tx: &tokio::sync::mpsc::UnboundedSender<ProgressMsg>,
) -> Result<()> {
    let mut current = start.clone();
    for redirects in 0..=MAX_REDIRECTS {
        let mut request = client.get(current.clone());
        for (name, value) in headers_for(&current, credential_origin, headers) {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("请求 HLS 分片失败：{}", url_label(&current)))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .context("HLS 分片重定向缺少 Location")?;
            let next = resolve_url(&current, location)?;
            if redirects == MAX_REDIRECTS {
                bail!("HLS 重定向次数超过上限（{MAX_REDIRECTS}）");
            }
            current = next;
            continue;
        }
        if !status.is_success() {
            bail!("HLS 分片请求失败：HTTP {status}（{}）", url_label(&current));
        }
        if let Some(len) = response.content_length() {
            if len > MAX_SEGMENT_BYTES {
                bail!("HLS 分片超过大小限制（512 MiB）");
            }
            let _ = tx.send(ProgressMsg::Total(len));
        }
        let mut file = tokio::fs::File::create(part)
            .await
            .with_context(|| format!("创建 HLS 分片临时文件失败：{}", part.display()))?;
        let mut written: u64 = 0;
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("读取 HLS 分片失败")?;
            written = written.saturating_add(chunk.len() as u64);
            if written > MAX_SEGMENT_BYTES {
                bail!("HLS 分片超过大小限制（512 MiB）");
            }
            file.write_all(&chunk)
                .await
                .context("写入 HLS 分片临时文件失败")?;
            let _ = tx.send(ProgressMsg::Bytes(chunk.len() as u64));
        }
        file.flush().await.context("刷新 HLS 分片临时文件失败")?;
        if written == 0 {
            bail!("HLS 分片内容为空：{}", url_label(&current));
        }
        return Ok(());
    }
    bail!("HLS 重定向次数超过上限（{MAX_REDIRECTS}）")
}

/// 播放列表里的相对/绝对地址 → 受支持的 HTTPS 绝对地址。
fn resolve_url(base: &Url, raw: &str) -> Result<Url> {
    let resolved = base
        .join(raw.trim())
        .with_context(|| format!("HLS 地址无法解析：{raw}"))?;
    if resolved.scheme() != "https" {
        bail!("HLS 目标地址不是 HTTPS：{raw}");
    }
    Ok(resolved)
}

/// 是否是 master playlist（含 `#EXT-X-STREAM-INF`）。
fn is_master(text: &str) -> bool {
    text.lines()
        .any(|line| line.trim_start().starts_with("#EXT-X-STREAM-INF:"))
}

/// 从 master playlist 里选码率最高的子播放列表；不是 master 返回 `None`。
///
/// 对齐 Kotlin 的 `resolveMediaPlaylist`（都取 `#EXT-X-STREAM-INF` 的下一行 URI），
/// 但按 `BANDWIDTH` 取最大，而不是取第一个。
fn select_variant(text: &str, base: &Url) -> Result<Option<Url>> {
    let lines: Vec<&str> = text.lines().collect();
    let mut best: Option<(u64, Url)> = None;
    for (index, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") else {
            continue;
        };
        // BANDWIDTH 缺失按 0 处理（不因此放弃该清晰度）
        let bandwidth = parse_attribute(attrs, "BANDWIDTH")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        // variant 的 URI 在 #EXT-X-STREAM-INF 的下一行
        let mut uri = None;
        for next in lines.iter().skip(index + 1) {
            let next = next.trim();
            if next.is_empty() {
                continue;
            }
            if next.starts_with('#') {
                break;
            }
            uri = Some(next);
            break;
        }
        let Some(uri) = uri else { continue };
        let resolved = resolve_url(base, uri)?;
        match &best {
            Some((best_bandwidth, _)) if *best_bandwidth >= bandwidth => {}
            _ => best = Some((bandwidth, resolved)),
        }
    }
    Ok(best.map(|(_, url)| url))
}

/// 解析 media playlist：分片地址 + `#EXT-X-MAP` 初始化段。
///
/// 加密流与 BYTERANGE 在这里明确报错（见模块注释）。`#EXT-X-KEY:METHOD=NONE` 表示清空密钥，
/// 允许通过（Kotlin 版把任何 `#EXT-X-KEY` 都当不支持，这里更精确一点）。
fn parse_media_playlist(text: &str, base: &Url) -> Result<MediaPlaylist> {
    let mut playlist = MediaPlaylist {
        init: None,
        segments: Vec::new(),
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-KEY:") {
            let method = parse_attribute(attrs, "METHOD").unwrap_or_default();
            if !method.eq_ignore_ascii_case("NONE") {
                // 依赖白名单里没有 AES 实现，只能明确失败；不要产出损坏的“解密失败”文件
                bail!(
                    "HLS 流已加密（#EXT-X-KEY METHOD={method}）：当前未引入 AES-128 解密依赖，暂不支持加密流"
                );
            }
            continue;
        }
        if line.starts_with("#EXT-X-BYTERANGE") {
            bail!("HLS 分片使用 #EXT-X-BYTERANGE（字节区间），暂不支持");
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-MAP:") {
            // 只取第一个初始化段（对齐 Kotlin parseMapUri 用 firstOrNull）
            if playlist.init.is_none() {
                if let Some(uri) = parse_attribute(attrs, "URI") {
                    playlist.init = Some(resolve_url(base, &uri)?);
                }
            }
            continue;
        }
        if line.starts_with('#') {
            // 其余标签（#EXTINF / #EXT-X-TARGETDURATION / #EXT-X-ENDLIST ...）不影响地址解析
            continue;
        }
        if playlist.segments.len() >= MAX_SEGMENTS {
            bail!("HLS 分片数量超过上限（{MAX_SEGMENTS}）");
        }
        playlist.segments.push(resolve_url(base, line)?);
    }
    Ok(playlist)
}

/// 解析 HLS 属性列表里某个属性值（支持带引号的值，如 `URI="init.mp4"`）。
fn parse_attribute(attrs: &str, name: &str) -> Option<String> {
    for part in split_attributes(attrs) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case(name) {
            continue;
        }
        let value = value.trim();
        // 属性值可能带引号；引号内的逗号已在 split_attributes 里跳过
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        return Some(value.to_string());
    }
    None
}

/// 按逗号切属性列表，但不切双引号里的逗号（如 `CODECS="avc1.4d401f,mp4a.40.2"`）。
fn split_attributes(attrs: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    for (index, ch) in attrs.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                out.push(&attrs[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    out.push(&attrs[start..]);
    out
}

/// 分片临时文件路径（隐藏文件，避免用户看到中间产物）。
fn part_path(dir: &Path, base_name: &str, stamp: u128, index: usize) -> PathBuf {
    dir.join(format!(".{base_name}.hls-{stamp}-{index:04}.part"))
}

/// 每批下载的唯一标记，避免同一文件并发下载/上次残留互相覆盖。
fn unique_stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ ((std::process::id() as u128) << 64)
}

/// 失败时清理分片临时文件。
async fn cleanup_parts(dir: &Path, base_name: &str, stamp: u128, count: usize) {
    for index in 0..count {
        let part = part_path(dir, base_name, stamp, index);
        let _ = tokio::fs::remove_file(&part).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    /// m3u8 解析：master playlist 选最高码率（CODECS 里的逗号不能切断属性解析）。
    #[test]
    fn selects_highest_bandwidth_variant() {
        let base = url("https://cdn.example.com/hls/master.m3u8");
        let text = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=800000,CODECS=\"avc1.4d401f,mp4a.40.2\",RESOLUTION=640x360\n\
            low/index.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5400000,RESOLUTION=1920x1080\n\
            https://cdn2.example.com/hls/1080p.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=1280x720\n\
            mid/index.m3u8\n";
        assert!(is_master(text));
        let variant = select_variant(text, &base).unwrap().unwrap();
        assert_eq!(variant.as_str(), "https://cdn2.example.com/hls/1080p.m3u8");

        // 不是 master：返回 None
        let media = "#EXTM3U\n#EXTINF:2.0,\na.ts\n";
        assert!(!is_master(media));
        assert!(select_variant(media, &base).unwrap().is_none());
    }

    /// m3u8 解析 + 分片 URL 解析：EXT-X-MAP、相对路径、根路径、绝对地址、CRLF。
    #[test]
    fn parses_media_playlist_and_resolves_segment_urls() {
        let base = url("https://cdn.example.com/hls/media/index.m3u8");
        let text = "#EXTM3U\r\n\
            #EXT-X-VERSION:7\r\n\
            #EXT-X-TARGETDURATION:2\r\n\
            #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\"\r\n\
            #EXTINF:2.000,\r\n\
            seg-1.m4s\r\n\
            #EXTINF:2.000,\r\n\
            /absolute/seg-2.m4s\r\n\
            #EXTINF:1.500,\r\n\
            https://edge.example.com/seg-3.m4s\r\n\
            #EXT-X-ENDLIST\r\n";
        let playlist = parse_media_playlist(text, &base).unwrap();
        assert_eq!(
            playlist.init.unwrap().as_str(),
            "https://cdn.example.com/hls/media/init.mp4"
        );
        let segments: Vec<&str> = playlist
            .segments
            .iter()
            .map(|segment| segment.as_str())
            .collect();
        assert_eq!(
            segments,
            vec![
                "https://cdn.example.com/hls/media/seg-1.m4s",
                "https://cdn.example.com/absolute/seg-2.m4s",
                "https://edge.example.com/seg-3.m4s",
            ]
        );
    }

    /// 加密流 / BYTERANGE / 非 HTTPS 分片都要明确报错，而不是产出损坏文件。
    #[test]
    fn rejects_encrypted_byterange_and_plain_http() {
        let base = url("https://cdn.example.com/media.m3u8");

        let encrypted = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:1,\na.ts\n";
        let err = parse_media_playlist(encrypted, &base)
            .unwrap_err()
            .to_string();
        assert!(err.contains("加密"), "错误信息应当说明加密不支持：{err}");

        // METHOD=NONE 只是清空密钥，允许通过
        let clear = "#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:1,\na.ts\n";
        assert_eq!(
            parse_media_playlist(clear, &base).unwrap().segments.len(),
            1
        );

        let byterange = "#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:100@0\na.ts\n";
        assert!(parse_media_playlist(byterange, &base).is_err());

        let plain_http = "#EXTM3U\n#EXTINF:1,\nhttp://cdn.example.com/a.ts\n";
        assert!(parse_media_playlist(plain_http, &base).is_err());
    }
}
