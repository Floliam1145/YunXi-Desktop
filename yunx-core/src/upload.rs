//! 上传：夸克网盘（对齐 Kotlin `UploadController` / `QuarkUpload`）+ 多平台分发。
//!
//! 本次只实现夸克上传，其他网盘由 [`upload`] 分发时明确报错「该网盘暂不支持上传」。
//! 夸克流程（逐行对齐 `QuarkUpload.kt`）：
//!
//! 1. `file/upload/pre` 建任务 → `file/update/hash` 登记 MD5/SHA1（返回 `finish=true` 即秒传）；
//! 2. 逐片算 OSS 待签串 → `file/upload/auth` 换 `auth_key` → 带 `Authorization` PUT 到 OSS；
//! 3. 用 XML 合并分片（带 `x-oss-callback`，让 OSS 回调通知网盘落库）→ `file/upload/finish`。
//!
//! ★ 每个请求的 `x-oss-date` 与 auth_meta 里的日期必须**同一次取值**，否则签名对不上；
//! ★ OSS 阶段不带 Cookie（`Authorization` 已含全部权限）；
//! ★ 待签串里的 `x-oss-user-agent` 必须与请求头逐字一致。
//!
//! 与 Kotlin 版的实现差异（详见文件末尾单测旁注释）：
//! - 依赖白名单里没有 sha1 crate，所以内置了一份标准 SHA-1 实现（只用于哈希登记）；
//! - 没有 chrono/HTTP 日期库，`httpDate` 用公历换算手写实现；
//! - 分片上传按「一片读进内存（默认 8 MiB）再发定长请求」实现：OSS 临时凭据 PUT 必须带
//!   `Content-Length`，reqwest 的流式 body 会退化成 chunked，签名/兼容性都有风险；
//!   因此进度是「分片粒度」而不是 Kotlin 的「边发边回报」；
//! - 响应里的 `Set-Cookie` 不会回写（调用方只传 `&str` cookie，无法持久化会话刷新）。

use anyhow::{bail, Context, Result};
use md5::{Digest, Md5};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// 夸克业务 API 域名（对齐 QuarkConstants.API_BASE）。
const QUARK_API_BASE: &str = "https://drive-pc.quark.cn";
/// 夸克 `pr` 参数。
const QUARK_PRODUCT: &str = "ucpro";
/// 夸克网页端 origin（OSS 阶段 Referer 用）。
const QUARK_ORIGIN: &str = "https://pan.quark.cn";
/// 夸克 PC 客户端 UA，所有业务请求必须携带（对齐 QuarkConstants.API_USER_AGENT）。
const QUARK_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) quark-cloud-drive/2.5.20 Chrome/100.0.4896.160 Electron/18.3.5.12-a038f7b798 Safari/537.36 Channel/pckk_other_ch";
/// 签名串与请求头里逐字一致的 OSS UA（对齐 QuarkUpload.OSS_AGENT）。
const OSS_AGENT: &str = "aliyun-sdk-js/6.6.1 Chrome 98.0.4758.80 on Windows 10 64-bit";
/// OSS 分片默认 8 MiB（对齐 QuarkUpload.DEFAULT_PART_SIZE；服务端会在 metadata.part_size 给值）。
const DEFAULT_PART_SIZE: u64 = 8 * 1024 * 1024;
/// 单分片内存上限：防止服务端返回离谱的 part_size 把内存打爆。
const MAX_PART_SIZE: u64 = 512 * 1024 * 1024;
/// 预览/日志用的响应片段长度。
const SNIPPET_CHARS: usize = 300;

/// 夸克/UC 这类「OSS 临时凭据直传」网的公共参数。
///
/// UC（`UCApi.upload`）与夸克接口路径、签名流程完全一致，只有域名 / `pr` / UA / origin 不同；
/// 以后要支持 UC，只要再给一个 `QuarkEndpoint` 常量并开放到 [`upload`] 分发即可。
struct QuarkEndpoint {
    api_base: &'static str,
    product: &'static str,
    origin: &'static str,
    user_agent: &'static str,
}

