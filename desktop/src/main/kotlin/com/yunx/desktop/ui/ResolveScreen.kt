package com.yunx.desktop.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsHoveredAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.Surface
import androidx.compose.material3.FilterChip
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.yunx.app.data.db.DownloadTaskEntity
import com.yunx.app.data.network.ShareLinkParser
import com.yunx.app.data.network.SharePlatform
import com.yunx.app.data.network.model.ShareFile
import com.yunx.desktop.AppServices
import com.yunx.desktop.app.DriveId
import com.yunx.desktop.app.RecentResolve
import com.yunx.desktop.app.ResolveController
import com.yunx.desktop.app.ResolvedDownload
import com.yunx.desktop.app.formatSize
import com.yunx.desktop.app.formatSpeedText
import java.awt.Desktop
import java.io.File
import javax.swing.JFileChooser
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/* ======================= 解析页 ======================= */

@Composable
fun ResolveScreen(services: AppServices, snackbar: SnackbarHostState, scope: CoroutineScope) {
    val r = services.resolver
    var link by remember { mutableStateOf("") }
    var pwd by remember { mutableStateOf("") }
    // 剪贴板自动识别：复制分享链接后自动提示，一键解析（可在设置里关闭）
    var clipOffer by remember { mutableStateOf<String?>(null) }
    // 列表搜索 / 排序
    var query by remember { mutableStateOf("") }
    var sortKey by remember { mutableStateOf(0) }   // 0=名称 1=大小 2=时间
    var sortDesc by remember { mutableStateOf(false) }

    // 每 1.5 秒看一次剪贴板；只在「未在浏览分享」且识别到分享链接时提示，避免打扰
    LaunchedEffect(Unit) {
        var lastSeen = ""
        while (true) {
            kotlinx.coroutines.delay(1500)
            if (!services.settings.clipboardWatch || r.share != null) continue
            val text = withContext(Dispatchers.IO) { clipboardText() }
            if (text.isNullOrBlank() || text == lastSeen || text.length > 3000) continue
            lastSeen = text
            val parsed = ShareLinkParser.parse(text)
            if (parsed != null) clipOffer = text
        }
    }

    // 解析成功（share 非空）即记一条「最近解析」；视频解析不进记录
    val shareOk = r.share
    LaunchedEffect(shareOk?.session) {
        if (shareOk != null) {
            services.recentResolves.record(
                link = r.rootLink,
                pwd = pwd,
                title = shareOk.session.title,
                platform = sharePlatformLabel(shareOk.platform),
            )
        }
    }

    // 浏览分享/视频/GitHub 结果时把空间让给结果区，不显示「最近解析」
    val browsing = r.share != null || r.video != null || r.ghReleases != null ||
        r.videoLoading || r.ghLoading

    Column(Modifier.fillMaxSize().padding(16.dp)) {
        r.error?.let { e ->
            ErrorBanner(e) { r.consumeError() }
            Spacer(Modifier.height(8.dp))
        }
        r.message?.let { m ->
            InfoBanner(m) { r.consumeMessage() }
            Spacer(Modifier.height(8.dp))
        }

        if (r.share == null) {
            if (browsing) {
                // 浏览视频 / GitHub 结果：与改动前一致，不套滚动容器
                ResolveInputArea(services, r, link, { link = it }, pwd, { pwd = it }, clipOffer, { clipOffer = it }, snackbar, scope)
            } else {
                // 首页态：整页可滚动，窄窗下能滚到历史区块底部
                Column(Modifier.weight(1f).verticalScroll(rememberScrollState())) {
                    ResolveInputArea(services, r, link, { link = it }, pwd, { pwd = it }, clipOffer, { clipOffer = it }, snackbar, scope)
                    RecentResolveSection(services) { item -> link = item.link; pwd = item.pwd }
                }
            }
            // ---------- 视频解析结果 ----------
            val vid = r.video
            if (r.videoLoading) {
                Spacer(Modifier.height(12.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.width(8.dp))
                    Text("视频解析中…", style = MaterialTheme.typography.bodySmall)
                }
            }
            if (vid != null) {
                Spacer(Modifier.height(12.dp))
                Card(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(14.dp)) {
                        Text(vid.title.ifBlank { "（无标题）" }, fontWeight = FontWeight.Medium, maxLines = 2)
                        val sub = listOf(vid.author, vid.platform.displayName)
                            .filter { it.isNotBlank() }.joinToString(" · ")
                        if (sub.isNotBlank()) {
                            Text(sub, style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                        vid.medias.forEach { media ->
                            Row(Modifier.fillMaxWidth().padding(top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                                Text(
                                    (media.quality.ifBlank { media.kind.name }) + "  " +
                                        (if (media.size > 0) formatSize(media.size) else ""),
                                    Modifier.weight(1f),
                                    style = MaterialTheme.typography.bodySmall, maxLines = 1,
                                )
                                TextButton(onClick = {
                                    scope.launch {
                                        val name = media.fileName.ifBlank {
                                            (vid.title.ifBlank { "video" }).take(40) + ".mp4"
                                        }
                                        services.downloadManager.enqueue(
                                            url = media.url,
                                            fileName = name,
                                            headers = media.headers,
                                            platform = com.yunx.app.data.download.DownloadPlatform.VIDEO,
                                        )
                                        snackbar.showSnackbar("已加入下载：" + name)
                                    }
                                }) { Text("下载") }
                            }
                        }
                        TextButton(onClick = { r.clearVideo(); link = "" }) { Text("清除") }
                    }
                }
            }
            // ---------- GitHub 仓库浏览（release 附件直接下载）----------
            val ghRel = r.ghReleases
            if (r.ghLoading || ghRel != null) {
                Spacer(Modifier.height(14.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("GitHub · " + r.ghRepoLabel, style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.Bold)
                    if (r.ghLoading) {
                        Spacer(Modifier.width(10.dp))
                        CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
                    }
                }
                Spacer(Modifier.height(8.dp))
                ghRel.orEmpty().forEach { rel ->
                    Card(Modifier.fillMaxWidth().padding(vertical = 4.dp)) {
                        Column(Modifier.padding(14.dp)) {
                            Text(rel.name, fontWeight = FontWeight.Medium, maxLines = 1)
                            Text(rel.tag, style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant)
                            rel.assets.forEach { asset ->
                                Row(
                                    Modifier.fillMaxWidth().padding(top = 8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Text(asset.name, Modifier.weight(1f), maxLines = 1,
                                        style = MaterialTheme.typography.bodySmall)
                                    Text(formatSize(asset.size), style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant)
                                    Spacer(Modifier.width(8.dp))
                                    TextButton(onClick = {
                                        scope.launch {
                                            services.downloadManager.enqueue(
                                                url = asset.url,
                                                fileName = asset.name,
                                                platform = com.yunx.app.data.download.DownloadPlatform.GITHUB,
                                            )
                                            snackbar.showSnackbar("已加入下载：" + asset.name)
                                        }
                                    }) { Text("下载") }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // ---------- 文件浏览 ----------
            val s = r.share!!
            Row(verticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = { r.reset(); link = "" }) { Text("← 重新输入") }
                if (s.currentDir.isNotBlank()) {
                    TextButton(onClick = { r.goBackToRoot() }) { Text("返回根目录") }
                }
                Spacer(Modifier.weight(1f))
                PlatformChip(s.platform)
            }
            Spacer(Modifier.height(4.dp))
            Text(s.session.title, style = MaterialTheme.typography.titleMedium)
            Spacer(Modifier.height(6.dp))
            // 搜索 + 排序（大分享里找文件用）
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = query,
                    onValueChange = { query = it },
                    modifier = Modifier.width(260.dp),
                    placeholder = { Text("按文件名筛选") },
                    singleLine = true,
                    textStyle = MaterialTheme.typography.bodySmall,
                )
                listOf("名称" to 0, "大小" to 1, "时间" to 2).forEach { (label, key) ->
                    FilterChip(selected = sortKey == key, onClick = {
                        if (sortKey == key) sortDesc = !sortDesc else sortKey = key
                    }, label = { Text(label + if (sortKey == key && sortDesc) " ↓" else "") })
                }
                Text("共 " + visibleFiles(s.files, query, sortKey, sortDesc).size + " / " + s.files.size + " 项",
                    style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Spacer(Modifier.height(8.dp))
            if (r.loading) {
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center) {
                    CircularProgressIndicator()
                }
            } else {
                Card(Modifier.fillMaxSize(), elevation = CardDefaults.cardElevation(defaultElevation = 2.dp)) {
                    LazyColumn(Modifier.fillMaxSize()) {
                        items(visibleFiles(s.files, query, sortKey, sortDesc), key = { it.fid }) { f ->
                            FileRow(
                                file = f,
                                loading = r.downloading,
                                showThumbnails = services.settings.listThumbnails,
                                onClick = {
                                    if (f.isdir) r.openFolder(f)
                                    else scope.launch {
                                        val dl = r.getDownloadFor(f)
                                        if (dl != null) {
                                            enqueue(services, dl)
                                            snackbar.showSnackbar("已加入下载：" + dl.fileName)
                                        }
                                    }
                                },
                            )
                            HorizontalDivider(Modifier.padding(horizontal = 8.dp))
                        }
                    }
                }
            }
        }
    }
}

/** 输入区：剪贴板提示 + 链接输入 + 粘贴/解析按钮（首页态与视频/GitHub 浏览态共用） */
@Composable
private fun ResolveInputArea(
    services: AppServices,
    r: ResolveController,
    link: String,
    onLink: (String) -> Unit,
    pwd: String,
    onPwd: (String) -> Unit,
    clipOffer: String?,
    onClipOffer: (String?) -> Unit,
    snackbar: SnackbarHostState,
    scope: CoroutineScope,
) {
    clipOffer?.let { offer ->
        Surface(
            shape = RoundedCornerShape(8),
            color = MaterialTheme.colorScheme.primaryContainer,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Row(Modifier.padding(horizontal = 12.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                Text("检测到剪贴板里的分享链接", Modifier.weight(1f),
                    style = MaterialTheme.typography.bodySmall)
                TextButton(onClick = {
                    onLink(offer)
                    onPwd(ShareLinkParser.parse(offer)?.pwd.orEmpty())
                    onClipOffer(null)
                    r.resolve(offer, ShareLinkParser.parse(offer)?.pwd)
                }) { Text("立即解析") }
                TextButton(onClick = { onClipOffer(null) }) { Text("忽略") }
            }
        }
        Spacer(Modifier.height(8.dp))
    }
    OutlinedTextField(
        value = link,
        onValueChange = onLink,
        modifier = Modifier.fillMaxWidth(),
        label = { Text("粘贴分享链接或视频链接（也支持整段分享文案）") },
        supportingText = {
            // 两行分开写：网盘与视频是两套不同的解析链路，混成一行在窄窗里会挤成一团
            Text("网盘：夸克 / UC / 迅雷 / 百度 / 139 / 123 / 115 / 蓝奏云（含优享版）/ 光鸭云盘\n视频：抖音 / 快手 / 小红书 / 哔哩哔哩 / 微博 / AcFun / Pixiv")
        },
        minLines = 2,
    )
    Spacer(Modifier.height(8.dp))
    Row(verticalAlignment = Alignment.CenterVertically) {
        OutlinedButton(onClick = {
            val text = clipboardText()
            if (text.isNullOrBlank()) {
                scope.launch { snackbar.showSnackbar("剪贴板里没有文本") }
            } else {
                onLink(text)
                val p = ShareLinkParser.parse(text)
                val video = com.yunx.app.data.network.video.VideoLinkParser.parse(text)
                p?.pwd?.let { onPwd(it) }
                scope.launch {
                    // 视频链接会走 VideoLinkParser 自动解析，不能沿用「没识别出分享链接」那句话误导用户
                    snackbar.showSnackbar(
                        when {
                            video != null -> "识别到 " + video.platform.displayName + " 视频"
                            p != null -> "已识别：" + sharePlatformLabel(p.platform) +
                                (p.pwd?.let { "，提取码 $it" } ?: "（无需提取码）")
                            else -> "已粘贴，但没识别出支持的分享链接"
                        }
                    )
                }
            }
        }) { Text("从剪贴板粘贴") }
        Spacer(Modifier.width(12.dp))
        LinkRecognizeHint(link, Modifier.weight(1f))
    }
    Spacer(Modifier.height(8.dp))
    Row(verticalAlignment = Alignment.CenterVertically) {
        OutlinedTextField(
            value = pwd,
            onValueChange = onPwd,
            modifier = Modifier.weight(1f),
            singleLine = true,
            label = { Text("提取码（可选）") },
        )
        Spacer(Modifier.width(12.dp))
        Button(onClick = {
            // GitHub 链接走独立解析器（不是网盘分享），直链直接入队下载
            // 先看是不是视频链接（抖音/快手/B站/小红书/微博/AcFun/Pixiv）
            if (com.yunx.app.data.network.video.VideoLinkParser.parse(link.trim()) != null) {
                r.parseVideo(link.trim())
            } else when (val gh = com.yunx.app.data.network.GitHubLinkParser.parse(link.trim())) {
                // 直链：直接入队下载
                is com.yunx.app.data.network.GitHubLinkType.DirectFile -> scope.launch {
                    val (ok, msg) = r.downloadGitHub(link.trim()) { url, name ->
                        services.downloadManager.enqueue(
                            url = url,
                            fileName = name,
                            platform = com.yunx.app.data.download.DownloadPlatform.GITHUB,
                        )
                    }
                    snackbar.showSnackbar(msg)
                }
                // 仓库：打开 release 浏览
                is com.yunx.app.data.network.GitHubLinkType.Repository -> r.openGitHubRepo(gh.owner, gh.repo)
                is com.yunx.app.data.network.GitHubLinkType.Account -> scope.launch {
                    snackbar.showSnackbar("这是 GitHub 用户主页，请粘贴仓库或文件链接")
                }
                null -> r.resolve(link, pwd.ifBlank { null })
            }
        }, enabled = link.isNotBlank() && !r.loading) {
            if (r.loading) CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
            Text("解析")
        }
        if (link.isNotBlank()) {
            Spacer(Modifier.width(4.dp))
            TextButton(onClick = { onLink(""); onPwd("") }) { Text("清空") }
        }
    }
}

/** 最近解析：卡片高度随条目自适应（最多展示 6 条），分隔线只画在条与条之间 */
@Composable
private fun RecentResolveSection(services: AppServices, onPick: (RecentResolve) -> Unit) {
    val recent = services.recentResolves.items
    if (recent.isEmpty()) return
    val shown = recent.take(6)
    Spacer(Modifier.height(YunxTokens.SectionSpacing))
    SectionHeader(
        title = "最近解析 · " + recent.size,
        trailing = {
            TextButton(onClick = { services.recentResolves.clear() }) { Text("清空") }
        },
    )
    Card(Modifier.fillMaxWidth(), shape = YunxTokens.CardShape) {
        Column(Modifier.fillMaxWidth()) {
            shown.forEachIndexed { index, item ->
                RecentResolveRow(
                    item = item,
                    onClick = { onPick(item) },
                    onDelete = { services.recentResolves.remove(item.link) },
                )
                if (index < shown.lastIndex) HorizontalDivider(Modifier.padding(horizontal = 8.dp))
            }
        }
    }
}

/** 按关键字过滤 + 排序分享列表：文件夹优先，其余按所选键（时间缺失时退回名称） */
private fun visibleFiles(src: List<ShareFile>, query: String, sortKey: Int, desc: Boolean): List<ShareFile> {
    val filtered = if (query.isBlank()) src else src.filter { it.fname.contains(query, ignoreCase = true) }
    val byName = compareBy<ShareFile> { it.fname.lowercase() }
    val comparator = when (sortKey) {
        1 -> compareBy { it.fsize }
        2 -> compareBy { it.modifyTime.ifBlank { "" } }
        else -> byName
    }
    return filtered.sortedWith(
        compareByDescending<ShareFile> { it.isdir }.then(
            if (desc) comparator.reversed() else comparator
        )
    )
}

private suspend fun enqueue(services: AppServices, dl: ResolvedDownload) {
    services.downloadManager.enqueue(
        url = dl.url,
        fileName = dl.fileName,
        headers = dl.headers,
        size = dl.size,
        platform = dl.platform,
        onComplete = { dl.cleanup() },
    )
}

/** 读取系统剪贴板文本（无文本/被占用时返回 null） */
private fun clipboardText(): String? = runCatching {
    val clipboard = java.awt.Toolkit.getDefaultToolkit().systemClipboard
    clipboard.getData(java.awt.datatransfer.DataFlavor.stringFlavor) as? String
}.getOrNull()

/** 边输边提示：这段文本能不能识别、识别成哪个网盘、提取码是多少 */
@Composable
private fun LinkRecognizeHint(text: String, modifier: Modifier = Modifier) {
    val parsed = remember(text) { if (text.isBlank()) null else ShareLinkParser.parse(text) }
    val video = remember(text) {
        if (text.isBlank()) null else com.yunx.app.data.network.video.VideoLinkParser.parse(text)
    }
    val hint = when {
        text.isBlank() -> "整段分享文案会自动拆出链接与提取码"
        // 视频链接不是网盘分享，别再说「没识别出」——直接点明识别到的平台
        video != null -> "识别到 " + video.platform.displayName + " 视频"
        parsed != null -> "已识别：" + sharePlatformLabel(parsed.platform) +
            (parsed.pwd?.let { "，提取码 $it" } ?: "（无需提取码）")
        else -> "没识别出支持的分享链接（夸克 / UC / 迅雷 / 百度 / 139 / 123）"
    }
    Text(
        text = hint,
        modifier = modifier,
        style = MaterialTheme.typography.bodySmall,
        color = when {
            text.isBlank() -> MaterialTheme.colorScheme.onSurfaceVariant
            video != null || parsed != null -> MaterialTheme.colorScheme.primary
            else -> MaterialTheme.colorScheme.error
        },
        maxLines = 2,
    )
}

private fun sharePlatformLabel(p: SharePlatform): String = when (p) {
    SharePlatform.QUARK -> "夸克网盘"; SharePlatform.UC -> "UC网盘"
    SharePlatform.XUNLEI -> "迅雷网盘"; SharePlatform.BAIDU -> "百度网盘"
    SharePlatform.C139 -> "139网盘"; SharePlatform.PAN123 -> "123云盘"
    SharePlatform.PAN115 -> "115网盘"; SharePlatform.GUANGYA -> "光鸭云盘"
    SharePlatform.LANZOU -> "蓝奏云"; SharePlatform.ILANZOU -> "蓝奏云优享版"
    else -> "其他网盘"
}

/** 最近解析的一行：点整行回填输入框，右侧「删除」不触发行点击 */
@Composable
private fun RecentResolveRow(item: RecentResolve, onClick: () -> Unit, onDelete: () -> Unit) {
    val interaction = remember { MutableInteractionSource() }
    val hovered by interaction.collectIsHoveredAsState()
    Row(
        // indication = null：去掉整块 hover 亮层，改为淡背景；background 在 clickable 之前才铺满整行
        Modifier.fillMaxWidth().heightIn(min = YunxTokens.ListRowMinHeight)
            .then(if (hovered) Modifier.background(MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.18f)) else Modifier)
            .clickable(interactionSource = interaction, indication = null, enabled = true) { onClick() }
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(
                item.title.ifBlank { linkSummary(item.link) },
                style = MaterialTheme.typography.bodyMedium,
                maxLines = 1,
            )
            Text(
                listOf(item.platform, relativeTime(item.time)).filter { it.isNotBlank() }.joinToString(" · "),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
        }
        TextButton(onClick = onDelete) { Text("删除") }
    }
}

/** 标题为空时的兜底：去掉协议，超 48 字符截断 */
private fun linkSummary(link: String): String {
    val bare = link.substringAfter("://", link)
    return if (bare.length > 48) bare.take(48) + "…" else bare
}

/** 相对时间：刚刚 / n 分钟前 / n 小时前 / n 天前；超过 7 天显示 yyyy-MM-dd */
private fun relativeTime(time: Long): String {
    if (time <= 0L) return ""
    val diff = System.currentTimeMillis() - time
    if (diff < 60_000L) return "刚刚"
    val minutes = diff / 60_000L
    return when {
        minutes < 60 -> "$minutes 分钟前"
        minutes < 60 * 24 -> "${minutes / 60} 小时前"
        minutes < 60 * 24 * 7 -> "${minutes / (60 * 24)} 天前"
        else -> java.text.SimpleDateFormat("yyyy-MM-dd").format(java.util.Date(time))
    }
}

@Composable
private fun FileRow(
    file: com.yunx.app.data.network.model.ShareFile,
    loading: Boolean,
    showThumbnails: Boolean,
    onClick: () -> Unit,
) {
    val interaction = remember { MutableInteractionSource() }
    val hovered by interaction.collectIsHoveredAsState()
    Row(
        // indication = null：去掉整块 hover 亮层，改为淡背景；background 在 clickable 之前才铺满整行
        Modifier.fillMaxWidth()
            .then(if (hovered) Modifier.background(MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.18f)) else Modifier)
            .clickable(interactionSource = interaction, indication = null, enabled = !loading) { onClick() }
            .padding(horizontal = 12.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        FileLeadingIcon(if (showThumbnails) file.thumbnail else null, file.isdir)
        Spacer(Modifier.width(10.dp))
        Column(Modifier.weight(1f)) {
            Text(file.fname, maxLines = 1)
            if (file.isdir) Text("文件夹", style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        if (!file.isdir) {
            Text(formatSize(file.fsize), style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
            Spacer(Modifier.width(8.dp))
            Text("下载", color = MaterialTheme.colorScheme.primary, fontWeight = FontWeight.Medium)
        }
    }
}

@Composable
private fun PlatformChip(p: SharePlatform) {
    val label = when (p) {
        SharePlatform.QUARK -> "夸克"; SharePlatform.UC -> "UC"
        SharePlatform.XUNLEI -> "迅雷"; SharePlatform.BAIDU -> "百度"
        SharePlatform.C139 -> "139"; SharePlatform.PAN123 -> "123"
        SharePlatform.PAN115 -> "115"; SharePlatform.GUANGYA -> "光鸭"
        SharePlatform.LANZOU -> "蓝奏"; SharePlatform.ILANZOU -> "优享"
        else -> "其他"
    }
    Surface(shape = RoundedCornerShape(50), color = MaterialTheme.colorScheme.primaryContainer) {
        Row(
            Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            PlatformLogo(com.yunx.desktop.ui.PlatformLogos.keyOfDrive(p.name), size = 14.dp)
            Spacer(Modifier.width(6.dp))
            Text(label, style = MaterialTheme.typography.labelMedium)
        }
    }
}

@Composable
fun ErrorBanner(msg: String, onDismiss: () -> Unit) {
    Surface(shape = RoundedCornerShape(8), color = MaterialTheme.colorScheme.errorContainer, modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(msg, Modifier.weight(1f), color = MaterialTheme.colorScheme.onErrorContainer, fontSize = 13.sp)
            TextButton(onClick = onDismiss) { Text("知道了") }
        }
    }
}

@Composable
fun InfoBanner(msg: String, onDismiss: () -> Unit) {
    Surface(shape = RoundedCornerShape(8), color = MaterialTheme.colorScheme.secondaryContainer, modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(msg, Modifier.weight(1f), color = MaterialTheme.colorScheme.onSecondaryContainer, fontSize = 13.sp)
            TextButton(onClick = onDismiss) { Text("知道了") }
        }
    }
}
