/*
 * YunX Desktop - AGPL-3.0.
 * 上游用 Android WebView 在页面里执行 JS 取直链（抖音/快手/小红书等）。桌面端没有 WebView，这里改用
 * **本机已安装的 Chromium 系浏览器（Edge/Chrome）无头实例 + CDP**：
 *
 *   · 会话复用：浏览器进程与页面 target 在进程内保持，空闲 [IDLE_TIMEOUT_MS] 后由清理线程回收
 *     （冷启约 6s，复用后约 0.3s —— 连续解析多条视频时差别很大）；
 *   · 独立临时 profile + 自动挑选的空闲调试端口，不碰用户日常浏览器数据；
 *   · 结束按**调试端口**找到宿主进程杀整棵树（绝不按进程名杀浏览器）。
 */
package com.yunx.app.data.network.video

import com.yunx.app.util.DiagnosticLog
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.net.http.WebSocket
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

object HeadlessWebView {

    /** 桌面端无需装配；保留签名与上游一致 */
    fun install() = Unit

    private const val IDLE_TIMEOUT_MS = 60_000L
    private const val READY_TIMEOUT_MS = 25_000L
    private const val POLL_INTERVAL_MS = 350L

    private val http: HttpClient = HttpClient.newBuilder()
        .connectTimeout(java.time.Duration.ofSeconds(5))
        .build()

    /** 只复用**浏览器进程**本身（冷启才是大头）；页面 target 每次新建，避免复用页面状态导致导航变慢 */
    private class Session(
        val browser: Browser,
        val process: Process,
        val port: Int,
        val profile: File,
    ) {
        @Volatile var lastUsed = System.currentTimeMillis()
    }

    @Volatile private var shared: Session? = null

    /**
     * 打开 [url]、按 [readyCheckJs] 轮询、就绪后执行 [extractJs]。
     *
     * @param cookieHeader 注入本次无头会话的 Cookie 头（`a=1; b=2` 形态）；空 = 匿名访问
     * @param cookieDomain Cookie 的 domain（如 `douyin.com`）；空 = 取 [url] 的 host
     * @return 结果字符串；无浏览器/超时/出错返回 null。
     */
    suspend fun loadAndExtract(
        url: String,
        userAgent: String,
        readyCheckJs: String,
        extractJs: String,
        timeoutMs: Long = READY_TIMEOUT_MS,
        pollIntervalMs: Long = POLL_INTERVAL_MS,
        extraDocumentStartJs: List<String> = emptyList(),
        cookieHeader: String = "",
        cookieDomain: String = "",
    ): String? = withContext(Dispatchers.IO) {
        // 实测：复用无头浏览器反而更慢（每次 3–5s，冷启约 2.4s），因为 CDP 握手与建 target 的开销
        // 大于浏览器启动本身。所以每次解析用完即关，只保留「按端口杀树」的清理保证。
        try {
            runExtract(
                url, userAgent, readyCheckJs, extractJs, timeoutMs, pollIntervalMs,
                extraDocumentStartJs, cookieHeader, cookieDomain,
            )
        } finally {
            closeSession()
        }
    }

    private fun runExtract(
        url: String,
        userAgent: String,
        readyCheckJs: String,
        extractJs: String,
        timeoutMs: Long,
        pollIntervalMs: Long,
        extraDocumentStartJs: List<String>,
        cookieHeader: String,
        cookieDomain: String,
    ): String? {
        val session = obtainSession() ?: return null
        val target = createTarget(session.port, "about:blank") ?: return null
        val ws = runCatching { WsClient(target).also { it.connect() } }.getOrNull() ?: return null
        return try {
            for (script in extraDocumentStartJs) ws.eval(script)
            ws.send("Page.enable")
            ws.send("Runtime.enable")
            if (userAgent.isNotBlank()) {
                ws.send("Network.enable")
                ws.send("Network.setUserAgentOverride", JSONObject().put("userAgent", userAgent))
            }
            // ★ 必须在 Page.navigate **之前**注入：Cookie 是随导航请求一起发出去的，导航之后再设只影响
            //   后续请求，服务端已经按匿名身份把页面渲染完了（登录态也就没用了）。
            if (cookieHeader.isNotBlank()) injectCookies(ws, cookieHeader, cookieDomain, url)
            ws.send("Page.navigate", JSONObject().put("url", url))

            val deadline = System.currentTimeMillis() + timeoutMs
            var ready = false
            while (System.currentTimeMillis() < deadline) {
                Thread.sleep(pollIntervalMs)
                val v = ws.eval(readyCheckJs) ?: continue
                if (v == "true" || v == "1") { ready = true; break }
            }
            if (!ready) {
                DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_not_ready", summary = url.take(80))
                return null
            }
            ws.eval(extractJs)
        } catch (t: Throwable) {
            DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_error", summary = t.message ?: t.javaClass.simpleName)
            null
        } finally {
            session.lastUsed = System.currentTimeMillis()
            runCatching { ws.send("Page.close") }
            runCatching { ws.close() }
        }
    }