/// 夸克端点常量。
const QUARK: QuarkEndpoint = QuarkEndpoint {
    api_base: QUARK_API_BASE,
    product: QUARK_PRODUCT,
    origin: QUARK_ORIGIN,
    user_agent: QUARK_USER_AGENT,
};

/// 夸克上传：预检 → 登记哈希（秒传）→ OSS 分片直传 → 合并 → finish。
///
/// - `cookie`：夸克网页端 Cookie（含 `__pus` / `__puus`）；
/// - `file_path`：待上传的本地文件；
/// - `to_pdir_fid`：目标目录 fid，空串按根目录 `"0"` 处理；
/// - `on_progress(已处理字节, 总字节)`：算哈希阶段回报读取进度，上传阶段回报已传分片边界，
///   完成/秒传后回报 `(size, size)`。
pub async fn quark_upload(
    cookie: &str,
    file_path: &Path,
    to_pdir_fid: &str,
    on_progress: impl Fn(u64, u64) + Send,
) -> Result<()> {
    quark_like_upload(&QUARK, cookie, file_path, to_pdir_fid, on_progress).await
}

/// 多平台上传分发：目前只有夸克实现，其余网盘一律返回明确错误。
///
/// 平台名不区分大小写，也接受中文「夸克」；未实现平台返回 `该网盘暂不支持上传`
/// （对齐 Kotlin UploadController.supports 的失败文案）。
pub async fn upload(
    platform: &str,
    cookie: &str,
    file_path: &Path,
    to_pdir_fid: &str,
    on_progress: impl Fn(u64, u64) + Send,
) -> Result<()> {
    match platform.trim().to_ascii_lowercase().as_str() {
        "quark" | "夸克" => quark_upload(cookie, file_path, to_pdir_fid, on_progress).await,
        _ => bail!("该网盘暂不支持上传"),
    }
}

