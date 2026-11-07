package com.yunx.desktop

import com.yunx.app.data.db.DownloadTaskEntity
import kotlinx.coroutines.flow.first
import com.yunx.app.data.download.ChunkDownloader
import com.yunx.app.data.download.DownloadManager
import com.yunx.app.data.download.DownloadPlatform
import com.yunx.app.data.download.ExternalHandoff
import com.yunx.app.data.download.JsonDownloadTaskStore
import com.yunx.app.data.network.HttpClients
import com.yunx.app.data.network.XunleiDeviceFingerprint
import com.yunx.app.data.security.FileCredentialCipher
import com.yunx.app.util.DiagnosticLog
import com.yunx.desktop.app.CloudDriveController
import com.yunx.desktop.app.DriveAccountStore
import com.yunx.desktop.app.DriveLogin
import com.yunx.desktop.app.GopeedClient
import com.yunx.desktop.app.GopeedProvisioner
import com.yunx.desktop.app.GopeedTaskSync
import com.yunx.desktop.app.RecentResolveStore
import com.yunx.desktop.app.ResolveController
import androidx.compose.runtime.mutableStateOf
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * YunX Desktop 应用装配：数据目录、持久化、下载引擎、账号与解析控制器。
 * 单一共享实例由 Compose 根持有并逐层传入。
 */
class AppServices {
    companion object {
        /** Gopeed 引擎更新检测间隔：24 小时（避免每次启动都打 GitHub 接口） */
        private const val GOPEED_CHECK_INTERVAL_MS = 24L * 60 * 60 * 1000

        fun dataDir(): File = File(System.getProperty("user.home"), ".yunx-desktop").apply { mkdirs() }

        @Volatile
        private var cachedDownloadDir: File? = null

        /**
         * 系统真实的「下载」文件夹。
         * 不能硬编码成 ~/Downloads：Windows 允许用户把「下载」移到别的盘（属性 → 位置），
         * 那样硬编码路径要么不存在、要么与系统认知不一致。优先读注册表里的已知文件夹。
         */
        fun downloadDir(): File = cachedDownloadDir ?: resolveDownloadDir().also { cachedDownloadDir = it }

        private fun resolveDownloadDir(): File = runCatching {
            val home = System.getProperty("user.home")
            val fromRegistry = if (System.getProperty("os.name").orEmpty().startsWith("Windows", true)) {
                val proc = ProcessBuilder(
                    "reg", "query",
                    "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Shell Folders",
                    "/v", "{374DE290-123F-4565-9164-39C4925E467B}",
                ).redirectErrorStream(true).start()
                val out = proc.inputStream.bufferedReader().use { it.readText() }
                proc.waitFor()
                Regex("REG_SZ\\s+(.+)").find(out)?.groupValues?.get(1)?.trim()?.takeIf { it.isNotBlank() }
            } else null

            listOfNotNull(fromRegistry?.let(::File), File(home, "Downloads"), File(home))
                .firstOrNull { it.isDirectory || it.mkdirs() } ?: File(home)
        }.getOrElse { File(System.getProperty("user.home"), "Downloads") }.apply { mkdirs() }
    }

    /** 实际生效的下载目录：设置里指定过就用它，否则用系统「下载」文件夹 */
    fun effectiveDownloadDir(): File =
        settings.downloadDir?.let(::File)?.takeIf { it.isDirectory || it.mkdirs() } ?: downloadDir()

    val settings = SettingsStore(File(dataDir(), "settings.json"))

    /**
     * Gopeed 引擎的自备/自启（零配置）：设置页「一键准备」与下载提交共用同一实例，
     * 端口状态（随机空闲端口）就只存在一处——否则 UI 拉起的引擎和提交端认的端口对不上。
     */
    val gopeedProvisioner = GopeedProvisioner(
        dataDir(),
        { com.yunx.app.data.network.GitHubTokenStore.getToken() },
        { settings.githubMirror },
        { settings.threadsFor("") },
    )

