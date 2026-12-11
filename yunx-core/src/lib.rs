//! YunX 核心库：网盘 / GitHub 链接解析与下载。
//!
//! `yunx`（bin，命令行验证用）与 Tauri 壳 `yunx-desktop-rs` 共享这套实现。

pub mod accounts;
pub mod cloud;
pub mod aria2;
pub mod download;
pub mod github;
pub mod gopeed;
pub mod hls;
pub mod login;
pub mod pan;
pub mod pan_189;
pub mod pan_115;
pub mod pan_123;
pub mod pan_lanzou;
pub mod pan_baidu;
pub mod pan_c139;
pub mod pan_dispatch;
pub mod pan_guangya;
pub mod pan_starsea;
pub mod pan_uc;
pub mod provision;
pub mod quark;
pub mod settings;
pub mod tasks;
pub mod pan_xunlei;
pub mod update;
pub mod video;
pub mod video_acfun;
pub mod video_bilibili;
pub mod video_douyin;
pub mod video_kuaishou;
pub mod video_pixiv;
pub mod video_weibo;
pub mod video_xhs;
pub mod upload;
