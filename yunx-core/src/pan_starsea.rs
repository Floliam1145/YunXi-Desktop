//! 星海「中文口令解析」（夸克 / UC）。
//!
//! 中文口令（如「绝对有效 咐置松君杂货铺叩苓」）不是分享链接，本地解析不出来：
//! 问一次星海接口拿到 pwd_id，再合成夸克/UC 分享链接走既有链路。
//! 对齐 Kotlin 版 StarSeaApi / StarSeaConstants。
//!
//! 隐私：口令原文会发往第三方，本地不打日志；失败只记录长度与原因。

use anyhow::{bail, Context, Result};
use serde_json::json;

const RESOLVE_URL: &str = "https://starsea-api.qwq.pics/api/resolve";
const API_KEY: &str = "8bfbe163c670ae500aca5f3b2f060ecc8463e1eb1691ba8d";
const MAX_COMMAND_LENGTH: usize = 120;

#[derive(Debug, Clone)]
pub struct CommandResolve {
    pub platform: String,
    pub pwd_id: String,
}

/// 判断一段文本是否可能是中文口令（非空、不超长、自身不是 URL）。
pub fn looks_like_command(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.len() > MAX_COMMAND_LENGTH {
        return false;
    }
    if t.to_lowercase().contains("http://") || t.to_lowercase().contains("https://") {
        return false;
    }
    true
}

/// pwd_id → 真实分享链接（口令背后的分享本来就在夸克/UC 上）。
pub fn share_link_for(platform: &str, pwd_id: &str) -> String {
    if platform.eq_ignore_ascii_case("uc") {
        format!("https://drive.uc.cn/s/{pwd_id}")
    } else {
        format!("https://pan.quark.cn/s/{pwd_id}")
    }
}

/// 中文口令 → 分享链接（夸克/UC）。只走 step=parse：拿 pwd_id，不碰用户 Cookie。
pub async fn resolve_to_share_link(command: &str) -> Result<String> {
    let r = resolve(command).await?;
    Ok(share_link_for(&r.platform, &r.pwd_id))
}

pub async fn resolve(command: &str) -> Result<CommandResolve> {
    let payload = json!({
        "clipboard": command.trim(),
        "platform": "auto",
        "step": "parse",
    });
    let resp = reqwest::Client::new()
        .post(RESOLVE_URL)
        .header("X-API-Key", API_KEY)
        .header("Accept", "application/json")
        .json(&payload)
        .send()
        .await
        .context("口令解析服务不可达")?;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|_| anyhow::anyhow!(describe_failure(status, "")))?;
    let server_msg = json.get("msg").and_then(|x| x.as_str()).unwrap_or("");
    if json.get("success").and_then(|x| x.as_bool()) != Some(true) {
        bail!("{}", describe_failure(status, server_msg));
    }
    let data = json.get("data").context("口令解析失败：响应缺少 data")?;
    let pwd_id = data.get("pwdId").and_then(|x| x.as_str()).unwrap_or("");
    if pwd_id.is_empty() {
        bail!("口令解析失败：未取到分享 ID");
    }
    Ok(CommandResolve {
        platform: data
            .get("platform")
            .and_then(|x| x.as_str())
            .unwrap_or("quark")
            .to_string(),
        pwd_id: pwd_id.to_string(),
    })
}

fn describe_failure(code: u16, server_msg: &str) -> String {
    if !server_msg.is_empty() {
        return server_msg.to_string();
    }
    match code {
        400 => "口令为空或格式不对".into(),
        401 => "口令解析服务鉴权失败（Key 无效或已轮换）".into(),
        413 => "口令过长".into(),
        429 => "口令解析服务限流，请稍后再试".into(),
        404 => "口令解析服务地址不可用".into(),
        _ => format!("口令解析失败（HTTP {code}）"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_like_command_basics() {
        assert!(looks_like_command("绝对有效 咐置松君杂货铺叩苓"));
        assert!(!looks_like_command("https://pan.quark.cn/s/abc"));
        assert!(!looks_like_command(""));
        assert!(!looks_like_command(&"长".repeat(200)));
    }

    #[test]
    fn share_link_shapes() {
        assert_eq!(share_link_for("uc", "abc"), "https://drive.uc.cn/s/abc");
        assert_eq!(share_link_for("quark", "abc"), "https://pan.quark.cn/s/abc");
    }
}
