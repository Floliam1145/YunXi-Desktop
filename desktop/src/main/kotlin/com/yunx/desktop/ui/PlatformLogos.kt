/*
 * YunX Desktop - AGPL-3.0.
 * 平台图标：直接复用上游 app/src/main/res/drawable/logo_*.png（AGPL-3.0 同一来源）。
 * 从 classpath 解码并缓存，避免每帧重读文件。
 */
package com.yunx.desktop.ui

import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.toComposeImageBitmap
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import java.util.concurrent.ConcurrentHashMap

private val cache = ConcurrentHashMap<String, ImageBitmap?>()

private fun load(key: String): ImageBitmap? = cache.getOrPut(key) {
    runCatching {
        val stream = PlatformLogos::class.java.getResourceAsStream("/logos/logo_" + key + ".png")
            ?: return@runCatching null
        stream.use { javax.imageio.ImageIO.read(it)?.toComposeImageBitmap() }
    }.getOrNull()
}

object PlatformLogos {
    /** 平台标识 → 资源名（与上游 drawable 一致） */
    fun keyOfDrive(platformName: String): String? = when (platformName) {
        "QUARK" -> "quark"
        "UC" -> "uc"
        "BAIDU" -> "baidu"
        "C139" -> "c139"
        "PAN123" -> "123pan"
        "XUNLEI" -> "xunlei"
        "PAN115" -> "pan115"
        "GUANGYA" -> "guangya"
        "LANZOU" -> "lanzou"
        "ILANZOU" -> "ilanzou"
        else -> null
    }

    fun keyOfVideo(displayName: String): String? = when {
        displayName.contains("抖音") -> "douyin"
        displayName.contains("快手") -> "kuaishou"
        displayName.contains("B站") || displayName.contains("哔哩") -> "bilibili"
        displayName.contains("小红书") -> "xhs"
        displayName.contains("微博") -> "weibo"
        displayName.contains("AcFun") -> "acfun"
        displayName.contains("Pixiv") -> "pixiv"
        else -> null
    }
}

/** 渲染平台图标；没有对应资源时不渲染（调用方保留文字） */
@Composable
fun PlatformLogo(key: String?, size: Dp = 32.dp) {
    if (key == null) return
    val bitmap = remember(key) { load(key) } ?: return
    Image(bitmap = bitmap, contentDescription = null, modifier = Modifier.size(size))
}
