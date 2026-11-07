/*
 * YunX Desktop - AGPL-3.0. Share-link resolve orchestration for desktop UI.
 * Ported logic reuse: ShareLinkParser + per-drive ResolveRepositories from core.
 */
package com.yunx.desktop.app

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.yunx.app.data.network.BaiduConstants
import com.yunx.app.data.network.C139Constants
import com.yunx.app.data.network.Pan115Constants
import com.yunx.app.data.network.Pan123Constants
import com.yunx.app.data.network.QuarkConstants
import com.yunx.app.data.network.ShareLinkParser
import com.yunx.app.data.network.SharePlatform
import com.yunx.app.data.network.UCConstants
import com.yunx.app.data.network.XunleiConstants
import com.yunx.app.data.network.model.DownloadLink
import com.yunx.app.data.network.model.ShareFile
import com.yunx.app.data.network.model.ShareSession
import com.yunx.app.data.repository.BaiduResolveRepository
import com.yunx.app.data.repository.C139ResolveRepository
import com.yunx.app.data.repository.Pan123ResolveRepository
import com.yunx.app.data.repository.QuarkResolveRepository
import com.yunx.app.data.repository.ShareResolveRepository
import com.yunx.app.data.repository.UCResolveRepository
import com.yunx.app.data.repository.XunleiResolveRepository
import com.yunx.app.data.download.DownloadPlatform
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

data class DriveShare(
    val platform: SharePlatform,
    val session: ShareSession,
    val files: List<ShareFile>,
    val currentDir: String, // fid of folder being viewed (root "")
)

/** 解析好的直链 + 平台下载信息（交给 DownloadManager 入队） */
data class ResolvedDownload(
    val url: String,
    val fileName: String,
    val size: Long,
    val headers: Map<String, String>,
    val platform: String,
    val cleanupDirFid: String?,
    val cleanup: suspend () -> Unit
)

/**
 * 解析编排器：粘贴分享链接 → 会话 → 文件浏览 → 取直链。
 * 平台凭证从 [login] 提供的 DriveAccountStore 读取。
 */
