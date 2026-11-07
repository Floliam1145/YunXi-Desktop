package com.yunx.desktop

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.MediumTopAppBar
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.lightColorScheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.painter.BitmapPainter
import androidx.compose.ui.graphics.toComposeImageBitmap
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Window
import androidx.compose.ui.window.application
import androidx.compose.ui.window.rememberWindowState
import com.yunx.app.data.db.DownloadTaskEntity
import com.yunx.desktop.app.TrayController
import com.yunx.desktop.ui.AboutScreen
import com.yunx.desktop.ui.CloudScreen
import com.yunx.desktop.ui.DownloadScreen
import com.yunx.desktop.ui.ResolveScreen
import com.yunx.desktop.ui.SettingsScreen
import com.yunx.desktop.ui.WindowTitleBar
import com.yunx.desktop.ui.YunxIcons
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.layout.Box
import androidx.compose.ui.unit.sp
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsHoveredAsState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.draw.clip
import androidx.compose.foundation.layout.heightIn

fun main() = application {
    val services = remember { AppServices() }
    // 装配诊断日志（按设置决定是否落盘）：上游各处的 DiagnosticLog 调用从此有去处
    remember { com.yunx.app.util.DiagnosticLog.install() }
    val windowState = rememberWindowState(size = initialWindowSize(services.settings))
    var tray by remember { mutableStateOf<TrayController?>(null) }
    var exitRequested by remember { mutableStateOf(false) }
    // onCloseRequest 在 WindowScope 之外求值，拿不到 window；由内容作用域捕获一次
    var windowRef by remember { mutableStateOf<java.awt.Window?>(null) }
    val uiScope = rememberCoroutineScope()
    // 选过 Gopeed 引擎的话，启动就在后台把它准备好（没装则自动下载、没跑则拉起），
    // 之后用户点下载直接提交，不必再进设置点「一键准备」
    androidx.compose.runtime.LaunchedEffect(Unit) { services.warmUpGopeedEngine(uiScope) }
    // 把当前窗口尺寸同步给设置页（「记住当前」用它落盘）
    androidx.compose.runtime.LaunchedEffect(windowState.size) {
        services.currentWindowWidth.value = windowState.size.width.value.toInt()
        services.currentWindowHeight.value = windowState.size.height.value.toInt()
    }
    // 贴边自动收起（QQ 风格）：窗口停靠左/右边缘后，鼠标离开即滑出屏幕只留窄条，靠近再滑回
    androidx.compose.runtime.LaunchedEffect(windowRef) {
        windowRef?.let { w ->
            val guard = com.yunx.desktop.app.EdgeAutoHide(w) { services.settings.edgeAutoHide }
            guard.start()
            // 夹紧 + 吸附：传 guard 以便收起态（窗口在屏幕外）直接跳过
            com.yunx.desktop.app.WindowSnap(w, guard).start()
        }
    }

    // 关闭：收进托盘（closeToTray 生效）或退出；onCloseRequest 与自绘标题栏的关闭按钮共用这段逻辑
    val closeWindow: () -> Unit = {
        // 收掉本应用拉起的 Gopeed 引擎：留着会变成孤儿进程占住 bolt 存储锁，下次启动又起不来
        runCatching { services.gopeedProvisioner.stop() }
        // 记住窗口尺寸，下次启动沿用
        services.settings.windowWidth = windowState.size.width.value.toInt()
        services.settings.windowHeight = windowState.size.height.value.toInt()
        // 记住用户手动调过的尺寸：下次启动原样还原
        services.settings.windowAspect = "custom"
        val t = tray
        if (!exitRequested && services.settings.closeToTray && t != null) {
            // 收进托盘：下载继续在后台跑，双击托盘图标唤回窗口（右键菜单可退出）
            windowRef?.isVisible = false
            if (!services.settings.trayHintShown) {
                t.notify("云析已收进托盘", "下载会继续在后台进行。双击托盘图标重新打开窗口，右键菜单可暂停/退出。")
                services.settings.trayHintShown = true
            }
        } else {
            tray?.dispose()
            exitApplication()
        }
    }

    Window(
        onCloseRequest = closeWindow,
        undecorated = true,
        title = "云析",
        icon = remember { loadAppIcon()?.let { BitmapPainter(it) } },
        state = windowState,
    ) {
        windowRef = window   // 捕获窗口引用供关闭处理使用

        // ---- 系统托盘：关闭到托盘 + 右键菜单（暂停/继续全部、退出） ----
        LaunchedEffect(Unit) {
            val t = TrayController(
                onShow = { javax.swing.SwingUtilities.invokeLater { window.isVisible = true; window.toFront() } },
                onPauseAll = {
                    uiScope.launch {
                        val n = services.pauseAllDownloads()
                        tray?.notify("暂停全部下载", if (n == 0) "没有正在进行的下载任务" else "已暂停 " + n + " 个任务")
                    }
                },
                onResumeAll = {
                    uiScope.launch {
                        val n = services.resumeAllDownloads()
                        tray?.notify("继续全部下载", if (n == 0) "没有已暂停的任务" else "已继续 " + n + " 个任务")
                    }
                },
                onExit = { exitRequested = true },
            )
            t.install()
            tray = t
            // 后台组件的 Windows 通知出口（Gopeed 任务同步的「下载完成」走这里；托盘不可用时保持 null）
            services.notifier = { title, body -> t.notify(title, body) }
        }
        LaunchedEffect(exitRequested) {
            if (exitRequested) { tray?.dispose(); exitApplication() }
        }

        // ---- 下载完成 → 托盘气泡通知 ----
        // 外部引擎（Gopeed）任务的完成通知由 GopeedTaskSync 发（它才知道是引擎完成而非本机完成），
        // 这里跳过 prev == STATUS_EXTERNAL，避免同一个任务弹两次气泡。
        val tasks by services.taskDao.observeAll().collectAsState(initial = emptyList())
        val seenStatus = remember { mutableMapOf<Long, Int>() }
        LaunchedEffect(tasks) {
            tasks.forEach { task ->
                val prev = seenStatus[task.id]
                if (prev != null && prev != DownloadTaskEntity.STATUS_COMPLETED &&
                    prev != DownloadTaskEntity.STATUS_EXTERNAL &&
                    task.status == DownloadTaskEntity.STATUS_COMPLETED
                ) {
                    tray?.notify("下载完成", task.fileName)
                }
                seenStatus[task.id] = task.status
            }
        }

        AppRoot(
            services = services,
            window = window,
            windowState = windowState,
            onCloseWindow = closeWindow,
            // 确认框出现时把窗口提到最前并临时置顶：此时用户正在浏览器里登录，看不到 App
            onConfirmVisible = { visible ->
                runCatching {
                    window.isAlwaysOnTop = visible
                    if (visible) window.toFront()
                }
            },
        )
    }
}

