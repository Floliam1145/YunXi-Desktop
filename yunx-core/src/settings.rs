//! 应用设置：主题、引擎、线程数、保存目录等，持久化到 %LOCALAPPDATA%/yunx-rs/settings.json。

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// 主题色（Material 3 primary）
    pub theme_color: String,
    /// dark / light
    pub theme: String,
    /// builtin / aria2 / gopeed
    pub engine: String,
    pub threads: u32,
    pub save_dir: String,
    /// GitHub 镜像前缀（空 = 内置默认）
    pub mirror_prefix: String,
    /// GitHub Token（更新检查/限流用）
    pub github_token: String,
    /// 主窗口尺寸（启动时恢复）
    pub window_width: f64,
    pub window_height: f64,
    /// 夸克取链方式：true=免转存（直接换直链不写入网盘）；默认关闭（走转存）
    pub quark_no_save_download: bool,
    /// 引擎独立线程数：内置分片
    pub threads_builtin: u32,
    /// 引擎独立线程数：aria2（上限 16）
    pub threads_aria2: u32,
    /// 引擎独立线程数：gopeed
    pub threads_gopeed: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme_color: "#6750A4".into(),
            theme: "dark".into(),
            engine: "builtin".into(),
            threads: 8,
            save_dir: String::new(),
            mirror_prefix: String::new(),
            github_token: String::new(),
            window_width: 480.0,
            window_height: 900.0,
            quark_no_save_download: false,
            threads_builtin: 8,
            threads_aria2: 16,
            threads_gopeed: 16,
        }
    }
}

fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yunx-rs")
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

impl Settings {
    pub fn load() -> Settings {
        let path = settings_path();
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let path = settings_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(&path, text)?;
        Ok(())
    }

    /// 按键设置值（字符串），返回更新后的设置。
    pub fn set_key(&mut self, key: &str, value: &str) -> Settings {
        match key {
            "theme_color" => self.theme_color = value.to_string(),
            "theme" => self.theme = value.to_string(),
            "engine" => self.engine = value.to_string(),
            "threads" => {
                if let Ok(n) = value.parse::<u32>() {
                    self.threads = n.clamp(1, 16384);
                }
            }
            "save_dir" => self.save_dir = value.to_string(),
            "mirror_prefix" => self.mirror_prefix = value.to_string(),
            "github_token" => self.github_token = value.to_string(),
            "window_width" => {
                if let Ok(v) = value.parse::<f64>() {
                    self.window_width = v.clamp(400.0, 10000.0);
                }
            }
            "window_height" => {
                if let Ok(v) = value.parse::<f64>() {
                    self.window_height = v.clamp(300.0, 10000.0);
                }
            }
            "quark_no_save_download" => self.quark_no_save_download = value == "true" || value == "1",
            "threads_builtin" => {
                if let Ok(v) = value.parse::<u32>() {
                    self.threads_builtin = v.clamp(1, 16384);
                }
            }
            "threads_aria2" => {
                if let Ok(v) = value.parse::<u32>() {
                    self.threads_aria2 = v.clamp(1, 16);
                }
            }
            "threads_gopeed" => {
                if let Ok(v) = value.parse::<u32>() {
                    self.threads_gopeed = v.clamp(1, 16384);
                }
            }
            _ => {}
        }
        let _ = self.save();
        self.clone()
    }
}
