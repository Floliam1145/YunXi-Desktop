/*
 * YunX Desktop - AGPL-3.0.
 * 账号页「视频平台」分区：8 个平台全列出，卡片样式与网盘分区一致。
 * 登录态来自 VideoAccountRepository（与解析器共用同一实例），昵称由平台解析器校验得到。
 * 网页登录复用 BrowserLogin；Pixiv 风控不允许内置网页登录，只给「手动填 Cookie」。
 */
package com.yunx.desktop.ui

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.border
import androidx.compose.foundation.hoverable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsHoveredAsState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.yunx.app.data.network.video.VideoParsers
import com.yunx.app.data.network.video.VideoPlatform
import com.yunx.app.data.repository.VideoAccountRepository
import com.yunx.desktop.AppServices
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** 单个视频平台的登录态（分区内缓存） */
private sealed interface VideoLoginState {
    /** 无需登录：匿名即可解析 */
    data object Anonymous : VideoLoginState

    /** 读 Cookie / 校验昵称 / 存取进行中 */
    data object Checking : VideoLoginState
    data object LoggedOut : VideoLoginState

    /** nickname 为 null 或空 = 校验拿不到昵称，只显示「已登录」 */
    data class LoggedIn(val nickname: String?) : VideoLoginState

    /** 存了 Cookie 但校验判定失效：仍然算「已存凭证」（可退出/重登），但不能显示「已登录」 */
    data object Expired : VideoLoginState
}

/** 单平台校验的最长等待；超时按「无法校验」处理，不把卡片挂在「校验中…」 */
private const val VALIDATE_TIMEOUT_MS = 8_000L

/** 读一次该平台登录态：先乐观显示「已登录」，再后台校验昵称（各平台并发调用，互不等待） */
private suspend fun refreshVideoState(
    repo: VideoAccountRepository,
    platform: VideoPlatform,
    publish: (VideoLoginState) -> Unit,
) {
    // states 是 Compose 状态表，写入统一回主线程
    suspend fun emit(state: VideoLoginState) = withContext(Dispatchers.Main) { publish(state) }

    if (!platform.needsLogin) {
        emit(VideoLoginState.Anonymous)
        return
    }
    val cookie = runCatching { repo.activeCookie(platform) }.getOrDefault("")
    if (cookie.isBlank()) {
        emit(VideoLoginState.LoggedOut)
        return
    }
    // 有 Cookie 就先算已登录，昵称等校验回来再补，避免整页先停在「校验中…」
    emit(VideoLoginState.LoggedIn(null))
    // 没有解析器 → 无从校验，只能认为已存凭证
    val parser = VideoParsers.of(platform) ?: return
    // 超时 / 抛异常（网络 / 接口失败）≠ 凭证失效：都按「无法校验」处理，保持「已登录」无昵称
    val checked: Result<String?>? = withTimeoutOrNull(VALIDATE_TIMEOUT_MS) {
        runCatching { parser.validateCookie(cookie) }
    }
    emit(
        when {
            checked == null -> VideoLoginState.LoggedIn(null)
            checked.isFailure -> VideoLoginState.LoggedIn(null)
            checked.getOrNull() != null -> VideoLoginState.LoggedIn(checked.getOrNull())
            // 校验明确返回 null = 该 Cookie 已失效，不再谎报「已登录」
            else -> VideoLoginState.Expired
        }
    )
}

/**
 * 「视频平台」分区：直接放进账号页的滚动 Column 里（一次发出标题 + 8 张卡片）。
 */