    /** 当前窗口尺寸（dp），由 UI 每帧同步；「记住当前」用它落盘 */
    val currentWindowWidth = androidx.compose.runtime.mutableStateOf(0)
    val currentWindowHeight = androidx.compose.runtime.mutableStateOf(0)
    val accountStore = DriveAccountStore(File(dataDir(), "accounts.json"))
    val login = DriveLogin(accountStore)
    /** 网页登录识别到登录态后的「是否保存」确认闸门（UI 弹框，登录线程等待结果） */
    val loginConfirm = com.yunx.desktop.app.LoginConfirmGate()

    /** 上传控制器（115 / 光鸭 / 百度） */
    val upload: com.yunx.desktop.app.UploadController by lazy { com.yunx.desktop.app.UploadController(login) }
    /** 视频平台账号：账号页写入与解析器读取必须共用这一实例 */
    val videoAccounts = com.yunx.app.data.repository.VideoAccountRepository()
    val resolver = ResolveController(login, { settings.transferFreeDownload }, videoAccounts)
    val cloud = CloudDriveController(login) { url, name, headers, size, platform ->
        downloadManager.enqueue(url, name, headers, size, platform)
    }
    val credentialKey = File(dataDir(), "credential.key")

    /** 认证信息备份（导出/导入 accounts.json 与 prefs/video_accounts.json，口令加密） */
    val authBackup = com.yunx.desktop.app.AuthBackupService(
        File(dataDir(), "accounts.json"),
        File(dataDir(), "prefs/video_accounts.json"),
    )

    private val taskFile = File(dataDir(), "download_tasks.json")
    val taskDao = JsonDownloadTaskStore(taskFile)
    /** 解析页「最近解析」记录（手动删除，不自动裁剪） */
    val recentResolves = RecentResolveStore(File(dataDir(), "recent_resolves.json"))

    /**
     * Windows 通知出口（标题, 正文）：由 main 侧接到托盘气泡上（托盘不可用时保持 null，静默忽略）。
     * 在托盘创建后赋值，之前的通知按「没有托盘」处理。
     */
    var notifier: ((String, String) -> Unit)? = null

    /**
     * 后台服务作用域：Gopeed 任务同步跑在这里。
     * 不挂窗口组合作用域，因为用户可能在会话中途才把引擎切成 Gopeed（此时启动期 warmUp 早已返回），
     * 提交成功那一刻也必须能把同步拉起来。
     */
    private val serviceScope = kotlinx.coroutines.CoroutineScope(
        kotlinx.coroutines.SupervisorJob() + Dispatchers.IO
    )

    /** Gopeed 任务同步：外部引擎接手的任务靠它补上进度/完成/失败（引擎没起就整轮跳过） */
    val gopeedTaskSync by lazy {
        GopeedTaskSync(
            dao = taskDao,
            baseUrlProvider = {
                val manual = settings.gopeedManualUrl
                if (manual.isNotEmpty()) manual
                else gopeedProvisioner.currentPort().let { port -> if (port > 0) "http://127.0.0.1:$port" else null }
            },
            notifier = { title, body -> notifier?.invoke(title, body) },
            tokenProvider = { settings.gopeedManualToken },
        )
    }

