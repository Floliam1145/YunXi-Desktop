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