/// 夸克/UC 共用的上传实现。
async fn quark_like_upload(
    endpoint: &QuarkEndpoint,
    cookie: &str,
    file_path: &Path,
    to_pdir_fid: &str,
    on_progress: impl Fn(u64, u64) + Send,
) -> Result<()> {
    // ---------- 0. 本地文件信息（对齐 UploadSource.from + QuarkUpload 的空文件校验）----------
    let metadata = std::fs::metadata(file_path)
        .with_context(|| format!("读取本地文件失败：{}", file_path.display()))?;
    if !metadata.is_file() {
        bail!("上传目标不是文件：{}", file_path.display());
    }
    let size = metadata.len();
    if size == 0 {
        bail!("网盘不支持上传空文件");
    }
    let file_name = file_path
        .file_name()
        .and_then(|name| name.to_str())
        .context("文件名不是合法 UTF-8，暂不支持上传")?
        .to_string();
    let mime = guess_mime(&file_name);
    let parent_fid = if to_pdir_fid.trim().is_empty() {
        "0"
    } else {
        to_pdir_fid.trim()
    };

    let client = reqwest::Client::builder()
        // 对齐 OkHttp 的默认超时语义：连接/读不能无限等（慢速大分片放宽到 60s/次读）
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .context("创建上传 HTTP 客户端失败")?;
    on_progress(0, size);

    // ---------- 1. 建上传任务（file/upload/pre）----------
    let now_ms = now_millis();
    let pre_body = json!({
        "ccp_hash_update": true,
        "dir_name": "",
        "file_name": file_name,
        "format_type": mime,
        "pdir_fid": parent_fid,
        "size": size,
        "l_created_at": now_ms,
        "l_updated_at": now_ms,
        "same_path_reuse": false,
    });
    let pre = data_of(&post_json(&client, endpoint, "file/upload/pre", cookie, &pre_body).await?);
    let task_id = pre
        .get("task_id")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string())
        .context("网盘未返回上传任务")?;

    // ---------- 2. 流式计算 MD5 / SHA1 并登记（file/update/hash）----------
    // 注意：这里把读文件/算哈希循环直接写在 async fn 里而不是抽成带回调的辅助函数——
    // 回调类型只有 `Send` 约束，包成闭包跨 await 持有时还需要 `Sync`，会破坏公开签名。
    let (md5_hex, sha1_hex) = {
        use tokio::io::AsyncReadExt;

        let mut file = tokio::fs::File::open(file_path)
            .await
            .with_context(|| format!("打开本地文件失败：{}", file_path.display()))?;
        let mut md5 = Md5::new();
        let mut sha1 = Sha1::new();
        let mut buffer = vec![0u8; 64 * 1024];
        let mut read_total: u64 = 0;
        let mut last_report: u64 = 0;
        loop {
            let count = file
                .read(&mut buffer)
                .await
                .with_context(|| format!("读取本地文件失败：{}", file_path.display()))?;
            if count == 0 {
                break;
            }
            md5.update(&buffer[..count]);
            sha1.update(&buffer[..count]);
            read_total += count as u64;
            // 1 MiB 粒度回报，避免大文件算哈希时界面看起来卡死（对齐 Kotlin digest 的进度）
            if read_total - last_report >= 1024 * 1024 {
                last_report = read_total;
                on_progress(read_total.min(size), size);
            }
        }
        if read_total != size {
            bail!("读取本地文件不完整，请重新选择");
        }
        on_progress(size, size);
        (hex(md5.finalize().as_slice()), hex(&sha1.finalize()))
    };
    let hash_body = json!({
        "md5": md5_hex,
        "sha1": sha1_hex,
        "task_id": task_id,
    });
    let hash =
        data_of(&post_json(&client, endpoint, "file/update/hash", cookie, &hash_body).await?);
    if hash
        .get("finish")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        // 秒传：服务端已有同内容文件，不用传字节
        on_progress(size, size);
        return Ok(());
    }

    // ---------- 3. 校验 OSS 上传凭据（对齐 QuarkUpload 的字段检查）----------
    let bucket = pre
        .get("bucket")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let object_key = pre
        .get("obj_key")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let upload_id = pre
        .get("upload_id")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if bucket.is_empty() || object_key.is_empty() || upload_id.is_empty() {
        bail!("网盘未返回完整上传凭据");
    }
    let upload_url = pre
        .get("upload_url")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let host = reqwest::Url::parse(upload_url)
        .ok()
        .and_then(|url| url.host_str().map(|host| host.to_string()))
        .unwrap_or_default();
    if host.is_empty() {
        bail!("网盘未返回上传服务器");
    }
    // bucket 必须作为子域名出现：上传地址可能是区域域名，也可能是已带 bucket 的域名
    let bucket_host = if host.starts_with(&format!("{bucket}.")) {
        host.clone()
    } else {
        format!("{bucket}.{host}")
    };
    // 对象键按 / 分段编码：OSS 要求每段单独转义，斜杠本身保留
    let object_path = object_key
        .split('/')
        .map(java_url_encode)
        .collect::<Vec<_>>()
        .join("/");
    let address = format!("https://{bucket_host}/{object_path}");
    let declared_part_size = pre
        .get("metadata")
        .and_then(|metadata| metadata.get("part_size"))
        .and_then(|value| value.as_u64())
        .unwrap_or(DEFAULT_PART_SIZE);
    let part_size = if declared_part_size > 0 {
        declared_part_size
    } else {
        DEFAULT_PART_SIZE
    };
    if part_size > MAX_PART_SIZE {
        bail!("网盘返回的分片大小异常（{part_size} 字节）");
    }
    let auth_info = pre.get("auth_info").cloned().unwrap_or(Value::Null);

    // ---------- 4. 分片 PUT 到 OSS（逐片换 auth_key）----------
    let count = size.div_ceil(part_size);
    let mut etags: Vec<String> = Vec::with_capacity(count as usize);
    for index in 0..count {
        let start = index * part_size;
        let stop = (start + part_size).min(size);
        // 同一次取值的日期：auth_meta 与请求头必须逐字一致，否则签名对不上
        let date = http_date();
        let meta = format!(
            "PUT\n\n{mime}\n{date}\n\
             x-oss-date:{date}\n\
             x-oss-user-agent:{OSS_AGENT}\n\
             /{bucket}/{object_key}?partNumber={part_number}&uploadId={upload_id}",
            part_number = index + 1
        );
        let auth_key =
            authorize_part(&client, endpoint, cookie, &task_id, &auth_info, &meta).await?;
        let part_url = format!("{address}?partNumber={}&uploadId={}", index + 1, upload_id);
        // 定长请求体：先按片读进内存（≤ part_size，默认 8 MiB），保证 Content-Length 固定
        let bytes = read_part(file_path, start, stop).await?;
        let response =
            put_part(&client, endpoint, &part_url, &auth_key, &date, mime, &bytes).await?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            bail!(
                "文件上传失败（HTTP {status}）：{}",
                first_chars(&body, SNIPPET_CHARS)
            );
        }
        let etag = response
            .headers()
            .get("ETag")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        if etag.is_empty() {
            bail!("网盘未确认上传分段");
        }
        etags.push(etag);
        on_progress(stop, size);
    }

    // ---------- 5. 合并分片（CompleteMultipartUpload + x-oss-callback）----------
    on_progress(size, size);
    let xml = complete_xml(&etags);
    let date = http_date();
    let content_md5 = base64(Md5::digest(xml.as_bytes()).as_slice());
    let callback_value = pre
        .get("callback")
        .filter(|value| !value.is_null())
        .context("网盘未返回上传回调")?;
    let callback = base64(
        serde_json::to_string(callback_value)
            .context("上传回调序列化失败")?
            .as_bytes(),
    );
    let complete_meta = format!(
        "POST\n{content_md5}\napplication/xml\n{date}\n\
         x-oss-callback:{callback}\n\
         x-oss-date:{date}\n\
         x-oss-user-agent:{OSS_AGENT}\n\
         /{bucket}/{object_key}?uploadId={upload_id}"
    );
    let complete_auth = authorize_part(
        &client,
        endpoint,
        cookie,
        &task_id,
        &auth_info,
        &complete_meta,
    )
    .await?;
    let merged = client
        .post(format!("{address}?uploadId={upload_id}"))
        .header("Authorization", complete_auth)
        .header("Content-MD5", content_md5.as_str())
        .header("Referer", format!("{}/", endpoint.origin))
        .header("User-Agent", endpoint.user_agent)
        .header("x-oss-callback", callback.as_str())
        .header("x-oss-date", date.as_str())
        .header("x-oss-user-agent", OSS_AGENT)
        .header("Content-Type", "application/xml")
        .body(xml)
        .send()
        .await
        .context("合并分片请求失败")?;
    let merged_status = merged.status();
    let merged_body = merged.text().await.unwrap_or_default();
    if !merged_status.is_success() || xml_error(&merged_body) {
        bail!(
            "网盘未完成上传分段合并（HTTP {merged_status}）：{}",
            first_chars(&merged_body, SNIPPET_CHARS)
        );
    }

    // ---------- 6. 通知网盘落库（file/upload/finish）----------
    let finish_body = json!({ "obj_key": object_key, "task_id": task_id });
    post_json(
        &client,
        endpoint,
        "file/upload/finish",
        cookie,
        &finish_body,
    )
    .await?;
    Ok(())
}

