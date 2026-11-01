/*
 * YunX Desktop - AGPL-3.0.
 * 列表缩略图：上游把「地址 + 请求头」放在 ShareFile.thumbnail 里，这里按需拉取并解码成 ImageBitmap。
 * 带一个小的内存缓存（按 URL），避免列表重组时重复下载；失败静默回退到默认图标。
 */
package com.yunx.desktop.ui

import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.toComposeImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.dp
import com.yunx.app.data.network.model.FileThumbnail
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

private val cache = object : LinkedHashMap<String, ImageBitmap>(64, 0.75f, true) {
    override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, ImageBitmap>?) = size > 64
}

private suspend fun loadThumb(t: FileThumbnail): ImageBitmap? = withContext(Dispatchers.IO) {
    cache[t.url]?.let { return@withContext it }
    runCatching {
        val request = okhttp3.Request.Builder().url(t.url).apply {
            t.headers.forEach { (k, v) -> header(k, v) }
        }.build()
        com.yunx.app.data.network.HttpClients.downloadClient().newCall(request).execute().use { resp ->
            if (!resp.isSuccessful) return@runCatching null
            val bytes = resp.body?.bytes() ?: return@runCatching null
            javax.imageio.ImageIO.read(bytes.inputStream())?.toComposeImageBitmap()
        }
    }.getOrNull()?.also { cache[t.url] = it }
}

/** 文件行左侧：有缩略图就显示图，否则回退到文件夹/文件图标 */
@Composable
fun FileLeadingIcon(thumbnail: FileThumbnail?, isDir: Boolean, size: androidx.compose.ui.unit.Dp = 34.dp) {
    var bmp by remember(thumbnail?.url) { mutableStateOf(cache[thumbnail?.url ?: ""]) }
    LaunchedEffect(thumbnail?.url) {
        if (thumbnail != null && !isDir && bmp == null) bmp = loadThumb(thumbnail)
    }
    Box(Modifier.size(size), contentAlignment = Alignment.Center) {
        val image = bmp
        if (image != null) {
            Image(
                bitmap = image,
                contentDescription = null,
                contentScale = ContentScale.Crop,
                modifier = Modifier.size(size).clip(RoundedCornerShape(8.dp)),
            )
        } else {
            Text(if (isDir) "📁" else "📄")
        }
    }
}
