/*
 * YunX Desktop - AGPL-3.0.
 * 上游的 HeadlessWebView 依赖 Android WebView（1x1 挂载 + JS 注入）来拿需要执行 JS 才能得到的直链。
 * 桌面端没有 WebView，这里保留**完全相同的签名**：
 *   1) 现阶段返回 null 并记诊断日志——调用方（抖音解析等）按「拿不到直链」降级提示，不会崩也不会假装成功；
 *   2) 后续阶段改为本机浏览器 + CDP（网页登录已在用同一套能力）。
 */
package com.yunx.app.data.network.video

import com.yunx.app.util.DiagnosticLog

object HeadlessWebView {

    /** 桌面版无需装配（保留签名以便上游代码零改动编译） */
    fun install() = Unit

    suspend fun loadAndExtract(
        url: String,
        userAgent: String,
        readyCheckJs: String,
        extractJs: String,
        timeoutMs: Long = 25_000L,
        pollIntervalMs: Long = 350L,
        extraDocumentStartJs: List<String> = emptyList(),
    ): String? {
        DiagnosticLog.log(
            DiagnosticLog.NETWORK,
            "headless_webview_unsupported",
            summary = "桌面端暂不支持内嵌浏览器取直链（待接入 CDP 方案）",
        )
        return null
    }
}