/// 夸克业务接口 URL：`{api_base}/1/clouddrive/{path}?pr={product}&fr=pc`。
fn api_url(endpoint: &QuarkEndpoint, path: &str) -> String {
    format!(
        "{}/1/clouddrive/{}?pr={}&fr=pc",
        endpoint.api_base, path, endpoint.product
    )
}

/// 发一次 JSON POST 并校验业务 `status == 200`，返回整个响应 JSON。
///
/// 对齐 Kotlin `postJsonRaw`：只带 Cookie / UA / Content-Type；允许响应没有 `data`。
async fn post_json(
    client: &reqwest::Client,
    endpoint: &QuarkEndpoint,
    path: &str,
    cookie: &str,
    body: &Value,
) -> Result<Value> {
    let url = api_url(endpoint, path);
    let response = client
        .post(&url)
        .header("Cookie", cookie)
        .header("User-Agent", endpoint.user_agent)
        .json(body)
        .send()
        .await
        .with_context(|| format!("请求夸克上传接口失败：{path}"))?;
    let http_status = response.status();
    let text = response.text().await.context("读取夸克上传接口响应失败")?;
    let value: Value = serde_json::from_str(&text).with_context(|| {
        format!(
            "夸克上传接口 {path} 响应不是合法 JSON（HTTP {http_status}）：{}",
            first_chars(&text, SNIPPET_CHARS)
        )
    })?;
    let api_status = value
        .get("status")
        .and_then(|status| status.as_i64())
        .unwrap_or(0);
    if api_status != 200 {
        let code = value
            .get("code")
            .and_then(|code| code.as_i64())
            .unwrap_or(0);
        let message = value
            .get("message")
            .and_then(|message| message.as_str())
            .unwrap_or("");
        match code {
            31001 => bail!("夸克登录态失效，请重新登录（{message}）"),
            _ => bail!("夸克上传请求失败（{path} status={api_status} code={code} {message}）"),
        }
    }
    Ok(value)
}