    val downloadManager: DownloadManager by lazy {
        DownloadManager(
            dao = taskDao,
            downloader = ChunkDownloader { HttpClients.downloadClient() },
            threadProvider = { platform -> settings.threadsFor(platform) },
            saveDirProvider = { settings.downloadDir ?: downloadDir().absolutePath },
            concurrencyProvider = { settings.maxConcurrent },
            speedLimitProvider = { settings.speedLimitBytes },
            retryCountProvider = { settings.retryCount },
            externalEngine = { url, name, headers, size ->
                // null 只表示「用户没启用外部引擎 → 走内置」；一旦启用 Gopeed，任何失败都要抛出去，
                // 由任务层记为失败并露出原因（用户要求：选了 Gopeed 就一直用 Gopeed，不回退）
                if (settings.downloadEngine != "gopeed") null
                else {
                    if (!gopeedProvisioner.localExe().isFile) {
                        throw IllegalStateException("还没有下载 Gopeed 引擎，请到「设置 → 下载 → 下载引擎」点「一键准备」")
                    }
                    // 高级：手填了地址就用它（用户自己装的 Gopeed）；留空 = 零配置随机端口 + 空 token
                    val manualUrl = settings.gopeedManualUrl
                    val port = if (manualUrl.isNotEmpty()) 0
                               else withContext(Dispatchers.IO) {
                                   // 阻塞：起进程并等 /api/v1/info
                                   val launched = gopeedProvisioner.launch()
                                   launched.exceptionOrNull()?.let { err ->
                                       DiagnosticLog.warn(
                                           DiagnosticLog.NETWORK,
                                           "gopeed_launch_failed",
                                           err.message ?: err.javaClass.simpleName,
                                       )
                                   }
                                   gopeedProvisioner.currentPort()
                               }
                    val baseUrl = manualUrl.ifEmpty { if (port > 0) "http://127.0.0.1:$port" else "" }
                    if (baseUrl.isEmpty()) throw IllegalStateException("Gopeed 引擎没能启动，详见「打开目录」里的 gopeed.log")
                    // 每条任务都带上软件设置的下载目录 → 应用下发的任务天然落在同一处
                    val saveDir = effectiveDownloadDir().absolutePath
                    GopeedClient(baseUrl, settings.gopeedManualToken)
                        .createTask(url, name, headers, saveDir)
                        .fold(
                            onSuccess = { taskId ->
                                // 已有一条任务在引擎里跑：确保同步在跑（会话中途切引擎时启动期 warmUp 早已返回）
                                gopeedTaskSync.start(serviceScope)
                                ExternalHandoff(taskId, saveDir)
                            },
                            onFailure = { err ->
                                DiagnosticLog.warn(DiagnosticLog.NETWORK, "gopeed_submit_failed", err.message ?: "")
                                throw IllegalStateException(err.message ?: "提交到 Gopeed 失败")
                            },
                        )
                }
            },
        )
    }

    init {
        XunleiDeviceFingerprint.init(File(dataDir(), "xunlei_fp.properties"))        // 网络代理：启动时按设置注入（core 的 HttpClients 会据此重建所有客户端）
        HttpClients.setProxy(
            if (settings.proxyEnabled && settings.proxyHost.isNotBlank()) settings.proxyHost else null,
            settings.proxyPort,
        )
    }

    /**
     * 认证信息导入后重新加载内存副本（DriveAccountStore 的 StateFlow 与视频 Cookie 的 prefs 缓存都要重建）。
     * 网盘账号：accountStore.reload() 真正重新读盘并刷新 StateFlow。
     * 视频 Cookie：VideoAccountRepository 包装的是 AppEnv.prefs(...) 的内存 Map，没有重新读盘的入口，
     * 这里不做假动作——由设置页提示用户重启应用，重启后才会全部生效。
     */
    fun reloadAccounts() {
        accountStore.reload()
    }

