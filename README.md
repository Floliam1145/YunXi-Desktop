# YunX RS

YunX Desktop 的 Rust + Tauri 重写版，与 Kotlin 版（`E:\build\yunx-desktop`）并存。

## 为什么并存

Kotlin 版功能完整、持续可用；本仓用 Rust 重写以缩小体积、加快启动，并保留同一套网盘链路。

## 当前进度

**桌面应用（与 Kotlin 原版功能对齐）**
- [x] 完整 UI：自定义标题栏、左侧导航（解析/下载/云盘/设置）、关于页、系统托盘
- [x] 解析页：自动识别网盘、Cookie 输入、目录导航、行内下载进度
- [x] 下载页：任务列表（队列/并发/暂停/继续/取消/重试/删除）、实时进度与速度
- [x] 云盘页：10 个网盘个人盘浏览、下载入队、删除
- [x] 设置页：账号登录（WebView 抓 Cookie）、引擎状态与一键准备/启停、主题色/深浅色、线程数、保存目录
- [x] 任务管理：JSON 持久化、并发槽、暂停/恢复/重试、引擎回退
- [x] 引擎：aria2/gopeed 自动部署（GitHub release → sha256 → 解压 → 启动）
- [x] 上传（夸克 OSS 分片）、HLS(m3u8) 下载
- [x] 更新检查（设置/关于页）

**视频平台解析（与 Kotlin 原版对齐）**
- [x] 7 个平台：哔哩哔哩 / AcFun / 抖音 / 快手 / 微博 / 小红书 / Pixiv
- [x] 统一入口：粘贴视频链接自动识别 → 标题/作者/封面/多条清晰度流/图集
- [x] 视频流下载（m3u8 走 HLS、mp4 走分片）、图集下载（带防盗链 Referer）
- [x] 真实实测：B站（BV/av/b23 短链）与 AcFun 匿名解析通过

**核心链路**
- [x] Cargo workspace：`yunx-core`（lib，解析/下载）+ `yunx-core` bin `yunx`（CLI）+ `src-tauri`（Tauri 壳）
- [x] GitHub 直链解析（releases / raw / blob→raw）与下载
- [x] `yunx pan <url>` 自动识别网盘；`yunx dl` 全网盘通用下载
- [x] Tauri 前端：粘贴链接 → 自动识别 → 目录导航 → 下载 → 进度条 / 引擎/线程选择 / 检查更新

**网盘（11 个，全部接入统一分发）**
| 网盘 | 列表 | 免转存/取链 | 转存 | 说明 |
|---|---|---|---|---|
| 夸克 Quark | ✅ | ✅ | ✅ | 唯一子目录防去重 404；save_as 取新 fid |
| UC | ✅ | ✅ | ✅ | transfer_share/detail + entry=ft |
| 百度 Baidu | ✅ | ✅（内部临时转存） | ✅ | 同步转存；路径型目录参数 |
| 天翼 139 | ✅ | ✅ | ✅ | AES 请求/响应 + mcloud-sign（真机实测列表） |
| 光鸭 GuangYa | ✅ | ✅ | ✅ | 真实匿名链路实测通过 |
| 蓝奏 Lanzou | ✅ | ✅ | — | HTML 解析型；两代模板 + acw 挑战（真链实测） |
| 115 | ✅ | ✅（需 CDN Cookie） | ✅ | 自实现 RSA/XOR/base64 加密协议 |
| 123 | ✅ | ✅ | ✅ | 签名 CRC-32 + 设备 ID + 登录 |
| 天翼 189 | ✅ | ✅ | — | ssoH5 token + MD5 签名 |
| 迅雷 Xunlei | ✅ | ✅（内部临时转存） | ✅ | captcha 双通道签名 |
| 星海口令 | — | — | — | 中文口令 → 夸克/UC 分享链接 |

**下载引擎**
- [x] 内置流式下载（进度回调）
- [x] 内置多线程分片下载（Range 分片 + 写后校验 + 服务器忽略 Range 自动回退单流）
- [x] aria2 引擎（查找本机 aria2c → 随机端口 + 随机 secret → JSON-RPC addUri/tellStatus）
- [x] Gopeed 引擎模块（查找/启动/REST 建任务/进度）

