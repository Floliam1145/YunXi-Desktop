//! 网盘统一操作分发：把各网盘模块的差异收敛成一组统一函数。
//!
//! 各模块接口签名一致但结构体不同（file_name/name、isdir/dir 等），
//! 本模块负责转换，CLI 与 Tauri 只依赖这里。

use crate::pan::{detect, PanKind};
use anyhow::{bail, Result};

/// 统一的分享文件。
#[derive(Debug, Clone)]
pub struct PanFile {
    pub fid: String,
    pub name: String,
    pub size: u64,
    pub dir: bool,
}

/// 从 URL 识别网盘。
pub fn kind_of(url: &str) -> Result<PanKind> {
    detect(url).ok_or_else(|| anyhow::anyhow!("不支持的链接（无法识别网盘类型）：{url}"))
}

/// 列分享目录（自动按网盘分发）。
pub async fn list(url: &str, cookie: &str, pdir_fid: &str) -> Result<Vec<PanFile>> {
    let kind = kind_of(url)?;
    match kind {
        PanKind::Quark => {
            let share = crate::quark::parse_share_url(url)?;
            let files = crate::quark::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        PanKind::UC => {
            let share = crate::pan_uc::parse_share_url(url)?;
            let files = crate::pan_uc::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        PanKind::Pan189 => {
            let share = crate::pan_189::parse_share_url(url)?;
            let files = crate::pan_189::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.name,
                    size: f.size,
                    dir: f.isdir,
                })
                .collect())
        }
        PanKind::GitHub => {
            let f = crate::github::parse(url)?;
            Ok(vec![PanFile {
                fid: f.url.clone(),
                name: f.file_name,
                size: 0,
                dir: false,
            }])
        }
        PanKind::GuangYa => {
            let share = crate::pan_guangya::parse_share_url(url)?;
            let files = crate::pan_guangya::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        PanKind::Baidu => {
            let share = crate::pan_baidu::parse_share_url(url)?;
            let files = crate::pan_baidu::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        PanKind::Pan123 => {
            let share = crate::pan_123::parse_share_url(url)?;
            let files = crate::pan_123::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        PanKind::Pan115 => {
            let share = crate::pan_115::parse_share_url(url)?;
            let files = crate::pan_115::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        PanKind::Xunlei => {
            let share = crate::pan_xunlei::parse_share_url(url)?;
            let files = crate::pan_xunlei::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        PanKind::C139 => {
            let share = crate::pan_c139::parse_share_url(url)?;
            let files = crate::pan_c139::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
        PanKind::Lanzou => {
            let share = crate::pan_lanzou::parse_share_url(url)?;
            let files = crate::pan_lanzou::list_share(&share, cookie, pdir_fid).await?;
            Ok(files
                .into_iter()
                .map(|f| PanFile {
                    fid: f.fid,
                    name: f.file_name,
                    size: f.size,
                    dir: f.dir,
                })
                .collect())
        }
    }
}

/// 免转存取链（自动分发）。GitHub 返回原 URL。
pub async fn share_link(url: &str, cookie: &str, pdir_fid: &str, index: usize) -> Result<(PanFile, String)> {
    let kind = kind_of(url)?;
    match kind {
        PanKind::Quark => {
            let share = crate::quark::parse_share_url(url)?;
            let (token, files) = crate::quark::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.file_name.clone(),
                size: f.size,
                dir: f.dir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::quark::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
        PanKind::UC => {
            let share = crate::pan_uc::parse_share_url(url)?;
            let (token, files) = crate::pan_uc::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.file_name.clone(),
                size: f.size,
                dir: f.dir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::pan_uc::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
        PanKind::Pan189 => {
            let share = crate::pan_189::parse_share_url(url)?;
            let (token, files) = crate::pan_189::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.name.clone(),
                size: f.size,
                dir: f.isdir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::pan_189::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
        PanKind::GitHub => {
            let f = crate::github::parse(url)?;
            Ok((
                PanFile {
                    fid: f.url.clone(),
                    name: f.file_name,
                    size: 0,
                    dir: false,
                },
                f.url,
            ))
        }
        PanKind::GuangYa => {
            let share = crate::pan_guangya::parse_share_url(url)?;
            let (token, files) =
                crate::pan_guangya::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.file_name.clone(),
                size: f.size,
                dir: f.dir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::pan_guangya::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
        PanKind::Baidu => {
            let share = crate::pan_baidu::parse_share_url(url)?;
            let (token, files) =
                crate::pan_baidu::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.file_name.clone(),
                size: f.size,
                dir: f.dir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::pan_baidu::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
        PanKind::Pan123 => {
            let share = crate::pan_123::parse_share_url(url)?;
            let (token, files) =
                crate::pan_123::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.file_name.clone(),
                size: f.size,
                dir: f.dir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::pan_123::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
        PanKind::Pan115 => {
            let share = crate::pan_115::parse_share_url(url)?;
            let (token, files) =
                crate::pan_115::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.file_name.clone(),
                size: f.size,
                dir: f.dir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::pan_115::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
        PanKind::Xunlei => {
            let share = crate::pan_xunlei::parse_share_url(url)?;
            let (token, files) =
                crate::pan_xunlei::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.file_name.clone(),
                size: f.size,
                dir: f.dir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::pan_xunlei::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
        PanKind::C139 => {
            let share = crate::pan_c139::parse_share_url(url)?;
            let (token, files) =
                crate::pan_c139::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.file_name.clone(),
                size: f.size,
                dir: f.dir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::pan_c139::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
        PanKind::Lanzou => {
            let share = crate::pan_lanzou::parse_share_url(url)?;
            let (token, files) =
                crate::pan_lanzou::list_share_with_token(&share, cookie, pdir_fid).await?;
            let f = files.get(index).ok_or_else(|| anyhow::anyhow!("文件序号越界"))?;
            let file = PanFile {
                fid: f.fid.clone(),
                name: f.file_name.clone(),
                size: f.size,
                dir: f.dir,
            };
            if file.dir {
                bail!("这是目录，请点进目录后选择文件");
            }
            let link = crate::pan_lanzou::share_download_link(&share, &token, f, cookie).await?;
            Ok((file, link))
        }
    }
}
