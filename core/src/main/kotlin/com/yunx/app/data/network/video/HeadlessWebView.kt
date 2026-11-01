/*
 * YunX Desktop - AGPL-3.0.
 * 上游用 Android WebView 在页面里执行 JS 取直链（抖音/快手/小红书等）。桌面端没有 WebView，
 * 这里改为**启动本机已安装的 Chromium 系浏览器（Edge/Chrome）无头实例 + CDP**：
 *   1. 用独立临时 profile 与随机调试端口启动无头浏览器（不碰用户日常 profile）；
 *   2. 通过 http://127.0.0.1:<port>/json/new 建一个页面 target；
 *   3. Page.navigate，然后轮询 Runtime.evaluate(readyCheckJs)，就绪后取 extractJs 的结果；
 *   4. 结束时关闭浏览器进程树（只杀我们启动的那个 PID，按名字杀浏览器是红线）。
 */
package com.yunx.app.data.network.video

import com.yunx.app.util.DiagnosticLog
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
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

    private val http: HttpClient = HttpClient.newBuilder()
        .connectTimeout(java.time.Duration.ofSeconds(5))
        .build()

    /**
     * 打开 [url] 并按 [readyCheckJs] 轮询，就绪后执行 [extractJs]。
     * @return 就绪并取到的结果（字符串化）；超时/无浏览器/出错返回 null。
     */
    suspend fun loadAndExtract(
        url: String,
        userAgent: String,
        readyCheckJs: String,
        extractJs: String,
        timeoutMs: Long = 25_000L,
        pollIntervalMs: Long = 350L,
        extraDocumentStartJs: List<String> = emptyList(),
    ): String? = withContext(Dispatchers.IO) {
        val browser = findBrowser() ?: run {
            DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_no_browser",
                summary = "未找到 Edge/Chrome，无法执行页面脚本")
            return@withContext null
        }
        val profile = File(System.getProperty("java.io.tmpdir"), "yunx-headless-" + System.nanoTime())
        // 端口必须真的空闲：随机段里可能残留着上次的实例（会绑定失败导致启动超时）
        val port = freePort()
        var process: Process? = null
        var ws: WsClient? = null
        try {
            process = ProcessBuilder(
                browser.absolutePath,
                "--headless=new",
                "--disable-gpu",
                "--disable-extensions",
                "--no-first-run",
                "--no-default-browser-check",
                "--mute-audio",
                // 新版 Chromium 默认拒绝外部 origin 的 WebSocket 调试连接（v111+）
                "--remote-allow-origins=*",
                "--remote-debugging-port=$port",
                "--user-data-dir=" + profile.absolutePath,
                "about:blank",
            ).redirectErrorStream(true).apply { environment()["USER_DATA_DIR"] = profile.absolutePath }.start()

            if (!awaitPort(port, 12_000)) {
                DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_port_timeout", summary = browser.name)
                return@withContext null
            }

            val target = createTarget(port, "about:blank") ?: return@withContext null
            ws = WsClient(target).also { it.connect() }

            for (script in extraDocumentStartJs) ws.eval(script)

            ws.send("Page.enable")
            ws.send("Runtime.enable")
            if (userAgent.isNotBlank()) {
                ws.send("Network.enable")
                ws.send(
                    "Network.setUserAgentOverride",
                    JSONObject().put("userAgent", userAgent),
                )
            }
            ws.send("Page.navigate", JSONObject().put("url", url))

            val deadline = System.currentTimeMillis() + timeoutMs
            var ready = false
            while (System.currentTimeMillis() < deadline) {
                delay(pollIntervalMs)
                val v = ws.eval(readyCheckJs) ?: continue
                if (v == "true" || v == "1") { ready = true; break }
            }
            if (!ready) {
                DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_not_ready", summary = url.take(80))
                return@withContext null
            }
            ws.eval(extractJs)
        } catch (t: Throwable) {
            DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_error", summary = t.message ?: t.javaClass.simpleName)
            null
        } finally {
            runCatching { ws?.close() }
            runCatching { process?.destroy() }
            // Edge 的启动器会立刻退出，真正的浏览器是另一个 PID：按**调试端口**找到宿主进程杀整棵树
            runCatching { killByPort(port) }
            runCatching { profile.deleteRecursively() }
        }
    }

    // ---------- 浏览器定位 ----------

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

    /**
     * 杀掉监听 [port] 的进程树。
     * 只按端口定位，绝不按进程名杀浏览器 —— 用户自己开着的 Edge/Chrome 不能被误伤。
     */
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

    /** 找一个当前可绑定的本地端口（绑定后立刻释放，交给浏览器去绑） */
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
                val req = HttpRequest.newBuilder(URI.create("http://127.0.0.1:$port/json/version"))
                    .timeout(java.time.Duration.ofSeconds(2)).GET().build()
                http.send(req, HttpResponse.BodyHandlers.ofString()).statusCode() == 200
            }.getOrDefault(false)
            if (ok) return true
            Thread.sleep(250)
        }
        return false
    }

    /** 新建一个页面 target，返回它的 webSocketDebuggerUrl */
    private fun createTarget(port: Int, url: String): String? = runCatching {
        val req = HttpRequest.newBuilder(URI.create("http://127.0.0.1:$port/json/new?url=" + url))
            .timeout(java.time.Duration.ofSeconds(5))
            .header("Content-Type", "application/json")
            .PUT(HttpRequest.BodyPublishers.noBody())
            .build()
        val body = http.send(req, HttpResponse.BodyHandlers.ofString()).body()
        JSONObject(body).optString("webSocketDebuggerUrl").takeIf { it.isNotBlank() }
    }.getOrNull()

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
            socket?.sendText(payload.toString(), true)?.get(10, TimeUnit.SECONDS)
            return runCatching { future.get(15, TimeUnit.SECONDS) }.getOrNull()
        }

        /** 执行 JS 并返回其字符串值（returnByValue） */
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
            runCatching { send("Browser.close") }
            runCatching { socket?.sendClose(WebSocket.NORMAL_CLOSURE, "bye") }
        }
    }
}