    /**
     * 启动时按设置把 Gopeed 引擎准备好：没装就后台下载，装了没跑就拉起来。
     * 放后台协程、失败只记日志 —— 不能让「准备引擎」拖慢或拖垮启动。
     */
    fun warmUpGopeedEngine(scope: kotlinx.coroutines.CoroutineScope) {
        if (settings.downloadEngine != "gopeed") return
        scope.launch(kotlinx.coroutines.Dispatchers.IO) {
            runCatching {
                val installed = gopeedProvisioner.localExe().isFile
                if (!installed) {
                    val asset = gopeedProvisioner.fetchLatest().getOrElse { err ->
                        throw IllegalStateException("取 Gopeed 最新版本失败：" + (err.message ?: ""), err)
                    }
                    gopeedProvisioner.download(asset) { }.getOrElse { err ->
                        throw IllegalStateException("下载 Gopeed 引擎失败：" + (err.message ?: ""), err)
                    }
                } else if (shouldCheckGopeedUpdate()) {
                    // 自动检测更新：不阻塞主流程，失败只记日志；有新版本就换掉再起
                    val latest = gopeedProvisioner.fetchLatest().getOrNull()
                    val local = gopeedProvisioner.localVersion()
                    settings.gopeedLastCheck = System.currentTimeMillis()
                    if (latest != null && gopeedProvisioner.needsUpdate(local, latest.tag)) {
                        // 覆盖运行中的 exe 前必须先停引擎（Windows 上占用会写失败）
                        gopeedProvisioner.stop()
                        gopeedProvisioner.download(latest) { }.getOrElse { err ->
                            throw IllegalStateException("更新 Gopeed 引擎失败：" + (err.message ?: ""), err)
                        }
                        com.yunx.app.util.DiagnosticLog.log(
                            com.yunx.app.util.DiagnosticLog.OPERATION,
                            "gopeed_engine_updated",
                            summary = (local ?: "无") + " -> " + latest.tag,
                        )
                    }
                }
                gopeedProvisioner.launch().getOrElse { err ->
                    throw IllegalStateException("启动 Gopeed 引擎失败：" + (err.message ?: ""), err)
                }
            }.onSuccess {
                if (gopeedProvisioner.currentPort() > 0) {
                    com.yunx.app.util.DiagnosticLog.log(
                        com.yunx.app.util.DiagnosticLog.OPERATION,
                        "gopeed_warmup_ready",
                        summary = "port=" + gopeedProvisioner.currentPort(),
                    )
                }
                // 引擎就绪后开始跟踪已交给 Gopeed 的任务（没有外部任务时每轮零请求）
                gopeedTaskSync.start(serviceScope)
            }.onFailure { err ->
                com.yunx.app.util.DiagnosticLog.warn(
                    com.yunx.app.util.DiagnosticLog.NETWORK,
                    "gopeed_warmup_failed",
                    err.message ?: err.javaClass.simpleName,
                )
            }
        }
    }

    /** 更新检测节流：24 小时内只查一次 GitHub，避免每启动都打接口（未认证每小时仅 60 次） */
    private fun shouldCheckGopeedUpdate(): Boolean =
        System.currentTimeMillis() - settings.gopeedLastCheck > GOPEED_CHECK_INTERVAL_MS

    /** 暂停所有「下载中/排队中」的任务，返回受影响的任务数（托盘菜单用） */
    suspend fun pauseAllDownloads(): Int {
        val running = taskDao.observeAll().first()
            .filter { it.status == DownloadTaskEntity.STATUS_DOWNLOADING || it.status == DownloadTaskEntity.STATUS_PENDING }
        running.forEach { downloadManager.pause(it.id) }
        return running.size
    }

    /** 继续所有「已暂停」的任务，返回受影响的任务数（托盘菜单用） */
    suspend fun resumeAllDownloads(): Int {
        val paused = taskDao.observeAll().first().filter { it.status == DownloadTaskEntity.STATUS_PAUSED }
        paused.forEach { downloadManager.start(it.id) }
        return paused.size
    }
}

/** 设置持久化（JSON 小文件） */
class SettingsStore(file: File) {
    private val f = file
    private val j get() = runCatching { org.json.JSONObject(f.readText(Charsets.UTF_8)) }.getOrDefault(org.json.JSONObject())

    var downloadDir: String?
        get() = j.optString("download_dir").takeIf { it.isNotBlank() }
        set(v) { put("download_dir", v ?: "") }
    var maxConcurrent: Int
        get() = j.optInt("max_concurrent", 3).coerceIn(1, 10)
        set(v) { put("max_concurrent", v.coerceIn(1, 10)) }
    var speedLimitBytes: Long
        get() = j.optLong("speed_limit", 0L)
        set(v) { put("speed_limit", v.coerceAtLeast(0L)) }
    var retryCount: Int
        get() = j.optInt("retry", 3).coerceIn(0, 10)
        set(v) { put("retry", v.coerceIn(0, 10)) }