/** 窗口/任务栏图标：原项目 YunX 的 launcher 图标（AGPL-3.0，随包分发）。internal：自绘标题栏也用它。 */
internal fun loadAppIcon(): ImageBitmap? {
    val stream = AppServices::class.java.getResourceAsStream("/yunx_icon.png") ?: return null
    return runCatching {
        org.jetbrains.skia.Image.makeFromEncoded(stream.use { it.readBytes() }).toComposeImageBitmap()
    }.getOrNull()
}

/** 记忆的窗口尺寸；若超过当前屏幕可用尺寸（如高 DPI 小屏、或分辨率被改小）则按屏幕收敛，避免窗口超出屏幕。 */
/**
 * 窗口形状：高度占满可用区域，宽度按选定比例反推。
 *   phone195 —— 9:19.5，最"像手机"，但在这块屏上只有约 367dp 宽；
 *   phone16  —— 9:16（默认），竖屏手机观感同时够宽，约 447dp；
 *   wide     —— 实用宽屏 520dp，比例不再是手机。
 */
@Composable
private fun initialWindowSize(settings: SettingsStore): DpSize {
    // ★ 实测：该平台上 WindowState.size 与物理像素 1:1（不随 density 缩放），所以这里直接按像素算
    val screen = java.awt.Toolkit.getDefaultToolkit().screenSize
    val maxWidth = (screen.width * 0.94f).toInt()
    val maxHeight = (screen.height * 0.92f).toInt()
    // 用户手动调过尺寸（或点过"用当前尺寸"）时严格沿用，不再按比例重算
    val mode = settings.windowAspect
    if (mode == "custom") {
        val sw = settings.windowWidth
        val sh = settings.windowHeight
        if (sw >= 240 && sh >= 320) {
            return DpSize(sw.coerceAtMost(maxWidth).dp, sh.coerceAtMost(maxHeight).dp)
        }
    }
    val height = maxHeight
    val width = when (mode) {
        "phone195" -> (height / (19.5f / 9f)).toInt()
        "wide" -> 520
        else -> (height / (16f / 9f)).toInt()
    }.coerceIn(300, maxWidth)
    return DpSize(width.dp, height.dp)
}

