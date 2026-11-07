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

import com.yunx.app.data.network.HttpClients
import java.io.File
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.zip.ZipFile
import kotlinx.coroutines.Dispatchers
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
 * @param dataDir       数据目录（通常是 ~/.yunx-desktop）
 * @param tokenProvider 读 GitHub Token 用；没有就返回 null（匿名只有 60 次/小时）
 */
class GopeedProvisioner(
    private val dataDir: File,
    private val tokenProvider: () -> String?,
) {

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

    /** 下载 zip → 校验 sha256 → 解出包内 gopeed.exe；进度回调 0f..1f（已节流到 ~200ms 一次） */
    suspend fun download(asset: GopeedRelease, onProgress: (Float) -> Unit): Result<File> =
        withContext(Dispatchers.IO) {
            val dir = installDir().apply { mkdirs() }
            val pkg = File(dir, asset.assetName)
            val tmp = File(dir, asset.assetName + ".tmp")
            try {
                val req = Request.Builder()
                    .url(asset.downloadUrl)
                    .header("User-Agent", USER_AGENT)
                    .build()
                HttpClients.downloadClient().newCall(req).execute().use { resp ->
                    if (!resp.isSuccessful) throw IOException("下载失败（HTTP ${resp.code}）")
                    val body = resp.body ?: throw IOException("响应体为空")
                    val total = if (asset.size > 0) asset.size else body.contentLength()
                    var written = 0L
                    var lastReport = 0L
                    tmp.outputStream().use { out ->
                        body.byteStream().use { input ->
                            val buffer = ByteArray(BUFFER_SIZE)
                            while (true) {
                                val n = input.read(buffer)
                                if (n <= 0) break
                                out.write(buffer, 0, n)
                                written += n
                                val now = System.currentTimeMillis()
                                // 节流到 ~200ms 一次：每 64KB 回调会让 Compose 每帧重组
                                if (total > 0 && now - lastReport >= PROGRESS_INTERVAL_MS) {
                                    lastReport = now
                                    onProgress((written.toFloat() / total).coerceIn(0f, 1f))
                                }
                            }
                        }
                    }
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
                if (e is InterruptedException) Thread.currentThread().interrupt()
                Result.failure(
                    if (e is GopeedException) e
                    else GopeedException("下载 Gopeed 失败：" + (e.message ?: e.javaClass.simpleName), e)
                )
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
     * 启动引擎并等它就绪（轮询 /api/v1/info）。已经运行时返回 success(null)，不重复拉起。
     * @return Process 为 null 表示「本来就在运行」
     */
    fun launch(): Result<Process?> = try {
        val exe = localExe()
        when {
            !exe.isFile -> Result.failure(GopeedException("还没有下载 Gopeed 引擎，请先点「下载引擎」"))
            isRunning() -> Result.success(null)
            else -> {
                val log = File(installDir(), "gopeed.log")
                val proc = ProcessBuilder(exe.absolutePath)
                    .directory(exe.parentFile)
                    .redirectOutput(ProcessBuilder.Redirect.appendTo(log))
                    .redirectError(ProcessBuilder.Redirect.appendTo(log))
                    .start()
                if (!awaitReady(READY_TIMEOUT_MS)) {
                    runCatching { proc.destroy() }
                    Result.failure(
                        GopeedException(
                            "启动超时（${READY_TIMEOUT_MS / 1000}s 内未响应 /api/v1/info），详见 ${log.absolutePath}"
                        )
                    )
                } else Result.success(proc)
            }
        }
    } catch (e: Exception) {
        Result.failure(GopeedException("启动 Gopeed 失败：" + (e.message ?: e.javaClass.simpleName), e))
    }

    /** 轮询端口直到引擎起来 */
    private fun awaitReady(timeoutMs: Long): Boolean {
        val deadline = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < deadline) {
            if (isRunning()) return true
            Thread.sleep(POLL_INTERVAL_MS)
        }
        return false
    }

    /** 9999 端口有监听即视为在运行（Gopeed 的 REST API 端口） */
    fun isRunning(): Boolean = runCatching {
        Socket().use { it.connect(InetSocketAddress("127.0.0.1", API_PORT), PROBE_TIMEOUT_MS) }
        true
    }.getOrDefault(false)

    /** 本地为空（没装/没有版本文件）视为需要下载 */
    fun needsUpdate(local: String?, latestTag: String): Boolean =
        local.isNullOrBlank() || UpdateChecker.compareVersions(latestTag, local) > 0

    // ---------- 内部实现 ----------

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
        const val API_PORT = 9999
        const val PROBE_TIMEOUT_MS = 1000
        const val READY_TIMEOUT_MS = 30_000L
        const val POLL_INTERVAL_MS = 400L
        const val PROGRESS_INTERVAL_MS = 200L
        const val BUFFER_SIZE = 64 * 1024
    }
}
