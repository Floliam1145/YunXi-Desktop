# YunX RS

YunX Desktop 的 Rust + Tauri 重写版，与 Kotlin 版（`E:\build\yunx-desktop`）并存。

## 为什么并存

Kotlin 版功能完整、持续可用；本仓只验证一条最小闭环，跑通后再决定要不要继续扩。

## 当前进度

- [x] Cargo workspace：`yunx-core`（解析/下载，无 GUI）+ `src-tauri`（Tauri 壳）
- [x] GitHub 直链解析（releases / raw / blob→raw）
- [x] 夸克分享：链接解析 → share token → 文件列表 → 免转存直链
- [x] 内置下载器（reqwest 流式 + 进度回调）
- [x] 最小前端（粘贴链接 → 列表 → 下载）
- [ ] 真实跑通一次夸克下载（需要有效 Cookie）
- [ ] aria2 接管
- [ ] 打包体积/启动时间对比

## 用法

```
cargo run -p yunx-core -- github <url>
cargo run -p yunx-core -- quark <share-url> [cookie]
```

## 结构

```
yunx-core/src/
  quark.rs     夸克分享解析（对齐 Kotlin 版 QuarkApi）
  github.rs    GitHub 直链解析
  download.rs  流式下载
  main.rs      命令行入口，用于脱离 GUI 验证
src-tauri/    Tauri 壳，暴露三个 command
src/          静态前端（无构建步骤）
```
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
下一步：重跑 `transfer` 确认轮询走完 → `personal_download_link` 取链 → 用 `fetch` 拉真实数据。

### 踩过的三个 41020（token 校验异常）

同一个错误码，三个不同原因，恢复时不要再踩：

1. 免转存 body 必须带 `speedup_session: ""` 和 `token: ""`
2. `pdir_fid` 是**文件在分享内所在的目录 fid**，不是个人盘目录，也不是写死的 "0"
3. 文件 token 必须与**列出该文件时用的那个 stoken**配对 —— 所以有 `list_share_with_token`

### 环境要求

crates.io 在本机下不动，必须保留 `~/.cargo/config.toml` 里的 rsproxy 镜像配置。

### 未开始

- Tauri 窗口实际运行（`icon.ico` 已补齐，`cargo build -p yunx-desktop-rs` 未重跑）
- 前端与后端联调（`src/` 下的静态页面从未真正加载过）
- 多线程分片下载、aria2 接管、其余 11 个网盘