**其他**
- [x] 更新检查（releases/latest + 版本比较 + 镜像前缀；Tauri「检查更新」按钮）
- [x] 单元测试 109 个（链接解析、签名、加密向量、分片、版本比较等）
- [x] release 构建通过（`yunx-desktop-rs.exe` ~12 MB；Kotlin 版含 JRE 100 MB+）
- [ ] 各网盘真实账号联调（用到再验证：Cookie/token 由用户提供）

## 用法

```
yunx github <url>                                    # GitHub 直链解析
yunx fetch <url> [name] [outdir] [--aria2]           # 下载直链（内置/aria2）
yunx pan <share-url> [cookie] [pdir_fid]             # 自动识别网盘列目录
yunx dl <share-url> <cookie> <pdir_fid> <idx> [dir] [threads] [--aria2]  # 全网盘通用下载
yunx quark/link/transfer/lsmine ...                  # 夸克专用旧命令（保留）
```

桌面版：直接运行 `target/release/yunx-desktop-rs.exe`。

## 结构

```
yunx-core/src/
  lib.rs        模块注册
  pan.rs        URL → 网盘识别（PanKind）
  pan_dispatch.rs  统一分发（list / share_link）
  quark.rs      夸克
  pan_uc.rs     UC
  pan_baidu.rs  百度
  pan_c139.rs   天翼139（AES）
  pan_guangya.rs 光鸭
  pan_lanzou.rs 蓝奏（HTML 解析）
  pan_115.rs    115（RSA）
  pan_123.rs    123（签名）
  pan_189.rs    天翼189（MD5 签名）
  pan_xunlei.rs 迅雷（captcha）
  pan_starsea.rs 星海口令
  github.rs     GitHub
  download.rs   流式 + 多线程分片下载
  aria2.rs       aria2 引擎
  gopeed.rs     Gopeed 引擎
  update.rs     更新检查
  main.rs       CLI（yunx）
src-tauri/      Tauri 壳（统一 command：pan_kind/pan_list/pan_download/check_update）
src/            静态前端（无构建步骤）
```

## 已知限制

- 各网盘真实账号联调未做（模块均按 Kotlin 源逐行移植 + 部分匿名链路实测）；
- 115 下载需 CDN Cookie（`*_with_cookie` 变体；统一分发暂用普通版）；
- 天翼 139 签名时间戳按 UTC+8（可用 `YUNX_C139_TZ_OFFSET_MINUTES` 覆盖）；
- 蓝奏/189 不支持程序内转存（有免转存取链）；
- 百度/迅雷的免转存取链内部会临时转存一次并清理。

---

## 搁置记录（2026-11-29）

按用户要求暂停，代码在此存档。恢复时从下面的断点继续。

### 已验证可用

- `yunx fetch <url>`：真实下载并落盘（README 6034 bytes，进度 100%）
- `yunx github <url>`：releases / raw / blob→raw 三种形态
- `yunx quark <share> <cookie> [dir]`：真实夸克分享，返回文件列表
- `yunx lsmine <cookie> [dir]`：个人盘列目录
- `yunx transfer <share> <cookie> <dir> <idx>`：建目录 + 转存提交成功（拿到 task_id）

### 断点：转存轮询之后

`transfer` 卡在 3/4（轮询完成状态）。17 GB 文件转存提交成功但未确认落盘，
原因是连续轮询被服务端掐断（`error sending request`），已加容错重试但未重跑验证。

---

## 恢复记录（2026-12-11）

### 第一批（库化 + Tauri 联调）

- 补 lib target（此前 Tauri 壳从未编译通过）；修 `quark_list` 签名；
- 轮询强化（指数退避 5 分钟预算、网络错误容错、status 3/-1 失败判定）；
- transfer 闭环（唯一子目录防去重 404、save_as 取新 fid、下载后清理）；
- Tauri v2 `withGlobalTauri` 修复（此前前端拿不到 invoke）；ping 自检；
- 目录导航、进度条、selftest 自动驱动前端验证。

### 第二批（全部网盘 + 引擎）

- 11 个网盘模块全部移植并接入 `pan_dispatch`（见上表）；
- 多线程分片下载、Gopeed 引擎模块、更新检查；
- CLI `yunx pan` / `yunx dl` 通用命令；
- 单元测试 109 个，selftest 验证前端闭环，release 构建通过。