    // ---------- Cookie 注入 ----------

    /**
     * 用 CDP 把 [cookieHeader] 设进本次无头会话（只影响这一次会话，退出即随临时 profile 销毁）。
     *
     * 失败一律不抛：登录态注入不成功时仍按匿名继续解析（匿名本来也有能跑通的平台）。
     * 日志只记条数与失败原因，**不写 Cookie 明文**。
     */
    private fun injectCookies(ws: WsClient, cookieHeader: String, cookieDomain: String, url: String) {
        val domain = cookieDomain.ifBlank { runCatching { URI.create(url).host }.getOrNull().orEmpty() }
        if (domain.isBlank()) {
            DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_cookie_inject_failed", summary = "无法确定 cookie 域")
            return
        }
        val cookies = JSONArray()
        for (raw in cookieHeader.split(';')) {
            val part = raw.trim()
            // 只认 name=value；值里可能还有 `=`（base64 类），所以只在第一个 `=` 处切
            val eq = part.indexOf('=')
            if (eq <= 0) continue
            val name = part.substring(0, eq).trim()
            if (name.isEmpty()) continue
            cookies.put(
                JSONObject()
                    .put("name", name)
                    .put("value", part.substring(eq + 1).trim())
                    .put("domain", domain)
                    .put("path", "/")
            )
        }
        if (cookies.length() == 0) return
        try {
            ws.send("Network.enable")
            val resp = ws.send("Network.setCookies", JSONObject().put("cookies", cookies))
            if (resp?.has("error") == true) {
                val message = resp?.optJSONObject("error")?.optString("message").orEmpty()
                DiagnosticLog.log(
                    DiagnosticLog.NETWORK, "headless_cookie_inject_failed",
                    summary = "domain=" + domain + " err=" + message.take(120)
                )
            } else {
                DiagnosticLog.log(
                    DiagnosticLog.NETWORK, "headless_cookie_injected",
                    summary = "domain=" + domain + " 注入 " + cookies.length() + " 条"
                )
            }
        } catch (t: Throwable) {
            DiagnosticLog.log(
                DiagnosticLog.NETWORK, "headless_cookie_inject_failed",
                summary = t.message ?: t.javaClass.simpleName
            )
        }
    }

    // ---------- 会话管理 ----------

    private fun obtainSession(): Session? = synchronized(this) {
        shared?.let { if (it.process.isAlive) return it else closeSessionLocked() }
        val browser = findBrowser() ?: run {
            DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_no_browser", summary = "未找到 Edge/Chrome")
            return null
        }
        val port = freePort()
        val profile = File(System.getProperty("java.io.tmpdir"), "yunx-headless-" + System.nanoTime())
        val process = runCatching {
            ProcessBuilder(
                browser.absolutePath,
                "--headless=new",
                "--disable-gpu",
                "--disable-extensions",
                "--no-first-run",
                "--no-default-browser-check",
                "--mute-audio",
                // 新版 Chromium 默认拒绝外部 origin 的 WebSocket 调试连接（v111+）
                "--remote-allow-origins=*",
                "--remote-debugging-port=" + port,
                "--user-data-dir=" + profile.absolutePath,
                "about:blank",
            ).redirectErrorStream(true).start()
        }.getOrNull() ?: return null

        if (!awaitPort(port, 12_000)) {
            runCatching { killByPort(port) }
            runCatching { profile.deleteRecursively() }
            return null
        }
        Session(browser, process, port, profile).also {
            shared = it
            startReaper()
            Runtime.getRuntime().addShutdownHook(Thread { runCatching { closeSession() } })
        }
    }

    private fun startReaper() {
        val existing = reaperThread
        if (existing != null && existing.isAlive) return
        val t = Thread {
            while (true) {
                runCatching { Thread.sleep(5_000) }
                val s = shared ?: continue
                if (System.currentTimeMillis() - s.lastUsed > IDLE_TIMEOUT_MS) closeSession()
            }
        }
        t.isDaemon = true
        t.name = "yunx-headless-reaper"
        reaperThread = t
        t.start()
    }

    @Volatile private var reaperThread: Thread? = null

    fun closeSession() = synchronized(this) { closeSessionLocked() }

    private fun closeSessionLocked() {
        val s = shared ?: return
        shared = null
        runCatching { s.process.destroy() }
        runCatching { killByPort(s.port) }
        runCatching { s.profile.deleteRecursively() }
    }

    // ---------- 浏览器定位 / 端口 ----------

    private class Browser(val name: String, val executable: File) {
        val absolutePath: String get() = executable.absolutePath
    }

    private fun findBrowser(): Browser? {
        val candidates = listOf(
            "Microsoft Edge" to listOf(
                "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
                "C:/Program Files/Microsoft/Edge/Application/msedge.exe",
            ),
            "Google Chrome" to listOf(
                "C:/Program Files/Google/Chrome/Application/chrome.exe",
                "C:/Program Files (x86)/Google/Chrome/Application/chrome.exe",
            ),
        )
        for ((name, paths) in candidates) {
            paths.map(::File).firstOrNull { it.isFile }?.let { return Browser(name, it) }
        }
        return null
    }