@Composable
fun VideoAccountsSection(services: AppServices, snackbar: SnackbarHostState) {
    val repo = services.videoAccounts
    val scope = rememberCoroutineScope()
    val states = remember { mutableStateMapOf<VideoPlatform, VideoLoginState>() }
    var manualFor by remember { mutableStateOf<VideoPlatform?>(null) }

    LaunchedEffect(Unit) {
        // 8 个平台并发校验：总耗时≈最慢的一个；未登录的平台不发网络请求
        coroutineScope {
            VideoPlatform.entries.forEach { p ->
                launch { refreshVideoState(repo, p) { states[p] = it } }
            }
        }
    }

    SectionHeader("视频平台")
    VideoPlatform.entries.forEach { p ->
        VideoPlatformCard(
            platform = p,
            state = states[p],
            onWebLogin = {
                BrowserLogin(
                    windowTitle = p.displayName + "登录",
                    url = p.loginUrl,
                    storageKey = null,
                    isValidCredential = { it.isNotBlank() },
                    onCredential = { credential ->
                        scope.launch {
                            states[p] = VideoLoginState.Checking
                            repo.save(p, credential)
                            snackbar.showSnackbar(p.displayName + " 登录态已保存")
                            refreshVideoState(repo, p) { states[p] = it }
                        }
                    },
                    onStatus = { m -> scope.launch { snackbar.showSnackbar(m) } },
                    onError = { m -> scope.launch { snackbar.showSnackbar(m) } },
                    confirm = services.loginConfirm,
                ).show()
            },
            onManualCookie = { manualFor = p },
            onLogout = {
                scope.launch {
                    states[p] = VideoLoginState.Checking
                    repo.removeAll(p)
                    snackbar.showSnackbar(p.displayName + " 已退出登录")
                    refreshVideoState(repo, p) { states[p] = it }
                }
            },
        )
    }

    manualFor?.let { p ->
        ManualCookieDialog(
            platform = p,
            onDismiss = { manualFor = null },
            onSave = { text ->
                manualFor = null
                scope.launch {
                    states[p] = VideoLoginState.Checking
                    val saved = repo.save(p, text)
                    if (saved == null) {
                        snackbar.showSnackbar("Cookie 为空，未保存")
                    } else {
                        val nickname = runCatching { VideoParsers.of(p)?.validateCookie(saved) }.getOrNull()
                        snackbar.showSnackbar(
                            if (nickname.isNullOrBlank()) p.displayName + " Cookie 未生效"
                            else p.displayName + " 已保存：" + nickname
                        )
                    }
                    refreshVideoState(repo, p) { states[p] = it }
                }
            },
        )
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun VideoPlatformCard(
    platform: VideoPlatform,
    state: VideoLoginState?,
    onWebLogin: () -> Unit,
    onManualCookie: () -> Unit,
    onLogout: () -> Unit,
) {
    val busy = state == null || state is VideoLoginState.Checking
    val loggedIn = state is VideoLoginState.LoggedIn
    // 失效态也算「已存凭证」：可退出、可重新登录，只是不给「已登录」文案
    val hasCredential = loggedIn || state is VideoLoginState.Expired
    var menuOpen by remember { mutableStateOf(false) }
    val interaction = remember { MutableInteractionSource() }
    val hovered by interaction.collectIsHoveredAsState()
    Card(
        Modifier.fillMaxWidth()
            .then(
                if (hovered) Modifier.border(1.dp, MaterialTheme.colorScheme.outlineVariant, YunxTokens.CardShape)
                else Modifier
            )
            .hoverable(interaction),
        shape = YunxTokens.CardShape,
        elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
    ) {
        Column(Modifier.padding(YunxTokens.CardPadding)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                PlatformLogo(PlatformLogos.keyOfVideo(platform.displayName), size = 30.dp)
                Spacer(Modifier.width(10.dp))
                Column(Modifier.weight(1f)) {
                    Text(platform.displayName, style = MaterialTheme.typography.titleMedium)
                    Spacer(Modifier.height(2.dp))
                    Text(
                        videoSubtitle(platform, state),
                        style = MaterialTheme.typography.bodySmall,
                        color = if (loggedIn) MaterialTheme.colorScheme.primary
                                else MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                // 免登录平台没有可做的操作，不摆「…」按钮
                if (platform.needsLogin) {
                    Box {
                        IconButton(onClick = { menuOpen = true }, enabled = !busy) {
                            Icon(YunxIcons.More, contentDescription = "更多")
                        }
                        DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
                            // 只有「有网页登录页」的平台才给网页登录；Pixiv 风控必然失败，不给入口。
                            // 已登录隐藏；未登录 / 失效（需重新登录）都显示
                            if (!loggedIn && platform.loginUrl.isNotBlank()) {
                                DropdownMenuItem(
                                    text = { Text("网页登录") },
                                    enabled = !busy,
                                    onClick = { menuOpen = false; onWebLogin() },
                                )
                            }
                            DropdownMenuItem(
                                text = { Text("手动填 Cookie") },
                                enabled = !busy,
                                onClick = { menuOpen = false; onManualCookie() },
                            )
                            if (hasCredential) {
                                DropdownMenuItem(
                                    text = { Text("退出") },
                                    enabled = !busy,
                                    onClick = { menuOpen = false; onLogout() },
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

private fun videoSubtitle(platform: VideoPlatform, state: VideoLoginState?): String = when {
    !platform.needsLogin -> "无需登录，可直接解析"
    state == null || state is VideoLoginState.Checking -> "校验中…"
    state is VideoLoginState.Expired -> "Cookie 已失效，请重新登录"
    state is VideoLoginState.LoggedIn ->
        if (state.nickname.isNullOrBlank()) "已登录" else "已登录：" + state.nickname
    else -> "未登录"
}

@Composable
private fun ManualCookieDialog(
    platform: VideoPlatform,
    onDismiss: () -> Unit,
    onSave: (String) -> Unit,
) {
    var text by remember(platform) { mutableStateOf("") }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("手动填 Cookie · " + platform.displayName) },
        text = {
            Column {
                Text(
                    "从浏览器开发者工具复制该平台的 Cookie",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                if (platform.loginBenefit.isNotBlank()) {
                    Spacer(Modifier.height(6.dp))
                    Text(
                        platform.loginBenefit,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Spacer(Modifier.height(10.dp))
                OutlinedTextField(
                    value = text,
                    onValueChange = { text = it },
                    modifier = Modifier.fillMaxWidth(),
                    minLines = 3,
                    label = { Text("Cookie") },
                    placeholder = { Text("从浏览器开发者工具复制该平台的 Cookie") },
                )
            }
        },
        confirmButton = {
            TextButton(onClick = { onSave(text) }, enabled = text.isNotBlank()) { Text("保存") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("取消") } },
    )
}
