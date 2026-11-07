/*
 * YunX Desktop - AGPL-3.0.
 * 上游用 Android WebView 在页面里执行 JS 取直链（抖音/快手/小红书等）。桌面端没有 WebView，这里改用
 * **本机已安装的浏览器无头实例**，两套后端都只靠 JDK 自带能力，无第三方依赖：
 *
 *   · Chromium 系（Edge/Chrome）→ DevTools Protocol (CDP)；
 *   · Firefox → WebDriver BiDi（Firefox 已移除 CDP 支持，只能用 BiDi）。
 *   Chromium 优先（原行为不变），找不到或流程失败时再退到 Firefox。
 *
 * 共同约定：
 *   · 独立临时 profile + 自动挑选的空闲调试端口，不碰用户日常浏览器数据；
 *   · 结束按**调试端口**找到宿主进程杀整棵树（绝不按进程名杀浏览器）；
 *   · 异常/超时路径同样要回收进程与临时 profile。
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

    /** 等 Firefox 的 BiDi 端点上线的上限（与 Chromium 的 12s 对齐） */
    private const val BIDI_CONNECT_TIMEOUT_MS = 12_000L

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
     * 先试 Chromium 系（CDP），找不到浏览器或该分支失败时再试 Firefox（WebDriver BiDi）。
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
        val chromium = findChromium()
        val firefox = findFirefox()
        if (chromium == null && firefox == null) {
            DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_no_browser", summary = "未找到 Edge/Chrome/Firefox")
            return@withContext null
        }
        if (chromium != null) {
            val result = try {
                runExtract(
                    chromium, url, userAgent, readyCheckJs, extractJs, timeoutMs, pollIntervalMs,
                    extraDocumentStartJs, cookieHeader, cookieDomain,
                )
            } finally {
                closeSession()
            }
            if (result != null) return@withContext result
        }
        if (firefox == null) return@withContext null
        try {
            runExtractFirefox(
                firefox, url, userAgent, readyCheckJs, extractJs, timeoutMs, pollIntervalMs,
                extraDocumentStartJs, cookieHeader, cookieDomain,
            )
        } finally {
            closeSession()
        }
    }

    // ---------- CDP 分支（Chromium 系） ----------

    private fun runExtract(
        browser: Browser,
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
        val session = obtainSession(browser) ?: return null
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

    // ---------- BiDi 分支（Firefox） ----------

    @Volatile private var firefoxProcess: Process? = null
    private var firefoxHookInstalled = false

    /**
     * Firefox 无头实例 + WebDriver BiDi：与 CDP 分支等价（Cookie/预置脚本注入 → 导航 → 轮询就绪 → 抽取）。
     * Firefox 不复用会话（每次都是新临时 profile），进程与 profile 在 finally 里无条件回收。
     */
    private fun runExtractFirefox(
        browser: Browser,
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
        val port = freePort()
        val profile = File(System.getProperty("java.io.tmpdir"), "yunx-firefox-" + System.nanoTime())
        runCatching { profile.mkdirs() }
        val process = runCatching {
            ProcessBuilder(
                browser.absolutePath,
                "--headless",
                "--remote-debugging-port=" + port,
                // 独立临时 profile + --no-remote：不碰日常 profile，也不把本次实例转发给已在运行的 Firefox
                "--profile=" + profile.absolutePath,
                "--no-remote",
            ).redirectOutput(ProcessBuilder.Redirect.DISCARD)
                .redirectError(ProcessBuilder.Redirect.DISCARD)
                .start()
        }.getOrNull()
        if (process == null) {
            runCatching { profile.deleteRecursively() }
            DiagnosticLog.log(
                DiagnosticLog.NETWORK, "headless_firefox_error",
                summary = "启动失败: " + browser.absolutePath
            )
            return null
        }
        firefoxProcess = process
        installFirefoxShutdownHook()
        var ws: WsClient? = null
        return try {
            // Firefox 不提供 /json/version，BiDi 端点固定是 ws://127.0.0.1:<port>/session
            val client = connectBiDi(port, BIDI_CONNECT_TIMEOUT_MS)
            if (client == null) {
                DiagnosticLog.log(
                    DiagnosticLog.NETWORK, "headless_firefox_error",
                    summary = "BiDi 端点未就绪: port=" + port
                )
                return null
            }
            ws = client
            // 连接后必须先 session.new 建立会话，之后命令直接挂在会话上（消息里不带 sessionId）
            if (!biDiNewSession(client)) {
                DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_firefox_error", summary = "session.new 失败")
                return null
            }
            val context = biDiTopContext(client)
            if (context == null) {
                DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_firefox_error", summary = "取不到 browsingContext")
                return null
            }
            if (userAgent.isNotBlank()) biDiUserAgent(client, context, userAgent)
            // 预置脚本必须在导航前挂上，才能拿到页面自己发出的请求
            for (script in extraDocumentStartJs) biDiAddPreloadScript(client, script)
            // 同 CDP：Cookie 必须随导航请求发出，导航之后再设就晚了
            if (cookieHeader.isNotBlank()) injectCookiesBiDi(client, cookieHeader, cookieDomain, url)
            client.send(
                "browsingContext.navigate",
                JSONObject().put("context", context).put("url", url).put("wait", "none"),
            )

            val deadline = System.currentTimeMillis() + timeoutMs
            var ready = false
            while (System.currentTimeMillis() < deadline) {
                Thread.sleep(pollIntervalMs)
                val v = biDiEval(client, context, readyCheckJs, awaitPromise = true) ?: continue
                if (v == "true" || v == "1") { ready = true; break }
            }
            if (!ready) {
                DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_not_ready", summary = url.take(80))
                return null
            }
            biDiEval(client, context, toExtractFunction(extractJs), awaitPromise = true)
        } catch (t: Throwable) {
            DiagnosticLog.log(
                DiagnosticLog.NETWORK, "headless_firefox_error",
                summary = t.message ?: t.javaClass.simpleName
            )
            null
        } finally {
            runCatching { ws?.close() }
            cleanupFirefox(process, port, profile)
        }
    }

    /** JVM 退出时也要能回收 Firefox；钩子只装一次，避免每次解析累积 */
    private fun installFirefoxShutdownHook() {
        synchronized(this) {
            if (firefoxHookInstalled) return
            firefoxHookInstalled = true
            Runtime.getRuntime().addShutdownHook(Thread { runCatching { firefoxProcess?.destroyForcibly() } })
        }
    }

    /** 回收：杀进程树 → 等它真正退出（Windows 上句柄没释放删不掉 profile）→ 删临时 profile */
    private fun cleanupFirefox(process: Process?, port: Int, profile: File) {
        firefoxProcess = null
        runCatching { process?.destroy() }
        runCatching { killByPort(port) }
        runCatching { process?.waitFor(3, TimeUnit.SECONDS) }
        repeat(3) {
            if (profile.deleteRecursively() || !profile.exists()) return
            runCatching { Thread.sleep(300) }
        }
    }

    /** Firefox 的 BiDi 端点固定是 /session（没有 /json/version），只能靠 WebSocket 连上来判断就绪 */
    private fun connectBiDi(port: Int, timeoutMs: Long): WsClient? {
        val wsUrl = "ws://127.0.0.1:" + port + "/session"
        val deadline = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < deadline) {
            val client = runCatching { WsClient(wsUrl).also { it.connect() } }.getOrNull()
            if (client != null) return client
            Thread.sleep(300)
        }
        return null
    }

    private fun biDiNewSession(ws: WsClient): Boolean {
        val resp = ws.send("session.new", JSONObject().put("capabilities", JSONObject())) ?: return false
        return !resp.has("error")
    }

    private fun biDiTopContext(ws: WsClient): String? = runCatching {
        val tree = ws.send("browsingContext.getTree", JSONObject()) ?: return null
        val contexts = tree.optJSONObject("result")?.optJSONArray("contexts") ?: return null
        (0 until contexts.length()).map { contexts.getJSONObject(it) }
            .firstOrNull { it.optString("context").isNotBlank() }?.optString("context")
    }.getOrNull()

    /** BiDi 的 UA 覆盖是可选能力（老版本不认），失败只记一行，按默认 UA 继续 */
    private fun biDiUserAgent(ws: WsClient, context: String, userAgent: String) {
        val resp = ws.send(
            "emulation.setUserAgentOverride",
            JSONObject().put("userAgent", userAgent).put("context", context),
        )
        if (resp == null || resp.has("error")) {
            DiagnosticLog.log(
                DiagnosticLog.NETWORK, "headless_firefox_ua_failed",
                summary = resp?.optJSONObject("error")?.optString("message").orEmpty().take(120)
            )
        }
    }

    /** preload 脚本是**函数体**：必须包成 `() => { … }`，直接给语句会被 BiDi 当语法错误拒收 */
    private fun biDiAddPreloadScript(ws: WsClient, js: String) {
        val resp = ws.send(
            "script.addPreloadScript",
            JSONObject().put("functionDeclaration", "() => {\n" + js + "\n}"),
        )
        if (resp == null || resp.has("error")) {
            DiagnosticLog.log(
                DiagnosticLog.NETWORK, "headless_firefox_preload_failed",
                summary = resp?.optJSONObject("error")?.optString("message").orEmpty().take(120)
            )
        }
    }

    /**
     * 执行一段脚本并取回字符串值。BiDi 的结果是远程值包装（`{"type":"string","value":"…"}` 这类），
     * 取值必须走 [biDiValue]，否则拿回来的是整段 JSON。
     */
    private fun biDiEval(ws: WsClient, context: String, expression: String, awaitPromise: Boolean): String? {
        val resp = ws.send(
            "script.evaluate",
            JSONObject()
                .put("expression", expression)
                .put("target", JSONObject().put("context", context))
                .put("awaitPromise", awaitPromise),
        ) ?: return null
        resp.optJSONObject("error")?.let {
            DiagnosticLog.log(
                DiagnosticLog.NETWORK, "headless_firefox_eval_error",
                summary = it.optString("message").take(160)
            )
            return null
        }
        return biDiValue(resp.optJSONObject("result")?.opt("result"))
    }

    /** 解 BiDi 远程值：{"type":"string","value":…} / {"type":"base64",…} / 个别实现直接给标量 */
    private fun biDiValue(raw: Any?): String? = when (raw) {
        null, JSONObject.NULL -> null
        is String -> raw
        is JSONObject -> when (raw.optString("type")) {
            "string" -> raw.optString("value")
            "base64" -> runCatching {
                String(java.util.Base64.getDecoder().decode(raw.optString("value")), Charsets.UTF_8)
            }.getOrNull()
            else -> raw.opt("value")?.toString()
        }
        else -> raw.toString()
    }

    /** 调用方传的是 IIFE（`(function(){…})()`）时原样求值；传裸语句时包一层，避免语法错误 */
    private fun toExtractFunction(js: String): String {
        val t = js.trim()
        return if (t.startsWith("(") || t.startsWith("function") || t.startsWith("async")) t
        else "(function(){ " + t + " })()"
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

    /**
     * 用 BiDi `storage.setCookie` 逐条注入（CDP 的批量 `Network.setCookies` 在 BiDi 没有对应物）。
     * 同样失败不抛、日志不写明文。
     */
    private fun injectCookiesBiDi(ws: WsClient, cookieHeader: String, cookieDomain: String, url: String) {
        val rawDomain = cookieDomain.ifBlank { runCatching { URI.create(url).host }.getOrNull().orEmpty() }
        // BiDi 的 domain 不接受前导点
        val domain = rawDomain.removePrefix(".")
        if (domain.isBlank()) {
            DiagnosticLog.log(DiagnosticLog.NETWORK, "headless_cookie_inject_failed", summary = "无法确定 cookie 域")
            return
        }
        var ok = 0
        val failed = ArrayList<String>()
        for (raw in cookieHeader.split(';')) {
            val part = raw.trim()
            val eq = part.indexOf('=')
            if (eq <= 0) continue
            val name = part.substring(0, eq).trim()
            if (name.isEmpty()) continue
            val cookie = JSONObject()
                .put("name", name)
                // BiDi 的 cookie 值是 BytesValue：{"type":"string","value":"…"}
                .put("value", JSONObject().put("type", "string").put("value", part.substring(eq + 1).trim()))
                .put("domain", domain)
                .put("path", "/")
            val resp = ws.send("storage.setCookie", JSONObject().put("cookie", cookie))
            if (resp == null || resp.has("error")) {
                failed.add(name)
            } else {
                ok++
            }
        }
        if (failed.isNotEmpty()) {
            DiagnosticLog.log(
                DiagnosticLog.NETWORK, "headless_cookie_inject_failed",
                summary = "domain=" + domain + " 失败 " + failed.size + " 条: " + failed.joinToString(",").take(120)
            )
        }
        if (ok > 0 && failed.isEmpty()) {
            DiagnosticLog.log(
                DiagnosticLog.NETWORK, "headless_cookie_injected",
                summary = "domain=" + domain + " 注入 " + ok + " 条"
            )
        }
    }

    // ---------- 会话管理 ----------

    private fun obtainSession(browser: Browser): Session? = synchronized(this) {
        shared?.let { if (it.process.isAlive) return it else closeSessionLocked() }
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

    private enum class Engine { CHROMIUM, FIREFOX }

    private class Browser(val name: String, val executable: File, val engine: Engine) {
        val absolutePath: String get() = executable.absolutePath
    }

    /** `-Dyunx.browser=<exe>` 手工指定（企业定制安装路径）；浏览器名以 firefox 开头即按 Firefox 处理 */
    private fun overrideBrowser(): Browser? {
        val raw = System.getProperty("yunx.browser")?.takeIf { it.isNotBlank() } ?: return null
        val exe = File(raw)
        if (!exe.isFile) return null
        val firefox = exe.name.startsWith("firefox", ignoreCase = true)
        return Browser(
            if (firefox) "Mozilla Firefox" else exe.nameWithoutExtension,
            exe,
            if (firefox) Engine.FIREFOX else Engine.CHROMIUM,
        )
    }

    private fun findChromium(): Browser? {
        overrideBrowser()?.let { if (it.engine == Engine.CHROMIUM) return it }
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
            paths.map(::File).firstOrNull { it.isFile }?.let { return Browser(name, it, Engine.CHROMIUM) }
        }
        return null
    }

    private fun findFirefox(): Browser? {
        overrideBrowser()?.let { if (it.engine == Engine.FIREFOX) return it }
        val pf = System.getenv("ProgramFiles").orEmpty().ifBlank { "C:/Program Files" }
        val pf86 = System.getenv("ProgramFiles(x86)").orEmpty().ifBlank { "C:/Program Files (x86)" }
        val lad = System.getenv("LOCALAPPDATA").orEmpty()
        val paths = listOf(
            "$pf/Mozilla Firefox/firefox.exe",
            "$pf86/Mozilla Firefox/firefox.exe",
            if (lad.isBlank()) "" else "$lad/Mozilla Firefox/firefox.exe",
        ).filter { it.isNotBlank() }
        return paths.map(::File).firstOrNull { it.isFile }
            ?.let { Browser("Mozilla Firefox", it, Engine.FIREFOX) }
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

    // ---------- 极简 CDP / BiDi 客户端 ----------

    /** 两套协议的消息格式一致（`{id, method, params}` → `{id, result | error}`），因此共用这一个客户端 */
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