class ResolveController(
    private val login: DriveLogin,
    /** 免转存下载开关（设置里可关，关掉后走传统「转存到网盘再取链」） */
    private val transferFree: () -> Boolean = { true },
    /** 视频平台账号仓库；由 AppServices 传入，保证与账号页是同一实例 */
    private val videoAccounts: com.yunx.app.data.repository.VideoAccountRepository =
        com.yunx.app.data.repository.VideoAccountRepository(),
) {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    var platform by mutableStateOf<SharePlatform?>(null); private set
    var share by mutableStateOf<DriveShare?>(null); private set
    var loading by mutableStateOf(false); private set
    var error by mutableStateOf<String?>(null); private set
    var message by mutableStateOf<String?>(null); private set
    var downloading by mutableStateOf(false); private set
    var rootLink by mutableStateOf(""); private set

    private var repo: ShareResolveRepository? = null

    /** 视频解析结果（上游 v1.3.1）：识别到视频链接时展示，否则为 null */
    var video by mutableStateOf<com.yunx.app.data.network.video.VideoParseResult?>(null); private set
    var videoLoading by mutableStateOf(false); private set
    private val videoRepo by lazy {
        com.yunx.app.data.repository.VideoParseRepository(videoAccounts)
    }

    /** 解析视频链接（抖音/快手/B站/小红书/微博/AcFun/Pixiv）；识别不到返回 false */
    fun parseVideo(text: String, onDone: (Boolean) -> Unit = {}) {
        if (com.yunx.app.data.network.video.VideoLinkParser.parse(text) == null) {
            onDone(false); return
        }
        video = null; error = null
        scope.launch {
            videoLoading = true
            try {
                video = videoRepo.parse(text)
                onDone(true)
            } catch (t: Throwable) {
                error = "视频解析失败：" + (t.message ?: t.javaClass.simpleName)
                onDone(true)
            } finally { videoLoading = false }
        }
    }

    fun clearVideo() { video = null }

    /** GitHub 仓库浏览（上游 v1.3.1）：release 列表 + 附件 */
    var ghReleases by mutableStateOf<List<GhReleaseInfo>?>(null); private set
    var ghRepoLabel by mutableStateOf(""); private set
    var ghLoading by mutableStateOf(false); private set

    /** 打开 GitHub 仓库：拉最近的 release（只保留带附件的） */
    fun openGitHubRepo(owner: String, repoName: String) {
        ghRepoLabel = owner + "/" + repoName
        ghReleases = null
        ghLoading = true
        error = null
        scope.launch {
            try {
                val fetched = com.yunx.app.data.network.GitHubApi().getReleases(owner, repoName)
                if (fetched == null) {
                    error = "读取 GitHub 失败：可能触发 API 限流（未登录 60 次/小时），请在设置里填 GitHub Token"
                    return@launch
                }
                val list = fetched
                val mapped = list.mapNotNull { rel ->
                    val assets = rel.assets.map { GhAssetInfo(it.name, it.size, it.downloadUrl) }
                    if (assets.isEmpty()) null
                    else GhReleaseInfo(rel.tagName, rel.name.orEmpty().ifBlank { rel.tagName }, assets)
                }
                ghReleases = mapped
                if (mapped.isEmpty()) error = "该仓库没有带附件的 Release"
            } catch (t: Throwable) {
                error = "读取 GitHub 仓库失败：" + (t.message ?: t.javaClass.simpleName)
            } finally { ghLoading = false }
        }
    }

    fun reset() {
        platform = null; share = null; repo = null; error = null; message = null
    }

    fun consumeError() { error = null }
    fun consumeMessage() { message = null }

    /** 解析分享链接（自动识别平台）→ 列出根目录 */
    fun resolve(link: String, pwd: String?) {
        rootLink = link
        error = null; message = null
        val parsed = ShareLinkParser.parse(link)
        if (parsed == null) { error = "无法识别该分享链接（支持夸克/UC/迅雷/百度/139/123）"; return }
        val p = parsed.platform
        if (requiresLogin(p) && credentialOrEmpty(p).isBlank()) {
            error = "请先登录" + platformLabel(p) + "（在网盘页粘贴 Cookie 登录）"
            return
        }
        scope.launch {
            loading = true
            try {
                val r = buildRepo(p)
                val session = r.createSession(link, pwd, credentialOrEmpty(p)).getOrThrow()
                val files = r.listFiles(session, "", credentialOrEmpty(p)).getOrThrow()
                share = DriveShare(p, session, files, "")
                platform = p
                message = "解析成功：" + session.title.ifBlank { platformLabel(p) }
            } catch (t: Throwable) {
                error = t.message ?: t.javaClass.simpleName
            } finally { loading = false }
        }
    }

    fun openFolder(file: ShareFile) {
        val s = share ?: return; val r = repo ?: return
        if (!file.isdir) return
        scope.launch {
            loading = true
            try {
                val files = r.listFiles(s.session, file.fid, credentialOrEmpty(s.platform)).getOrThrow()
                share = s.copy(files = files, currentDir = file.fid)
            } catch (t: Throwable) { error = t.message ?: "打开目录失败" }
            finally { loading = false }
        }
    }

    fun goBackToRoot() {
        val s = share ?: return; val r = repo ?: return
        if (s.currentDir.isBlank()) return
        scope.launch {
            loading = true
            try {
                val files = r.listFiles(s.session, "", credentialOrEmpty(s.platform)).getOrThrow()
                share = s.copy(files = files, currentDir = "")
            } catch (t: Throwable) { error = t.message ?: "返回失败" }
            finally { loading = false }
        }
    }

    /** 单个文件取直链（失败返回 null，error 已置位） */
    suspend fun getDownloadFor(file: ShareFile): ResolvedDownload? {
        val s = share ?: return null; val r = repo ?: return null
        downloading = true
        return try {
            val cookie = credentialOrEmpty(s.platform)
            // 免转存优先：不把文件转存进用户网盘（少一次建目录/转存/轮询，也不留临时目录）；
            // 未登录时尝试游客取链（夸克/UC 支持），其余平台会给出"请先登录"的明确提示。
            val link = when {
                cookie.isNotBlank() && transferFree() ->
                    r.getShareDownloadLinkWithoutSave(s.session, file, cookie).getOrThrow()
                cookie.isNotBlank() ->
                    r.getShareDownloadLink(s.session, file, cookie).getOrThrow()
                else ->
                    r.getGuestShareDownloadLink(s.session, file).getOrThrow()
            }
            // 游客取链会下发临时 Cookie，下载必须带上（夸克缺它 412、UC 缺它 403）
            val effectiveCookie = link.guestCookie.takeIf { it.isNotBlank() } ?: cookie
            val (url, headers) = finalUrlAndHeaders(s.platform, link, effectiveCookie)
            val cleanup: suspend () -> Unit = {
                link.cleanupDirFid?.let { fid -> runCatching { r.cleanupTempDir(fid, cookie) } }
            }
            ResolvedDownload(
                url = url,
                fileName = file.fname,
                size = link.size.takeIf { it > 0 } ?: file.fsize,
                headers = headers,
                platform = platformTag(s.platform),
                cleanupDirFid = link.cleanupDirFid,
                cleanup = cleanup,
            )
        } catch (t: Throwable) {
            error = t.message ?: t.javaClass.simpleName
            null
        } finally { downloading = false }
    }

    /**
     * GitHub 链接（上游 v1.3.1 新增解析）：release 直链 / raw 文件直接入队下载，
     * 仓库页给出去到发布页的提示（仓库浏览 UI 待移植）。
     */
    suspend fun downloadGitHub(
        text: String,
        enqueue: suspend (url: String, fileName: String) -> Unit,
    ): Pair<Boolean, String> {
        val parsed = com.yunx.app.data.network.GitHubLinkParser.parse(text.trim())
            ?: return false to "无法识别的 GitHub 链接"
        return when (parsed) {
            is com.yunx.app.data.network.GitHubLinkType.DirectFile -> {
                enqueue(parsed.url, parsed.fileName)
                true to ("已加入下载：" + parsed.fileName)
            }
            is com.yunx.app.data.network.GitHubLinkType.Repository ->
                false to "这是仓库链接，请粘贴具体文件（releases/download/… 或 raw/…）"
            is com.yunx.app.data.network.GitHubLinkType.Account ->
                false to "这是用户主页链接，请粘贴具体文件直链"
        }
    }

    private fun finalUrlAndHeaders(
        p: SharePlatform,
        link: DownloadLink,
        credential: String
    ): Pair<String, Map<String, String>> = when (p) {
        SharePlatform.XUNLEI -> link.downloadUrl to mapOf("User-Agent" to XunleiConstants.APP_UA)
        SharePlatform.BAIDU -> link.downloadUrl to mapOf("Cookie" to credential, "User-Agent" to BaiduConstants.UA_NETDISK)
        SharePlatform.C139 -> link.downloadUrl to mapOf("User-Agent" to C139Constants.PC_UA)
        SharePlatform.PAN123 -> link.downloadUrl to mapOf("User-Agent" to Pan123Constants.WEB_UA, "Referer" to Pan123Constants.DOWNLOAD_REFERER)
        SharePlatform.UC -> link.downloadUrl to mapOf("Cookie" to credential, "User-Agent" to UCConstants.USER_AGENT, "Referer" to UCConstants.DOWNLOAD_REFERER, "Origin" to UCConstants.WEB_ORIGIN)
        SharePlatform.QUARK -> link.downloadUrl to mapOf("Cookie" to credential, "User-Agent" to QuarkConstants.API_USER_AGENT, "Referer" to QuarkConstants.DOWNLOAD_REFERER)
        // 115：CDN 同时校验登录 Cookie 与取链下发的临时 Cookie（缺一 403），UA 必须是客户端串
        SharePlatform.PAN115 -> link.downloadUrl to mapOf(
            "Cookie" to credential,
            "User-Agent" to Pan115Constants.CLIENT_UA,
            "Referer" to Pan115Constants.DOWNLOAD_REFERER,
        )
        // 光鸭：签名 CDN 地址，只带 UA + Referer
        SharePlatform.GUANGYA -> link.downloadUrl to mapOf(
            "User-Agent" to com.yunx.app.data.network.GuangYaConstants.WEB_UA,
            "Referer" to com.yunx.app.data.network.GuangYaConstants.DOWNLOAD_REFERER,
        )
        // 蓝奏云：节点要求 Referer 为节点 origin
        SharePlatform.LANZOU -> {
            val origin = runCatching { java.net.URI(link.downloadUrl) }.getOrNull()
                ?.let { it.scheme + "://" + it.host } ?: "https://pan.lanzoui.com"
            link.downloadUrl to mapOf(
                "User-Agent" to com.yunx.app.data.network.LanzouConstants.WEB_UA,
                "Referer" to origin,
            )
        }
        // 优享蓝奏：CDN 直链，带 UA + Referer + Origin，不带 Cookie
        SharePlatform.ILANZOU -> link.downloadUrl to mapOf(
            "User-Agent" to com.yunx.app.data.network.ILanzouConstants.WEB_UA,
            "Referer" to com.yunx.app.data.network.ILanzouConstants.DOWNLOAD_REFERER,
            "Origin" to com.yunx.app.data.network.ILanzouConstants.WEB_SITE,
        )
        else -> link.downloadUrl to emptyMap()
    }

    private fun platformTag(p: SharePlatform): String = when (p) {
        SharePlatform.XUNLEI -> DownloadPlatform.XUNLEI
        SharePlatform.BAIDU -> DownloadPlatform.BAIDU
        SharePlatform.C139 -> DownloadPlatform.C139
        SharePlatform.PAN123 -> DownloadPlatform.PAN123
        SharePlatform.UC -> DownloadPlatform.UC
        SharePlatform.QUARK -> DownloadPlatform.QUARK
        SharePlatform.PAN115 -> DownloadPlatform.PAN115
        SharePlatform.GUANGYA -> DownloadPlatform.GUANGYA
        SharePlatform.LANZOU -> DownloadPlatform.LANZOU
        SharePlatform.ILANZOU -> DownloadPlatform.ILANZOU
        else -> DownloadPlatform.GENERIC
    }

    private fun platformLabel(p: SharePlatform): String = when (p) {
        SharePlatform.QUARK -> "夸克网盘"
        SharePlatform.UC -> "UC网盘"
        SharePlatform.XUNLEI -> "迅雷网盘"
        SharePlatform.BAIDU -> "百度网盘"
        SharePlatform.C139 -> "139网盘"
        SharePlatform.PAN123 -> "123云盘"
        SharePlatform.PAN115 -> "115网盘"
        SharePlatform.GUANGYA -> "光鸭云盘"
        SharePlatform.LANZOU -> "蓝奏云"
        SharePlatform.ILANZOU -> "蓝奏云优享版"
        else -> "其他网盘"
    }

    /** 哪些平台必须有登录态才能解析分享（蓝奏/115 的分享页匿名可见，光鸭试公开接口） */
    private fun requiresLogin(p: SharePlatform): Boolean = when (p) {
        SharePlatform.QUARK, SharePlatform.UC, SharePlatform.BAIDU, SharePlatform.C139,
        SharePlatform.XUNLEI, SharePlatform.ILANZOU -> true
        else -> false
    }

    private fun credentialOrEmpty(p: SharePlatform): String = when (p) {
        SharePlatform.QUARK -> login.account("QUARK")?.cookie.orEmpty()
        SharePlatform.UC -> login.account("UC")?.cookie.orEmpty()
        SharePlatform.BAIDU -> login.account("BAIDU")?.cookie.orEmpty()
        SharePlatform.C139 -> login.account("C139")?.cookie.orEmpty()
        SharePlatform.PAN123 -> login.account("PAN123")?.accessToken.orEmpty()
        SharePlatform.XUNLEI -> login.account("XUNLEI")?.accessToken.orEmpty()
        SharePlatform.PAN115 -> login.account("PAN115")?.cookie.orEmpty()
        SharePlatform.GUANGYA -> login.account("GUANGYA")?.accessToken.orEmpty()
        SharePlatform.LANZOU -> login.account("LANZOU")?.cookie.orEmpty()
        else -> ""
    }

    /** 平台 → ResolveRepository（Xunlei/Pan123 凭证实时从 store 读取） */
    private fun buildRepo(p: SharePlatform): ShareResolveRepository {
        val r = when (p) {
            SharePlatform.QUARK -> QuarkResolveRepository(com.yunx.app.data.network.QuarkApi())
            SharePlatform.UC -> UCResolveRepository(com.yunx.app.data.network.UCApi())
            SharePlatform.BAIDU -> BaiduResolveRepository(com.yunx.app.data.network.BaiduApi())
            SharePlatform.C139 -> C139ResolveRepository(com.yunx.app.data.network.C139Api())
            SharePlatform.PAN123 -> Pan123ResolveRepository(
                com.yunx.app.data.network.Pan123Api(),
                { login.account("PAN123")?.accessToken },
            )
            SharePlatform.XUNLEI -> xunleiRepo()
            SharePlatform.PAN115 -> com.yunx.app.data.repository.Pan115ResolveRepository(
                com.yunx.app.data.network.Pan115Api(),
            )
            SharePlatform.LANZOU -> com.yunx.app.data.repository.LanzouResolveRepository(
                com.yunx.app.data.network.LanzouApi(),
            )
            SharePlatform.GUANGYA -> com.yunx.app.data.repository.GuangYaResolveRepository(
                com.yunx.app.data.network.GuangYaApi(),
                { login.account("GUANGYA")?.accessToken?.takeIf { it.isNotBlank() } },
            )
            SharePlatform.ILANZOU -> com.yunx.app.data.repository.ILanzouResolveRepository(
                com.yunx.app.data.network.ILanzouApi(),
                com.yunx.app.data.repository.ILanzouAccountRepository(),
            )
            else -> throw UnsupportedOperationException("桌面版暂不支持该网盘（等待移植）：" + p.name)
        }
        repo = r
        return r
    }

    private fun xunleiRepo(): XunleiResolveRepository {
        val api = com.yunx.app.data.network.XunleiApi()
        return XunleiResolveRepository(
            api = api,
            accountProvider = { login.account("XUNLEI")?.accessToken?.takeIf { it.isNotBlank() } },
            deviceIdProvider = { com.yunx.app.data.network.XunleiDeviceFingerprint.deviceId() },
            captchaProvider = { login.account("XUNLEI")?.captchaToken.orEmpty() },
            refreshProvider = {
                val acc = login.account("XUNLEI") ?: return@XunleiResolveRepository null
                if (acc.refreshToken.isBlank()) return@XunleiResolveRepository null
                val pair = api.refreshToken(acc.refreshToken, com.yunx.app.data.network.XunleiDeviceFingerprint.deviceId())
                if (pair != null) login.updateXunleiTokens(pair.first, pair.second)
                pair
            },
        )
    }
}

/** GitHub release 展示条目 */
data class GhReleaseInfo(val tag: String, val name: String, val assets: List<GhAssetInfo>)
data class GhAssetInfo(val name: String, val size: Long, val url: String)

fun formatSize(bytes: Long): String {
    if (bytes <= 0) return "0 B"
    val units = arrayOf("B", "KB", "MB", "GB", "TB")
    var v = bytes.toDouble(); var i = 0
    while (v >= 1024 && i < units.size - 1) { v /= 1024; i++ }
    return String.format("%.1f %s", v, units[i])
}

fun formatSpeedText(bytesPerSec: Long): String {
    if (bytesPerSec <= 0) return ""
    val units = arrayOf("B/s", "KB/s", "MB/s", "GB/s")
    var v = bytesPerSec.toDouble(); var i = 0
    while (v >= 1024 && i < units.size - 1) { v /= 1024; i++ }
    return String.format("%.1f %s", v, units[i])
}