/** 与手机版 MainTab 一致：4 个 Tab（解析 / 账号 / 下载 / 设置），「关于」是覆盖页而不是 Tab */
private enum class Tab(val icon: androidx.compose.ui.graphics.vector.ImageVector, val label: String) {
    RESOLVE(YunxIcons.Link, "解析"),
    CLOUD(YunxIcons.Cloud, "账号"),
    DOWNLOAD(YunxIcons.Download, "下载"),
    SETTINGS(YunxIcons.Settings, "设置"),
}


@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AppRoot(
    services: AppServices,
    window: java.awt.Window,
    windowState: androidx.compose.ui.window.WindowState,
    onCloseWindow: () -> Unit,
    onConfirmVisible: (Boolean) -> Unit = {},
) {
    LaunchedEffect(Unit) {
        services.taskDao.markInterruptedAsPaused()
    }
    // 启动后静默检查更新：只在发现更新的正式版本、且用户没忽略过该版本时才打扰（移植自上游更新检测）
    var updateInfo by remember { mutableStateOf<com.yunx.desktop.app.ReleaseInfo?>(null) }
    LaunchedEffect(Unit) {
        val r = withContext(Dispatchers.IO) {
            com.yunx.desktop.app.UpdateChecker.fetchLatest(includePrerelease = services.settings.acceptPrerelease)
        }
        if (r is com.yunx.desktop.app.UpdateResult.Success &&
            com.yunx.desktop.app.UpdateChecker.compareVersions(r.release.tagName, com.yunx.desktop.ui.APP_VERSION) > 0 &&
            r.release.tagName != services.settings.skippedVersion
        ) updateInfo = r.release
    }
    updateInfo?.let { rel ->
        com.yunx.desktop.ui.UpdateAvailableDialog(
            release = rel,
            currentVersion = com.yunx.desktop.ui.APP_VERSION,
            onOpen = { url -> runCatching { java.awt.Desktop.getDesktop().browse(java.net.URI(url)) } },
            onSkip = { tag -> services.settings.skippedVersion = tag; updateInfo = null },
            onDismiss = { updateInfo = null },
            mirrorPrefix = services.settings.githubMirror,
        )
    }
    val snackbar = remember { SnackbarHostState() }
    // 「关于」与手机版一样是覆盖页：从设置页进入，顶栏出现返回按钮
    var showAbout by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    var tab by remember {
        mutableStateOf(Tab.entries[services.settings.lastTab.coerceIn(0, Tab.entries.size - 1)])
    }
    LaunchedEffect(tab) { services.settings.lastTab = tab.ordinal }
    val dark = when (services.settings.theme) {
        "light" -> false
        "dark" -> true
        else -> isSystemInDarkTheme()
    }
    MaterialTheme(
        colorScheme = com.yunx.desktop.ui.yunxScheme(
            dark = dark,
            accentArgb = services.settings.accentArgb,
            baseArgb = services.settings.baseArgb,
        ),
    ) {
        // 与手机版一致：可折叠大标题顶栏 + 底部导航栏（标题随当前页变化）
        // CMP 的 MediumTopAppBar 折叠动画在桌面端不生效，这里自己按滚动方向折叠，行为可控
        var collapsed by remember { mutableStateOf(false) }
        val scrollConnection = remember {
            object : androidx.compose.ui.input.nestedscroll.NestedScrollConnection {
                override fun onPreScroll(
                    available: androidx.compose.ui.geometry.Offset,
                    source: androidx.compose.ui.input.nestedscroll.NestedScrollSource,
                ): androidx.compose.ui.geometry.Offset {
                    if (available.y < -3f) collapsed = true
                    if (available.y > 3f) collapsed = false
                    return androidx.compose.ui.geometry.Offset.Zero
                }
            }
        }
        Column(Modifier.fillMaxSize()) {
            WindowTitleBar(window = window, windowState = windowState, onClose = onCloseWindow)
            Box(Modifier.weight(1f)) {
        Scaffold(
            modifier = Modifier.nestedScroll(scrollConnection),
            snackbarHost = { SnackbarHost(snackbar) },
            topBar = {
                FlexibleTitleBar(
                    title = if (showAbout) "关于" else tab.label,
                    collapsed = collapsed,
                    onBack = if (showAbout) ({ showAbout = false }) else null,
                    actions = {
                        // 账号页：搜索 / 排序（与手机版把这两个动作放顶栏一致）
                        if (!showAbout && tab == Tab.CLOUD && services.cloud.platform != null) {
                            val cloud = services.cloud
                            androidx.compose.material3.IconButton(onClick = { cloud.searchOpen = !cloud.searchOpen }) {
                                androidx.compose.material3.Icon(
                                    YunxIcons.Search, contentDescription = "搜索",
                                    modifier = Modifier.size(20.dp),
                                )
                            }
                            androidx.compose.material3.TextButton(onClick = { cloud.cycleSort() }) {
                                Text(
                                    text = when (cloud.sortKey) {
                                        1 -> if (cloud.sortDesc) "大小 ↓" else "大小 ↑"
                                        2 -> if (cloud.sortDesc) "时间 ↓" else "时间 ↑"
                                        else -> "名称"
                                    },
                                    style = MaterialTheme.typography.labelMedium,
                                )
                            }
                        }
                    },
                )
            },
            bottomBar = { YunxNavBar(current = tab, onSelect = { tab = it }) },
        ) { innerPadding ->
            Surface(
                Modifier
                    .fillMaxSize()
                    .padding(innerPadding)
            ) {
                    // 页面切换动画：按导航方向左右滑入 + 淡入淡出
                    AnimatedContent(
                        targetState = tab,
                        transitionSpec = {
                            val forward = targetState.ordinal > initialState.ordinal
                            val dir = if (forward) 1 else -1
                            val enter = slideInHorizontally(tween(260)) { w -> dir * w / 8 } + fadeIn(tween(220))
                            val exit = slideOutHorizontally(tween(260)) { w -> -dir * w / 10 } + fadeOut(tween(160))
                            // 各页高度不同：尺寸立即切换，避免容器高度跟着弹簧动画弹一下
                            androidx.compose.animation.ContentTransform(
                                enter,
                                exit,
                                0f,
                                androidx.compose.animation.SizeTransform(
                                    clip = false,
                                    sizeAnimationSpec = { _, _ -> androidx.compose.animation.core.tween(0) },
                                ),
                            )
                        },
                        label = "tab-content",
                    ) { current ->
                        when (current) {
                            Tab.RESOLVE -> ResolveScreen(services, snackbar, scope)
                            Tab.DOWNLOAD -> DownloadScreen(services, snackbar)
                            Tab.CLOUD -> CloudScreen(services, snackbar)
                            Tab.SETTINGS -> if (showAbout) {
                                AboutScreen(services, snackbar)
                            } else {
                                SettingsScreen(services, snackbar, onOpenAbout = { showAbout = true })
                            }
                        }
                    }
            }
                }
            }
        }
        // 网页登录识别到登录态后，先由用户决定：保存并关闭 / 继续登录
        val confirmPending = services.loginConfirm.pending.value
        val confirmDecision = services.loginConfirm.decision.value
        val confirmVisible = confirmPending != null && confirmDecision == null
        LaunchedEffect(confirmVisible) { onConfirmVisible(confirmVisible) }
        if (confirmVisible) {
            AlertDialog(
                onDismissRequest = { /* 必须二选一 */ },
                title = { Text("已识别到登录态") },
                text = {
                    Text(
                        confirmPending!!.title + "：检测到已登录。要保存并关闭登录窗口吗？\n" +
                            "选择「继续登录」则不保存，浏览器窗口保持打开。"
                    )
                },
                confirmButton = { Button(onClick = { services.loginConfirm.answer(true) }) { Text("保存并关闭") } },
                dismissButton = { TextButton(onClick = { services.loginConfirm.answer(false) }) { Text("继续登录") } },
            )
        }
    }
}