    /** 下载引擎：builtin = 应用内分片下载（默认）；gopeed = 新任务交给本机 Gopeed（外部进程） */
    var downloadEngine: String
        get() = if (j.optString("download_engine", "builtin") == "gopeed") "gopeed" else "builtin"
        set(v) { put("download_engine", if (v == "gopeed") "gopeed" else "builtin") }

    /** Gopeed REST API 地址（默认 http://127.0.0.1:9999） */
    var gopeedUrl: String
        get() = j.optString("gopeed_url").trim().ifBlank { "http://127.0.0.1:9999" }
        set(v) { put("gopeed_url", v.trim()) }

    /** Gopeed API Token（Gopeed 未开启 API 认证时可为空） */
    var gopeedToken: String
        get() = j.optString("gopeed_token").trim()
        set(v) { put("gopeed_token", v.trim()) }

    /** 高级：手填地址原值（空 = 没填，走零配置随机端口）；上面的 getter 会给默认值，判断「填没填」用它 */
    /** 高级：手填地址原值；**等于内置默认值也算没填**（早期版本会把默认值当用户输入写进来） */
    val gopeedManualUrl: String
        get() = j.optString("gopeed_url").trim()
            .takeIf { it.isNotEmpty() && it != "http://127.0.0.1:9999" } ?: ""

    /** 高级：手填 Token 原值（空 = 引擎没开 API 鉴权，不带 token） */
    val gopeedManualToken: String get() = j.optString("gopeed_token").trim()

    /** 上次自动检测 Gopeed 更新的时间（毫秒），用于节流 */
    var gopeedLastCheck: Long
        get() = j.optLong("gopeed_last_check", 0L)
        set(v) { put("gopeed_last_check", v) }

    /** 外观主题：system / light / dark（Compose 可观察，设置里切换后立即生效） */
    private val themeState = mutableStateOf(
        j.optString("theme").takeIf { it == "light" || it == "dark" } ?: "system"
    )
    val theme: String get() = themeState.value
    fun setTheme(v: String) {
        if (v != "light" && v != "dark" && v != "system") return
        themeState.value = v
        put("theme", v)
    }

    /** 自定义主题色（ARGB，null = Material3 默认）；Compose 可观察，滑杆拖动即时生效 */
    private val accentState = mutableStateOf(j.optString("accent").takeIf { it.length == 8 }?.toLongOrNull(16)?.toInt())
    val accentArgb: Int? get() = accentState.value
    fun setAccent(argb: Int?) {
        accentState.value = argb
        put("accent", argb?.let { "%08X".format(it) } ?: "")
    }

    /** 自定义背景色（ARGB，null = 默认） */
    private val baseColorState = mutableStateOf(j.optString("base").takeIf { it.length == 8 }?.toLongOrNull(16)?.toInt())
    val baseArgb: Int? get() = baseColorState.value
    fun setBaseColor(argb: Int?) {
        baseColorState.value = argb
        put("base", argb?.let { "%08X".format(it) } ?: "")
    }

    /** 关闭窗口时收进系统托盘而不是退出（默认开；系统不支持托盘时无效） */
    var closeToTray: Boolean
        get() = j.optBoolean("close_to_tray", true)
        set(v) { put("close_to_tray", v) }

    /** 剪贴板里出现分享链接时在解析页提示一键解析（默认开） */
    /** 免转存下载：直接从分享取直链，不把文件转存进用户网盘（关掉则走传统转存） */
    var transferFreeDownload: Boolean
        get() = j.optBoolean("transfer_free_download", true)
        set(v) { put("transfer_free_download", v) }

