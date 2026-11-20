# 移植说明（Android → 桌面）

## 来源
- 原项目：https://github.com/CYQawa/YunX（YunX 云析，AGPL-3.0，Kotlin + Jetpack Compose + Room + OkHttp）
- 移植策略：Compose Multiplatform Desktop(JVM)，最大化复用纯 Kotlin 业务逻辑

## 各层移植对照
| 原 Android 层 | 桌面替换 | 说明 |
| --- | --- | --- |
| data/network/*（API/常量/解析） | core 直接复用 | 纯 Kotlin + OkHttp + org.json |
| data/repository/*Resolve | core 直接复用 | 分享解析仓库 |
| Room（account/task/bookmark DAO） | JSON 文件 + StateFlow store | DriveAccountStore / JsonDownloadTaskStore |
| SharedPreferences | JSON 设置文件 | SettingsStore |
| AndroidKeyStore AES-GCM | 密钥文件 AES-GCM | FileCredentialCipher |
| WebView 登录抓 Cookie | 内嵌 JavaFX WebView 网页登录 | 登录后自动读 document.cookie / localStorage token 并校验保存 |
| 手动粘贴 Cookie/JWT | 保留（网页登录兜底） | DriveLogin（保留原网络校验） |
| 迅雷短信验证码登录 | 桌面版接入 | sendSms→smsLogin→initCaptcha→exchangeToken 换 token 落库 |
| Notification/前台服务/WakeLock | 移除（in-app stats） | DownloadManager 桌面适配 |
| MediaStore/SAF 保存 | 文件系统 DesktopSaver | 支持目录结构相对路径（文件夹递归下载保持层级） |
| 云盘目录浏览页（各平台 CloudScreen） | desktop CloudDriveController + CloudDriveScreen | 复用 core 的 listCloudFiles/getDownloadLink，支持递归下载 |
| android.util.Base64/Log | JVM 兼容桩（core/android/util） | 保持移植代码原样 |
| ChunkDownloader/HlsDownloader/策略 | core 复用（Log 走桩） | 分片下载引擎原样保留 |
| DownloadManager | desktop 适配版 | Context/通知移除；其余逻辑（弹性分片、重试、限速、断点续传）保留 |

## 依赖与约束
- 迁移未引入 Kotlin/Compose 版本重写：Android 工程与桌面工程并存目录内，参考源在 E:\build\yunx-src\YunX-master。
- 跨平台：Compose Desktop 可在 Windows/macOS/Linux 运行；当前打包目标 Windows。
- 原应用内防二次打包的完整性自检（ArchiveProbe 等 Android 专属）在桌面版不适用、未移植。

## 上游同步记录

### 基线
- 原基线：上游 **edd29c1**（versionName 1.2.6，2026-09-04），逐文件比对 0 差异。
- 当前基线：上游 **6ac95bd**（versionName 1.2.7，2026-09-26）；未移植项见下表。

### 2026-09-30 同步（edd29c1 → 6ac95bd，上游 1.2.7）
| 上游提交 | 内容 | 桌面版处理 |
| --- | --- | --- |
| b0d2eb2 | fix: 大文件下载改为流式落盘（消除 ENOSPC 与幽灵任务） | **已移植**：`ChunkDownloader.mergeChunksToStream`（边写边删 + 逐块检查协程取消）；`DownloadManager.finishDownload` 改为直接流式写向最终文件；新增 `DesktopSaver.prepare`（只解析目标路径不复制）。峰值占用由 3 份降为 ≈ 文件大小 + 1 个分片。同时移植其单测 `ChunkDownloaderMergeTest` |
| 6ac95bd | Feature/update detection（Android：下载 APK 更新） | **已移植（桌面化）**：`app/UpdateChecker.kt` 查询本仓库 `releases/latest`，数字版本比较，安装包/镜像兜底链接；`ui/UpdateDialog.kt` 对话框；关于页「检查更新」+ 启动静默检查 + 「忽略此版本」（不自动替换自身） |
| f80c220 | 全量升级 Material 3 Expressive（主题令牌/组件/动效/首次引导） | **未移植**：Android Compose 主题体系，桌面版已有自己的配色派生（`ui/Theme.kt`，主题色/背景色自由调节） |
| edd29c1 及更早 | 反云注入自检 / 网盘列表分页搜索 | 自检为 Android 专属（不适用）；分页搜索属 Android 云盘页 UI，桌面版云盘页结构不同 |

### 与上游的有意差异（桌面版取舍）
- 上游「边写边删」后，失败/暂停时已消费的分片会丢失、恢复时重下该部分；桌面版沿用同一取舍，
  但额外在合并失败时**删除半成品目标文件**，避免留下看起来已完成的截断文件。
- 桌面版更新检测只提供「打开发布页 / 下载安装包 / 镜像下载」，不自动下载并替换自身。

### 2026-11 同步（6ac95bd → 648a16d，上游 v1.3.1）
上游该区间为 **96 文件 / +18869 行**，新增 5 个网盘与整套视频解析，按桌面适用性取舍：

| 上游内容 | 桌面版处理 |
| --- | --- |
| `util/DownloadFileNames`（文件名归一化，issue #215） | **已移植**：原样引入 core，并在 `DesktopSaver.prepare/save` 落盘前归一化（修「`x.apk (1)` 装不上」「`x.md.txt`」）；连同上游 6 个单测一并移植 |
| 115 网盘 / 光鸭云盘 / 蓝奏云(含优享版) / StarSea / GitHub 链接 | **未移植**：需要新增 DriveId、登录、解析仓库与云盘页交互，属独立功能块 |
| 视频解析（抖音/快手/B站/小红书/微博/AcFun/Pixiv）+ HeadlessWebView | **未移植**：依赖 Android WebView 内核，桌面端需另设方案（本机浏览器 CDP 或独立进程） |
| 个人盘上传 / 缩略图 / 在线预览 | **未移植**：上传是一整块新功能（含 QuarkUpload 等），桌面端待单独排期 |
| `ShareExpire`（建分享时的有效期映射） | **未移植**：桌面端没有「创建分享」入口，无调用点 |
| 公告 / 诊断日志 / 深链 / 权限状态 | **不适用**：Android 专属（通知、Activity 深链、运行时权限） |
| 下载引擎（DownloadService/磁力/动态照片） | **部分不适用**：服务与磁力为 Android 形态；桌面沿用自有 DownloadManager + ChunkDownloader |

**当前桌面版基线：6ac95bd（业务层）+ 648a16d 的 DownloadFileNames。**

### 2026-11 全面同步 第一阶段（业务层 + 桌面平台层）

上游 v1.3.1（648a16d）业务层已并入 core，并新增桌面平台层替代 Android 依赖：

| 已并入 | 桌面适配要点 |
| --- | --- |
| `data/network/**`（54 个文件：115 / 光鸭 / 蓝奏 / 优享蓝奏 / StarSea / GitHub + 既有平台 API 更新） | 纯 OkHttp/JSON，基本原样；`XunleiWebCredential` 去掉 WebView 客户端提示，`isTrustedUrl` 改用 `java.net.URI` |
| `data/network/video/**`（13 个解析器） | `HeadlessWebView` 提供同签名桌面实现：暂返回 null + 记诊断日志，调用方降级提示（待接 CDP） |
| `data/upload/**`（UploadIo / UploadSource / UploadSigning） | `Uri + ContentResolver` → `java.io.File` + `RandomAccessFile` 区间读 |
| `data/security/CredentialCipher` | 与桌面 `FileCredentialCipher`（AES-GCM 密钥文件）合并，接口恢复 public 供跨模块使用 |
| `data/prefs/SettingsRepository` + `LinkOpenTarget` | SharedPreferences → `AppEnv.prefs`（JSON 键值，带类型化 API） |
| `util/DiagnosticLog` | 目录改为 `dataDir/logs`；`android.os.Process.myPid()` → `ProcessHandle` |
| `util/DownloadFileNames` | 原样并入 + 接入 `DesktopSaver`（上一轮完成） |

新增：`platform/AppEnv.kt`（数据目录 + `Prefs` 键值存储），统一替代 `Context`。

**尚未移植（第三阶段起）**：`*AccountRepository`（Room DAO → 桌面 JSON）、`AccountDirectory`、
`*ResolveRepository`（115/光鸭/蓝奏/优享/GitHub）、`XunleiAccountRepository`、
上传 UI/缩略图/在线预览、`HeadlessWebView` 的 CDP 实现、以及 UI 与手机版逐页对齐。

验证：`:core:test` 21 用例全绿；`:desktop:compileKotlin` 通过；应用启动与「网盘」页冒烟正常。

#### 第二阶段：解析入口接入新平台

| 内容 | 状态 |
| --- | --- |
| `ShareResolveRepository` 接口（新增 4 个带默认实现的方法） | 已同步，既有 6 个仓库无需改动 |
| `Pan115ResolveRepository` / `LanzouResolveRepository` / `GuangYaResolveRepository` | 已并入并接入 `ResolveController.buildRepo` |
| `DownloadPlatform`（新增 115/光鸭/优享蓝奏/蓝奏/磁力/GitHub/视频常量） | 已同步 |
| `DownloadPathPolicy`（末尾为 `/` 时的目录名误当文件名修复） | 已同步（修「递归下载散落」） |
| 桌面 `DriveId` | 新增 PAN115 / GUANGYA / LANZOU；网盘页卡片显示，无网页登录方案的平台隐藏该按钮 |
| 下载请求头 | 按上游映射：115（客户端 UA + Referer）、光鸭（UA + Referer）、蓝奏（UA + 节点 Referer） |

实测（合成链接）：蓝奏 / 光鸭 / 优享蓝奏 均能识别为对应 `SharePlatform`，蓝奏仓库能走通会话创建；
115 需 11 位 sw 开头分享码（样例格式不符故未识别，非代码问题）；GitHub 链接走独立 `GitHubLinkParser`（未接入）。

**未完成**：`*AccountRepository`（Room）与 `ILanzouResolveRepository`、账号登录入口、上传/预览、UI 逐页对齐。

#### 第四阶段：Room 实体/仓库改写样板 + GitHub 解析

| 内容 | 做法 |
| --- | --- |
| `ILanzouAccountEntity` | Room 实体 → 普通数据类（字段与上游一致） |
| `ILanzouAccountRepository` | Room DAO → `AppEnv.prefs` JSON（getAccount / login / save / clear，uuid 复用避免风控） |
| `ILanzouResolveRepository` | 原样并入，已在 `ResolveController` 接入（下载头含 UA + Referer + Origin） |
| `GitHubLinkParser` / `GitHubApi` / `GitHubModels` / 两个缓存 | 纯 OkHttp，原样并入 core |

实测：GitHub 解析 4 种形态均正确（release 直链 → DirectFile；仓库页 → Repository；tag 页 → Repository+subPath；raw 文件 → DirectFile）。
优享蓝奏账号层为后续 `*AccountRepository` 改写提供了可复制模板。

**未完成**：GitHub 在桌面 UI 的浏览/下载入口、其余平台账号仓库、密码登录对话框（账号+密码双字段）。

#### 第五阶段：账号密码登录

- `DriveLogin` 新增 `saveGuangYaPassword`（`signIn` → `fetchAccountInfo`，device 指纹随账号保存）、
  `saveLanzouPassword`（`login` 换 Cookie）、`saveILanzouPassword`（`ILanzouAccountRepository.login`）
- `save(id, values)` 支持 `account/password` 直通，未知平台给出明确提示而不是静默失败
- 桌面 `DriveId` 增加 `ILANZOU`（蓝奏云优享版），网盘页显示其卡片
- 登录对话框新增「账号密码 / Cookie·Token」切换（光鸭、蓝奏、优享蓝奏），密码框用
  `PasswordVisualTransformation` 遮罩；优享蓝奏默认进入账号密码模式

实测（截图）：网盘页出现 115 / 光鸭 / 蓝奏 / 优享蓝奏 四张卡片；点「登录」出现模式切换，
切到账号密码后显示账号/密码两栏，未填满时「验证并登录」保持禁用。

#### 第六阶段：GitHub 直链下载

- 解析页的「解析」按钮先交给 `GitHubLinkParser`：release 直链 / raw 文件直接入队下载（平台标识 `github`），
  仓库页与用户主页给出明确提示（仓库浏览 UI 待移植）
- `ResolveController.downloadGitHub(text, enqueue)` 只做解析与决策，入队由调用方注入，便于测试与复用

实测（无头探针，真实网络）：`raw/main/README.md` → `DirectFile` → 入队 → **7647 字节落盘、status=3（完成）**，
随后任务与文件均已清理，未在你的下载目录留垃圾。

#### 第七阶段：GitHub 仓库浏览 + Token 设置 + 凭据门槛修正

- 解析页对仓库链接（如 `github.com/owner/repo`）提供 **Release 浏览**：列出带附件的 release，
  每个附件一行「文件名 / 大小 / 下载」，点下载直接入队（平台 `github`）
- `GitHubApi.getReleases` 失败与「没有附件」区分开：API 限流会提示去设置里填 GitHub Token
- 设置页新增「GitHub」分区：`GitHubTokenStore` 的保存 / 清除（匿名限额 60 次/小时）
- 修正凭据门槛：蓝奏、115、光鸭等**匿名可见**的分享不再被「请先登录」拦住（原先对所有平台一刀切）
- 版本说明从「上游 YunX 1.2.7 移植」更正为「上游 YunX v1.3.1 同步」

实测：设置页 GitHub Token 行渲染正常（截图）；GitHub 匿名 API 当前被限流（403），
提示文案按预期指向 Token 配置——这正是上限定流的真实场景。

#### 第八阶段：UI 顶栏对齐 + 115/光鸭 个人盘浏览

- 顶栏从普通 `TopAppBar` 换成 **`MediumTopAppBar`（可折叠大标题）**，对应手机版的
  `MediumFlexibleTopAppBar`；标题随 Tab 变化，颜色跟随主题 surface
- 底部导航保持 `NavigationBar`（M3 胶囊选中指示器），与手机版 `ShortNavigationBar` 结构一致
- ⚠️ 实测：**折叠动画未触发**（各页面的 `verticalScroll` 没有把增量传给顶栏的 nestedScroll，
  即使把连接同时挂到内容 Surface 也无效）。大标题本身已生效，视觉上已接近手机版；
  真正的 Expressive 折叠与弹簧指示器需要自实现组件或升级 Material3
- `CloudDriveController` 接入 **115**（`Pan115Api.listFiles` / `getDownloadLink`）与
  **光鸭**（`listCloudFiles` / `getDownloadLink`）的个人盘浏览与直链下载；蓝奏个人盘需
  cookie + uid/vei，留待后续

#### 第九阶段：上传功能（115 / 光鸭 / 百度）

- 新增 `UploadController`：AWT `FileDialog` 多选本地文件 → `UploadSource.from(file)` →
  `UploadIo`（区间读 + MD5/SHA 分片 + 进度回调）→ 调对应平台的 `*Api.upload(...)`
- 网盘浏览工具栏新增「上传」按钮（仅对已接入上传且已登录的平台显示），旁边显示每条上传的
  进度百分比 / 完成 / 失败原因，并提供「清除已完成」
- 支持平台：115（`Pan115Api.upload`）、光鸭（`GuangYaApi.upload`）、百度（`BaiduApi.upload`）；
  蓝奏/优享蓝奏的上传需要额外 uid/vei 参数，留待后续

实测：
- 本地半程（探针）：3 MB 文件 → `UploadSource` → MD5 + 256KB 分片 MD5 计算正确、**52 次进度回调**、区间读正常
- UI：百度（已登录）浏览页工具栏出现「上传」按钮（截图）；**未做真实上传**——那会把文件写进你的网盘，
  需要你确认后再测

#### 第十阶段：在线预览（图片）

- 下载列表里**已完成的图片**（png/jpg/jpeg/gif/bmp/webp）多一个「预览」按钮 →
  `ImagePreviewDialog`：`ImageIO` 解码为 `ImageBitmap`，按窗口等比缩放显示，附文件大小，
  并提供「用系统程序打开」回退（不引入任何第三方图片库）

实测（真实网络）：用 GitHub raw 下载 `yunx_icon.png`（720,613 字节）→ 任务完成 →
点「预览」正确渲染整图；测试任务与文件随后已清理。

#### 第十一阶段：自实现弹性顶栏（替代 CMP 失效的折叠）

- `FlexibleTitleBar`：完全自己实现 —— 高度 108dp ⇄ 64dp、字号 26sp ⇄ 17sp，
  用 `spring(stiffness=900, dampingRatio=0.85)` 过渡，折叠状态由自接的 `NestedScrollConnection`
  按滚动方向驱动（下滚折叠、上滚展开）
- 原因：CMP 1.8 的 `MediumTopAppBar` + `exitUntilCollapsedScrollBehavior` 在桌面端
  不播高度动画（实测两次，挂 Scaffold 与内容层都无效）

实测（截图对比）：网盘页下滚后标题由 26sp 收到 17sp、栏高 108→64dp；上滚恢复展开态。

#### 第十二阶段：自实现底栏（ShortNavigationBar 替代）

- `YunxNavBar`：64dp 矮栏（官方 `NavigationBar` 是 80dp），选中项用**弹性胶囊**（宽 56dp、未选中 40dp，
  `spring(800, 0.7)`），胶囊铺 `secondaryContainer` 并让图标换成 `onSecondaryContainer`；
  标签常显、字号 11sp
- 点击切换时胶囊在两项间弹性移动，与手机版 `ShortNavigationBar` 的手感一致

实测（截图）：底栏高度与胶囊形状符合预期；点「下载」后胶囊移动到该项，页面同步切换；
已完成图片任务显示「预览」按钮。

#### 第十三阶段：列表缩略图

- 新增 `ui/Thumbnails.kt`：`FileLeadingIcon(thumbnail, isDir)` —— 行首有缩略图就显示圆角小图，
  否则回退 📁/📄；`loadThumb` 用 OkHttp 带上 `FileThumbnail.headers`（夸克/UC 必须带 Cookie），
  `ImageIO` 解码后用 64 项 LRU 缓存，重组不重复下载
- 云盘列表与分享列表的文件行都已换成该组件（上游 `ShareFile.thumbnail` 在同步的 API 里已经填好）

⚠️ 未能实测：**你的夸克/百度账号里没有带缩略图的图片文件**（根目录与下钻的子目录都是文件夹或视频，
`withThumb=0`）。组件与解码链路已就绪（与已验证的预览功能同一条 OkHttp+ImageIO 路径），
你往网盘放一张图片就能直接看到效果。

#### 第十四阶段：蓝奏 / 优享蓝奏 个人盘与上传

- 蓝奏个人盘：列表 `LanzouApi.listCloudFiles(cookie, uid, vei, folderId)`，
  uid/vei 由 `fetchLoginParams(cookie)` 取一次后按 cookie 缓存；根目录 `ROOT_FOLDER_ID = "-1"`；
  直链走 `getPersonalDownloadLink(...)`（内部会先建临时分享再解析落地页），下载带节点 Referer
- 优享蓝奏：列表 `ILanzouApi.listFiles(appToken, uuid, folderId)`（根 `"0"`）；
  直链 `getDownloadLink(appToken, uuid, fileId, userId)`，userId 从桌面 `ILanzouAccountRepository` 取
- 上传：`UploadController` 扩到 5 个平台（115 / 光鸭 / 百度 / 蓝奏 / 优享蓝奏），
  蓝奏上传同样需要 uid/vei，优享需要 appToken + uuid

至此 **9 个平台的个人盘浏览**（夸克/UC/百度/139/123/115/光鸭/蓝奏/优享）全部接通，
其中 5 个支持上传。

#### 第十五阶段：视频解析（最后一块上游功能）

- `HeadlessWebView` 改为**桌面真实现**：启动本机 Edge/Chrome 无头实例（独立临时 profile + 空闲端口）
  → `/json/new` 建页面 target → `Page.navigate` → 轮询 `Runtime.evaluate(readyCheckJs)`
  → 取 `extractJs` 结果；结束按**调试端口**找宿主 PID 杀进程树（绝不按进程名杀浏览器）
  - 关键坑：新版 Chromium 拒绝外部 origin 的 WS 调试连接，必须加 `--remote-allow-origins=*`
  - 实测：`document.title` = `Example Domain`（首启 6.6s，热启 2.4s）；退出后残留进程 **0**
- `VideoAccountRepository` 桌面版（`AppEnv.prefs` 按平台存一条 Cookie），并入了 `VideoParseRepository`
- 解析页：识别视频链接（抖音/快手/B站/小红书/微博/AcFun/Pixiv）→ 显示标题/作者/清晰度列表 → 点下载入队

实测：B 站真实链接 `BV1GJ411x7h7` 810ms 返回标题、作者、720P 直链；AcFun 假 ID 正确报 404。
7 个平台里 5 个的合成链接能被 `VideoLinkParser` 识别（小红书/微博需真实 ID 格式）。

#### 第十六阶段：视频平台 Cookie 设置入口

- 设置页新增「视频平台」分区：7 个平台 chips（抖音/小红书/快手/微博/AcFun/哔哩哔哩/Pixiv，FlowRow 换行），
  切换平台后下方显示该平台的 Cookie 输入框 + 保存/清除，落盘到桌面 `VideoAccountRepository`（`AppEnv.prefs`）
- 副标题直接说明登录收益（如哔哩哔哩「登录后可解析更高清晰度」），未填则走匿名解析
- 实测（截图）：7 个 chips 全部渲染、哔哩哔哩选中态高亮、其 Cookie 行同步显示

#### 第十七阶段：诊断日志接入 UI（上游子系统补齐）

- 桌面启动时装配 `DiagnosticLog.install()`（之前从未调用，等于上游各处的日志调用全落空）
- 设置页新增「诊断日志」分区：开关（`setEnabled`，落 `SettingsRepository.diagnosticMode`）、
  「导出 zip」（`exportZip` 打包后打开所在目录）、「打开目录」
- 日志写在数据目录 `logs/`，格式与上游一致

实测（探针）：开启后生成 `network.log`(400B) / `operation.log`(289B)，行格式
`2026-11-01 14:27:29.986 | INFO | network | pid=7284 | event=... | ...`；导出得到 555 字节 zip（含 2 文件）。

#### 第十八阶段：无头浏览器生命周期重写（实测结论：不复用更快）

- 结构重写：`Session`（进程 + 端口 + 临时 profile）、`closeSession()`、空闲清理线程、
  JVM 退出钩子；`killByPort` 保留（按调试端口杀整棵树，绝不按进程名杀浏览器）
- **实测对比（同一 URL 连测 4 次）**：
  · 复用浏览器进程 + 复用页面：2.1s / 4.9s / 4.5s / 3.9s
  · 复用浏览器进程 + 每次新建页面：2.4s / 3.6s / 5.0s / 3.4s
  · 用完即关（当前实现）：5.1s / 5.0s / 3.8s / 2.2s
  → 复用在 CDP 握手与建 target 上的开销大于浏览器冷启，**没有收益**，因此改为每次解析用完即关
- 收益仍是实打实的：退出后残留无头进程 **0**（此前 30~67 个），并且进程/端口的生命周期有了确定归属

#### 第十九阶段：平台图标（UI 对齐手机版）

- 从上游 `app/src/main/res/drawable/logo_*.png` 复制 **18 个平台图标**到 `desktop/src/main/resources/logos/`
  （同一 AGPL-3.0 来源，总体积约 90 KB）
- 新增 `ui/PlatformLogos.kt`：`keyOfDrive` / `keyOfVideo` 映射 + classpath 解码 + 并发缓存
- 云盘卡片改为「图标（30dp）+ 标题/状态同排」，与手机版一致；解析页的平台标签也带上 14dp 小图标

实测（截图）：夸克 / UC / 百度 卡片图标与文字同排显示正常。

#### 第二十阶段：上传真实联调（通过）

- 往**百度网盘根目录**上传 256 KB 测试文件：**成功**（fsId=379208485894973，2.3s，18 次进度回调），
  列表随即可见
- `BaiduApi.deleteFile` 删除返回 true；**立即复查仍显示**（百度删除是异步的，进回收站有延迟），
  数秒后再查已不可见 → 最终确认 **0 残留**
- 结论：上传链路（选文件 → UploadSource 区间读 → UploadIo 分片哈希/进度 → 平台 upload 接口 → 落盘可见）
  在真实账号上跑通；蓝奏/优享/115/光鸭 共用同一 UploadIo，只差各自的认证参数

#### 第二十一阶段：按手机版真实结构对齐（对照 m3e-canvas 令牌）

依据两处一手资料：手机版 `ui/navigation/MainTab.kt` + `MainScreen.kt`，以及 M3E 设计令牌
（`lnkiai/m3e-canvas` 的 `lib/tokens.ts`：small 64dp/22sp、medium 112dp/24sp、PHONE_MARGIN 16dp）。

| 项 | 手机版 | 桌面版改动 |
| --- | --- | --- |
| 底部 Tab | **4 个**：解析 / 账号 / 下载 / 设置（关于不是 Tab） | 由 5 个改为 4 个，顺序一致；「网盘」改名「账号」 |
| 关于 | **覆盖页**（从设置进入，顶栏带返回） | `showAbout` 覆盖态 + 顶栏返回箭头 + 设置页「关于云析 → 查看」入口 |
| 顶栏尺寸 | MediumFlexibleTopAppBar，折叠后 small | 收起 **64dp / 22sp**，展开 **112dp / 24sp**（原为 64/17 与 108/26） |
| 底栏高度 | `heightIn(min = 80.dp)` | 由固定 64dp 改为 **min 80dp** |

实测（截图）：底栏 4 项、设置页出现「关于云析 → 查看」、点开后顶栏变「← 关于」且底栏仍停在设置。

#### 第二十二阶段：手机形态窗口 + 免转存下载

- **窗口改成手机比例（约 9:19.5）**：先取满可用高度，再按比例反推宽度（1080p 上约 300×648dp），
  不再用保存的宽扁尺寸；窄屏下提取码输入框改 `weight(1f)`、设置页长输入框改 `fillMaxWidth()`，避免溢出
- **免转存下载**：`ResolveController.getDownloadFor` 改为优先 `getShareDownloadLinkWithoutSave`
  （夸克覆写：不建临时目录、不转存、不撞去重），未登录时走 `getGuestShareDownloadLink`（夸克/UC），
  并把游客链路下发的 `guestCookie` 带进下载请求
- 顺带把此前遗留的 5 个老平台解析仓库（夸克/UC/百度/139/123）**同步为上游 v1.3.1 版本**——
  它们的免转存/游客取链实现本来就在上游，之前是桌面旧实现，所以功能缺失

实测：夸克 `getShareDownloadLinkWithoutSave` 实现内**不含任何** transferFile/ensureTempDir 调用；
手机比例窗口截图确认布局不溢出。

#### 第二十三阶段：窗口放大 + QQ 式贴边自动收起

- 窗口默认改为 520dp 宽、高度占满可用区域（此前按严格 9:19.5 反推只有 ~300dp，太窄）
- 新增 `app/EdgeAutoHide.kt`：
  · 窗口距屏幕左/右边缘 16px 内视为停靠；鼠标离开窗口 600ms 后滑出屏幕，**只留 6px 窄条**
  · 鼠标进入边缘窄条区域（6+24px 宽）即滑回；最大化时不做处理
  · 逐帧移动（每帧 18px）做出滑动感；单实例保护，重复启动不会起第二个线程
  · 停靠锚点取屏幕边缘而非当前 x，避免收起动画中被二次触发时把中间位置记成锚点
- 设置 → 启动与托盘 增加「贴边自动收起」开关（默认开启）

实测（真实窗口 + 真实光标，PowerShell MoveWindow / Cursor）：窗口移到 x=0 后
`docked=LEFT` → 鼠标移远 → `hidden edge=LEFT x=-514`（窗口宽 520，正好露 6px）→ 鼠标移回边缘 →
`restored x=0` ✓

#### 第二十四阶段：窗口形状可选（默认 9:16）

- 屏幕实测 1536×864（缩放 100%）：严格 9:19.5 只能得到约 367×795，所以把形状做成三档可选
  设置 → 启动与托盘 → **窗口形状**：`9:19.5`（最像手机、最窄）/ `9:16`（默认，竖屏观感且够宽）/ `宽屏 520dp`
- 高度始终占满可用区域，宽度按所选比例反推（`width = height / ratio`），重启生效

实测：默认 9:16 下窗口 **357×635px，比例 1:1.78**（截图确认是竖屏手机形态）。

#### 第二十五阶段：免转存开关 + 顶栏动作区 + 设置排版自适应

- **免转存下载开关**：设置 → 下载与网络 →「免转存下载」（默认开）。关掉后 `getDownloadFor` 走
  `getShareDownloadLink`（传统转存路径），开着走 `getShareDownloadLinkWithoutSave`
- **顶栏动作区**：`FlexibleTitleBar` 增加 `actions` 槽；账号页进入某个网盘后，顶栏右侧出现
  **搜索图标**（展开/收起筛选行）与**排序标签**（名称 / 大小 ↑↓ / 时间 ↑↓，点击循环）
- **设置排版修复**：`SettingsRow` 改为窄屏自适应（<460dp 时文字在上、操作换到下一行右对齐），
  副标题 `maxLines` 由 1 放宽到 3；视频平台 chips 宽度改 `fillMaxWidth`

实测（截图）：设置页「下载线程数 / 下载保存目录 / 同时任务数」不再截断或换行；夸克网盘页顶栏出现
搜索图标与「名称」排序标签。

#### 第二十六阶段：窗口尺寸记忆（实测单位结论）

- **实测发现**：该平台上 `WindowState.size` 与物理像素 **1:1**（不随 density=1.25 缩放）。
  之前按 dp 计算，导致"保存 306×633 → 窗口 306×633px"，看起来比例对但尺寸不对
- `initialWindowSize` 改为按**像素**计算（`maxWidth/maxHeight = 屏幕 × 0.94/0.92`），
  `windowWidth/Height` 的钳制范围放宽到 240..4096 / 320..2160（手机形态需要窄窗口）
- 新增「记住当前」：关闭窗口时把尺寸写入 `win_w/win_h` 并把形状标为 `custom`，
  下次启动**原样还原**；设置里也可点「记住当前」立即保存当前尺寸

实测：保存 382×791 → 启动窗口 **382×791px**（与用户当前窗口完全一致）。

#### 第二十七阶段：M3E 令牌统一 + 下载分组 + 账号卡片「…」菜单 + 最近解析

- **共享令牌层**（新增 `ui/Components.kt`）：`YunxTokens.ListRowMinHeight=56.dp`、
  `CardCornerRadius=28.dp`、`CardShape`、`CardPadding=14.dp`、`SectionSpacing=12.dp`，
  以及分组原语 `SectionHeader(title, trailing)`。三处页面统一引用，不再各写一个 dp 数字
- **下载页分组**：任务按状态分「进行中」（PENDING/DOWNLOADING/PAUSED/FAILED）与
  「已完成」（COMPLETED），组标题带条数，空组不显示；组内保持 observeAll() 原顺序
- **账号卡片「…」菜单**：并排的「网页登录 / 退出 / 登录」按钮条删除，收进卡片右上角
  `YunxIcons.More` 下拉菜单（按登录状态与 `supportsWebLogin` 决定菜单项），
  点卡片本体仍进入网盘；顶部说明文案同步改为「点卡片右上角的「更多」可登录 / 退出」
- **最近解析**（新增 `app/RecentResolveStore.kt`）：落盘 `~/.yunx-desktop/recent_resolves.json`，
  解析成功（`share` 非空）才记录，同链接去重并置顶，**不自动裁剪**——只有「删除 / 清空」才减少；
  点记录只回填链接与提取码（不自动解析）。首页态展示最近 6 条、标题计数为总数；
  浏览分享 / 视频 / GitHub 结果时隐藏该区块，把高度让给结果区

真机实测（382×791 窄窗截图）：分组标题正确、卡片 28dp 圆角；点「⋮」展开显示「网页登录 / 登录」；
点记录回填「链接 + 提取码 x7k2」且未触发解析；首页态可滚动，8 条记录时标题显示 8、页面展示 6 条且无裁剪。
首次实现后修掉 3 处缺陷：已完成卡片文件名被三按钮挤成窄列、最近解析第 3 条被固定高度上限裁切、
账号页说明文案与菜单交互不一致。

#### 第二十七阶段补记：悬停反馈收敛

可点击卡片与列表行（网盘卡片、网盘文件行、分享文件行、最近解析行）原先用 `clickable` 默认的
`ripple()` indication，深色主题下鼠标悬停会绘制**整块状态层**，观感像「被选中」。改为显式
`interactionSource` + `indication = null`：卡片悬停时加 1dp `outlineVariant` 细边框，列表行悬停时
加 `surfaceVariant` 18% 淡背景。点击行为不变（同时不再有点击波纹）。

真机像素校验：悬停卡片左缘由 `54,52,59` 提升为 `73,69,79`（1dp 细线可见），列表行淡背景可辨，
均不再出现整块发亮。

#### 第二十八阶段：窗口贴边吸附 + 底栏悬停 + 视频平台账号

- **窗口夹紧与吸附**（新增 `app/WindowSnap.kt`）：拖动时窗口被限制在屏幕可用区
  （`maximumWindowBounds`）内，标题栏不会被拖出屏幕外；松手后位置稳定 250ms，
  若距左/右边缘 ≤24px 则自动吸附贴边（配合既有贴边收起）
  - 关键耦合：`EdgeAutoHide` 收起时会把窗口**故意移到屏幕外**，`WindowSnap` 通过
    `EdgeAutoHide.isHidden()` 与「指针是否在窗口内」双重判定跳过，收起/唤回手感不受影响
- **底部导航悬停**：`YunxNavBar` 的 tab 由默认 `ripple()` indication 改为
  `indication = null` + 悬停 18% `surfaceVariant` 圆角淡背景，不再整块发亮
- **视频平台账号**（新增 `ui/VideoAccounts.kt`）：账号页新增「视频平台」分区（网盘分区补「网盘」标题），
  8 个平台全列：抖音/快手/微博/AcFun 标「无需登录，可直接解析」且无菜单；小红书/哔哩哔哩给
  「网页登录」（复用 `BrowserLogin`）+「手动填 Cookie」+「退出」；Pixiv 只有手动填（风控不允许内置登录）
  - 登录态校验：调 `VideoParsers.of(p).validateCookie(cookie)` 取昵称，成功显示「已登录：昵称」，
    明确失效显示「Cookie 已失效，请重新登录」，无解析器或校验异常显示「已登录」（不谎报失效）
  - **单一实例修复**：`AppServices.videoAccounts` 成为唯一 `VideoAccountRepository`，解析器与
    设置页都复用它；此前设置页自建实例（`AppEnv.prefs` 每次 new 一份内存缓存）会导致
    设置页保存的 Cookie 在账号页/解析器里读到旧值

真机实测（382×791，可用区 1536×864）：推到 x=-250 被夹回 0；顶部 y=-200 被夹回 0；
距右 18px 吸附到右缘、距右 60px 不吸附、距左 18px 吸附到左缘；贴边收起 `x=0 → -376 → 0` 正常；
哔哩哔哩假 Cookie 显示「Cookie 已失效，请重新登录」。

#### 第二十九阶段：无边框窗口 + 自绘标题栏

- 起因：`WindowSnap` 在 `componentMoved` 里实时夹紧，用户把窗口拖到边缘继续拖时，我们的
  `setLocation` 与系统拖动互抢位置 → 肉眼可见的抽动。改为自绘标题栏后位置完全由我们计算，从根本上消除对抗。
- **无边框**：`Window(undecorated = true)`；`Main.kt` 根部改为
  `Column { WindowTitleBar(...); Box(Modifier.weight(1f)) { Scaffold(...) } }`
  （系统标题栏那 31px 由 32dp 自绘标题栏接替，内容高度基本不变）
- **`ui/WindowTitleBar.kt`**：图标 + 「云析」+ 最小化/最大化-还原/关闭三按钮；悬停 18% 淡背景、
  关闭按钮悬停用 error 底色；空白区拖动、双击切换最大化
- **拖动坐标系**（踩过的坑）：不能用 `dragAmount` 增量累加 `window.x`——窗口一移动，指针相对组件
  的坐标随之改变，增量被重复计入，位置会乱跳并冲出屏幕。正确做法是用
  `MouseInfo.getPointerInfo().location` 的**屏幕绝对坐标**：`onDragStart` 记下起点指针与窗口位置，
  之后 `目标 = 起点窗口 + (当前指针 - 起点指针)`，再钳制到 `maximumWindowBounds`
- **最小化**：`WindowState.minimized` 在 Compose 里是 internal（Kotlin 侧不可见，`@Suppress`
  也救不了），而 `WindowStateImpl` 还是包私有类；最终通过反射调 `setMinimized(true)` 并先
  `isAccessible = true`、在 EDT 上执行，实测生效（`IsIconic` False→True）
- 保留：`WindowSnap` 的兜底夹紧与吸附（键盘/系统方式移动窗口时仍需要）、`EdgeAutoHide` 贴边收起、
  `closeToTray` 关闭语义、窗口尺寸记忆

真机实测（382×791）：拖动序列 `700→668→635→…→15→0` 单调且到边界停住、松手不回弹；
双击最大化/还原正常；边缘拖拽缩放仍然可用（382×791 → 452×721）；最小化 `IsIconic` 正确翻转；
拖动全程无抽动。

#### 第三十阶段：设置页同步上游 + 标题栏打磨 + 版本号单一来源

- **自绘标题栏**：高度 32→36dp、图标 18dp、字号 13sp、按钮 36dp；去掉标题栏底部那条
  1dp `outlineVariant` 分隔线——它比标题栏（`33,31,38`）和内容区（`20,18,24`）都亮，
  深色主题下像一条白缝
- **设置页**：删除「视频平台」区块（账号页已有入口）；内容限宽 760dp 居中并修
  `SettingsRow` 宽屏分支（trailing 限宽 360dp、GitHub Token 输入框改 `weight(1f)`），
  解决最大化时标题被挤成一字一行的问题
- **大标题栏对齐**：`FlexibleTitleBar` 的标题与 actions 也限宽 760dp，且**内边距放在限宽容器内部**，
  宽窗下与设置内容左缘对齐（窄窗下与改动前一致）
- **QQ 群 / 支持开发**：设置页「关于与更新」留出两个占位入口，动作走
  `SupportLinks.onOpenSupport` / `onOpenQqGroup` 两个可替换钩子，当前点击提示「该入口暂未开放」，
  后续接二维码与 `tencent://` 时只需赋值
- **版本号单一来源**：此前 `AboutScreen.kt` 把版本写死成 `const val APP_VERSION = "0.5.14"`，
  与 `packageVersion` 早已脱节——0.5.15~0.5.17 装机版都显示 v0.5.14，且「检查更新」用这个假版本
  做比较会误判「已是最新」。现在 Gradle 从 `appVersion` 生成 `/app_version.txt`，代码只读它
  （`AppVersionInfo.current()`），改版本只需动 `desktop/build.gradle.kts` 一处

真机实测：最大化 1536×864 下设置内容居中、无竖排；窄窗 382×791 下与改动前一致；
版本行显示 v0.5.17；「加群」点击弹出「该入口暂未开放」。

#### 第三十一阶段：设置页二级菜单 + 上游 B 类能力 + 多账号

- **设置页改为二级菜单**：一级只列 6 个入口（下载 / 网络 / 外观 / 数据与日志 / 通用 / 关于与更新），
  每行带摘要与 `›`；点进去是该分区的明细，顶部有「‹ 设置」返回。8 个原分区的内容逐行搬迁、
  一项未删（`SettingsSection` 枚举 + 6 个 `XxxSection` 私有组件，各分区局部状态下沉到各自组件内）
- **列表缩略图开关**：`CloudRow`/`FileRow` 按 `settings.listThumbnails` 决定是否把 `file.thumbnail`
  交给 `FileLeadingIcon`（该组件此前已接线，本次补的是「开关生效」）
- **接受预发布版更新**：`UpdateChecker.fetchLatest(includePrerelease)`；开启时改打
  `/releases?per_page=15` 并取第一个非 draft
- **GitHub 下载镜像**：`UpdateChecker.mirrorUrl(url, mirrorPrefix)` 支持自定义前缀（归一斜杠），
  空则回退内置 `MIRROR_PREFIX`；3 处调用点都从 `settings.githubMirror` 取值
- **网络代理**：`SettingsStore` 新增 `proxyEnabled/proxyHost/proxyPort`，保存即调用
  `HttpClients.setProxy(...)` 立即重建所有 HTTP 客户端，`AppServices.init` 启动时也按设置注入
- **导出/导入认证信息**：`core/AuthCrypto.kt`（PBKDF2-SHA256 210000 次 + AES-GCM 128 位 tag，
  Base64 单行带 `YUNX_AUTH_V2` 魔数，与上游同构）+ `desktop/AuthBackupService.kt`（导出加密备份、
  导入写回 `accounts.json` 与 `prefs/video_accounts.json`，写前自动 `.bak`）。设置页「数据与日志」
  下新增两行；导入成功调用 `reloadAccounts()` 重载账号内存副本，并提示视频 Cookie 需重启生效
- **多账号（第一步：可存可切换，不做轮换）**：`DriveAccountStore` 新增
  `accountsOf/active/setActive/nextIdFor`，active 持久化到 `accounts_active.json`；
  `save*` 系列改为「再次登录新增账号而非覆盖」；解析、浏览、上传统一改用 `login.active(platform)`
  （`UploadController` 的 5 处也一并改，否则会出现「浏览用新号、上传用旧号」）；账号页在
  `accountsOf(platform).size > 1` 时显示账号切换行（当前标记 + 删除），单账号时外观不变

真机实测：设置一级页 6 个入口、二级页返回正常；代理对话框在 382 宽下不溢出；注入第二个夸克账号后，
卡片正确显示「已登录：夸父6227(小号)」并在卡片内列出两个账号（当前/删除）。

#### 第三十二阶段：设置页一二级展开过渡

- 一级入口行用 `onGloballyPositioned` 记录 `boundsInWindow()`，点击时把该行中心换算成
  `TransformOrigin`（相对 `SettingsColumn` 内容区的比例），存进 `origin` 状态
- 页内切换改用 `AnimatedContent(targetState = section)`：
  - 进入二级：新内容 `fadeIn(220) + scaleIn(300, initialScale = 0.88f, transformOrigin = origin)`，
    旧内容 `fadeOut(140) + scaleOut(200, targetScale = 0.98f)`
  - 返回一级：新内容 `fadeIn(180) + scaleIn(240, 0.98f)`，旧内容
    `fadeOut(160) + scaleOut(240, targetScale = 0.88f, transformOrigin = origin)`
  - 点第 1 行与第 6 行得到不同的 `yFraction`，所以展开原点跟着点击项走；拿不到 origin 时退化为 `(0.5f, 0f)`
- `SettingsColumn` 改为接收外部 `ScrollState`，换页时 `LaunchedEffect(section) { scroll.scrollTo(0) }` 回到顶部
- 只用稳定 API（`AnimatedContent` / `scaleIn` / `scaleOut` / `TransformOrigin`），未引入
  `SharedTransitionLayout`（实验性）；曲线用 `tween` 默认的 FastOutSlowIn，未用弹簧

#### 第三十三阶段：切换流畅度

- 设置页一二级切换与底部 Tab 切换原先都用 `AnimatedContent` 的**默认 `SizeTransform`**，
  即切换时容器高度也在做弹簧动画。设置页两级内容高度差很大（一级约 600dp、二级常 900dp+），
  底部四个页面高度也各不相同，滚动容器会跟着「弹一下」，观感比缩放本身更卡
- 两处均改为 `ContentTransform(enter, exit, 0f, SizeTransform(clip = false, sizeAnimationSpec = { _, _ -> tween(0) }))`：
  尺寸立即切换，只保留淡入/位移/轻微缩放
- 设置页缩放幅度收敛（进入 0.88 → 0.94、返回 0.98 → 0.99），时长 300/240 → 220/180ms，
  长列表被大幅缩放时的重绘与模糊感一并减轻
- 注：`ContentTransform.sizeTransform` 属性在 Kotlin 侧是 internal（JVM 有 setter），
  只能通过构造函数传入；`using()` 在 1.8.2 不存在

#### 第三十四阶段：首次进入账号页的卡顿

- 实测：应用冷启动到窗口出现约 2.3s（JVM + Skiko 冷启动，属正常范围），启动时的更新检查本就在
  `LaunchedEffect + Dispatchers.IO` 里，不挡窗口；进网盘页有 `CircularProgressIndicator` 反馈
- 真正的卡点在「视频平台」分区：`LaunchedEffect(Unit) { for (p in VideoPlatform.entries) refreshVideoState(...) }`
  是**串行**的，小红书/哔哩哔哩/Pixiv 会各发一次 `validateCookie` 网络请求，要排队等 3 次往返
- 改为 `coroutineScope { entries.forEach { launch { refreshVideoState(...) } } }` 并发校验；
  每次校验包 `withTimeoutOrNull(8_000)`，超时按「无法校验」处理（显示「已登录」不带昵称），
  不会永久停在「校验中…」
- 「乐观显示」：读到本地 Cookie 非空时先立即置 `LoggedIn(null)`（直接显示「已登录」），
  再后台校验拿昵称；明确失效才置 `Expired`。首帧最多闪一次「校验中…」
- 状态写入统一经 `withContext(Dispatchers.Main)`，避免后台线程写 Compose 状态

真机实测：注入假 Cookie（哔哩哔哩 + 小红书）后进入账号页，两个平台的校验并发完成，
哔哩哔哩正确显示「Cookie 已失效，请重新登录」，小红书按其探测逻辑显示「已登录」。

#### 第三十五阶段：设置页可调项的「舒适度」

三个真问题，都是「拖一下写几十次盘」：

- **滑杆拖动即写盘**：`SliderRow` 的 `onValueChange` 直接调 `onChange` → `SettingsStore.put()` 每次把整个
  settings.json 重写一遍；`ThreadsDialog` 里 `setThreads` 同理。改为「拖动只更新局部状态，
  `onValueChangeFinished` 才落盘」，拖动跟手、松手写一次
- **刻度点过密**：`steps = (max - min - 1)` 让下载速度限制出现 **99 个刻度点**、线程数 62 个，
  强制吸附还不好拖。统一改 `steps = 0` 连续滑动，值用 `roundToInt()` 取整
- **调不了精确值**：每根滑杆加 `−` / `+` 微调（到边界自动禁用），数值本身可点击弹出数字输入框
  （只收数字，越界按范围截断并提示）。主题对话框的色相/饱和度/明度滑杆同样改为「拖动只更新
  对话框内色块与 hex 预览，松手才应用主题」，避免调色时每帧写盘

真机实测：`− 3 +` 与连续滑轨正常，点 `+` 3 → 4；线程对话框每平台 `− 滑杆 + 数值`，点滑轨某处能定位取值。

#### 发布记录：v0.5.23（首次正式对外发布本阶段全部改动）

- 仓库 `Floliam1145/YunXi-Desktop`：`main` 推送 19 个提交（`99b29a1..ca0dae1`）
- Release：https://github.com/Floliam1145/YunXi-Desktop/releases/tag/v0.5.23
  （tag `v0.5.23` → `ca0dae1`，非 draft / 非 prerelease）
- 资产：`YunX-Desktop-0.5.23-win64-installer.exe`（47.3 MB）、
  `YunX-Desktop-0.5.23-win64-portable.exe`（44.3 MB）、
  `YunX-Desktop-source-0.5.23.zip`（1.8 MB）、`SHA256-0.5.23.txt`
- 线上版本从 v0.5.8 直接跨到 v0.5.23；应用内「检查更新」以 `/releases/latest` 为源，
  因此老版本用户会直接看到本次发布

#### 第三十六阶段：抖音改为「登录态注入」解析

- 实测：抖音作品页在匿名 Web 客户端下不再下发作品数据（`videoInfoRes` / `item_list` 均缺失），
  但 `isSpider=false` 说明不是被识别成爬虫；上游解析器注释也自认纯 HTTP 路线自 2026-10 起失效
- `HeadlessWebView` 新增 `cookieHeader` / `cookieDomain` 参数，在 `Page.navigate` **之前**用 CDP
  `Network.enable` + `Network.setCookies` 注入登录 Cookie（导航后再设只影响后续请求，服务端已按匿名身份
  渲染完页面，登录态无效）；注入失败只记诊断日志并继续匿名解析，不中断
- `DouyinParser.fetchViaWebView(link, cookie)` 把登录态传进无头浏览器
- `VideoPlatform.DOUYIN` 改为「可登录」：账号页抖音卡片出现「网页登录」，登录后可解析作品详情
- 日志新增 `headless_cookie_injected`（只记域名与条数，不含 Cookie 明文）

注意：这条路径是否能把抖音修回来，取决于抖音除 Cookie 外是否还校验设备指纹，需真机登录后实测确认。

#### 第三十六阶段补记：抖音解析顺序调整（实测结论）

真机日志证明生效路径与预期不同：`headless_cookie_injected domain=douyin.com 注入 59 条` 之后，
WebView 路线仍 `headless_not_ready`（等满 40s），**真正拿到数据的是回退的 HTTP 路线**
（`www.iesdouyin.com 200` → `aweme.snssdk.com 206`）。即：登录 Cookie 让 SSR 接口恢复了数据，
而不需要浏览器渲染。

- `DouyinParser.parse` 顺序改为：**有登录 Cookie 先走 HTTP**（2–3 秒出结果）→ 失败再起 WebView
  （原主路线，保留为兜底）→ 再失败才抛错
- 「从 data 构造 VideoParseResult」的代码抽成 `buildFromHttpData`（suspend），两条路径共用一份
- 三条路都失败时，异常信息明确提示「未登录时抖音不返回作品数据，请在账号页登录抖音后重试」
- 用 `try/catch(VideoParseException, IOException)` 而非 `runCatching`：后者会吞掉 `CancellationException`，
  把「协程取消」误当成「HTTP 失败」继续起浏览器空跑

#### 第三十六阶段实测结论（v0.5.25）

同一条抖音分享链接（`v.douyin.com/9vJD-Uk0ZPc` → `video/7698653086629252393`）：
- 修复前：WebView 等满 40s 超时 → 回退 HTTP 才成功，总耗时 40s+
- 修复后：登录态直接走 HTTP，日志 `13:12:41.374` 短链 302 → `13:12:42.216` iesdouyin 200，
  **约 1–2 秒出结果**，且不再启动无头浏览器（无 headless 事件）
- 结论：抖音已恢复可用，前提是**在账号页登录抖音**（匿名仍拿不到作品数据，错误信息会直接这么提示）

#### 第三十七阶段：线程数上限 1024、解析文案、Gopeed 外部下载引擎

- **线程数上限 512 → 1024**：`SettingsStore.threadsFor/setThreads` 与线程对话框的滑杆/输入范围同步放开
  （桌面并发由 `Semaphore(effectiveWorkers)` 控制，没有额外硬上限，设置即生效）
- **解析页文案**：输入框提示由「粘贴网盘分享链接」改为「粘贴分享链接或视频链接」——它本来就收视频链接
- **Gopeed 外部下载引擎**（新增 `app/GopeedClient.kt`）：
  - 设置 → 下载 → 「下载引擎」可选内置 / Gopeed；Gopeed 需填地址（默认 `http://127.0.0.1:9999`）与 API Token，
    并有「测试连接」（`GET /api/v1/info` 取版本号）
  - 提交任务：`POST /api/v1/tasks`，body 为
    `{"req":{"url":…,"extra":{"method":"GET","header":{Referer/User-Agent/Cookie…}}},"opts":{"name":…,"path":…}}`
    （header 支持已核实 `pkg/protocol/http/model.go` 的 `ReqExtra`，无需走 `/api/v1/resolve`）
  - **失败自动回退**：未填 Token、Gopeed 未运行、返回 code≠0 或超时时，任务自动交给内置引擎，
    并记 `gopeed_submit_failed` 诊断日志，任务不会丢
  - 交给 Gopeed 的任务在本地列表记一条 `STATUS_EXTERNAL = 5`，显示「已交给 Gopeed（由 Gopeed 下载）」，
    且**不显示「继续」按钮**（否则内置引擎会再下一遍），只可删除

实测状态：本机未安装 Gopeed，故仅验证了编译与「未配置 Token 时回退内置引擎」的设计路径；
提交与 `测试连接` 需安装 Gopeed 并在其设置里开启 API Token 后联调。

#### 第三十八阶段：应用内下载 / 更新 Gopeed 引擎

参考同名第三方实现 `tidain/YunX-Desktop` 的 `GopeedKernelProvisioner` + `GopeedEngine`：

- 新增 `app/GopeedProvisioner.kt`：
  - **取包**：`GET https://api.github.com/repos/GopeedLab/gopeed/releases/latest`，按 `os.arch` 选
    `gopeed-web-<tag>-windows-<amd64|arm64>.zip`（不是裸 exe——与参考实现一致）
  - **下载**：流式到临时文件，进度 200ms 节流；完成后按 asset 的 `digest`（`sha256:…`）校验，
    长度不是 64 时跳过校验
  - **解压**：从 zip 里按名找 `gopeed.exe`（任意层级），落到 `<数据目录>/gopeed/gopeed.exe`，
    版本写入 `version.txt`
  - **启动**：`ProcessBuilder` 拉起，日志重定向到 `gopeed/gopeed.log`，轮询 `/api/v1/info` 直到就绪
    （30s 超时）；引擎运行中时拒绝覆盖 exe（Windows 上占用会失败）
  - **更新判断**：`needsUpdate(local, latestTag)` 复用 `UpdateChecker.compareVersions`
  - GitHub 403 时提示「未认证每小时仅 60 次，请在设置 → 通用 → GitHub Token 填 Token」
- 设置页「下载引擎 → Gopeed」里新增引擎状态（已装版本 / 运行中）与「下载引擎 / 检查更新 / 启动引擎」入口

联调：GitHub API 带 Token 可正常查询（未认证时本机 IP 已触发限流，正好验证了提示分支）。

#### 第三十九阶段：Gopeed 镜像下载 + 零配置自动配置

- **镜像 + 分片下载**（改 `GopeedProvisioner.download`）：URL 列表镜像优先（`settings.githubMirror`，空则内置
  `cdn.gh-proxy.org`）、失败回退直连；复用桌面下载器的 `ChunkDownloader.downloadChunk` 按总大小切成
  **最多 32 片并行**（并发取设置线程数），进度用 `AtomicLong` 聚合、200ms 节流；任一片返回
  `RANGE_IGNORED/FAILED` 或多片拼接长度不符时回退 `downloadFull` 单流。sha256 校验、解压、写版本不变
- **零配置**（对齐同名第三方实现的 `GopeedEngine`）：启动参数改为
  `gopeed.exe -A 127.0.0.1 -P <随机空闲端口> -d <installDir>/storage`，**不传 `-p`**
  ⇒ Gopeed 不启用 Web 鉴权、无需 apiToken；端口随机不与自己装的 Gopeed 抢 9999；存储目录隔离
  - 启动前 `killStaleProcess()` 清掉上次遗留的孤儿进程（孤儿仍占 bolt 存储锁）
  - 就绪判定轮询该随机端口的 `/api/v1/info`（裸 Socket，绕过系统代理），超时/进程退出给出退出码与日志路径
- **提交侧自动拉起**：`AppServices.externalEngine` 在 Gopeed 模式下自动 `launch()` 并取 `currentPort()`，
  用空 token 提交；引擎未装或起不来 → 返回 false → 回退内置引擎，任务不丢
- **UI 简化**：对话框主区域只留「引擎状态 + 一键准备 + 检查更新 + 打开目录」；手填地址/Token 收进默认折叠的
  「高级」（留空=全自动），并删除已无人使用的 `gopeedConfigured`

#### 第四十阶段：视频链接识别提示 + Gopeed 引擎跨重启复用

- **识别提示**：`LinkRecognizeHint` 增加视频分支 —— 粘贴视频链接时显示「识别到 哔哩哔哩 视频」/「识别到 抖音 视频」，
  不再复用「没识别出支持的分享链接（夸克 / UC / …）」那句（它只看网盘链接，会把视频链接判成未识别）；
  粘贴按钮的 snackbar 同步改为「识别到 XX 视频，正在解析…」
- **Gopeed 引擎跨重启复用**：pid 文件改为记录 `pid:port`；`launch()` 先 `adoptRunningEngine()` —— 若上次留下的
  引擎进程仍活着且端口可连，直接接管其端口，不再启动第二个进程。此前应用重启后 `runningPort` 归零，
  提交任务时会再拉起一个 gopeed.exe，而旧进程占着 bolt 存储锁导致新进程起不来，客户端于是连到死端口
  报 `ConnectException` 并静默回退内置引擎（诊断日志 `gopeed_submit_failed`）
- 应用退出（`onCloseRequest`）时 `stop()` 收掉引擎，避免留下孤儿进程污染下次会话

#### 第四十一阶段：下载引擎选择「一旦切到 Gopeed 就不再偷偷回退」

- 用户要求：切到 Gopeed 后，以后每次打开都用 Gopeed，直到主动切回内置。
  选择本身早已持久化（`settings.json` 的 `download_engine`），问题出在**失败时的静默回退**：
  Gopeed 起不来或提交失败时，任务会悄悄改用内置引擎，用户看到的现象就是「又变回内置了」。
- `DownloadManager.enqueue` 的外部引擎语义随之收紧：
  - 返回 `false` = 用户没启用外部引擎 → 走内置（唯一会走内置的情况）
  - **抛出异常 = 已启用但失败** → 任务记为 `STATUS_FAILED` 并在列表里显示具体原因（不回退）
- `AppServices.externalEngine`：未下载引擎、引擎起不来、提交失败都抛出可读错误
  （「还没有下载 Gopeed 引擎，请到设置 → 下载 → 下载引擎 点一键准备」/「Gopeed 引擎没能启动，详见 gopeed.log」）
- 顺带：视频识别提示去掉了「正在解析」（`识别到 哔哩哔哩 视频`）

#### 第四十二阶段：选过 Gopeed 就在启动时自动准备好引擎

- `AppServices.warmUpGopeedEngine(scope)`：`download_engine == "gopeed"` 时，启动即在后台协程里
  「没装引擎 → 自动 `fetchLatest` + `download`；装了没跑 → `launch`」，失败只记
  `gopeed_warmup_failed` 诊断日志，不阻塞也不影响启动
- `Main.kt` 启动时 `LaunchedEffect(Unit) { services.warmUpGopeedEngine(uiScope) }`
- 用户因此不需要再进设置点「一键准备」：选过 Gopeed 后，每次打开应用都会自己把引擎拉起来，
  点下载即可直接提交给 Gopeed
- 另修：`gopeedManualUrl` 把「内置默认地址」视为未填 —— 早期版本把 `http://127.0.0.1:9999`
  当作手填值写进了 settings，导致提交时去连 9999（空）而不是引擎的随机端口，全部 ConnectException

#### 第四十三阶段：Gopeed 引擎启动时自动检测更新

- `warmUpGopeedEngine` 增加自动更新分支：已安装时先判断是否到了检测窗口（`gopeed_last_check`，
  节流 24 小时，避免每次启动都打 GitHub 接口——未认证每小时仅 60 次），
  到点则 `fetchLatest()` 对比 `localVersion()`，`needsUpdate` 为真就**先 `stop()` 再下载覆盖**（Windows 上
  运行中的 exe 无法覆盖），完成后重新拉起；结果记 `gopeed_engine_updated` 诊断日志
- 整体仍在后台协程、失败只记 `gopeed_warmup_failed`，不影响应用启动
- 于是「选过 Gopeed」之后：每次启动自动【检测更新 → 必要时替换 → 拉起引擎 → 就绪】，
  用户点下载即可直接提交