/**
 * 手机版 `MediumFlexibleTopAppBar` 的桌面替代：大标题，滚动时高度与字号一起收起到普通标题栏，
 * 全程带动画。CMP 自带的折叠顶栏在桌面端不播动画，所以这里自己按折叠状态插值。
 */
@Composable
private fun FlexibleTitleBar(
    title: String,
    collapsed: Boolean,
    onBack: (() -> Unit)? = null,
    actions: @Composable () -> Unit = {},
) {
    // 尺寸取自 M3E 令牌：small 64dp/22sp，medium 112dp/24sp
    val height by animateDpAsState(
        targetValue = if (collapsed) 64.dp else 112.dp,
        animationSpec = androidx.compose.animation.core.spring(
            stiffness = 900f,
            dampingRatio = 0.85f,
        ),
        label = "topBarHeight",
    )
    val size by animateFloatAsState(
        targetValue = if (collapsed) 22f else 24f,
        animationSpec = androidx.compose.animation.core.spring(
            stiffness = 900f,
            dampingRatio = 0.85f,
        ),
        label = "topBarText",
    )
    Surface(color = MaterialTheme.colorScheme.surface, tonalElevation = 0.dp) {
        // 标题与 actions 与页面内容同样限宽 760dp 居中；内边距放在限宽容器内部，
        // 这样宽窗下标题与设置页卡片左边缘严格对齐（窄窗下与改动前一致）
        Box(
            Modifier.fillMaxWidth().height(height),
            contentAlignment = androidx.compose.ui.Alignment.BottomCenter,
        ) {
            Row(
                Modifier.widthIn(max = 760.dp)
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp)
                    .padding(bottom = 8.dp),
                verticalAlignment = androidx.compose.ui.Alignment.CenterVertically,
            ) {
                if (onBack != null) {
                    androidx.compose.material3.IconButton(onClick = onBack, modifier = Modifier.size(32.dp)) {
                        androidx.compose.material3.Icon(
                            imageVector = YunxIcons.Back,
                            contentDescription = "返回",
                            modifier = Modifier.size(20.dp),
                        )
                    }
                    Spacer(Modifier.width(4.dp))
                }
                Text(
                    text = title,
                    fontWeight = FontWeight.Bold,
                    maxLines = 1,
                    fontSize = size.sp,
                    modifier = Modifier.weight(1f),
                )
                actions()
            }
        }
    }
}

