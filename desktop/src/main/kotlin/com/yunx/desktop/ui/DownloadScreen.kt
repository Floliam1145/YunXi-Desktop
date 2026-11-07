package com.yunx.desktop.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.yunx.app.data.db.DownloadTaskEntity
import com.yunx.desktop.AppServices
import com.yunx.desktop.app.formatSize
import com.yunx.desktop.app.formatSpeedText
import java.awt.Desktop
import java.io.File
import kotlinx.coroutines.launch
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.heightIn
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.toComposeImageBitmap
import androidx.compose.ui.layout.ContentScale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

@Composable
fun DownloadScreen(services: AppServices, snackbar: SnackbarHostState) {
    val tasks by services.taskDao.observeAll().collectAsState(initial = emptyList())
    val stats by services.downloadManager.stats.collectAsState()
    val scope = rememberCoroutineScope()
    Column(Modifier.fillMaxSize().padding(16.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("共 " + tasks.size + " 个任务", style = MaterialTheme.typography.bodyMedium)
            Spacer(Modifier.weight(1f))
            // 与托盘菜单共用同一套服务层方法
            OutlinedButton(onClick = {
                scope.launch {
                    val n = services.pauseAllDownloads()
                    snackbar.showSnackbar(if (n == 0) "没有正在进行的下载" else "已暂停 " + n + " 个任务")
                }
            }) { Text("全部暂停") }
            Spacer(Modifier.width(8.dp))
            OutlinedButton(onClick = {
                scope.launch {
                    val n = services.resumeAllDownloads()
                    snackbar.showSnackbar(if (n == 0) "没有已暂停的任务" else "已继续 " + n + " 个任务")
                }
            }) { Text("全部恢复") }
        }
        Spacer(Modifier.height(12.dp))
        if (tasks.isEmpty()) {
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                Text("暂无下载任务", color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        } else {
            val ongoing = tasks.filter { it.status != DownloadTaskEntity.STATUS_COMPLETED }
            val completed = tasks.filter { it.status == DownloadTaskEntity.STATUS_COMPLETED }
            LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (ongoing.isNotEmpty()) {
                    item(key = "header-ongoing") { SectionHeader("进行中 · " + ongoing.size) }
                    items(ongoing, key = { it.id }) { t ->
                        DownloadTaskRow(services, t, stats[t.id]?.speed, snackbar)
                    }
                }
                if (completed.isNotEmpty()) {
                    item(key = "header-completed") { SectionHeader("已完成 · " + completed.size) }
                    items(completed, key = { it.id }) { t ->
                        DownloadTaskRow(services, t, stats[t.id]?.speed, snackbar)
                    }
                }
            }
        }
    }
}

@Composable
private fun DownloadTaskRow(
    services: AppServices,
    t: DownloadTaskEntity,
    speedBps: Long?,
    snackbar: SnackbarHostState,
) {
    val scope = rememberCoroutineScope()
    var preview by remember { mutableStateOf<File?>(null) }
    val active = t.status == DownloadTaskEntity.STATUS_DOWNLOADING || t.status == DownloadTaskEntity.STATUS_PENDING
    val fraction = if (t.totalSize > 0) (t.downloadedSize.toFloat() / t.totalSize).coerceIn(0f, 1f) else 0f
    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = YunxTokens.CardShape,
        elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
    ) {
        Column(
            Modifier
                .fillMaxWidth()
                .heightIn(min = YunxTokens.ListRowMinHeight)
                .padding(YunxTokens.CardPadding)
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text(t.fileName, maxLines = 1, style = MaterialTheme.typography.bodyLarge)
                    Spacer(Modifier.height(2.dp))
                    Text(statusText(t, speedBps), style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 2)
                }
                if (t.status != DownloadTaskEntity.STATUS_COMPLETED) {
                    when (t.status) {
                        DownloadTaskEntity.STATUS_DOWNLOADING, DownloadTaskEntity.STATUS_PENDING ->
                            TextButton(onClick = { services.downloadManager.pause(t.id) }) { Text("暂停") }
                        // 外部引擎（Gopeed）接管的任务不能"继续"：那会让内置引擎再下一遍。
                        // 但目标目录提交时就定了，给一个「打开目录」直接开下载文件夹。
                        DownloadTaskEntity.STATUS_EXTERNAL ->
                            TextButton(onClick = { openDownloadFolder(t.savePath, services.effectiveDownloadDir()) }) { Text("打开目录") }
                        else ->
                            TextButton(onClick = { services.downloadManager.start(t.id) }) { Text("继续") }
                    }
                    Spacer(Modifier.width(6.dp))
                    TextButton(onClick = { scope.launch { services.downloadManager.remove(t.id, deleteLocal = false) } }) { Text("删除") }
                }
            }
            if (t.status == DownloadTaskEntity.STATUS_COMPLETED) {
                Spacer(Modifier.height(6.dp))
                Row(
                    Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.End,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (isPreviewableImage(t.savePath)) {
                        OutlinedButton(onClick = { preview = File(t.savePath) }) { Text("预览") }
                        Spacer(Modifier.width(6.dp))
                    }
                    Button(onClick = {
                        runCatching { Desktop.getDesktop().open(File(t.savePath).parentFile ?: File(t.savePath)) }
                    }) { Text("打开目录") }
                    Spacer(Modifier.width(6.dp))
                    TextButton(onClick = { scope.launch { services.downloadManager.remove(t.id, deleteLocal = false) } }) { Text("删除") }
                }
            }
            if (active) {
                Spacer(Modifier.height(8.dp))
                LinearProgressIndicator(
                    progress = { fraction },
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            preview?.let { file -> ImagePreviewDialog(file) { preview = null } }
            if (t.status == DownloadTaskEntity.STATUS_FAILED && t.errorMsg.isNotBlank()) {
                Spacer(Modifier.height(4.dp))
                Text(t.errorMsg, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error, maxLines = 3)
            }
        }
    }
}

