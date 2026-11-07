/*
 * YunX Desktop - AGPL-3.0.
 * Gopeed（本机 Windows 外部进程）REST 客户端：健康检查 + 带自定义请求头的建任务。
 *
 * 已核实的「带 header 建任务」请求结构（来源：GitHub GopeedLab/gopeed，main 分支源码，2026-05 核对）：
 *   POST {base}/api/v1/tasks［Header: X-Api-Token: <token>］
 *   {
 *     "req":  { "url": "https://...",                      // base.Request.url（pkg/base/model.go）
 *               "extra": { "method": "GET",                 // http.ReqExtra（pkg/protocol/http/model.go）
 *                          "header": { "Referer": "...", "User-Agent": "...", "Cookie": "..." } } },
 *     "opts": { "name": "文件名.ext",                       // base.Options.name
 *               "path": "D:\\Downloads" }                   // base.Options.path = 下载「目录」，空则用 Gopeed 自己的下载目录
 *   }
 *   自定义请求头就是 req.extra.header（map[string]string）——即 header 是支持的，无需退回 /api/v1/resolve。
 *   依据：pkg/rest/model/task.go（type CreateTask { rid, req, opts }）、pkg/rest/api.go（CreateTask → Downloader.CreateDirect(req.Req, req.Opts)）、
 *         pkg/protocol/http/model.go（type ReqExtra struct { Method "method"; Header "header"; Body "body" }）、
 *         pkg/download/downloader.go（prepareDefaultPath：opts.Path 为空时取配置 DownloadDir → path 是目录）。
 *   统一响应：{ "code": 0, "msg": "", "data": ... }，code == 0 即成功（建任务时 data = taskId 字符串）。
 *   GET /api/v1/info → data = { version, runtime, os, arch, inDocker }（版本号用于设置页「测试连接」）。
 *   认证：X-Api-Token（pkg/rest/server.go 的 validateAPITokenHeaders；未设 token 的 Gopeed 不校验）。
 */
package com.yunx.desktop.app

import java.io.IOException
import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.net.http.HttpTimeoutException
import java.time.Duration
import org.json.JSONObject

/** Gopeed 调用失败：message 已是可直接展示给用户的中文 */
class GopeedException(message: String, cause: Throwable? = null) : Exception(message, cause)

/**
 * Gopeed 任务（GET /api/v1/tasks 的 data[]，只保留同步需要的字段）。
 * @param status    done / running / error / pause ...（completed 判定用 done，失败判定用含 "error"）
 * @param saveDir   meta.opts.path（下载目录）
 * @param totalSize meta.res.size（0 = 未知）
 */
data class GopeedRemoteTask(
    val id: String,
    val status: String,
    val name: String,
    val saveDir: String,
    val downloaded: Long,
    val totalSize: Long,
)

/**
 * @param baseUrl Gopeed REST API 地址（默认 http://127.0.0.1:9999）
 * @param token   API Token（Gopeed 未开启 API 认证时可为空）
 */
class GopeedClient(private val baseUrl: String, private val token: String) {

    /** 连接测试：返回 Gopeed 版本号（如 "1.7.0"） */
    fun health(): Result<String> = call {
        val data = okData(send(newRequest("/api/v1/info").GET().build()), "查询 Gopeed 信息失败")
        val version = (data as? JSONObject)?.optString("version")?.trim().orEmpty()
        if (version.isBlank()) throw GopeedException("Gopeed 没有返回版本号（GET /api/v1/info）")
        version
    }

    /**
     * 建任务（直链）。headers 会放进 req.extra.header，网盘直链的 Referer/UA/Cookie 靠它携带。
     * @param saveDir 下载目录（Gopeed 的 opts.path）；null/空则用 Gopeed 自己配置的下载目录
     */
    fun createTask(
        url: String,
        fileName: String,
        headers: Map<String, String>,
        saveDir: String?,
    ): Result<String> = call {
        val req = JSONObject().put("url", url)
        if (headers.isNotEmpty()) {
            val headerObj = JSONObject()
            headers.forEach { (name, value) -> headerObj.put(name, value) }
            req.put("extra", JSONObject().put("method", "GET").put("header", headerObj))
        }
        val opts = JSONObject().put("name", fileName)
        if (!saveDir.isNullOrBlank()) opts.put("path", saveDir)
        val body = JSONObject().put("req", req).put("opts", opts).toString()

        val resp = send(
            newRequest("/api/v1/tasks")
                .header("Content-Type", "application/json")
                .POST(HttpRequest.BodyPublishers.ofString(body, Charsets.UTF_8))
                .build()
        )
        // data = taskId（字符串）；拿不到就没法后续跟踪进度与完成，按失败处理
        val taskId = when (val data = okData(resp, "提交下载任务到 Gopeed 失败")) {
            is String -> data.trim()
            is JSONObject -> data.optString("id").trim()
            else -> ""
        }
        if (taskId.isBlank()) throw GopeedException("提交下载任务到 Gopeed 失败：Gopeed 没有返回任务 id")
        taskId
    }

