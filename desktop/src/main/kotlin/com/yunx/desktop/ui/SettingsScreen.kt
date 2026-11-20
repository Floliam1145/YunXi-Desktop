/*
 * YunX Desktop - AGPL-3.0.
 * 设置页两级结构：一级只列 6 个入口（下载/网络/外观/数据与日志/通用/关于与更新），
 * 点进去才看到该分区的明细（分区标题 SectionLabel + 条目行 SettingsRow，原有内容与顺序不变）；
 * 需要多项选择或精细调节的项仍进对话框二级菜单。
 */
package com.yunx.desktop.ui

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsHoveredAsState
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Slider
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import com.yunx.app.data.network.HttpClients
import com.yunx.desktop.AppServices
import com.yunx.desktop.app.ReleaseInfo
import com.yunx.desktop.app.GopeedClient
import com.yunx.desktop.app.GopeedProvisioner
import com.yunx.desktop.app.UpdateChecker
import com.yunx.desktop.app.UpdateResult
import java.awt.Desktop
import java.io.File
import javax.swing.JFileChooser
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.math.roundToInt

@Composable
fun SettingsScreen(services: AppServices, snackbar: SnackbarHostState, onOpenAbout: () -> Unit = {}) {
    val scope = rememberCoroutineScope()
    var section by remember { mutableStateOf<SettingsSection?>(null) }   // null = 一级页
    var origin by remember { mutableStateOf<TransformOrigin?>(null) }    // 点入口时算出的展开原点
    var pageArea by remember { mutableStateOf(Rect.Zero) }               // 内容区（窗口坐标），用于换算比例
    val scroll = rememberScrollState()

    // 每次换页回到顶部
    LaunchedEffect(section) { scroll.scrollTo(0) }

    SettingsColumn(scroll) {
        // AnimatedContent 留在 SettingsColumn 内：限宽与滚动仍由外层 Column 负责
        Box(Modifier.fillMaxWidth().onGloballyPositioned { pageArea = it.boundsInWindow() }) {
            AnimatedContent(
                targetState = section,
                transitionSpec = {
                    // 原点只在点入口时算一次，进出两个方向共用；拿不到就退化为靠上居中
                    val o = origin ?: TransformOrigin(0.5f, 0f)
                    val enter: EnterTransition
                    val exit: ExitTransition
                    if (targetState != null) {
                        // 进入二级：从入口行位置放大进来（tween 默认曲线即 FastOutSlowInEasing）
                        enter = fadeIn(tween(180)) + scaleIn(tween(220), initialScale = 0.94f, transformOrigin = o)
                        exit = fadeOut(tween(120)) + scaleOut(tween(160), targetScale = 0.99f)
                    } else {
                        // 返回一级：二级页缩回同一个原点
                        enter = fadeIn(tween(150)) + scaleIn(tween(180), initialScale = 0.99f)
                        exit = fadeOut(tween(130)) + scaleOut(tween(180), targetScale = 0.94f, transformOrigin = o)
                    }
                    // 尺寸不做动画：一二级内容高度差很大，默认 SizeTransform 会让滚动容器弹簧式弹一下，
                    // 比缩放本身更影响顺滑度（sizeTransform 属性是 internal，只能走构造函数）
                    ContentTransform(
                        enter,
                        exit,
                        0f,
                        SizeTransform(clip = false, sizeAnimationSpec = { _, _ -> tween(0) }),
                    )
                },
                label = "settings-section",
            ) { current ->
                Column(Modifier.fillMaxWidth()) {
                    if (current == null) {
                        SettingsSection.entries.forEach { item ->
                            SettingsEntry(item.title, item.summary, onClick = { center ->
                                origin = originOf(center, pageArea)
                                section = item
                            })
                            Spacer(Modifier.height(10.dp))
                        }
                    } else {
                        TextButton(onClick = { section = null }, contentPadding = PaddingValues(horizontal = 8.dp, vertical = 6.dp)) {
                            Text("‹ 设置")
                        }
                        when (current) {
                            SettingsSection.Download -> DownloadSection(services, snackbar)
                            SettingsSection.Network -> NetworkSection(services, snackbar, scope)
                            SettingsSection.Appearance -> AppearanceSection(services)
                            SettingsSection.DataLog -> DataLogSection(services, snackbar, scope)
                            SettingsSection.General -> GeneralSection(services, snackbar, scope)
                            SettingsSection.About -> AboutSection(services, snackbar, scope, onOpenAbout)
                        }
                    }
                }
            }
        }
    }
}

/** 点击行中心在内容区中的相对比例（0..1）；内容区尺寸无效时退化为靠上居中 */
private fun originOf(center: Offset, area: Rect): TransformOrigin =
    if (area.width <= 0f || area.height <= 0f) {
        TransformOrigin(0.5f, 0f)
    } else {
        TransformOrigin(
            ((center.x - area.left) / area.width).coerceIn(0f, 1f),
            ((center.y - area.top) / area.height).coerceIn(0f, 1f),
        )
    }

/** 一级页的 6 个入口（顺序即显示顺序） */
private enum class SettingsSection(val title: String, val summary: String) {
    Download("下载", "线程数 · 保存目录 · 并发与限速"),
    Network("网络", "免转存 · 网络代理 · GitHub 镜像"),
    Appearance("外观", "主题 · 列表缩略图"),
    DataLog("数据与日志", "任务与目录 · 诊断日志"),
    General("通用", "托盘 · 剪贴板 · GitHub Token"),
    About("关于与更新", "版本 · 更新检查 · 支持与反馈"),
}