private fun statusText(t: DownloadTaskEntity, speedBps: Long?): String = when (t.status) {
    DownloadTaskEntity.STATUS_DOWNLOADING -> {
        val sp = speedBps ?: 0L
        val progress = if (t.totalSize > 0)
            "下载中 " + formatSize(t.downloadedSize) + " / " + formatSize(t.totalSize)
        else "下载中 " + formatSize(t.downloadedSize)
        progress + (if (sp > 0) "（" + formatSpeedText(sp) + "）" else "")
    }
    DownloadTaskEntity.STATUS_PENDING -> "等待中"
    DownloadTaskEntity.STATUS_PAUSED -> "已暂停（" + formatSize(t.downloadedSize) + "）"
    DownloadTaskEntity.STATUS_COMPLETED -> "已完成 → " + t.savePath
    DownloadTaskEntity.STATUS_FAILED -> "失败"
    DownloadTaskEntity.STATUS_EXTERNAL -> "已交给 Gopeed"
    else -> "未知"
}

/**
 * 「打开目录」：外部引擎任务的 savePath 是「下载目录 + 分隔符」，完成任务的 savePath 是文件路径。
 * 目录还没建出来（引擎刚接手）时退回设置的下载目录，避免开到盘根。
 */
private fun openDownloadFolder(savePath: String, fallback: File) {
    val dirHint = savePath.endsWith("/") || savePath.endsWith("\\")
    val f = File(savePath)
    val target: File = when {
        savePath.isBlank() -> fallback
        f.isDirectory -> f
        dirHint -> fallback
        else -> f.parentFile?.takeIf { it.isDirectory } ?: fallback
    }
    runCatching { Desktop.getDesktop().open(target) }
}

/** 能就地预览的图片类型（视频/文档交给系统默认程序） */
fun isPreviewableImage(path: String): Boolean {
    if (path.isBlank()) return false
    val ext = path.substringAfterLast('.', "").lowercase()
    return ext in setOf("png", "jpg", "jpeg", "gif", "bmp", "webp")
}

/** 图片预览对话框：按窗口大小等比缩放显示（ImageIO 解码，不引入第三方库） */
@Composable
fun ImagePreviewDialog(file: File, onDismiss: () -> Unit) {
    var bitmap by remember(file) { mutableStateOf<ImageBitmap?>(null) }
    var failed by remember(file) { mutableStateOf<String?>(null) }
    LaunchedEffect(file) {
        val img = withContext(Dispatchers.IO) {
            runCatching {
                val buffered = javax.imageio.ImageIO.read(file)
                    ?: error("无法解码该图片格式")
                buffered.toComposeImageBitmap()
            }.getOrElse { e ->
                failed = e.message ?: "解码失败"
                null
            }
        }
        bitmap = img
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(file.name, maxLines = 1) },
        text = {
            Column(Modifier.heightIn(max = 520.dp)) {
                val bmp = bitmap
                if (bmp != null) {
                    Image(
                        bitmap = bmp,
                        contentDescription = file.name,
                        modifier = Modifier.fillMaxWidth().aspectRatio(bmp.width.toFloat() / bmp.height, matchHeightConstraintsFirst = true),
                        contentScale = ContentScale.Fit,
                    )
                } else {
                    Text(failed ?: "加载中…", style = MaterialTheme.typography.bodySmall)
                }
                Spacer(Modifier.height(8.dp))
                Text(formatSize(file.length()), style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("关闭") } },
        dismissButton = {
            TextButton(onClick = {
                runCatching { Desktop.getDesktop().open(file) }
            }) { Text("用系统程序打开") }
        },
    )
}
