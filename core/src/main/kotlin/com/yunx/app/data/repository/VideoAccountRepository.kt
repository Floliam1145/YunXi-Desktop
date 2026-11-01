/*
 * YunX Desktop - AGPL-3.0.
 * 上游用 Room 保存「各视频平台的登录 Cookie」（B站/小红书等需要登录才给高清）。
 * 桌面端改为 AppEnv.prefs：按平台各存一条 Cookie，主账号优先（这里只有一个槽位，够用）。
 */
package com.yunx.app.data.repository

import com.yunx.app.data.network.video.VideoPlatform
import com.yunx.app.platform.AppEnv
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

class VideoAccountRepository {

    private val prefs = AppEnv.prefs("video_accounts")

    /** 当前生效账号的 Cookie；未登录返回空串（解析器自行决定匿名可用还是提示登录） */
    suspend fun activeCookie(platform: VideoPlatform): String = withContext(Dispatchers.IO) {
        prefs.getString(key(platform), "").orEmpty()
    }

    suspend fun save(platform: VideoPlatform, cookie: String): String? = withContext(Dispatchers.IO) {
        val value = cookie.trim()
        if (value.isEmpty()) return@withContext null
        prefs.putString(key(platform), value)
        value
    }

    suspend fun removeAll(platform: VideoPlatform) = withContext(Dispatchers.IO) {
        prefs.remove(key(platform))
    }

    private fun key(platform: VideoPlatform) = "cookie_" + platform.name.lowercase()
}
