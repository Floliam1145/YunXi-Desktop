/*
 * YunX Desktop - AGPL-3.0. 「最近解析」记录的 JSON 文件持久化（不设条数上限，用户手动删除）。
 */
package com.yunx.desktop.app

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/** 一条解析成功的分享：链接 + 提取码 + 会话标题 + 平台 + 时间戳 */
data class RecentResolve(
    val link: String,
    val pwd: String = "",
    val title: String = "",
    val platform: String = "",
    val time: Long = System.currentTimeMillis(),
)

/**
 * 最近解析记录：内存 Compose 状态 + JSON 数组落盘（改动即写，最新在最前）。
 * 坏文件按空列表处理，不抛出。
 */
class RecentResolveStore(private val file: File) {

    private var state by mutableStateOf(load())

    /** 列表（最新在前）；读取即参与重组 */
    val items: List<RecentResolve> get() = state

    private fun load(): List<RecentResolve> {
        if (!file.exists()) return emptyList()
        return runCatching {
            val arr = JSONArray(file.readText(Charsets.UTF_8))
            buildList {
                for (i in 0 until arr.length()) {
                    val o = arr.optJSONObject(i) ?: continue
                    val link = o.optString("link")
                    if (link.isBlank()) continue
                    add(
                        RecentResolve(
                            link = link,
                            pwd = o.optString("pwd"),
                            title = o.optString("title"),
                            platform = o.optString("platform"),
                            time = o.optLong("time"),
                        )
                    )
                }
            }
        }.getOrDefault(emptyList())
    }

    private fun persist(list: List<RecentResolve>) {
        runCatching {
            val arr = JSONArray()
            list.forEach { r ->
                arr.put(
                    JSONObject()
                        .put("link", r.link)
                        .put("pwd", r.pwd)
                        .put("title", r.title)
                        .put("platform", r.platform)
                        .put("time", r.time)
                )
            }
            file.parentFile?.mkdirs()
            file.writeText(arr.toString(2), Charsets.UTF_8)
        }
        state = list
    }

    /** 记一条：同一链接只留一条，更新内容并置顶 */
    fun record(link: String, pwd: String, title: String, platform: String) {
        val l = link.trim()
        if (l.isBlank()) return
        val item = RecentResolve(l, pwd, title, platform, System.currentTimeMillis())
        persist(listOf(item) + state.filter { it.link != l })
    }

    fun remove(link: String) {
        persist(state.filter { it.link != link })
    }

    fun clear() {
        persist(emptyList())
    }
}
