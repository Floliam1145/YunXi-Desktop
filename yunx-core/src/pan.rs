//! 网盘统一分发：URL → 网盘类型。
//!
//! 各网盘模块（pan_uc / pan_baidu / ...）接口签名保持一致，
//! CLI 与 Tauri 前端通过本模块识别网盘后再分发。

/// 支持的网盘/直链类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanKind {
    Quark,
    UC,
    Baidu,
    C139,
    GuangYa,
    Lanzou,
    Pan115,
    Pan123,
    Pan189,
    Xunlei,
    GitHub,
}

impl PanKind {
    pub fn name(self) -> &'static str {
        match self {
            PanKind::Quark => "夸克",
            PanKind::UC => "UC",
            PanKind::Baidu => "百度",
            PanKind::C139 => "天翼139",
            PanKind::GuangYa => "光鸭",
            PanKind::Lanzou => "蓝奏",
            PanKind::Pan115 => "115",
            PanKind::Pan123 => "123",
            PanKind::Pan189 => "天翼189",
            PanKind::Xunlei => "迅雷",
            PanKind::GitHub => "GitHub",
        }
    }
}

/// 按域名识别网盘。返回 None 表示不支持。
pub fn detect(url: &str) -> Option<PanKind> {
    let u = url.trim().to_lowercase();
    if u.contains("pan.quark.cn") {
        Some(PanKind::Quark)
    } else if u.contains("drive.uc.cn") || u.contains("fast.uc.cn") {
        Some(PanKind::UC)
    } else if u.contains("pan.baidu.com") {
        Some(PanKind::Baidu)
    } else if u.contains("cloud.189.cn") {
        Some(PanKind::Pan189)
    } else if u.contains("139.com") || u.contains("h5.139.com") {
        Some(PanKind::C139)
    } else if u.contains("guangya") || u.contains("gy.k2k.top") {
        Some(PanKind::GuangYa)
    } else if u.contains("lanzou") || u.contains("lan.zou") || u.contains("lanzt") {
        Some(PanKind::Lanzou)
    } else if u.contains("115.com") || u.contains("115cdn.com") {
        Some(PanKind::Pan115)
    } else if u.contains("123pan") || u.contains("123684") || u.contains("123865") || u.contains("123912") {
        Some(PanKind::Pan123)
    } else if u.contains("xunlei.com") || u.contains("pan.xunlei") {
        Some(PanKind::Xunlei)
    } else if u.contains("github.com") || u.contains("raw.githubusercontent.com") {
        Some(PanKind::GitHub)
    } else {
        None
    }
}

/// 该网盘是否支持程序内转存（C139/189/Lanzou 等部分网盘仅支持免转存取链）。
pub fn supports_transfer(kind: PanKind) -> bool {
    matches!(
        kind,
        PanKind::Quark | PanKind::UC | PanKind::Baidu | PanKind::GuangYa | PanKind::Pan115 | PanKind::Pan123 | PanKind::Xunlei
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_pans() {
        assert_eq!(detect("https://pan.quark.cn/s/abc"), Some(PanKind::Quark));
        assert_eq!(detect("https://drive.uc.cn/s/abc"), Some(PanKind::UC));
        assert_eq!(detect("https://pan.baidu.com/s/abc"), Some(PanKind::Baidu));
        assert_eq!(detect("https://cloud.189.cn/t/abc"), Some(PanKind::Pan189));
        assert_eq!(detect("https://www.123pan.com/s/abc"), Some(PanKind::Pan123));
        assert_eq!(detect("https://115.com/s/abc"), Some(PanKind::Pan115));
        assert_eq!(detect("https://pan.xunlei.com/s/abc"), Some(PanKind::Xunlei));
        assert_eq!(detect("https://lanzouv.com/abc"), Some(PanKind::Lanzou));
        assert_eq!(detect("https://github.com/a/b"), Some(PanKind::GitHub));
    }

    #[test]
    fn rejects_unknown() {
        assert_eq!(detect("https://example.com/file.zip"), None);
    }
}