    private fun freePort(): Int {
        repeat(50) {
            val candidate = (9400..9900).random()
            val free = runCatching {
                java.net.ServerSocket().use { s ->
                    s.reuseAddress = true
                    s.bind(java.net.InetSocketAddress("127.0.0.1", candidate))
                }
                true
            }.getOrDefault(false)
            if (free) return candidate
        }
        return (9400..9900).random()
    }

    private fun awaitPort(port: Int, millis: Long): Boolean {
        val deadline = System.currentTimeMillis() + millis
        while (System.currentTimeMillis() < deadline) {
            val ok = runCatching {
                val req = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/json/version"))
                    .timeout(java.time.Duration.ofSeconds(2)).GET().build()
                http.send(req, HttpResponse.BodyHandlers.ofString()).statusCode() == 200
            }.getOrDefault(false)
            if (ok) return true
            Thread.sleep(250)
        }
        return false
    }

    private fun createTarget(port: Int, url: String): String? = runCatching {
        val req = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/json/new?url=" + url))
            .timeout(java.time.Duration.ofSeconds(5))
            .header("Content-Type", "application/json")
            .PUT(HttpRequest.BodyPublishers.noBody())
            .build()
        val body = http.send(req, HttpResponse.BodyHandlers.ofString()).body()
        JSONObject(body).optString("webSocketDebuggerUrl").takeIf { it.isNotBlank() }
    }.getOrNull()

    /** 只按端口定位宿主进程，绝不按进程名杀浏览器（用户自己的窗口不能被误伤） */
    private fun killByPort(port: Int) {
        val pid = runCatching {
            val proc = ProcessBuilder("netstat", "-ano", "-p", "tcp").redirectErrorStream(true).start()
            val out = proc.inputStream.bufferedReader().readText()
            proc.waitFor(5, TimeUnit.SECONDS)
            out.lineSequence()
                .firstOrNull { it.contains(":" + port + " ") && it.contains("LISTENING") }
                ?.trim()?.split(" ")?.filter { it.isNotBlank() }?.lastOrNull()?.toIntOrNull()
        }.getOrNull() ?: return
        if (pid <= 0) return
        runCatching {
            ProcessBuilder("taskkill", "/PID", pid.toString(), "/T", "/F")
                .redirectErrorStream(true).start().waitFor(5, TimeUnit.SECONDS)
        }
    }

    // ---------- 极简 CDP 客户端 ----------

    private class WsClient(private val wsUrl: String) {
        private val id = AtomicLong(0)
        private val pending = ConcurrentHashMap<Long, CompletableFuture<JSONObject>>()
        private var socket: WebSocket? = null

        fun connect() {
            socket = http.newWebSocketBuilder()
                .buildAsync(URI.create(wsUrl), object : WebSocket.Listener {
                    private val buf = StringBuilder()
                    override fun onOpen(webSocket: WebSocket) { webSocket.request(1) }
                    override fun onText(webSocket: WebSocket, data: CharSequence, last: Boolean): CompletableFuture<*>? {
                        buf.append(data)
                        if (last) {
                            val text = buf.toString(); buf.setLength(0)
                            runCatching {
                                val obj = JSONObject(text)
                                obj.optLong("id", -1).takeIf { it >= 0 }?.let { pending.remove(it)?.complete(obj) }
                            }
                        }
                        webSocket.request(1)
                        return null
                    }
                    override fun onClose(webSocket: WebSocket, statusCode: Int, reason: String): CompletableFuture<*>? {
                        pending.values.forEach { it.completeExceptionally(IllegalStateException("ws closed")) }
                        pending.clear()
                        return null
                    }
                }).get(10, TimeUnit.SECONDS)
        }

        fun send(method: String, params: JSONObject? = null): JSONObject? {
            val myId = id.incrementAndGet()
            val payload = JSONObject().put("id", myId).put("method", method)
            if (params != null) payload.put("params", params)
            val future = CompletableFuture<JSONObject>()
            pending[myId] = future
            runCatching { socket?.sendText(payload.toString(), true)?.get(10, TimeUnit.SECONDS) }
            return runCatching { future.get(15, TimeUnit.SECONDS) }.getOrNull()
        }

        fun eval(expression: String): String? = send(
            "Runtime.evaluate",
            JSONObject()
                .put("expression", expression)
                .put("returnByValue", true)
                .put("awaitPromise", true),
        )?.optJSONObject("result")?.optJSONObject("result")?.let { r ->
            when {
                r.has("value") -> r.get("value").toString()
                r.optString("description").isNotBlank() -> r.optString("description")
                r.optString("unserializableValue").isNotBlank() -> r.optString("unserializableValue")
                else -> null
            }
        }

        fun close() {
            runCatching { socket?.sendClose(WebSocket.NORMAL_CLOSURE, "bye") }
        }
    }
}