/// 取响应 JSON 的 `data` 对象（缺省给空对象，对齐 Kotlin `json.optJSONObject("data") ?: JSONObject()`）。
fn data_of(value: &Value) -> Value {
    value
        .get("data")
        .filter(|data| data.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// 换一片的 OSS 上传授权：`file/upload/auth` → `data.auth_key`。
async fn authorize_part(
    client: &reqwest::Client,
    endpoint: &QuarkEndpoint,
    cookie: &str,
    task_id: &str,
    auth_info: &Value,
    auth_meta: &str,
) -> Result<String> {
    let body = json!({
        "auth_info": auth_info,
        "auth_meta": auth_meta,
        "task_id": task_id,
    });
    let data = data_of(&post_json(client, endpoint, "file/upload/auth", cookie, &body).await?);
    let auth_key = data
        .get("auth_key")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if auth_key.is_empty() {
        bail!("网盘未签发上传授权");
    }
    Ok(auth_key.to_string())
}

/// 分片 PUT：对齐 Kotlin `retries = 1`（网络异常重试一次，HTTP 错误不重试）。
async fn put_part(
    client: &reqwest::Client,
    endpoint: &QuarkEndpoint,
    part_url: &str,
    auth_key: &str,
    date: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<reqwest::Response> {
    let mut attempt = 0u32;
    loop {
        let request = client
            .put(part_url)
            .header("Authorization", auth_key)
            .header("Referer", format!("{}/", endpoint.origin))
            .header("User-Agent", endpoint.user_agent)
            .header("Content-Type", mime)
            .header("x-oss-date", date)
            .header("x-oss-user-agent", OSS_AGENT)
            .body(bytes.to_vec());
        match request.send().await {
            Ok(response) => return Ok(response),
            Err(err) if attempt == 0 => {
                // 单次网络抖动重试一次（Kotlin：retries = 1）
                attempt += 1;
                if std::env::var("YUNX_DEBUG").is_ok() {
                    eprintln!("[debug] 分片上传重试：{err}");
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            Err(err) => {
                return Err(anyhow::Error::new(err)).context("分片上传请求失败");
            }
        }
    }
}

/// 读本地文件 `[start, end)` 区间到内存；读不满视为文件被改动/读取不完整。
async fn read_part(file_path: &Path, start: u64, end: u64) -> Result<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    let length = end - start;
    if length > MAX_PART_SIZE {
        bail!("分片大小异常（{length} 字节）");
    }
    let length = usize::try_from(length).context("分片大小超出平台限制")?;
    let mut file = tokio::fs::File::open(file_path)
        .await
        .with_context(|| format!("打开本地文件失败：{}", file_path.display()))?;
    file.seek(std::io::SeekFrom::Start(start))
        .await
        .context("定位本地文件失败")?;
    let mut buffer = vec![0u8; length];
    file.read_exact(&mut buffer)
        .await
        .context("读取本地文件不完整，请重新选择")?;
    Ok(buffer)
}

/// 当前时间毫秒（对齐 Kotlin `System.currentTimeMillis()`）。
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// HTTP 日期（OSS V1 `Date` / `x-oss-date` 用，RFC 1123 GMT）。
fn http_date() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    http_date_at(seconds)
}

/// 指定 Unix 秒数的 RFC 1123 GMT 日期（单测用固定时间戳验证，避免引入时间库）。
fn http_date_at(unix_seconds: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let seconds = unix_seconds.max(0);
    let days = seconds.div_euclid(86_400);
    let remainder = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = remainder / 3600;
    let minute = (remainder % 3600) / 60;
    let second = remainder % 60;
    let weekday = WEEKDAYS[days.rem_euclid(7) as usize];
    format!(
        "{weekday}, {day:02} {} {year:04} {hour:02}:{minute:02}:{second:02} GMT",
        MONTHS[(month - 1) as usize]
    )
}

/// 公历「1970-01-01 起的天数」→ (年, 月, 日)，Howard Hinnant civil_from_days 算法。
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month_u64 = if mp < 10 { mp + 3 } else { mp - 9 };
    let month = month_u64 as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// 按扩展名猜 MIME（对齐 Kotlin `UploadSource.guessMime`）。
fn guess_mime(file_name: &str) -> &'static str {
    let extension = file_name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        "txt" | "md" | "log" => "text/plain",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

/// 小写十六进制。
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0F) as usize] as char);
    }
    out
}