/** 一级页的一个入口行：标题 + 摘要 + ›（点击时回报自身窗口位置，供展开原点换算） */
@Composable
private fun SettingsEntry(title: String, summary: String, onClick: (Offset) -> Unit) {
    val interaction = remember { MutableInteractionSource() }
    val hovered by interaction.collectIsHoveredAsState()
    var bounds by remember { mutableStateOf(Rect.Zero) }
    Card(
        Modifier.fillMaxWidth().onGloballyPositioned { bounds = it.boundsInWindow() },
        shape = YunxTokens.CardShape,
        elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
    ) {
        Row(
            // indication = null：去掉整块 hover 亮层，改为淡背景（与项目其它列表行一致）
            Modifier.fillMaxWidth()
                .then(if (hovered) Modifier.background(MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.18f)) else Modifier)
                .clickable(interactionSource = interaction, indication = null) { onClick(bounds.center) }
                .padding(horizontal = 16.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text(title, style = MaterialTheme.typography.bodyLarge)
                Text(summary, style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 2)
            }
            Spacer(Modifier.width(10.dp))
            Text("›", style = MaterialTheme.typography.titleLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

// ---------------- 二级页：下载 ----------------
@Composable
private fun DownloadSection(services: AppServices, snackbar: SnackbarHostState) {
    var maxConc by remember { mutableIntStateOf(services.settings.maxConcurrent) }
    var retry by remember { mutableIntStateOf(services.settings.retryCount) }
    var speedMb by remember { mutableIntStateOf((services.settings.speedLimitBytes / 1024 / 1024).toInt()) }
    var threadsMenu by remember { mutableStateOf(false) }   // 二级菜单：各网盘线程数
    var engineMenu by remember { mutableStateOf(false) }    // 二级菜单：下载引擎（内置 / Gopeed）

    SectionLabel("下载")
    SettingsGroup {
        SettingsRow(
            "下载引擎",
            subtitle = if (services.settings.downloadEngine == "gopeed")
                "Gopeed：应用自己下载并用随机本地端口启动，不需要自己安装或填 Token｜起不来会自动回退内置引擎"
            else "内置：应用内分片下载；Gopeed：交给应用自带的 Gopeed 引擎（零配置）",
        ) {
            TextButton(onClick = { engineMenu = true }) { Text("选择…") }
            Spacer(Modifier.width(6.dp))
            Text(
                if (services.settings.downloadEngine == "gopeed") "Gopeed" else "内置",
                style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary,
            )
        }
        SettingsRow("下载线程数", subtitle = "每个网盘可分别调节，新建任务时生效") {
            Text(threadsSummary(services), style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.primary)
            Spacer(Modifier.width(10.dp))
            OutlinedButton(onClick = { threadsMenu = true }) { Text("调节…") }
        }
        SettingsRow(
            "下载保存目录",
            subtitle = if (services.settings.downloadDir == null) "默认：系统「下载」文件夹（跟随系统设置）"
                       else "已自定义",
        ) {
            Text(services.effectiveDownloadDir().absolutePath, style = MaterialTheme.typography.bodySmall,
                maxLines = 1, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Spacer(Modifier.width(10.dp))
            OutlinedButton(onClick = {
                val chooser = JFileChooser().apply {
                    fileSelectionMode = JFileChooser.DIRECTORIES_ONLY
                    dialogTitle = "选择下载目录"
                    currentDirectory = services.effectiveDownloadDir()
                }
                if (chooser.showOpenDialog(null) == JFileChooser.APPROVE_OPTION) {
                    services.settings.downloadDir = chooser.selectedFile.absolutePath
                }
            }) { Text("选择…") }
            Spacer(Modifier.width(6.dp))
            OutlinedButton(onClick = { services.settings.downloadDir = null }) { Text("默认") }
        }
        SliderRow("最大同时下载任务数", maxConc, 1, 10) { v -> maxConc = v; services.settings.maxConcurrent = v }
        SliderRow("失败自动重试次数", retry, 0, 10) { v -> retry = v; services.settings.retryCount = v }
        SliderRow("下载速度限制（MB/s，0=不限）", speedMb, 0, 100) { v ->
            speedMb = v
            services.settings.speedLimitBytes = v * 1024L * 1024L
        }
    }

    if (threadsMenu) ThreadsDialog(services) { threadsMenu = false }
    if (engineMenu) DownloadEngineDialog(services, snackbar) { engineMenu = false }
}

// ---------------- 二级页：网络 ----------------
@Composable
private fun NetworkSection(services: AppServices, snackbar: SnackbarHostState, scope: CoroutineScope) {
    var proxyMenu by remember { mutableStateOf(false) }     // 二级菜单：网络代理
    var mirrorText by remember { mutableStateOf(services.settings.githubMirror) }

    SectionLabel("下载与网络")
    SettingsRow(
        title = "网络代理",
        subtitle = "HTTP 代理，例如 127.0.0.1:7890；对所有解析与下载请求生效",
    ) {
        TextButton(onClick = { proxyMenu = true }) { Text("设置…") }
    }
    SettingsRow(
        title = "GitHub 下载镜像",
        subtitle = "留空使用内置镜像；可填以 https:// 开头的前缀，用于更新包与 Release 附件下载",
    ) {
        OutlinedTextField(
            value = mirrorText, onValueChange = { mirrorText = it },
            modifier = Modifier.weight(1f), singleLine = true,
            placeholder = { Text(UpdateChecker.MIRROR_PREFIX) },
        )
        Spacer(Modifier.width(8.dp))
        Button(onClick = {
            services.settings.githubMirror = mirrorText.trim()
            scope.launch { snackbar.showSnackbar("已保存") }
        }) { Text("保存") }
    }
    SettingsRow(
        title = "免转存下载",
        subtitle = "直接从分享取直链，不把文件转存进你的网盘（夸克支持）；关掉则走传统转存方式",
    ) {
        var tf by remember { mutableStateOf(services.settings.transferFreeDownload) }
        Switch(checked = tf, onCheckedChange = {
            tf = it
            services.settings.transferFreeDownload = it
        })
    }

    if (proxyMenu) ProxySettingsDialog(services) { proxyMenu = false }
}

// ---------------- 二级页：外观 ----------------
@Composable
private fun AppearanceSection(services: AppServices) {
    var themeMenu by remember { mutableStateOf(false) }     // 二级菜单：主题

    SectionLabel("主题与外观")
    SettingsGroup {
        val dark = darkMode(services)
        val accent = services.settings.accentArgb?.let { v -> Color(v.toLong()) } ?: defaultPrimary(dark)
        val bg = services.settings.baseArgb?.let { v -> Color(v.toLong()) } ?: defaultBackground(dark)
        SettingsRow(
            "主题",
            subtitle = when (services.settings.theme) { "light" -> "浅色"; "dark" -> "深色"; else -> "跟随系统" },
        ) {
            Box(Modifier.size(18.dp).clip(CircleShape).background(accent))
            Spacer(Modifier.width(6.dp))
            Box(Modifier.size(18.dp).clip(CircleShape).background(bg)
                .border(1.dp, MaterialTheme.colorScheme.outline, CircleShape))
            Spacer(Modifier.width(10.dp))
            OutlinedButton(onClick = { themeMenu = true }) { Text("设置主题…") }
        }
        var thumbs by remember { mutableStateOf(services.settings.listThumbnails) }
        SettingsRow(
            title = "列表缩略图",
            subtitle = "网盘与分享列表按需加载文件缩略图；关闭可省流量与内存",
        ) {
            Switch(checked = thumbs, onCheckedChange = {
                thumbs = it
                services.settings.listThumbnails = it
            })
        }
    }

    if (themeMenu) {
        ThemeSettingsDialog(
            mode = services.settings.theme,
            onMode = { services.settings.setTheme(it) },
            accent = services.settings.accentArgb?.let { v -> Color(v.toLong()) },
            base = services.settings.baseArgb?.let { v -> Color(v.toLong()) },
            dark = darkMode(services),
            onAccent = { services.settings.setAccent(it?.toArgb()) },
            onBase = { services.settings.setBaseColor(it?.toArgb()) },
            onClose = { themeMenu = false },
        )
    }
}

// ---------------- 二级页：数据与日志 ----------------
@Composable
private fun DataLogSection(services: AppServices, snackbar: SnackbarHostState, scope: CoroutineScope) {
    val tasks by services.taskDao.observeAll().collectAsState(initial = emptyList())
    var diagOn by remember { mutableStateOf(com.yunx.app.util.DiagnosticLog.isEnabled()) }

    fun openDir(dir: File) {
        runCatching { dir.mkdirs(); Desktop.getDesktop().open(dir) }
            .onFailure { scope.launch { snackbar.showSnackbar("无法打开目录：" + dir.absolutePath) } }
    }

    SectionLabel("任务与数据")
    SettingsGroup {
        val done = tasks.count { it.status == 3 }
        SettingsRow("已完成任务", subtitle = "$done 个") {
            OutlinedButton(
                enabled = done > 0,
                onClick = {
                    scope.launch {
                        tasks.filter { it.status == 3 }.forEach { services.downloadManager.remove(it.id, deleteLocal = false) }
                        snackbar.showSnackbar("已清除 $done 个已完成任务")
                    }
                },
            ) { Text("清除已完成") }
        }
        SettingsRow("数据目录", subtitle = AppServices.dataDir().absolutePath) {
            OutlinedButton(onClick = { openDir(AppServices.dataDir()) }) { Text("打开") }
        }
        SettingsRow("下载目录", subtitle = services.effectiveDownloadDir().absolutePath) {
            OutlinedButton(onClick = { openDir(services.effectiveDownloadDir()) }) { Text("打开") }
        }
    }

    SectionLabel("诊断日志")
    SettingsRow(
        title = "记录诊断日志",
        subtitle = "排查解析/下载失败用；开启后写入数据目录的 logs 子目录，含请求摘要（不含 Cookie 明文）",
    ) {
        Switch(checked = diagOn, onCheckedChange = {
            diagOn = it
            com.yunx.app.util.DiagnosticLog.setEnabled(it)
        })
    }
    SettingsRow(title = "导出诊断日志", subtitle = "打包成 zip 便于发给开发者") {
        val has = remember(diagOn) { com.yunx.app.util.DiagnosticLog.hasLogs() }
        Button(
            enabled = has,
            onClick = {
                scope.launch {
                    val zip = kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
                        com.yunx.app.util.DiagnosticLog.exportZip()
                    }
                    if (zip != null) {
                        runCatching { java.awt.Desktop.getDesktop().open(zip.parentFile) }
                        snackbar.showSnackbar("已导出：" + zip!!.absolutePath)
                    } else {
                        snackbar.showSnackbar("还没有日志可导出（先在旁边打开开关并复现一次问题）")
                    }
                }
            },
        ) { Text("导出 zip") }
        Spacer(Modifier.width(6.dp))
        TextButton(onClick = {
            runCatching { java.awt.Desktop.getDesktop().open(com.yunx.app.util.DiagnosticLog.dirOf()) }
        }) { Text("打开目录") }
    }

    var exportDialog by remember { mutableStateOf(false) }
    var importDialog by remember { mutableStateOf(false) }

    SectionLabel("认证备份")
    SettingsRow(
        title = "导出认证信息",
        subtitle = "把已登录的网盘与视频平台 Cookie 打包成加密文件，用于换机或备份",
    ) {
        TextButton(enabled = !exportDialog && !importDialog, onClick = { exportDialog = true }) { Text("导出…") }
    }
    SettingsRow(
        title = "导入认证信息",
        subtitle = "从备份文件恢复账号；导入后需要重启应用才会全部生效",
    ) {
        TextButton(enabled = !exportDialog && !importDialog, onClick = { importDialog = true }) { Text("导入…") }
    }

    if (exportDialog) AuthExportDialog(services, snackbar, scope) { exportDialog = false }
    if (importDialog) AuthImportDialog(services, snackbar, scope) { importDialog = false }
}

/** 导出认证信息对话框：两次口令一致且达到服务要求的最短长度才可导出 */
@Composable
private fun AuthExportDialog(
    services: AppServices,
    snackbar: SnackbarHostState,
    scope: CoroutineScope,
    onClose: () -> Unit,
) {
    var pwd by remember { mutableStateOf("") }      // 明文口令只留在对话框局部状态，不落设置、不进日志
    var pwd2 by remember { mutableStateOf("") }
    var onlyLoggedIn by remember { mutableStateOf(true) }
    var busy by remember { mutableStateOf(false) }
    val tooShort = pwd.isNotEmpty() && pwd.length < AUTH_MIN_PASSWORD
    val mismatch = pwd2.isNotEmpty() && pwd2 != pwd
    val canExport = !busy && pwd.length >= AUTH_MIN_PASSWORD && pwd == pwd2

    AlertDialog(
        onDismissRequest = { if (!busy) onClose() },
        title = { Text("导出认证信息") },
        text = {
            Column(Modifier.width(460.dp)) {
                OutlinedTextField(
                    value = pwd, onValueChange = { pwd = it }, enabled = !busy,
                    modifier = Modifier.fillMaxWidth(), singleLine = true,
                    label = { Text("口令（至少 $AUTH_MIN_PASSWORD 位）") },
                    visualTransformation = androidx.compose.ui.text.input.PasswordVisualTransformation(),
                )
                Spacer(Modifier.height(8.dp))
                OutlinedTextField(
                    value = pwd2, onValueChange = { pwd2 = it }, enabled = !busy,
                    modifier = Modifier.fillMaxWidth(), singleLine = true,
                    label = { Text("确认口令") },
                    isError = mismatch,
                    supportingText = {
                        if (tooShort) Text("口令至少 $AUTH_MIN_PASSWORD 位")
                        else if (mismatch) Text("两次输入的口令不一致")
                    },
                    visualTransformation = androidx.compose.ui.text.input.PasswordVisualTransformation(),
                )
                Spacer(Modifier.height(4.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Switch(checked = onlyLoggedIn, enabled = !busy, onCheckedChange = { onlyLoggedIn = it })
                    Spacer(Modifier.width(8.dp))
                    Text("仅导出已登录的网盘", style = MaterialTheme.typography.bodyMedium)
                }
                Text(
                    "文件导出到数据目录：" + AppServices.dataDir().absolutePath +
                        "；口令遗失后无法解密，请自行保管",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
        confirmButton = {
            Button(enabled = canExport, onClick = {
                busy = true
                scope.launch {
                    val file = withContext(Dispatchers.IO) {
                        runCatching { services.authBackup.export(pwd, onlyLoggedIn) }.getOrNull()
                    }
                    busy = false
                    if (file != null) {
                        runCatching { Desktop.getDesktop().open(file.parentFile) }
                        snackbar.showSnackbar("已导出：" + file.absolutePath)
                        onClose()
                    } else {
                        snackbar.showSnackbar("导出失败")
                    }
                }
            }) { Text(if (busy) "导出中…" else "导出") }
        },
        dismissButton = { TextButton(enabled = !busy, onClick = onClose) { Text("取消") } },
    )
}

/** 导入认证信息对话框：选文件 + 口令；成功后 reloadAccounts() 并提示重启以让视频 Cookie 生效 */
@Composable
private fun AuthImportDialog(
    services: AppServices,
    snackbar: SnackbarHostState,
    scope: CoroutineScope,
    onClose: () -> Unit,
) {
    var pwd by remember { mutableStateOf("") }
    var picked by remember { mutableStateOf<File?>(null) }
    var busy by remember { mutableStateOf(false) }

    AlertDialog(
        onDismissRequest = { if (!busy) onClose() },
        title = { Text("导入认证信息") },
        text = {
            Column(Modifier.width(460.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    OutlinedButton(
                        enabled = !busy,
                        onClick = {
                            val chooser = JFileChooser().apply {
                                dialogTitle = "选择认证备份文件"
                                currentDirectory = AppServices.dataDir()
                                fileFilter = javax.swing.filechooser.FileNameExtensionFilter(
                                    "YunX 认证备份 (*.yunxauth)", "yunxauth",
                                )
                            }
                            if (chooser.showOpenDialog(null) == JFileChooser.APPROVE_OPTION) picked = chooser.selectedFile
                        },
                    ) { Text("选择文件…") }
                    Spacer(Modifier.width(8.dp))
                    Text(
                        picked?.absolutePath ?: "未选择文件",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 2,
                    )
                }
                Spacer(Modifier.height(8.dp))
                OutlinedTextField(
                    value = pwd, onValueChange = { pwd = it }, enabled = !busy,
                    modifier = Modifier.fillMaxWidth(), singleLine = true,
                    label = { Text("备份口令") },
                    visualTransformation = androidx.compose.ui.text.input.PasswordVisualTransformation(),
                )
                Spacer(Modifier.height(4.dp))
                Text(
                    "导入会覆盖同名账号（原文件自动备份为 *.bak）；网盘账号立即生效，" +
                        "视频平台 Cookie 需要重启应用后才生效",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
        confirmButton = {
            Button(enabled = !busy && picked != null && pwd.isNotBlank(), onClick = {
                val file = picked
                if (file != null) {
                    busy = true
                    scope.launch {
                        val result = withContext(Dispatchers.IO) {
                            runCatching { services.authBackup.import(file, pwd) }.getOrElse { e ->
                                com.yunx.desktop.app.ImportResult(ok = false, message = "导入失败：" + (e.message ?: "未知错误"))
                            }
                        }
                        if (result.ok) {
                            // 视频 Cookie 侧无法原地刷新，只能重启；网盘账号这里真正重新读盘
                            withContext(Dispatchers.IO) { services.reloadAccounts() }
                            busy = false
                            snackbar.showSnackbar(result.message + "；视频平台 Cookie 需要重启应用后生效")
                            onClose()
                        } else {
                            busy = false
                            snackbar.showSnackbar(result.message.ifBlank { "导入失败" })
                        }
                    }
                }
            }) { Text(if (busy) "导入中…" else "导入") }
        },
        dismissButton = { TextButton(enabled = !busy, onClick = onClose) { Text("取消") } },
    )
}

/** AuthBackupService.export 的最短口令长度（服务私有常量，UI 侧对齐一份用于校验） */
private const val AUTH_MIN_PASSWORD = 8

// ---------------- 二级页：通用（GitHub + 启动与托盘） ----------------
@Composable
private fun GeneralSection(services: AppServices, snackbar: SnackbarHostState, scope: CoroutineScope) {
    var ghToken by remember { mutableStateOf(com.yunx.app.data.network.GitHubTokenStore.getToken().orEmpty()) }

    SectionLabel("GitHub")
    SettingsRow(
        title = "GitHub Token",
        subtitle = "用于浏览 GitHub 仓库 / 下载 Release；不填则用匿名限额（60 次/小时，容易受限流）",
    ) {
        OutlinedTextField(
            value = ghToken, onValueChange = { ghToken = it },
            modifier = Modifier.weight(1f), singleLine = true,
            label = { Text("Personal Access Token（可留空）") },
        )
        Spacer(Modifier.width(8.dp))
        Button(onClick = {
            val ok = com.yunx.app.data.network.GitHubTokenStore.setToken(ghToken.trim().ifBlank { null })
            scope.launch { snackbar.showSnackbar(if (ok) "已保存 GitHub Token" else "Token 保存失败") }
        }) { Text("保存") }
        Spacer(Modifier.width(6.dp))
        TextButton(onClick = {
            com.yunx.app.data.network.GitHubTokenStore.setToken(null)
            ghToken = ""
            scope.launch { snackbar.showSnackbar("已清除 GitHub Token（回到匿名限额）") }
        }) { Text("清除") }
    }

    SectionLabel("启动与托盘")
    SettingsGroup {
        var trayOn by remember { mutableStateOf(services.settings.closeToTray) }
        var clipOn by remember { mutableStateOf(services.settings.clipboardWatch) }
        SettingsRow("关闭窗口时收进托盘", subtitle = "下载继续在后台进行；双击托盘图标回到窗口，右键菜单可退出") {
            Switch(checked = trayOn, onCheckedChange = { trayOn = it; services.settings.closeToTray = it })
        }
        SettingsRow("剪贴板识别", subtitle = "复制分享链接后，在「解析」页提示一键解析") {
            Switch(checked = clipOn, onCheckedChange = { clipOn = it; services.settings.clipboardWatch = it })
        }
    }
}

// ---------------- 二级页：关于与更新 ----------------
@Composable
private fun AboutSection(
    services: AppServices,
    snackbar: SnackbarHostState,
    scope: CoroutineScope,
    onOpenAbout: () -> Unit,
) {
    var pre by remember { mutableStateOf(services.settings.acceptPrerelease) }
    var checking by remember { mutableStateOf(false) }
    var update by remember { mutableStateOf<ReleaseInfo?>(null) }
    // 支持开发 / QQ 群两个占位入口：SupportLinks 赋值真实实现后就不再走这个提示
    val notOpen: () -> Unit = { scope.launch { snackbar.showSnackbar("该入口暂未开放") } }

    SectionLabel("关于与更新")
    SettingsRow(
        title = "接受预发布版更新",
        subtitle = "检查更新时包含 GitHub 的 Pre-release 版本（可能不稳定）",
    ) {
        Switch(checked = pre, onCheckedChange = {
            pre = it
            services.settings.acceptPrerelease = it
        })
    }
    SettingsRow(title = "关于云析", subtitle = "版本信息、开源许可与免责声明") {
        TextButton(onClick = onOpenAbout) { Text("查看") }
    }
    SettingsGroup {
        SettingsRow("版本", subtitle = "v" + APP_VERSION + "　（已同步上游 YunX v1.3.1）") {
            OutlinedButton(
                enabled = !checking,
                onClick = {
                    checking = true
                    scope.launch {
                        val result = withContext(Dispatchers.IO) {
                            UpdateChecker.fetchLatest(includePrerelease = services.settings.acceptPrerelease)
                        }
                        checking = false
                        when (result) {
                            is UpdateResult.Success ->
                                if (UpdateChecker.compareVersions(result.release.tagName, APP_VERSION) > 0) {
                                    update = result.release
                                } else {
                                    snackbar.showSnackbar("已是最新版本（v" + APP_VERSION + "）")
                                }
                            is UpdateResult.Failure -> snackbar.showSnackbar("检查更新失败：" + result.reason)
                        }
                    }
                },
            ) { Text(if (checking) "检查中…" else "检查更新") }
            Spacer(Modifier.width(6.dp))
            OutlinedButton(onClick = {
                runCatching { Desktop.getDesktop().browse(java.net.URI("https://github.com/Floliam1145/YunXi-Desktop/releases")) }
            }) { Text("打开发布页") }
        }
    }
    SettingsRow(title = "支持开发", subtitle = "如果你觉得好用，可以请作者喝杯咖啡") {
        TextButton(onClick = { (SupportLinks.onOpenSupport ?: notOpen)() }) { Text("了解") }
    }
    SettingsRow(title = "QQ 交流群", subtitle = "遇到问题或想提建议，欢迎进群") {
        TextButton(onClick = { (SupportLinks.onOpenQqGroup ?: notOpen)() }) { Text("加群") }
    }

    Spacer(Modifier.height(14.dp))
    Text("YunX Desktop（云析桌面版）—— 由 Android 开源应用 YunX（AGPL-3.0，github.com/CYQawa/YunX）移植。",
        style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)

    update?.let { rel ->
        UpdateAvailableDialog(
            release = rel,
            currentVersion = APP_VERSION,
            onOpen = { url -> runCatching { Desktop.getDesktop().browse(java.net.URI(url)) } },
            onSkip = { tag -> services.settings.skippedVersion = tag; update = null },
            onDismiss = { update = null },
            mirrorPrefix = services.settings.githubMirror,
        )
    }
}

/** 关于与更新页的两个外部入口：先留占位，接真实实现（二维码 / tencent:// 跳转）时赋值即可 */
private object SupportLinks {
    var onOpenSupport: (() -> Unit)? = null
    var onOpenQqGroup: (() -> Unit)? = null
}

/** 设置内容限宽 760dp 并居中：窄窗（382）下 widthIn 不生效，表现与改动前一致 */
@Composable
private fun SettingsColumn(scroll: ScrollState, content: @Composable ColumnScope.() -> Unit) {
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
        Column(
            Modifier
                .widthIn(max = 760.dp)
                .fillMaxSize()
                .padding(horizontal = 20.dp, vertical = 14.dp)
                .verticalScroll(scroll),
            content = content,
        )
    }
}

/** 上游样式的小标题 */
@Composable
private fun SectionLabel(text: String) {
    Text(text, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.padding(start = 6.dp, top = 12.dp, bottom = 6.dp))
}

/** 一组条目（同一分区） */
@Composable
private fun SettingsGroup(content: @Composable ColumnScope.() -> Unit) {
    Card(Modifier.fillMaxWidth(), elevation = CardDefaults.cardElevation(defaultElevation = 1.dp)) {
        Column(content = content)
    }
}

/** 一条设置项：左标题（可带副标题）+ 右侧控件 */
@Composable
private fun SettingsRow(title: String, subtitle: String? = null, trailing: @Composable RowScope.() -> Unit = {}) {
    Column {
        // 窄屏（手机比例窗口）下把操作换到文字下面一行，否则标题会被按钮挤成两行、副标题被截断
        androidx.compose.foundation.layout.BoxWithConstraints(Modifier.fillMaxWidth()) {
            val narrow = maxWidth < 460.dp
            val text: @Composable (androidx.compose.ui.Modifier) -> Unit = { mod ->
                Column(mod) {
                    Text(title, style = MaterialTheme.typography.bodyLarge)
                    subtitle?.let {
                        Text(
                            it,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = if (narrow) 3 else 1,
                        )
                    }
                }
            }
            if (narrow) {
                Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp)) {
                    text(Modifier.fillMaxWidth())
                    Row(
                        Modifier.fillMaxWidth().padding(top = 8.dp),
                        horizontalArrangement = Arrangement.End,
                        verticalAlignment = Alignment.CenterVertically,
                    ) { trailing() }
                }
            } else {
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    text(Modifier.weight(1f))
                    // trailing 里的 fillMaxWidth 子组件（输入框）会吃掉整行宽度、把标题挤成竖排，
                    // 这里给 trailing 一个真实行宽上限；trailing 是 RowScope 扩展，必须包一层 Row 才有 scope
                    Row(Modifier.widthIn(max = 360.dp), verticalAlignment = Alignment.CenterVertically) { trailing() }
                }
            }
        }
        HorizontalDivider(Modifier.padding(start = 16.dp))
    }
}

/**
 * 数值型设置项：标题 + − / 数值（可点输入）/ + + 滑杆。
 * 拖动只改局部状态（界面立刻跟手），松手才 onChange 落盘 —— 避免每帧写 settings.json。
 */
@Composable
private fun SliderRow(title: String, value: Int, min: Int, max: Int, onChange: (Int) -> Unit) {
    var local by remember(value) { mutableIntStateOf(value) }   // 外部值（导入/别处修改）变化时同步回来
    var typing by remember { mutableStateOf(false) }            // 数值输入框是否打开

    fun commit(v: Int) {                                        // 一次性动作（± 点按、输入框确定）直接落盘
        val c = v.coerceIn(min, max)
        local = c
        onChange(c)
    }

    Column {
        Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(title, Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge)
                StepButton("−", enabled = local > min) { commit(local - 1) }
                Text(
                    local.toString(),
                    style = MaterialTheme.typography.titleMedium,
                    color = MaterialTheme.colorScheme.primary,
                    modifier = Modifier.clip(RoundedCornerShape(6.dp)).clickable { typing = true }
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
                StepButton("+", enabled = local < max) { commit(local + 1) }
            }
            Slider(
                value = local.toFloat(),
                onValueChange = { local = it.roundToInt().coerceIn(min, max) },    // 拖动：只改界面
                onValueChangeFinished = { if (local != value) onChange(local) },   // 松手：才写设置
                valueRange = min.toFloat()..max.toFloat(),
                steps = 0,                                                        // 连续滑动，不要密集刻度点
            )
        }
        HorizontalDivider(Modifier.padding(start = 16.dp))
    }

    if (typing) {
        NumberInputDialog(
            title = title, initial = local, min = min, max = max,
            onDismiss = { typing = false },
            onConfirm = { typing = false; commit(it) },
        )
    }
}

/** 紧凑的 − / + 微调按钮（固定尺寸，不依赖 Button 的默认最小宽高，窄窗里也放得下） */
@Composable
private fun StepButton(label: String, enabled: Boolean, onClick: () -> Unit) {
    Box(
        Modifier.size(26.dp).clip(CircleShape).clickable(enabled = enabled, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            label,
            style = MaterialTheme.typography.titleMedium,
            color = if (enabled) MaterialTheme.colorScheme.primary
                    else MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f),
        )
    }
}

/** 点数值弹出的直接输入框：只收数字，确定时 coerceIn(min, max) */
@Composable
private fun NumberInputDialog(
    title: String,
    initial: Int,
    min: Int,
    max: Int,
    onDismiss: () -> Unit,
    onConfirm: (Int) -> Unit,
) {
    var text by remember { mutableStateOf(initial.toString()) }
    val parsed = text.toIntOrNull()
    val outOfRange = parsed != null && (parsed < min || parsed > max)

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = {
            Column(Modifier.width(320.dp)) {
                OutlinedTextField(
                    value = text,
                    onValueChange = { t -> text = t.filter { it.isDigit() }.take(4) },
                    modifier = Modifier.fillMaxWidth(), singleLine = true,
                    label = { Text("取值 $min – $max") },
                    isError = outOfRange,
                    supportingText = { if (outOfRange) Text("超出范围，确定时将限制为 $min – $max") },
                    keyboardOptions = androidx.compose.foundation.text.KeyboardOptions(
                        keyboardType = androidx.compose.ui.text.input.KeyboardType.Number,
                    ),
                )
            }
        },
        confirmButton = {
            TextButton(enabled = parsed != null, onClick = { parsed?.let { onConfirm(it.coerceIn(min, max)) } }) {
                Text("确定")
            }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("取消") } },
    )
}

/** 各网盘线程数二级菜单 */
@Composable
private fun ThreadsDialog(services: AppServices, onClose: () -> Unit) {
    AlertDialog(
        onDismissRequest = onClose,
        title = { Text("各网盘下载线程数") },
        text = {
            Column(Modifier.width(520.dp)) {
                Text("不同网盘对并发敏感度不同，可分别调节（新建任务时生效）",
                    style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Spacer(Modifier.height(8.dp))
                PLATFORM_THREADS.forEach { (label, key) ->
                    var value by remember(key) { mutableIntStateOf(services.settings.threadsFor(key)) }
                    var typing by remember(key) { mutableStateOf(false) }
                    fun commit(v: Int) {
                        value = v.coerceIn(1, 1024)
                        services.settings.setThreads(key, value)
                    }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(label, Modifier.width(52.dp), style = MaterialTheme.typography.bodyMedium)
                        StepButton("−", enabled = value > 1) { commit(value - 1) }
                        Slider(
                            value = value.toFloat(),
                            onValueChange = { v -> value = v.roundToInt().coerceIn(1, 1024) },  // 拖动只改界面
                            onValueChangeFinished = { services.settings.setThreads(key, value) },  // 松手才写
                            valueRange = 1f..1024f,
                            steps = 0,
                            modifier = Modifier.weight(1f),
                        )
                        StepButton("+", enabled = value < 1024) { commit(value + 1) }
                        Text(value.toString(), Modifier.width(28.dp).clickable { typing = true }
                                .padding(horizontal = 2.dp, vertical = 2.dp),
                            style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.primary)
                    }
                    if (typing) {
                        NumberInputDialog(
                            title = "$label 线程数", initial = value, min = 1, max = 1024,
                            onDismiss = { typing = false },
                            onConfirm = { typing = false; commit(it) },
                        )
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = onClose) { Text("完成") } },
    )
}

/**
 * 二级菜单：网络代理（HTTP）。保存即写回设置并重建客户端，对所有解析与下载请求立即生效。
 */
@Composable
private fun ProxySettingsDialog(services: AppServices, onClose: () -> Unit) {
    var enabled by remember { mutableStateOf(services.settings.proxyEnabled) }
    var host by remember { mutableStateOf(services.settings.proxyHost) }
    var portText by remember { mutableStateOf(services.settings.proxyPort.toString()) }

    AlertDialog(
        onDismissRequest = onClose,
        title = { Text("网络代理") },
        text = {
            Column(Modifier.width(420.dp)) {
                Text("保存后立即对所有请求生效；若连不上请关闭代理",
                    style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Spacer(Modifier.height(10.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("启用代理", Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge)
                    Switch(checked = enabled, onCheckedChange = { enabled = it })
                }
                Spacer(Modifier.height(8.dp))
                OutlinedTextField(
                    value = host, onValueChange = { host = it },
                    modifier = Modifier.fillMaxWidth(), singleLine = true, enabled = enabled,
                    label = { Text("主机") },
                )
                Spacer(Modifier.height(8.dp))
                OutlinedTextField(
                    value = portText,
                    onValueChange = { t -> portText = t.filter { it.isDigit() }.take(5) },
                    modifier = Modifier.fillMaxWidth(), singleLine = true, enabled = enabled,
                    label = { Text("端口") },
                )
            }
        },
        confirmButton = {
            TextButton(onClick = {
                val port = portText.toIntOrNull()?.coerceIn(1, 65535) ?: services.settings.proxyPort
                services.settings.proxyEnabled = enabled
                services.settings.proxyHost = host
                services.settings.proxyPort = port
                HttpClients.setProxy(if (enabled && host.isNotBlank()) host.trim() else null, port)
                onClose()
            }) { Text("保存") }
        },
        dismissButton = { TextButton(onClick = onClose) { Text("取消") } },
    )
}

/**
 * 二级菜单：下载引擎。内置 = 应用内分片下载；Gopeed = 应用自带的 Gopeed 引擎（外部进程）。
 * Gopeed 走「一键准备」：没装就下载并自动启动，已装就直接启动——引擎监听随机本地端口、不开 API 鉴权，
 * 普通用户不用装 Gopeed、不用填端口或 Token；手填地址/Token 收在默认折叠的「高级」里。
 * 保存后只影响「之后新建」的任务，已在下的任务不变。
 */
@Composable
private fun DownloadEngineDialog(services: AppServices, snackbar: SnackbarHostState, onClose: () -> Unit) {
    val scope = rememberCoroutineScope()
    var engine by remember { mutableStateOf(services.settings.downloadEngine) }
    // 高级项只读原值：留空 = 自动（随机本地端口 + 不启用 API 鉴权）
    var url by remember { mutableStateOf(services.settings.gopeedManualUrl) }
    var token by remember { mutableStateOf(services.settings.gopeedManualToken) }
    var showAdvanced by remember { mutableStateOf(false) }
    var showToken by remember { mutableStateOf(false) }
    var testing by remember { mutableStateOf(false) }
    var testResult by remember { mutableStateOf<String?>(null) }
    var testOk by remember { mutableStateOf(false) }
    // 引擎装配细节见 app/GopeedProvisioner.kt；这里必须用 services 里的同一实例——
    // 「一键准备」起的端口和下载提交时认的端口要是同一个。
    val provisioner: GopeedProvisioner = services.gopeedProvisioner
    var installed by remember { mutableStateOf(provisioner.localVersion()) }
    var port by remember { mutableIntStateOf(0) }         // > 0 = 正在运行（零配置随机端口）
    var busy by remember { mutableStateOf(false) }        // 下载/检查/启动期间禁用按钮，避免并发点击
    var downloading by remember { mutableStateOf(false) }
    var progress by remember { mutableFloatStateOf(0f) }
    var notice by remember { mutableStateOf<String?>(null) }
    var noticeBad by remember { mutableStateOf(false) }

    AlertDialog(
        onDismissRequest = onClose,
        title = { Text("下载引擎") },
        text = {
            Column(Modifier.width(460.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    FilterChip(
                        selected = engine == "builtin",
                        onClick = { engine = "builtin"; testResult = null },
                        label = { Text("内置引擎") },
                    )
                    Spacer(Modifier.width(8.dp))
                    FilterChip(
                        selected = engine == "gopeed",
                        onClick = { engine = "gopeed"; testResult = null },
                        label = { Text("Gopeed") },
                    )
                }
                Spacer(Modifier.height(6.dp))
                Text(
                    text = if (engine == "gopeed")
                        "新任务交给应用自带的 Gopeed 引擎：引擎由应用自己下载、用随机本地端口启动，" +
                            "不需要你安装 Gopeed 或填 Token。引擎起不来时自动回退内置下载。"
                    else "使用应用内分片下载（支持断点续传、限速、多线程）。",
                    style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                if (engine == "gopeed") {
                    Spacer(Modifier.height(10.dp))

                    // 结果同时写进对话框和 snackbar：对话框是独立窗口，snackbar 可能被它盖住
                    fun say(msg: String, bad: Boolean = false) {
                        notice = msg
                        noticeBad = bad
                        scope.launch { snackbar.showSnackbar(msg) }
                    }
                    fun refresh() {
                        installed = provisioner.localVersion()
                        scope.launch { port = withContext(Dispatchers.IO) { provisioner.currentPort() } }
                    }
                    LaunchedEffect(Unit) { refresh() }

                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("引擎", style = MaterialTheme.typography.bodyLarge)
                        Spacer(Modifier.weight(1f))
                        Text(
                            (if (installed != null) "已安装 v" + installed.orEmpty().trimStart('v', 'V') else "未安装") +
                                (if (port > 0) " · 运行中（端口 $port）" else " · 未运行"),
                            style = MaterialTheme.typography.bodySmall,
                            color = if (port > 0) MaterialTheme.colorScheme.primary
                                    else MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    Spacer(Modifier.height(8.dp))
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        // 一键准备：没装就下载再启动，已装就直接启动；引擎已在跑就不用再点了
                        Button(
                            enabled = !busy && port <= 0,
                            onClick = {
                                busy = true
                                scope.launch {
                                    var ready = installed != null
                                    if (!ready) {
                                        downloading = true
                                        progress = 0f
                                        withContext(Dispatchers.IO) { provisioner.fetchLatest() }.fold(
                                            onSuccess = { rel ->
                                                var lastPaint = 0L
                                                withContext(Dispatchers.IO) {
                                                    provisioner.download(rel) { p ->
                                                        val now = System.currentTimeMillis()
                                                        if (now - lastPaint >= 150) { lastPaint = now; progress = p }
                                                    }
                                                }.fold(
                                                    onSuccess = { ready = true; say("引擎 " + rel.tag + " 已下载") },
                                                    onFailure = { e -> say(e.message ?: "下载失败", bad = true) },
                                                )
                                            },
                                            onFailure = { e -> say(e.message ?: "查询版本失败", bad = true) },
                                        )
                                        downloading = false
                                    }
                                    if (ready) {
                                        withContext(Dispatchers.IO) { provisioner.launch() }.fold(
                                            onSuccess = { p ->
                                                refresh()
                                                say(
                                                    if (p == null) "引擎已在运行（端口 " + provisioner.currentPort() + "）"
                                                    else "引擎已就绪（端口 " + provisioner.currentPort() + "）"
                                                )
                                            },
                                            onFailure = { e -> say(e.message ?: "启动失败", bad = true); refresh() },
                                        )
                                    }
                                    busy = false
                                }
                            },
                        ) {
                            Text(
                                when {
                                    port > 0 -> "已就绪"
                                    downloading -> "下载中 " + (progress * 100).roundToInt() + "%"
                                    busy -> "准备中…"
                                    else -> "一键准备"
                                }
                            )
                        }
                        Spacer(Modifier.width(8.dp))
                        OutlinedButton(
                            enabled = !busy,
                            onClick = {
                                busy = true
                                scope.launch {
                                    val latest = withContext(Dispatchers.IO) { provisioner.fetchLatest() }
                                    latest.fold(
                                        onSuccess = { rel ->
                                            if (provisioner.needsUpdate(installed, rel.tag))
                                                say("发现新版本 " + rel.tag + "（本地 " + (installed ?: "未安装") + "）")
                                            else say("已是最新 " + rel.tag)
                                        },
                                        onFailure = { e -> say(e.message ?: "检查更新失败", bad = true) },
                                    )
                                    busy = false
                                }
                            },
                        ) { Text("检查更新") }
                    }
                    Spacer(Modifier.height(8.dp))
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        TextButton(onClick = {
                            val dir = provisioner.installDir().apply { mkdirs() }
                            runCatching { Desktop.getDesktop().open(dir) }
                                .onFailure { say("无法打开目录：" + dir.absolutePath, bad = true) }
                        }) { Text("打开目录") }
                        Spacer(Modifier.weight(1f))
                        Text(
                            "引擎用随机本地端口，不改动你自己装的 Gopeed",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (downloading) {
                        Spacer(Modifier.height(8.dp))
                        LinearProgressIndicator(
                            progress = { progress },
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                    notice?.let {
                        Spacer(Modifier.height(6.dp))
                        Text(
                            it, style = MaterialTheme.typography.bodySmall,
                            color = if (noticeBad) MaterialTheme.colorScheme.error
                                    else MaterialTheme.colorScheme.primary,
                        )
                    }

                    Spacer(Modifier.height(12.dp))
                    HorizontalDivider()
                    // 手填地址/Token 是给「想接管自己装的 Gopeed」的人用的，默认折叠、不参与主流程
                    TextButton(onClick = { showAdvanced = !showAdvanced }) {
                        Text(if (showAdvanced) "高级 ▴" else "高级 ▾", style = MaterialTheme.typography.bodySmall)
                    }
                    if (showAdvanced) {
                        Text(
                            "一般不需要填写：应用会自动用随机本地端口且不启用 API 鉴权。" +
                                "两项都留空即为自动；只有想接管你自己安装的 Gopeed 时才填。",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Spacer(Modifier.height(8.dp))
                        OutlinedTextField(
                            value = url, onValueChange = { url = it },
                            modifier = Modifier.fillMaxWidth(), singleLine = true,
                            label = { Text("Gopeed 地址") },
                            placeholder = { Text("留空 = 自动（随机本地端口）") },
                        )
                        Spacer(Modifier.height(8.dp))
                        OutlinedTextField(
                            value = token, onValueChange = { token = it },
                            modifier = Modifier.fillMaxWidth(), singleLine = true,
                            label = { Text("API Token") },
                            placeholder = { Text("留空 = 自动（不启用鉴权）") },
                            visualTransformation =
                                if (showToken) VisualTransformation.None else PasswordVisualTransformation(),
                            trailingIcon = {
                                TextButton(onClick = { showToken = !showToken }) {
                                    Text(if (showToken) "隐藏" else "显示", style = MaterialTheme.typography.bodySmall)
                                }
                            },
                        )
                        Spacer(Modifier.height(8.dp))
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            OutlinedButton(
                                enabled = !testing,
                                onClick = {
                                    testing = true
                                    testResult = null
                                    scope.launch {
                                        val target = withContext(Dispatchers.IO) {
                                            url.trim().ifBlank {
                                                val p = provisioner.currentPort()
                                                if (p > 0) "http://127.0.0.1:$p" else "http://127.0.0.1:9999"
                                            }
                                        }
                                        val result = withContext(Dispatchers.IO) { GopeedClient(target, token).health() }
                                        testing = false
                                        result.fold(
                                            onSuccess = { v -> testOk = true; testResult = "连接成功，Gopeed v$v（$target）" },
                                            onFailure = { e -> testOk = false; testResult = "连接失败：" + (e.message ?: "") },
                                        )
                                    }
                                },
                            ) { Text(if (testing) "测试中…" else "测试连接") }
                        }
                        testResult?.let {
                            Spacer(Modifier.height(6.dp))
                            Text(
                                it, style = MaterialTheme.typography.bodySmall,
                                color = if (testOk) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.error,
                            )
                        }
                    }
                }
            }
        },
        confirmButton = {
            TextButton(onClick = {
                // 地址/Token 留空即「自动」：提交时用引擎自己起的随机端口、不带 token
                services.settings.gopeedUrl = url
                services.settings.gopeedToken = token
                services.settings.downloadEngine = engine
                onClose()
            }) { Text("保存") }
        },
        dismissButton = { TextButton(onClick = onClose) { Text("取消") } },
    )
}

/** 「下载线程数」行右侧的摘要：通用值 + 已单独设置过的平台数 */
private fun threadsSummary(services: AppServices): String {
    val generic = services.settings.threadsFor("")
    val custom = PLATFORM_THREADS.drop(1).count { (_, key) -> services.settings.threadsFor(key) != generic }
    return if (custom == 0) "通用 $generic" else "通用 $generic · 已单独设置 $custom 个"
}

/** 设置页「各网盘下载线程数」的条目：key 为空 = 通用（未知来源） */
private val PLATFORM_THREADS = listOf(
    "通用" to "",
    "夸克" to com.yunx.app.data.download.DownloadPlatform.QUARK,
    "UC" to com.yunx.app.data.download.DownloadPlatform.UC,
    "迅雷" to com.yunx.app.data.download.DownloadPlatform.XUNLEI,
    "百度" to com.yunx.app.data.download.DownloadPlatform.BAIDU,
    "139" to com.yunx.app.data.download.DownloadPlatform.C139,
    "123" to com.yunx.app.data.download.DownloadPlatform.PAN123,
)

/** 当前是否深色（用于取默认基准色）：跟随系统时读系统主题 */
@Composable
private fun darkMode(services: AppServices): Boolean = when (services.settings.theme) {
    "light" -> false
    "dark" -> true
    else -> isSystemInDarkTheme()
}

/** 主题色预选（null 不参与：主题色总有一个值） */
private val ACCENT_PRESETS: List<Pair<String, Color?>> = listOf(
    "紫" to Color(0xFF8B7BF7),
    "蓝" to Color(0xFF4C8DFF),
    "青" to Color(0xFF2BC4C4),
    "绿" to Color(0xFF3FBF6F),
    "黄" to Color(0xFFE0A93B),
    "橙" to Color(0xFFFF8A3D),
    "红" to Color(0xFFEF5350),
    "粉" to Color(0xFFE86BA8),
    "灰" to Color(0xFF9AA0A6),
)

/** 背景色预选（第一个是「默认」= 交回 Material3） */
private val BASE_PRESETS: List<Pair<String, Color?>> = listOf(
    "默认" to null,
    "纯黑" to Color(0xFF000000),
    "深灰" to Color(0xFF1B1B1F),
    "石墨" to Color(0xFF2B2B33),
    "深蓝" to Color(0xFF1E2430),
    "米白" to Color(0xFFF5F1E8),
    "浅灰" to Color(0xFFF2F2F5),
    "冷白" to Color(0xFFEEF2F7),
)

/** 一组预选色点（点一下即应用）；color == null 的条目渲染成「默认」文字按钮 */
@Composable
private fun PresetDots(presets: List<Pair<String, Color?>>, current: Color?, onPick: (Color?) -> Unit) {
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        presets.forEach { (_, color) ->
            if (color == null) {
                OutlinedButton(
                    onClick = { onPick(null) },
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 0.dp),
                    modifier = Modifier.height(26.dp),
                    enabled = current != null,
                ) { Text("默认", style = MaterialTheme.typography.labelSmall) }
            } else {
                val selected = current != null && roughlyEqual(color, current)
                Box(
                    Modifier
                        .size(22.dp)
                        .clip(CircleShape)
                        .background(color)
                        .border(
                            width = if (selected) 2.dp else 1.dp,
                            color = if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outline,
                            shape = CircleShape,
                        )
                        .clickable { onPick(color) },
                )
            }
        }
    }
}

/**
 * 二级菜单：**整个主题设置**都收在这里 —— 深浅模式、主题色、背景色（预选 + 自由调节）。
 * 所有改动实时生效（不点确定也生效），「完成」只负责关闭；「恢复默认」清空自定义配色。
 */
@Composable
private fun ThemeSettingsDialog(
    mode: String,
    onMode: (String) -> Unit,
    accent: Color?,
    base: Color?,
    dark: Boolean,
    onAccent: (Color?) -> Unit,
    onBase: (Color?) -> Unit,
    onClose: () -> Unit,
) {
    val defAccent = defaultPrimary(dark)
    val defBase = defaultBackground(dark)
    val accentNow = accent ?: defAccent
    val baseNow = base ?: defBase

    // 滑杆自己持有 HSV 状态（不随设置回调重置），只有在点预选色/重置时才同步过去
    val ai = remember { rgbToHsv(accentNow) }
    var ah by remember { mutableFloatStateOf(ai[0]) }
    var asat by remember { mutableFloatStateOf(ai[1]) }
    var av by remember { mutableFloatStateOf(ai[2]) }
    val bi = remember { rgbToHsv(baseNow) }
    var bh by remember { mutableFloatStateOf(bi[0]) }
    var bsat by remember { mutableFloatStateOf(bi[1]) }
    var bv by remember { mutableFloatStateOf(bi[2]) }

    fun syncAccent(c: Color) {
        val h = rgbToHsv(c); ah = h[0]; asat = h[1]; av = h[2]
    }
    fun syncBase(c: Color) {
        val h = rgbToHsv(c); bh = h[0]; bsat = h[1]; bv = h[2]
    }

    AlertDialog(
        onDismissRequest = onClose,
        title = { Text("主题设置") },
        text = {
            Column(Modifier.width(520.dp).heightIn(max = 430.dp).verticalScroll(rememberScrollState())) {
                // ---------- 深浅模式 ----------
                Text("深浅模式", style = MaterialTheme.typography.labelLarge)
                Spacer(Modifier.height(6.dp))
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf("system" to "跟随系统", "light" to "浅色", "dark" to "深色").forEach { (value, label) ->
                        FilterChip(selected = mode == value, onClick = { onMode(value) }, label = { Text(label) })
                    }
                }
                Spacer(Modifier.height(14.dp))

                // ---------- 主题色 ----------
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("主题色", style = MaterialTheme.typography.labelLarge, modifier = Modifier.width(64.dp))
                    PresetDots(ACCENT_PRESETS, accent) { c -> c?.let { syncAccent(it) }; onAccent(c) }
                }
                Spacer(Modifier.height(4.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Box(Modifier.size(26.dp).clip(RoundedCornerShape(6.dp)).background(hsvToColor(ah, asat, av)))
                    Spacer(Modifier.width(10.dp))
                    Text(hexOf(hsvToColor(ah, asat, av)), style = MaterialTheme.typography.bodyMedium)
                    Spacer(Modifier.weight(1f))
                    TextButton(onClick = { syncAccent(defAccent); onAccent(null) }) { Text("重置") }
                }
                HsvSliders(ah, asat, av, onChange = { h, s, v -> ah = h; asat = s; av = v }) {
                    onAccent(hsvToColor(ah, asat, av))
                }
                Spacer(Modifier.height(14.dp))

                // ---------- 背景色 ----------
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("背景色", style = MaterialTheme.typography.labelLarge, modifier = Modifier.width(64.dp))
                    PresetDots(BASE_PRESETS, base) { c -> c?.let { syncBase(it) }; onBase(c) }
                }
                Spacer(Modifier.height(4.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Box(Modifier.size(26.dp).clip(RoundedCornerShape(6.dp)).background(hsvToColor(bh, bsat, bv))
                        .border(1.dp, MaterialTheme.colorScheme.outline, RoundedCornerShape(6.dp)))
                    Spacer(Modifier.width(10.dp))
                    Text(hexOf(hsvToColor(bh, bsat, bv)), style = MaterialTheme.typography.bodyMedium)
                    Spacer(Modifier.weight(1f))
                    TextButton(onClick = { syncBase(defBase); onBase(null) }) { Text("重置") }
                }
                HsvSliders(bh, bsat, bv, onChange = { h, s, v -> bh = h; bsat = s; bv = v }) {
                    onBase(hsvToColor(bh, bsat, bv))
                }

                Spacer(Modifier.height(6.dp))
                Text("提示：正文与图标颜色会按背景亮度自动取深/浅，任意配色都保证可读",
                    style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        },
        confirmButton = { TextButton(onClick = onClose) { Text("完成") } },
        dismissButton = {
            TextButton(onClick = {
                syncAccent(defAccent); syncBase(defBase)
                onAccent(null); onBase(null)
            }) { Text("恢复默认") }
        },
    )
}
/** 色相 / 饱和度 / 明度 三根滑杆（0..360 / 0..100 / 0..100） */
@Composable
private fun HsvSliders(
    h: Float,
    s: Float,
    v: Float,
    onChange: (Float, Float, Float) -> Unit,
    // 松手才落盘：拖动中只更新对话框里的色块与 hex 预览，避免每帧写 settings.json
    onCommit: () -> Unit = {},
) {
    Column {
        listOf(Triple("色相", 0, 360f), Triple("饱和度", 1, 100f), Triple("明度", 2, 100f)).forEach { (label, idx, max) ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(label, Modifier.width(52.dp), style = MaterialTheme.typography.bodyMedium)
                val value = when (idx) { 0 -> h; 1 -> s * 100f; else -> v * 100f }
                Slider(
                    value = value,
                    onValueChange = { nv ->
                        when (idx) {
                            0 -> onChange(nv, s, v)
                            1 -> onChange(h, nv / 100f, v)
                            else -> onChange(h, s, nv / 100f)
                        }
                    },
                    valueRange = 0f..max,
                    onValueChangeFinished = onCommit,
                    modifier = Modifier.weight(1f),
                )
                Text(value.toInt().toString(), Modifier.width(38.dp),
                    style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
            }
        }
    }
}
