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
- [x] 真实跑通一次 GitHub 下载（fetch 落盘验证）
- [x] Tauri 窗口实际运行 + 前端页面加载（2026-12-11 验证，「云析 RS」窗口正常）
- [x] `yunx-core` 提供 lib target，CLI 与 Tauri 壳共享同一套实现
- [x] 单元测试：parse_share_url / github parse（8 个用例）
- [x] 前端闭环：目录导航、下载进度条、引擎选择（内置/aria2）
- [x] 转存全链路代码就绪（唯一子目录 → 转存 → 轮询 → save_as 取 fid → 取链 → 下载 → 清理）
- [x] aria2 引擎接管（CLI `--aria2` + 前端下拉；1.37.0 实测下载通）
- [x] release 构建通过（`yunx-desktop-rs.exe` 12.2 MB；Kotlin 版含 JRE 100 MB+）
- [ ] 真实跑通一次夸克 transfer 全链路（需登录 Cookie，用到再验证）
- [ ] 多线程分片下载、其余 11 个网盘（下阶段迭代）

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

---

## 恢复记录（2026-12-11）

从搁置断点恢复，先把「从未编译通过」的部分补齐，再准备真实链路验证。

### 本轮改动

- **补 lib target**：`yunx-core` 只有 bin（main.rs），Tauri 壳引 `yunx_core::` 其实从未编译过。
  新增 `src/lib.rs`，main.rs 改为 `use yunx_core::{download, github, quark}`，CLI 与 Tauri 共享一套实现。
- **修 Tauri 壳签名**：`quark_list` 调 `list_share` 少传 `pdir_fid`（搁置前 quark.rs 改签名时没同步）。
  现在 `cargo build -p yunx-desktop-rs` 通过，窗口实际运行验证 OK（标题「云析 RS」）。
- **轮询强化**：`wait_save_task` 从「40 次 × 800ms」改为「指数退避 1s→5s、总预算 5 分钟、
  网络错误单独容错拉长间隔、status 3/-1 直接判失败」。大文件（10GB+）服务端拷贝远超 30 秒。
- **transfer 补全**：4/4 找文件加重试（转存完成后列表有秒级延迟）；新增可选第 6 参 `[save_dir]`，
  给了就直接 `fetch` 下载落盘，一条命令走完「转存 → 取链 → 拉数据」闭环。
- **单元测试**：`parse_share_url` 4 例 + `github::parse` 4 例，`cargo test -p yunx-core` 8/8 通过。
- **前端联调打通**：Tauri v2 默认不注入 `window.__TAURI__`，此前前端根本拿不到 `invoke`
  （配 `app.withGlobalTauri: true` 才暴露）。另加 `ping` command 自检：前端加载即 invoke 一次，
  后端日志 `[tauri] ping invoked from frontend` 即证明「JS → invoke → Rust」整条链路通。
- **前端闭环**：quark 文件行加「下载」按钮 → `quark_transfer` command（唯一子目录→转存→轮询→
  取链→下载→清理）；下载进度通过 `download-progress` 事件推送到前端进度条。
- **目录导航**：quark 列表支持进入子目录/返回上级（面包屑），selftest 已验证
  `ROOT[目录 进入] SUB[zip 16.2 GB 下载] CRUMB[分享标题]`。
- **aria2 引擎**：`yunx-core/src/aria2.rs`（查找本机 aria2c → 随机端口+随机 secret 启动 →
  JSON-RPC addUri/tellStatus）。CLI `fetch --aria2`、`transfer ... --aria2`、前端引擎下拉均可选；
  实测 1.37.0 下载 19755 bytes 落盘成功。复用 Kotlin 版已部署的 `~/.yunx-desktop/aria2/aria2c.exe`。
- **游客态限流观察**：同一分享短时间内高频请求子目录会回 41038（服务端 message 里还带未替换的
  `{0}` 模板字符串，疑似对方 bug）；间隔 5 秒以上即恢复。正常使用（带 Cookie、点击节奏）不在这一层。
- **自测试模式**：`YUNX_SELFTEST=1` 启动时后端自动 eval 前端脚本（填链接→点解析→回读渲染结果），
  已验证游客态真实列表渲染：`[selftest] list=炽小阳音轨分离站离线版 目录`。
- **转存链对齐 Kotlin 生产版**：轮询完成判断补 `task_status == 2`；新 fid 优先取
  `data.save_as.save_as_top_fids[0]`（download 必须用它），拿不到才回退列表查找；
  每次转存落到唯一子目录 `tr_<纳秒>`（绕开 `to_pdir_fid` 去重键，避免二次转存返回旧 fid → 404 code:21001）；
  下载完成后删除临时子目录（Kotlin 同款行为）。

### 下一个断点（真实验证，需要登录 Cookie）

`yunx transfer <share> <cookie> 0 <idx> E:\build\_tmp\dl` 一条命令跑全链路。
轮询的 status 语义（2=成功，3/-1=失败）是按常见约定写的，若与真实响应不符，
开 `YUNX_DEBUG=1` 看 `task raw=` 校正。取链后 fetch 走 CDN，不需要夸克 Cookie。

### 游客态链路验证（2026-12-11，无 Cookie）

用原会话的真实分享 `pan.quark.cn/s/f8ef6c3ea784`（17.3 GB zip）验证：

- `yunx quark <link>`：游客列根目录/子目录 ✅（真数据：`Chixiaoyang-Offline-2.1.0-win64.zip` 17,345,772,473 bytes）
- `yunx link ...`：修复「stoken 配对」（link 命令漏改，另取 stoken 致 41020）后 →
  **31001 `require login [pc web guest only allows single image]`**。
  即游客被业务限制为只允许下图片，zip 必须登录态取链。参数/UA/签名全部正确，只差登录 Cookie。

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