/// 标准 Base64（带 `=` 填充；OSS `Content-MD5` 与 `x-oss-callback` 用）。
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let value = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((value >> 18) & 63) as usize] as char);
        out.push(TABLE[((value >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((value >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(value & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Java `URLEncoder.encode(segment, "UTF-8")` 的等价实现（再把 `+` 换成 `%20`）。
///
/// 夸克的对象键编码沿用 Java 规则：保留 `A-Z a-z 0-9 - _ . *`，空格编码成 `+`（这里直接
/// 输出 `%20`），其余字节按 UTF-8 逐字节 `%XX`。不直接使用 urlencoding crate 是因为它对
/// `*` / `~` 的处理与 Java 不同，会让 objectPath 与待签串/对象键对不上。
fn java_url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let ch = *byte as char;
        let keep = ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '*');
        if keep {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// XML 转义（OSS 回调/合并报文的 ETag 用）。
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// `CompleteMultipartUpload` 报文（对齐 Kotlin `UploadSigning.completeXml`）。
fn complete_xml(etags: &[String]) -> String {
    let mut xml = String::from("<CompleteMultipartUpload>");
    for (index, etag) in etags.iter().enumerate() {
        xml.push_str(&format!(
            "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
            index + 1,
            xml_escape(etag)
        ));
    }
    xml.push_str("</CompleteMultipartUpload>");
    xml
}

/// OSS/S3 的错误响应都是 XML `<Error>`（可能带命名空间前缀），不能只看状态码。
fn xml_error(body: &str) -> bool {
    body.contains("<Error>")
        || body.contains("<Error ")
        || body.contains(":Error>")
        || body.contains(":Error ")
}

/// 截取响应片段用于错误信息（避免把超长 HTML/XML 整个抛给 UI）。
fn first_chars(value: &str, count: usize) -> String {
    value.chars().take(count).collect()
}

// ---------------------------------------------------------------------------
// 内置 SHA-1（依赖白名单里没有 sha1 crate，只用于夸克的 file/update/hash 登记）
// ---------------------------------------------------------------------------

/// 极简 SHA-1：标准 FIPS 180-1 实现，`update` 可流式喂数据。
struct Sha1 {
    state: [u32; 5],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

impl Sha1 {
    fn new() -> Self {
        Self {
            state: [
                0x6745_2301,
                0xEFCD_AB89,
                0x98BA_DCFE,
                0x1032_5476,
                0xC3D2_E1F0,
            ],
            buffer: [0u8; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    /// 追加数据；内部按 64 字节分块压缩。
    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    /// 收尾：补 `0x80`、补零到 56 字节、追加 64 位大端总位数，输出 20 字节摘要。
    fn finalize(mut self) -> [u8; 20] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buffer_len != 56 {
            self.update(&[0x00]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 20];
        for (index, word) in self.state.iter().enumerate() {
            out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut words = [0u32; 80];
        for (index, word) in words.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                block[index * 4],
                block[index * 4 + 1],
                block[index * 4 + 2],
                block[index * 4 + 3],
            ]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SHA-1 已知测试向量（标准 FIPS 180-1 用例）。
    #[test]
    fn sha1_matches_known_vectors() {
        let mut sha1 = Sha1::new();
        sha1.update(b"abc");
        assert_eq!(
            hex(&sha1.finalize()),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );

        let sha1 = Sha1::new();
        assert_eq!(
            hex(&sha1.finalize()),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );

        // 跨 64 字节块边界的经典用例
        let mut sha1 = Sha1::new();
        sha1.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        assert_eq!(
            hex(&sha1.finalize()),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );

        // 分两次喂数据结果必须一致（流式读取依赖这一点）
        let mut one_shot = Sha1::new();
        one_shot.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        let mut chunked = Sha1::new();
        chunked.update(b"abcdbcdecdef");
        chunked.update(b"defgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        assert_eq!(one_shot.finalize(), chunked.finalize());
    }

    /// Base64 / HTTP 日期 / 合并 XML / OSS 错误识别 / 对象键编码。
    #[test]
    fn signing_helpers_match_known_values() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(
            base64(b"any carnal pleasure."),
            "YW55IGNhcm5hbCBwbGVhc3VyZS4="
        );
        assert_eq!(base64(b""), "");

        // 2023-11-14 22:13:20 UTC（OSS 的 Date 头必须是 RFC 1123 GMT）
        assert_eq!(http_date_at(1_700_000_000), "Tue, 14 Nov 2023 22:13:20 GMT");

        let xml = complete_xml(&[r#""etag-1""#.to_string()]);
        assert_eq!(
            xml,
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber>\
             <ETag>&quot;etag-1&quot;</ETag></Part></CompleteMultipartUpload>"
        );
        assert!(xml_error("<Error><Code>NoSuchUpload</Code></Error>"));
        assert!(xml_error("<oss:Error xmlns:oss=\"x\">"));
        assert!(!xml_error(
            "<CompleteMultipartUploadResult><ETag>x</ETag></CompleteMultipartUploadResult>"
        ));

        // 对象键按 Java URLEncoder 规则分段编码（斜杠由调用方保留）
        assert_eq!(java_url_encode("a b+c/d"), "a%20b%2Bc%2Fd");
        assert_eq!(java_url_encode("中文.txt"), "%E4%B8%AD%E6%96%87.txt");

        assert_eq!(guess_mime("movie.MP4"), "video/mp4");
        assert_eq!(guess_mime("unknown.bin"), "application/octet-stream");
    }
}
