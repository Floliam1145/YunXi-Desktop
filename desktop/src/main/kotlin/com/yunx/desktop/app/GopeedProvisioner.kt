/*
 * YunX Desktop - AGPL-3.0.
 * Gopeed 引擎的「取包 → 下载 → 校验 → 解压 → 落地 → 启动」。
 * 思路对齐同名第三方实现 tidain/YunX-Desktop 的 GopeedKernelProvisioner / GopeedEngine：
 * 同样取 Gopeed 官方 Release 的 `gopeed-web-<tag>-windows-<arch>.zip`，按 asset.digest 做 sha256 校验，
 * 解出包内的 gopeed.exe 落到私有目录，启动后等 /api/v1/info 就绪。
 *
 * 已核实的接口事实（GopeedLab/gopeed）：GET /repos/GopeedLab/gopeed/releases/latest 需要 User-Agent，
 * Windows 资产为 `gopeed-web-<tag>-windows-amd64.zip`（arm64 同理），asset 里带 size 与 digest。
 */
package com.yunx.desktop.app

import com.yunx.app.data.download.ChunkDownloader
import com.yunx.app.data.download.ChunkResult
import com.yunx.app.data.network.HttpClients
import java.io.File
import java.io.IOException
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import java.util.zip.ZipFile
import kotlin.math.min
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import okhttp3.Request
import org.json.JSONObject

/** 一个可下载的 Gopeed 官方 Windows 资产（`gopeed-web-…zip`） */
data class GopeedRelease(
    val tag: String,
    val assetName: String,
    val downloadUrl: String,
    val size: Long,
    /** 服务端给的摘要，形如 `sha256:xxxx`；空串表示不校验 */
    val digest: String = "",
)

/**
 * @param dataDir        数据目录（通常是 ~/.yunx-desktop）
 * @param tokenProvider  读 GitHub Token 用；没有就返回 null（匿名只有 60 次/小时）
 * @param mirrorProvider GitHub 镜像前缀；null/空 用内置默认（[UpdateChecker.MIRROR_PREFIX]）
 * @param threadsProvider 分片并发数：由调用方给（一般取设置的线程数，夹到 1..64）
 */