    /** 全量任务列表（GET /api/v1/tasks）；只取同步需要的字段 */
    fun tasks(): Result<List<GopeedRemoteTask>> = call {
        val data = okData(send(newRequest("/api/v1/tasks").GET().build()), "查询 Gopeed 任务列表失败")
        val arr = data as? org.json.JSONArray ?: throw GopeedException("查询 Gopeed 任务列表失败：返回内容不是数组")
        buildList {
            for (i in 0 until arr.length()) {
                val o = arr.optJSONObject(i) ?: continue
                val id = o.optString("id").trim()
                if (id.isBlank()) continue
                val meta = o.optJSONObject("meta") ?: JSONObject()
                val opts = meta.optJSONObject("opts") ?: JSONObject()
                val res = meta.optJSONObject("res") ?: JSONObject()
                // 文件名：opts.name 优先，空则用 res.files[0].name
                val name = opts.optString("name").trim().ifBlank {
                    res.optJSONArray("files")?.optJSONObject(0)?.optString("name")?.trim().orEmpty()
                }
                add(
                    GopeedRemoteTask(
                        id = id,
                        status = o.optString("status").trim(),
                        name = name,
                        saveDir = opts.optString("path").trim(),
                        downloaded = o.optJSONObject("progress")?.optLong("downloaded") ?: 0L,
                        totalSize = res.optLong("size").coerceAtLeast(0L),
                    )
                )
            }
        }
    }

    // ---------- 内部实现 ----------

    private fun newRequest(path: String): HttpRequest.Builder {
        val base = baseUrl.trim().ifBlank { DEFAULT_BASE_URL }.trimEnd('/')
        return HttpRequest.newBuilder(URI.create(base + path))
            .timeout(TIMEOUT)
            .header("Accept", "application/json")
            .apply { if (token.isNotBlank()) header("X-Api-Token", token.trim()) }
    }

    private fun send(request: HttpRequest): HttpResponse<String> =
        client.send(request, HttpResponse.BodyHandlers.ofString(Charsets.UTF_8))

    /** 校验 HTTP 状态与 { code, msg, data }，返回 data；任何失败都抛可读中文 GopeedException */
    private fun okData(resp: HttpResponse<String>, action: String): Any? {
        if (resp.statusCode() == 401 || resp.statusCode() == 403) {
            throw GopeedException("认证失败：API Token 不正确或未授权（HTTP ${resp.statusCode()}）")
        }
        if (resp.statusCode() !in 200..299) {
            throw GopeedException("$action：Gopeed 返回 HTTP ${resp.statusCode()}")
        }
        val obj = runCatching { JSONObject(resp.body().orEmpty()) }.getOrElse {
            throw GopeedException("$action：Gopeed 返回的内容不是 JSON")
        }
        val code = obj.optInt("code", -1)
        if (code != 0) {
            val msg = obj.optString("msg").ifBlank { "未提供错误信息" }
            throw GopeedException("$action：$msg（code=$code）")
        }
        return obj.opt("data")
    }

    /** 统一把网络/超时异常翻成可读中文 */
    private fun <T> call(block: () -> T): Result<T> = try {
        Result.success(block())
    } catch (e: GopeedException) {
        Result.failure(e)
    } catch (e: HttpTimeoutException) {
        Result.failure(GopeedException("连接 Gopeed 超时（10 秒）：请确认 Gopeed 正在运行并已开启 API", e))
    } catch (e: IOException) {
        Result.failure(GopeedException("连接 Gopeed 失败：${e.message ?: e.javaClass.simpleName}（请确认 Gopeed 正在运行）", e))
    } catch (e: InterruptedException) {
        Thread.currentThread().interrupt()
        Result.failure(GopeedException("请求 Gopeed 被中断", e))
    } catch (e: Exception) {
        Result.failure(GopeedException("调用 Gopeed 失败：${e.message ?: e.javaClass.simpleName}", e))
    }

    private companion object {
        const val DEFAULT_BASE_URL = "http://127.0.0.1:9999"
        val TIMEOUT: Duration = Duration.ofSeconds(10)

        /** 本机进程通信，共用一个客户端（不走系统代理，避免 127.0.0.1 被代理劫持） */
        val client: HttpClient by lazy { HttpClient.newBuilder().connectTimeout(TIMEOUT).build() }
    }
}