/**
 * 手机版 `ShortNavigationBar` 的桌面替代：64dp 矮栏 + 弹簧展开的胶囊指示器（选中项宽、其余窄），
 * 选中态用 secondaryContainer 铺底并让图标/文字换成 onSecondaryContainer。
 */
@Composable
private fun YunxNavBar(current: Tab, onSelect: (Tab) -> Unit) {
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, tonalElevation = 2.dp) {
        androidx.compose.foundation.layout.Row(
            Modifier.fillMaxWidth().heightIn(min = 80.dp).padding(horizontal = 6.dp),
            verticalAlignment = androidx.compose.ui.Alignment.CenterVertically,
        ) {
            Tab.entries.forEach { entry ->
                val selected = entry == current
                val interaction = remember { MutableInteractionSource() }
                val hovered by interaction.collectIsHoveredAsState()
                val pillWidth by animateDpAsState(
                    targetValue = if (selected) 56.dp else 40.dp,
                    animationSpec = androidx.compose.animation.core.spring(
                        stiffness = 800f,
                        dampingRatio = 0.7f,
                    ),
                    label = "navPill",
                )
                androidx.compose.foundation.layout.Column(
                    modifier = Modifier
                        .weight(1f)
                        // indication = null：去掉 clickable 的整块 hover 亮层，改为淡背景；clip+background 在 clickable 之前才铺满整块可点区
                        .then(
                            if (hovered) Modifier
                                .clip(RoundedCornerShape(16.dp))
                                .background(MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.18f))
                            else Modifier
                        )
                        .clickable(interactionSource = interaction, indication = null) { onSelect(entry) }
                        .padding(vertical = 6.dp),
                    horizontalAlignment = androidx.compose.ui.Alignment.CenterHorizontally,
                ) {
                    androidx.compose.foundation.layout.Box(
                        modifier = Modifier
                            .height(30.dp)
                            .width(pillWidth)
                            .clip(RoundedCornerShape(16.dp))
                            .background(
                                if (selected) MaterialTheme.colorScheme.secondaryContainer
                                else androidx.compose.ui.graphics.Color.Transparent
                            ),
                        contentAlignment = androidx.compose.ui.Alignment.Center,
                    ) {
                        Icon(
                            imageVector = entry.icon,
                            contentDescription = entry.label,
                            tint = if (selected) MaterialTheme.colorScheme.onSecondaryContainer
                                   else MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                    Text(
                        text = entry.label,
                        fontSize = 11.sp,
                        color = if (selected) MaterialTheme.colorScheme.onSurface
                                else MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
    }
}