    /** 窗口形状：phone195 = 9:19.5 严格手机比例 / phone16 = 9:16 / wide = 实用宽屏 */
    var windowAspect: String
        get() = j.optString("window_aspect", "phone16")
        set(v) { put("window_aspect", v) }

    /** 贴边自动收起（QQ 风格） */
    var edgeAutoHide: Boolean
        get() = j.optBoolean("edge_auto_hide", true)
        set(v) { put("edge_auto_hide", v) }

    var clipboardWatch: Boolean
        get() = j.optBoolean("clipboard_watch", true)
        set(v) { put("clipboard_watch", v) }

    /** 列表缩略图：网盘/分享列表是否按需加载缩略图 */
    var listThumbnails: Boolean
        get() = j.optBoolean("list_thumbnails", true)
        set(v) { put("list_thumbnails", v) }

    /** 检查更新时是否包含 GitHub Pre-release */
    var acceptPrerelease: Boolean
        get() = j.optBoolean("accept_prerelease", false)
        set(v) { put("accept_prerelease", v) }

    /** GitHub 下载镜像前缀（空 = 用内置默认 MIRROR_PREFIX） */
    var githubMirror: String
        get() = j.optString("github_mirror", "")
        set(v) { put("github_mirror", v) }

    /** 网络代理（HTTP）；enabled=false 时忽略 host/port */
    var proxyEnabled: Boolean
        get() = j.optBoolean("proxy_enabled", false)
        set(v) { put("proxy_enabled", v) }

    var proxyHost: String
        get() = j.optString("proxy_host", "127.0.0.1")
        set(v) { put("proxy_host", v.trim()) }

    var proxyPort: Int
        get() = j.optInt("proxy_port", 7890).coerceIn(1, 65535)
        set(v) { put("proxy_port", v.coerceIn(1, 65535)) }

    /** 是否已提示过「程序已收进托盘」（只提示一次） */
    var trayHintShown: Boolean
        get() = j.optBoolean("tray_hint_shown", false)
        set(v) { put("tray_hint_shown", v) }

    /** 被用户「忽略此版本」的版本号（启动静默检查时不再提示该版本） */
    var skippedVersion: String?
        get() = j.optString("skip_version").takeIf { it.isNotBlank() }
        set(v) { put("skip_version", v ?: "") }

    /** 上次停留的页面索引（下次启动恢复） */
    var lastTab: Int        get() = j.optInt("last_tab", 0).coerceIn(0, 15)
        set(v) { put("last_tab", v.coerceIn(0, 15)) }

    /** 窗口尺寸记忆 */
    // 手机形态窗口可以很窄，钳制范围放到 240..4096 / 320..2160
    var windowWidth: Int
        get() = j.optInt("win_w", 360).coerceIn(240, 4096)
        set(v) { put("win_w", v.coerceIn(240, 4096)) }

    var windowHeight: Int
        get() = j.optInt("win_h", 640).coerceIn(320, 2160)
        set(v) { put("win_h", v.coerceIn(320, 2160)) }

    /** 每个网盘独立的分片线程数：迅雷默认 8（其接口并发敏感），其余默认 32；全部可在设置页分别调节 */
    fun threadsFor(platform: String): Int =
        j.optInt(threadsKey(platform), defaultThreads(platform)).coerceIn(1, 1024)

    fun setThreads(platform: String, value: Int) = put(threadsKey(platform), value.coerceIn(1, 1024))

    private fun threadsKey(platform: String): String =
        if (platform.isBlank() || platform == DownloadPlatform.GENERIC) "threads" else "threads_$platform"

    private fun defaultThreads(platform: String): Int =
        if (platform == DownloadPlatform.XUNLEI) 8 else 32

    private fun put(key: String, value: Any) {
        val obj = j
        obj.put(key, value)
        f.parentFile?.mkdirs()
        f.writeText(obj.toString(2), Charsets.UTF_8)
    }
}