class GopeedProvisioner(
    private val dataDir: File,
    private val tokenProvider: () -> String?,
    private val mirrorProvider: () -> String? = { null },
    private val threadsProvider: () -> Int = { 32 },
) {

    /** 分片下载复用 core 的分片器：Range 请求、断点续传、写后字节数校验都在它里面 */
    private val downloader = ChunkDownloader { HttpClients.downloadClient() }

    /** 本进程拉起的引擎端口；0 = 没拉起过（零配置随机端口，不再假设 9999） */
    @Volatile
    private var runningPort: Int = 0

    /** 本进程拉起的引擎进程（stop 用） */
    @Volatile
    private var process: Process? = null

    /** 引擎装进应用自己的数据目录：免安装、免管理员权限，卸载应用即随数据目录一起消失 */
    fun installDir(): File = File(dataDir, INSTALL_SUBDIR)

    fun localExe(): File = File(installDir(), EXE_NAME)

    /** 已安装版本（exe 在才算装好）；未安装返回 null */
    fun localVersion(): String? {
        if (!localExe().isFile) return null
        return runCatching { File(installDir(), VERSION_FILE).readText().trim() }
            .getOrNull()?.takeIf { it.isNotBlank() }
    }

    /** 查最新 Release（阻塞调用，请在 IO 线程使用） */
    fun fetchLatest(): Result<GopeedRelease> {
        val token = runCatching { tokenProvider() }.getOrNull()?.trim().orEmpty()
        return try {
            val req = Request.Builder()
                .url(LATEST_URL)
                .header("Accept", "application/vnd.github+json")
                .header("User-Agent", USER_AGENT)
                .apply { if (token.isNotEmpty()) header("Authorization", "Bearer $token") }
                .build()
            val json = HttpClients.apiClient().newCall(req).execute().use { resp ->
                if (resp.isSuccessful) return@use JSONObject(resp.body?.string().orEmpty())
                // 未认证的 GitHub 接口 60 次/小时/IP，超额直接 403；只有 Token 能把限额提到 5000
                throw GopeedException(
                    when (resp.code) {
                        403, 429 -> if (token.isEmpty())
                            "GitHub 接口限流（HTTP ${resp.code}）：未认证每小时仅 60 次请求，" +
                                "请在「设置 → 通用 → GitHub Token」填写 Token 后重试"
                        else "GitHub 接口限流（HTTP ${resp.code}）：请稍后再试"
                        404 -> "Gopeed 仓库还没有正式 Release"
                        else -> "查询 Gopeed 最新版本失败（HTTP ${resp.code}）"
                    }
                )
            }
            Result.success(parseRelease(json))
        } catch (e: GopeedException) {
            Result.failure(e)
        } catch (e: Exception) {
            Result.failure(GopeedException("查询 Gopeed 最新版本失败：" + (e.message ?: e.javaClass.simpleName), e))
        }
    }

    /**
     * 下载 zip → 校验 sha256 → 解出包内 gopeed.exe；进度回调 0f..1f（已节流到 ~200ms 一次）。
     * 地址顺序：镜像优先、镜像失败再回退直连；两个都失败才算整体失败。
     */
    suspend fun download(asset: GopeedRelease, onProgress: (Float) -> Unit): Result<File> =
        withContext(Dispatchers.IO) {
            val dir = installDir().apply { mkdirs() }
            val pkg = File(dir, asset.assetName)
            val tmp = File(dir, asset.assetName + ".tmp")
            try {
                val mirror = runCatching { mirrorProvider() }.getOrNull()
                val urls = listOf(
                    UpdateChecker.mirrorUrl(asset.downloadUrl, mirror),
                    asset.downloadUrl,
                ).distinct()
                var lastError: Exception? = null
                var fetched = false
                for (url in urls) {
                    try {
                        fetch(asset, url, dir, tmp, onProgress)
                        fetched = true
                        break
                    } catch (e: CancellationException) {
                        throw e
                    } catch (e: Exception) {
                        lastError = e
                        runCatching { clearParts(dir) }
                    }
                }
                if (!fetched) {
                    throw GopeedException(
                        "下载 Gopeed 失败（已尝试镜像与直连共 ${urls.size} 个地址）：" +
                            (lastError?.message ?: lastError?.javaClass?.simpleName ?: "未知错误")
                    )
                }
                verifyDigest(tmp, asset.digest)
                Files.move(tmp.toPath(), pkg.toPath(), StandardCopyOption.REPLACE_EXISTING)
                // 运行中的 exe 在 Windows 上无法被覆盖：先停掉旧引擎再落地
                if (isRunning()) {
                    throw GopeedException("Gopeed 正在运行，请先在托盘退出它再更新引擎")
                }
                extractExe(pkg, localExe())
                File(dir, VERSION_FILE).writeText(asset.tag)
                runCatching { pkg.delete() }
                onProgress(1f)
                Result.success(localExe())
            } catch (e: Exception) {
                runCatching { Files.deleteIfExists(tmp.toPath()) }
                runCatching { Files.deleteIfExists(pkg.toPath()) }
                runCatching { clearParts(installDir()) }
                if (e is InterruptedException) Thread.currentThread().interrupt()
                Result.failure(
                    if (e is GopeedException) e
                    else GopeedException("下载 Gopeed 失败：" + (e.message ?: e.javaClass.simpleName), e)
                )
            }
        }

    /** 单个地址：有总大小就多片并行；某片失败、Range 被忽略或总大小未知时退回单流整包 */
    private suspend fun fetch(
        asset: GopeedRelease,
        url: String,
        dir: File,
        tmp: File,
        onProgress: (Float) -> Unit,
    ) {
        val total = asset.size
        val written = AtomicLong(0)
        val onBytes = throttledProgress(total, written, onProgress)
        if (total > 0) {
            // 最多 32 片：再切下去每片都要付一次建连/TLS 开销，小包反而更慢。
            val threads = runCatching { threadsProvider() }.getOrDefault(MAX_PARTS)
            val count = min(threads.coerceIn(1, MAX_THREADS), MAX_PARTS)
            val merged = try {
                downloadParts(url, dir, tmp, count, total, onBytes)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                false
            }
            if (merged) return
        }
        // 单流回退：Range 不可用或某片失败时整包重下一次，绝不拼接残缺分片
        runCatching { clearParts(dir) }
        written.set(0)
        val ok = downloader.downloadFull(
            taskId = CHUNK_TASK_ID,
            url = url,
            partFile = tmp,
            headers = DOWNLOAD_HEADERS,
            total = if (total > 0) total else -1L,
            onBytes = onBytes,
        )
        if (!ok) throw IOException("单流下载失败（响应异常或写入字节数不足）")
    }

    /** 多片并行写进 dl/part_<i>，全部 OK 后按序拼成 tmp；返回 false 表示该地址不宜分片 */
    private suspend fun downloadParts(
        url: String,
        dir: File,
        tmp: File,
        count: Int,
        total: Long,
        onBytes: suspend (Long) -> Unit,
    ): Boolean {
        val parts = partFiles(dir, count)
        try {
            val results = coroutineScope {
                parts.mapIndexed { i, part ->
                    val start = total / count * i
                    // 最后一片吃到末尾，避免整除余数丢字节
                    val end = if (i == count - 1) total - 1 else total / count * (i + 1) - 1
                    async {
                        downloader.downloadChunk(
                            taskId = CHUNK_TASK_ID,
                            url = url,
                            start = start,
                            end = end,
                            partFile = part,
                            headers = DOWNLOAD_HEADERS,
                            onBytes = onBytes,
                        )
                    }
                }.awaitAll()
            }
            if (results.any { it != ChunkResult.OK }) return false
            tmp.outputStream().use { out ->
                parts.forEach { p -> p.inputStream().use { it.copyTo(out, BUFFER_SIZE) } }
            }
            return tmp.length() == total
        } finally {
            parts.forEach { runCatching { it.delete() } }
        }
    }

    private fun partFiles(dir: File, count: Int): List<File> {
        val dl = File(dir, DL_SUBDIR).apply { mkdirs() }
        return (0 until count).map { File(dl, "part_$it") }
    }

    /** 清掉分片目录（换地址、回退单流、失败清理都用它） */
    private fun clearParts(dir: File) {
        val dl = File(dir, DL_SUBDIR)
        dl.listFiles()?.forEach { runCatching { it.delete() } }
        runCatching { dl.delete() }
    }

    /**
     * 进度聚合：多片共用一个累计器（[ChunkDownloader] 的 onBytes 给的是增量字节），
     * 用 CAS 抢时间戳做到 ≤5 次/秒——不分片时每片都会回调，直接转发会让 Compose 每帧重组。
     */
    private fun throttledProgress(
        total: Long,
        written: AtomicLong,
        onProgress: (Float) -> Unit,
    ): suspend (Long) -> Unit {
        val lastReport = AtomicLong(0L)
        return { delta ->
            val done = written.addAndGet(delta)
            val now = System.currentTimeMillis()
            val last = lastReport.get()
            if (total > 0 && now - last >= PROGRESS_INTERVAL_MS && lastReport.compareAndSet(last, now)) {
                onProgress((done.toFloat() / total).coerceIn(0f, 1f))
            }
        }
    }

    /** digest 形如 `sha256:xxxx`；长度不是 64（服务端未给/非 sha256）时跳过，不做无谓拦截 */
    private fun verifyDigest(file: File, digest: String) {
        val hex = digest.substringAfter(':', digest).trim().lowercase()
        if (hex.length != 64) return
        val md = MessageDigest.getInstance("SHA-256")
        file.inputStream().use { input ->
            val buf = ByteArray(BUFFER_SIZE)
            while (true) {
                val n = input.read(buf)
                if (n <= 0) break
                md.update(buf, 0, n)
            }
        }
        val actual = md.digest().joinToString("") { "%02x".format(it) }
        if (actual != hex) throw GopeedException("内核包校验失败（sha256 不匹配），已丢弃损坏的包")
    }

    /** 从 zip 里按名找 gopeed.exe（任意层级）解到目标位置 */
    private fun extractExe(zip: File, target: File) {
        ZipFile(zip).use { zf ->
            val entry = zf.entries().asSequence().firstOrNull {
                !it.isDirectory && it.name.substringAfterLast('/').equals(EXE_NAME, ignoreCase = true)
            } ?: throw GopeedException("内核包里没有 $EXE_NAME")
            target.parentFile?.mkdirs()
            zf.getInputStream(entry).use { input ->
                target.outputStream().use { out -> input.copyTo(out, BUFFER_SIZE) }
            }
        }
    }

    /**
     * 零配置启动：只听回环 + 随机空闲端口（不抢用户自装 Gopeed 的 9999）+ 应用私有存储目录，
     * **不传 `-p`** ⇒ Gopeed 服务端不开 Web 鉴权，调用方也就不需要 apiToken。
     * 已经运行时返回 success(null)，不重复拉起。
     * @return Process 为 null 表示「本来就在运行」
     */
    @Synchronized
    fun launch(): Result<Process?> = try {
        val exe = localExe()
        when {
            !exe.isFile -> Result.failure(GopeedException("还没有下载 Gopeed 引擎，请先点「一键准备」"))
            isRunning() -> Result.success(null)
            // 接管上次运行留下的引擎：同一个 bolt 存储目录下，第二个进程起不来
            adoptRunningEngine() -> Result.success(null)
            else -> {
                runningPort = 0
                // 上次被强杀留下的孤儿仍占着 bolt 存储锁，新进程会直接起不来：先清掉
                killStaleProcess()
                val port = pickFreePort()
                val storage = File(installDir(), STORAGE_SUBDIR).apply { mkdirs() }
                val log = File(installDir(), LOG_FILE)
                val proc = ProcessBuilder(
                    exe.absolutePath,
                    "-A", LOOPBACK,             // 只听回环，不暴露到局域网
                    "-P", port.toString(),      // 随机空闲端口，避开用户自装的 9999
                    "-d", storage.absolutePath, // 存储目录隔离（bolt 不与用户自装的 Gopeed 冲突）
                )
                    .directory(exe.parentFile)
                    .redirectOutput(ProcessBuilder.Redirect.appendTo(log))
                    .redirectError(ProcessBuilder.Redirect.appendTo(log))
                    .start()
                process = proc
                writePid(proc.pid(), port)
                if (awaitReady(port, proc, READY_TIMEOUT_MS)) {
                    runningPort = port
                    Result.success(proc)
                } else {
                    runCatching { proc.destroyForcibly() }
                    process = null
                    clearPid()
                    Result.failure(GopeedException(startFailureMessage(port, proc, log)))
                }
            }
        }
    } catch (e: Exception) {
        Result.failure(GopeedException("启动 Gopeed 失败：" + (e.message ?: e.javaClass.simpleName), e))
    }

    /** 停掉本进程拉起的引擎：清进程与 pid，下次 launch 会重新选端口 */
    @Synchronized
    fun stop() {
        runningPort = 0
        val proc = process
        process = null
        if (proc != null) {
            runCatching { proc.destroyForcibly() }
            runCatching { proc.waitFor(STOP_TIMEOUT_MS, TimeUnit.MILLISECONDS) }
        } else {
            destroyPidProcess(readPidInfo()?.first)
        }
        clearPid()
    }

    /** 轮询该端口的 /api/v1/info 直到就绪；进程提前退出就直接判定失败 */
    private fun awaitReady(port: Int, proc: Process, timeoutMs: Long): Boolean {
        val deadline = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < deadline) {
            if (infoReachable(port)) return true
            if (!proc.isAlive) return false
            Thread.sleep(POLL_INTERVAL_MS)
        }
        return infoReachable(port)
    }

    /**
     * GET http://127.0.0.1:<port>/api/v1/info 是否返回 200。
     * 直连 Socket 收发，不经系统代理（用户开着的 HTTP 代理不能把本机回环请求劫走）。
     */
    private fun infoReachable(port: Int): Boolean = runCatching {
        Socket().use { socket ->
            socket.connect(InetSocketAddress(LOOPBACK, port), PROBE_TIMEOUT_MS)
            socket.soTimeout = PROBE_TIMEOUT_MS
            socket.getOutputStream().apply {
                write("GET /api/v1/info HTTP/1.1\r\nHost: $LOOPBACK:$port\r\nConnection: close\r\n\r\n".toByteArray())
                flush()
            }
            socket.getInputStream().bufferedReader().readLine().orEmpty().contains(" 200")
        }
    }.getOrDefault(false)

    /** 只认本进程启动过、且端口仍可连的引擎（不再硬编码 9999） */
    fun isRunning(): Boolean = runningPort > 0 && portAlive(runningPort)

    /** 当前引擎端口；未启动/已停止返回 0（调用方据此拼 http://127.0.0.1:<port>） */
    fun currentPort(): Int = if (isRunning()) runningPort else 0

    private fun portAlive(port: Int): Boolean = runCatching {
        Socket().use { it.connect(InetSocketAddress(LOOPBACK, port), PROBE_TIMEOUT_MS) }
        true
    }.getOrDefault(false)

    /** 本地为空（没装/没有版本文件）视为需要下载 */
    fun needsUpdate(local: String?, latestTag: String): Boolean =
        local.isNullOrBlank() || UpdateChecker.compareVersions(latestTag, local) > 0

    // ---------- 内部实现 ----------

    /** 让系统分配一个空闲端口（ServerSocket(0) 关掉即释放，交给 Gopeed 用） */
    private fun pickFreePort(): Int = ServerSocket(0).use { it.localPort }

    /** 清掉上次被强杀留下的孤儿引擎：它仍占着 bolt 存储锁，新进程起不来 */
    private fun killStaleProcess() {
        val pid = readPidInfo()?.first
        if (pid != null && pid != ProcessHandle.current().pid()) destroyPidProcess(pid)
        clearPid()
    }

    private fun destroyPidProcess(pid: Long?) {
        if (pid == null || pid <= 0) return
        runCatching {
            ProcessHandle.of(pid).ifPresent { handle ->
                if (handle.isAlive) {
                    handle.destroyForcibly()
                    runCatching { handle.onExit().get(STOP_TIMEOUT_MS, TimeUnit.MILLISECONDS) }
                }
            }
        }
    }

    private fun pidFile(): File = File(installDir(), PID_FILE)

    /** pid 文件内容为 `pid:port`：跨进程复用引擎时必须知道端口，否则重启应用后会再起一个撞 bolt 锁 */
    private fun readPidInfo(): Pair<Long, Int>? = runCatching {
        val text = pidFile().readText().trim()
        val pid = text.substringBefore(':').trim().toLongOrNull() ?: return@runCatching null
        val port = text.substringAfter(':', "").trim().toIntOrNull() ?: 0
        pid to port
    }.getOrNull()

    private fun writePid(pid: Long, port: Int) {
        runCatching {
            installDir().mkdirs()
            pidFile().writeText("$pid:$port")
        }
    }

    /**
     * 上次运行留下的引擎是否还能直接用：进程活着 + 端口可连，就直接接管它的端口。
     * 不做这一步的话，应用重启后 runningPort 归零 → 提交任务时又 launch 一次 →
     * 新进程被旧进程占着的 bolt 锁挡住起不来 → 客户端连到死端口报 ConnectException。
     */
    private fun adoptRunningEngine(): Boolean {
        val (pid, port) = readPidInfo() ?: return false
        if (pid <= 0 || port <= 0) return false
        val alive = runCatching { ProcessHandle.of(pid).map { it.isAlive }.orElse(false) }.getOrDefault(false)
        if (!alive) { clearPid(); return false }
        if (!portAlive(port)) return false
        runningPort = port
        return true
    }

    private fun clearPid() {
        runCatching { pidFile().delete() }
    }

    /** 超时/进程已退出时给一条可读的错误，带上日志路径与退出码 */
    private fun startFailureMessage(port: Int, proc: Process, log: File): String {
        val exit = if (proc.isAlive) null else runCatching { proc.exitValue() }.getOrNull()
        val reason = if (exit != null) "引擎进程已退出（退出码 $exit）"
                     else "启动超时（${READY_TIMEOUT_MS / 1000}s 内未响应 /api/v1/info）"
        return "$reason：http://$LOOPBACK:$port/api/v1/info 无响应，详见 ${log.absolutePath}"
    }

    private fun parseRelease(json: JSONObject): GopeedRelease {
        val tag = json.optString("tag_name").trim()
        if (tag.isBlank()) throw GopeedException("Gopeed 最新 Release 缺少 tag_name")
        val arch = archName()
        // 与同名第三方实现一致：取 gopeed-web 变体（zip，内含 gopeed.exe），不是裸 exe
        val wanted = "$ASSET_PREFIX$tag-windows-$arch$ASSET_SUFFIX"
        val assets = json.optJSONArray("assets")
        val match = (0 until (assets?.length() ?: 0))
            .mapNotNull { assets?.optJSONObject(it) }
            .firstOrNull { a ->
                val name = a.optString("name")
                name.equals(wanted, ignoreCase = true) ||
                    (name.endsWith(ASSET_SUFFIX, ignoreCase = true) &&
                        name.startsWith(ASSET_PREFIX, ignoreCase = true) &&
                        name.contains("windows-$arch", ignoreCase = true))
            }
            ?: throw GopeedException("最新版本 $tag 里没有 Windows $arch 资产（期望 $wanted）")
        return GopeedRelease(
            tag = tag,
            assetName = match.optString("name"),
            downloadUrl = match.optString("browser_download_url"),
            size = match.optLong("size"),
            digest = match.optString("digest"),
        )
    }

    /** Windows 上 arm64 的 JVM 报 aarch64，其余一律按 amd64 */
    private fun archName(): String {
        val arch = System.getProperty("os.arch").orEmpty().lowercase()
        return if (arch.contains("arm") || arch.contains("aarch64")) "arm64" else "amd64"
    }

    private companion object {
        const val LATEST_URL = "https://api.github.com/repos/GopeedLab/gopeed/releases/latest"
        const val USER_AGENT = "YunX-Desktop-GopeedProvisioner"
        /** 与同名第三方实现一致：gopeed-web 变体（zip，内含 gopeed.exe） */
        const val ASSET_PREFIX = "gopeed-web-"
        const val ASSET_SUFFIX = ".zip"
        const val INSTALL_SUBDIR = "gopeed"
        const val EXE_NAME = "gopeed.exe"
        const val VERSION_FILE = "version.txt"
        /** 引擎存储目录（相对 installDir）：与用户自装 Gopeed 的数据互不影响 */
        const val STORAGE_SUBDIR = "storage"
        const val LOG_FILE = "gopeed.log"
        /** 本进程拉起的引擎 pid：下次启动时用它清掉被强杀留下的孤儿 */
        const val PID_FILE = "gopeed.pid"
        /** 只听回环：零配置起见不暴露 API 到局域网 */
        const val LOOPBACK = "127.0.0.1"
        const val PROBE_TIMEOUT_MS = 1000
        const val READY_TIMEOUT_MS = 30_000L
        const val STOP_TIMEOUT_MS = 3_000L
        const val POLL_INTERVAL_MS = 400L
        const val PROGRESS_INTERVAL_MS = 200L
        const val BUFFER_SIZE = 64 * 1024
        /** 合成任务 id：与真实下载任务隔离，避免 cancelCalls 串到别人的分片上 */
        const val CHUNK_TASK_ID = -20261107L
        /** 分片临时目录（相对 installDir） */
        const val DL_SUBDIR = "dl"
        /** 最多 32 片：小包切太碎时每片的建连/TLS 开销大于收益 */
        const val MAX_PARTS = 32
        const val MAX_THREADS = 64
        val DOWNLOAD_HEADERS = mapOf("User-Agent" to USER_AGENT)
    }
}
