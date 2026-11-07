/*
 * YunX Desktop - AGPL-3.0. Desktop account persistence & per-platform login
 * validation (manual paste of cookie / JWT token replaces Android WebView login).
 */
package com.yunx.desktop.app

import com.yunx.app.data.network.BaiduApi
import com.yunx.app.data.network.BaiduConstants
import com.yunx.app.data.network.C139Constants
import com.yunx.app.data.network.Pan123Api
import com.yunx.app.data.network.QuarkApi
import com.yunx.app.data.network.UCConstants
import com.yunx.app.data.network.XunleiApi
import com.yunx.app.data.network.XunleiDeviceFingerprint
import com.yunx.app.data.network.QuarkConstants
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/** 网盘平台元信息（桌面 UI 展示 + 登录字段定义） */
enum class DriveId(val label: String, val loginHint: String) {
    QUARK("夸克网盘", "粘贴夸克网盘 Cookie（需含 __puus）"),
    UC("UC网盘", "粘贴 UC 网盘 Cookie"),
    BAIDU("百度网盘", "粘贴百度网盘 Cookie（需含 BDUSS）"),
    C139("139网盘", "粘贴 139/和彩云 Cookie"),
    PAN123("123云盘", "粘贴 123 云盘 JWT（authorToken）"),
    XUNLEI("迅雷网盘", "粘贴迅雷 access_token（可附 refresh_token）"),
    // 上游 v1.3.1 新增平台（桌面版阶段 3 起接入）
    PAN115("115网盘", "粘贴 115 网盘 Cookie（需含 UID/CID/KID/SEID）"),
    GUANGYA("光鸭云盘", "粘贴光鸭云盘 Cookie 或 access_token"),
    LANZOU("蓝奏云", "蓝奏云分享多为公开链接，无需登录即可解析"),
    ILANZOU("蓝奏云优享版", "需账号密码登录（优享版分享必须登录态）"),
}

/** 账号记录（六平台统一结构） */
data class DriveAccount(
    val id: String = "",
    val platform: String = "",          // DriveId name
    val nickname: String = "",
    val cookie: String = "",
    val accessToken: String = "",
    val refreshToken: String = "",
    val deviceId: String = "",
    val captchaToken: String = "",
    val updatedAt: Long = System.currentTimeMillis()
) {
    fun isLoggedIn(): Boolean = cookie.isNotBlank() || accessToken.isNotBlank()
}

/**
 * 账号持久化：JSON 文件 + 内存 StateFlow（Room 替换）。
 */
class DriveAccountStore(
    private val file: File,
    private val activeFile: File = File(file.parentFile, "accounts_active.json"),
) {

    private val _accounts = MutableStateFlow(load())
    val accounts: StateFlow<Map<String, DriveAccount>> = _accounts.asStateFlow()

    /** 平台 → 当前选中账号 id（UI 也订阅它，切换账号后重绘） */
    private val _activeIds = MutableStateFlow(loadActive())
    val activeIds: StateFlow<Map<String, String>> = _activeIds.asStateFlow()

    private fun load(): Map<String, DriveAccount> {
        if (!file.exists()) return emptyMap()
        return runCatching {
            val arr = JSONArray(file.readText(Charsets.UTF_8))
            buildMap {
                for (i in 0 until arr.length()) {
                    val o = arr.optJSONObject(i) ?: continue
                    val id = o.optString("id")
                    if (id.isBlank()) continue
                    put(id, DriveAccount(
                        id = id,
                        platform = o.optString("platform"),
                        nickname = o.optString("nickname"),
                        cookie = o.optString("cookie"),
                        accessToken = o.optString("accessToken"),
                        refreshToken = o.optString("refreshToken"),
                        deviceId = o.optString("deviceId"),
                        captchaToken = o.optString("captchaToken"),
                        updatedAt = o.optLong("updatedAt")
                    ))
                }
            }
        }.getOrDefault(emptyMap())
    }

    private fun persist() {
        val arr = JSONArray()
        _accounts.value.values.forEach { a ->
            arr.put(JSONObject()
                .put("id", a.id)
                .put("platform", a.platform)
                .put("nickname", a.nickname)
                .put("cookie", a.cookie)
                .put("accessToken", a.accessToken)
                .put("refreshToken", a.refreshToken)
                .put("deviceId", a.deviceId)
                .put("captchaToken", a.captchaToken)
                .put("updatedAt", a.updatedAt))
        }
        file.parentFile?.mkdirs()
        file.writeText(arr.toString(2), Charsets.UTF_8)
    }

    private fun loadActive(): Map<String, String> {
        if (!activeFile.exists()) return emptyMap()
        return runCatching {
            val o = JSONObject(activeFile.readText(Charsets.UTF_8))
            buildMap {
                o.keys().forEach { k ->
                    val v = o.optString(k)
                    if (v.isNotBlank()) put(k, v)
                }
            }
        }.getOrDefault(emptyMap())
    }

    private fun persistActive() {
        activeFile.parentFile?.mkdirs()
        activeFile.writeText(JSONObject(_activeIds.value).toString(2), Charsets.UTF_8)
    }

    /**
     * 重新读盘并刷新内存副本。
     * 外部（认证备份导入）直接改写了 JSON 文件后调用，否则 StateFlow 仍是旧账号，
     * 且下一次 set() 会把文件覆盖回旧内容。
     */
    fun reload() {
        _accounts.value = load()
        _activeIds.value = loadActive()
    }

    fun account(id: String): DriveAccount? = _accounts.value[id]

    /** 某平台的全部账号（按 updatedAt 降序） */
    fun accountsOf(platform: String): List<DriveAccount> =
        _accounts.value.values.filter { it.platform == platform }.sortedByDescending { it.updatedAt }

    /** 某平台当前选中的账号：优先 active，其次该平台第一个；没有则 null */
    fun active(platform: String): DriveAccount? {
        val list = accountsOf(platform)
        if (list.isEmpty()) return null
        val id = _activeIds.value[platform]
        return list.firstOrNull { it.id == id } ?: list.first()
    }

    /** 选中某平台的一个账号（按 account.id） */
    fun setActive(platform: String, id: String) {
        if (_accounts.value[id]?.platform != platform) return
        _activeIds.value = _activeIds.value + (platform to id)
        persistActive()
    }

    /** 为某平台生成一个新账号 id：首次为平台名本身（兼容旧数据），之后为 "<PLATFORM>#2"、"<PLATFORM>#3"… */
    fun nextIdFor(platform: String): String {
        val keys = _accounts.value.keys
        if (keys.none { it == platform || it.startsWith(platform + "#") }) return platform
        var n = 2
        while (keys.contains(platform + "#" + n)) n++
        return platform + "#" + n
    }

    fun set(account: DriveAccount) {
        _accounts.value = _accounts.value + (account.id to account.copy(updatedAt = System.currentTimeMillis()))
        persist()
    }

    fun remove(id: String) {
        val platform = _accounts.value[id]?.platform
        _accounts.value = _accounts.value - id
        persist()
        // 删掉当前账号后回退到该平台第一个（active() 本身也会兜底）
        if (platform != null && _activeIds.value[platform] == id) {
            _activeIds.value = _activeIds.value - platform
            persistActive()
        }
    }
}

/** 登录结果消息 */
data class LoginOutcome(val ok: Boolean, val message: String)

/**
 * 六平台登录校验/保存（Cookie 或 JWT 粘贴）。网络校验失败返回失败原因。
 */
class DriveLogin(private val store: DriveAccountStore) {

    private val quarkApi = QuarkApi()
    private val baiduApi = BaiduApi()
    private val pan123Api = Pan123Api()
    private val xunleiApi = XunleiApi()

    // 迅雷短信登录的中间态（sendsms 返回，smslogin 需要）
    private var xunleiSmsCreditKey = ""
    private var xunleiSmsToken = ""

    fun account(id: String): DriveAccount? = store.account(id)

    /** 该平台当前选中的账号（解析与浏览取凭证都用它） */
    fun active(platform: String): DriveAccount? = store.active(platform)

    /** 新登录落库：该平台已有账号就新增一个 id 并切为当前，不覆盖旧账号 */
    private fun saveNew(account: DriveAccount): DriveAccount {
        val id = store.nextIdFor(account.platform)
        val saved = account.copy(id = id)
        store.set(saved)
        store.setActive(account.platform, id)
        return saved
    }

    suspend fun saveQuark(raw: String): LoginOutcome {
        val cookie = raw.trim()
        if (!QuarkConstants.isValidCookie(cookie)) return LoginOutcome(false, "Cookie 格式不完整（需含有效登录字段）")
        val nickname = quarkApi.fetchNickname(cookie) ?: "夸克用户"
        val saved = saveNew(DriveAccount(id = "QUARK", platform = DriveId.QUARK.name, nickname = nickname, cookie = cookie))
        // 回写合并后的 cookie 必须落在刚保存的那个账号上
        quarkApi.cookieSink = { merged, _ ->
            store.account(saved.id)?.let { if (it.cookie != merged) store.set(it.copy(cookie = merged)) }
        }
        return LoginOutcome(true, "夸克登录成功：" + nickname)
    }

    suspend fun saveUC(raw: String): LoginOutcome {
        val cookie = raw.trim()
        if (!UCConstants.isValidCookie(cookie)) return LoginOutcome(false, "Cookie 格式不完整")
        val nickname = com.yunx.app.data.network.UCApi().fetchNickname(cookie) ?: "UC用户"
        saveNew(DriveAccount(id = "UC", platform = DriveId.UC.name, nickname = nickname, cookie = cookie))
        return LoginOutcome(true, "UC 登录成功：" + nickname)
    }

    suspend fun saveBaidu(raw: String): LoginOutcome {
        val cookie = raw.trim()
        if (!BaiduConstants.isValidCookie(cookie)) return LoginOutcome(false, "Cookie 格式不完整（需含 BDUSS/STOKEN）")
        val nickname = baiduApi.fetchNickname(cookie) ?: "百度用户"
        saveNew(DriveAccount(id = "BAIDU", platform = DriveId.BAIDU.name, nickname = nickname, cookie = cookie))
        return LoginOutcome(true, "百度登录成功：" + nickname)
    }

    suspend fun saveC139(raw: String): LoginOutcome {
        val cookie = raw.trim()
        if (!C139Constants.isValidCookie(cookie)) return LoginOutcome(false, "Cookie 格式不完整")
        val nickname = C139Constants.extractAccount(cookie) ?: "139用户"
        saveNew(DriveAccount(
            id = "C139", platform = DriveId.C139.name, nickname = nickname,
            cookie = cookie,
            accessToken = C139Constants.extractAuthorization(cookie).orEmpty()
        ))
        return LoginOutcome(true, "139 登录成功：" + nickname)
    }

    suspend fun savePan123(raw: String): LoginOutcome {
        val token = raw.trim()
        if (token.isBlank()) return LoginOutcome(false, "Token 为空")
        val nickname = pan123Api.fetchNickname(token)
        if (nickname == null) return LoginOutcome(false, "Token 无效或已过期（请重新在网页登录后复制 authorToken）")
        saveNew(DriveAccount(id = "PAN123", platform = DriveId.PAN123.name, nickname = nickname, accessToken = token))
        return LoginOutcome(true, "123云盘登录成功：" + nickname)
    }

    /** 迅雷：导入 token（校验 JWT 有效期） */
    suspend fun saveXunleiTokens(access: String, refresh: String): LoginOutcome {
        val accessToken = access.trim()
        if (accessToken.isBlank()) return LoginOutcome(false, "access_token 为空")
        val exp = XunleiApi().jwtExp(accessToken)
        saveNew(DriveAccount(
            id = "XUNLEI", platform = DriveId.XUNLEI.name, nickname = "迅雷用户",
            accessToken = accessToken, refreshToken = refresh.trim()
        ))
        val now = System.currentTimeMillis() / 1000
        val hint = when {
            exp <= 0 -> ""
            exp < now -> "（token 已过期，下载时将自动刷新）"
            else -> "（有效期至 " + java.text.SimpleDateFormat("MM-dd HH:mm").format(java.util.Date(exp * 1000)) + "）"
        }
        return LoginOutcome(true, "迅雷登录成功：迅雷用户" + hint)
    }

    /** 迅雷 token 刷新后回写（保留其它字段；只回写取凭证用的那个账号） */
    fun updateXunleiTokens(access: String, refresh: String) {
        val cur = store.active("XUNLEI") ?: return
        store.set(cur.copy(accessToken = access, refreshToken = refresh))
    }

    /** 迅雷：发送短信验证码。返回是否已发出（errorDesc 非"短信已发送"视为失败） */
    suspend fun sendXunleiSms(mobile: String): LoginOutcome {
        val dev = XunleiDeviceFingerprint.deviceId()
        val step = xunleiApi.sendSms(mobile.trim(), dev)
        xunleiSmsCreditKey = step.smsCreditKey
        xunleiSmsToken = step.smsToken
        return if (step.needSms || step.message.contains("短信已发送") || step.message.isBlank()) {
            LoginOutcome(true, "短信已发送至 " + mobile.trim() + "，请查看手机")
        } else {
            LoginOutcome(false, step.message.ifBlank { "发送短信失败" })
        }
    }

    /** 迅雷：短信验证码登录 → 换 token 落库 */
    suspend fun xunleiSmsLogin(mobile: String, smsCode: String): LoginOutcome {
        val dev = XunleiDeviceFingerprint.deviceId()
        val step = xunleiApi.smsLogin(mobile.trim(), smsCode.trim(), xunleiSmsCreditKey, xunleiSmsToken, dev)
        if (step.sessionId.isBlank()) return LoginOutcome(false, step.message.ifBlank { "短信验证失败" })
        // 官方时序：smslogin → captcha/init → signin/token
        val captchaToken = xunleiApi.initCaptcha(dev, mobile.trim()) ?: ""
        val tokens = xunleiApi.exchangeToken(step.sessionId, dev, captchaToken)
        if (tokens == null) return LoginOutcome(false, "换取访问令牌失败，请重试")
        val nickname = step.nickname.ifBlank { "迅雷用户" }
        saveNew(DriveAccount(
            id = "XUNLEI", platform = DriveId.XUNLEI.name, nickname = nickname,
            accessToken = tokens.first, refreshToken = tokens.second,
            deviceId = dev, captchaToken = captchaToken
        ))
        return LoginOutcome(true, "迅雷登录成功：" + nickname)
    }

    /** 登录分发：UI 表单 → 平台保存校验 */
    /** 115 网盘：Cookie 需含 UID（其余 CID/KID/SEID 一并带上），用 fetchNickname 验一次 */
    suspend fun savePan115(raw: String): LoginOutcome {
        val cookie = raw.trim()
        if (!com.yunx.app.data.network.Pan115Constants.hasLoginCookie(cookie)) {
            return LoginOutcome(false, "Cookie 里没有 UID 字段，请重新复制完整的 115 登录 Cookie")
        }
        val nickname = runCatching { com.yunx.app.data.network.Pan115Api().fetchNickname(cookie) }.getOrNull()
            ?: "115用户"
        saveNew(DriveAccount(id = "PAN115", platform = DriveId.PAN115.name, nickname = nickname, cookie = cookie))
        return LoginOutcome(true, "115网盘登录成功：" + nickname)
    }

    /** 光鸭云盘：粘贴 access_token（或整段 Cookie，取其中的 access_token/token） */
    suspend fun saveGuangYa(raw: String): LoginOutcome {
        val value = raw.trim()
        if (value.isBlank()) return LoginOutcome(false, "请粘贴光鸭的 access_token 或 Cookie")
        // 整段 Cookie 里挑 token；纯 token 则原样使用
        val token = com.yunx.app.data.network.Pan115Constants.cookieValue(value, "access_token")
            ?: com.yunx.app.data.network.Pan115Constants.cookieValue(value, "token")
            ?: value
        saveNew(DriveAccount(id = "GUANGYA", platform = DriveId.GUANGYA.name, nickname = "光鸭用户", accessToken = token))
        return LoginOutcome(true, "光鸭云盘已保存凭证")
    }

    /** 蓝奏云：分享解析通常无需登录，账号仅用于个人盘；保存 Cookie 供后续使用 */
    suspend fun saveLanzou(raw: String): LoginOutcome {
        val cookie = raw.trim()
        if (cookie.isBlank()) return LoginOutcome(false, "请粘贴蓝奏账号 Cookie（可留空，公开分享无需登录）")
        saveNew(DriveAccount(id = "LANZOU", platform = DriveId.LANZOU.name, nickname = "蓝奏用户", cookie = cookie))
        return LoginOutcome(true, "蓝奏云已保存凭证")
    }

    /** 光鸭：账号密码登录（signIn → fetchAccountInfo），device 用于风控指纹 */
    suspend fun saveGuangYaPassword(account: String, password: String): LoginOutcome {
        if (account.isBlank() || password.isBlank()) return LoginOutcome(false, "请填写账号与密码")
        val api = com.yunx.app.data.network.GuangYaApi()
        val deviceId = com.yunx.app.data.network.GuangYaConstants.newDeviceId()
        val device = com.yunx.app.data.network.GuangYaDevice(
            deviceId = deviceId,
            deviceSign = com.yunx.app.data.network.GuangYaConstants.newDeviceSign(deviceId),
        )
        val tokens = runCatching { api.signIn(account.trim(), password, device) }.getOrElse {
            return LoginOutcome(false, "光鸭登录失败：" + (it.message ?: "账号或密码不正确"))
        }
        val info = runCatching { api.fetchAccountInfo(tokens.accessToken, device) }.getOrNull()
        val nickname = info?.nickname?.takeIf { it.isNotBlank() } ?: account.trim()
        saveNew(
            DriveAccount(
                id = "GUANGYA", platform = DriveId.GUANGYA.name, nickname = nickname,
                accessToken = tokens.accessToken, refreshToken = tokens.refreshToken, deviceId = deviceId,
            )
        )
        return LoginOutcome(true, "光鸭云盘登录成功：" + nickname)
    }

    /** 蓝奏云：账号密码登录换 Cookie */
    suspend fun saveLanzouPassword(account: String, password: String): LoginOutcome {
        if (account.isBlank() || password.isBlank()) return LoginOutcome(false, "请填写账号与密码（公开分享无需登录）")
        val cookie = runCatching { com.yunx.app.data.network.LanzouApi().login(account.trim(), password) }.getOrElse {
            return LoginOutcome(false, "蓝奏登录失败：" + (it.message ?: "账号或密码不正确"))
        }
        saveNew(DriveAccount(id = "LANZOU", platform = DriveId.LANZOU.name, nickname = account.trim(), cookie = cookie))
        return LoginOutcome(true, "蓝奏云登录成功：" + account.trim())
    }

    /** 蓝奏云优享版：账号密码登录（uuid 复用，避免被当成新设备） */
    suspend fun saveILanzouPassword(account: String, password: String): LoginOutcome {
        if (account.isBlank() || password.isBlank()) return LoginOutcome(false, "请填写账号与密码")
        val repo = com.yunx.app.data.repository.ILanzouAccountRepository()
        val entity = runCatching { repo.login(account.trim(), password) }.getOrElse {
            return LoginOutcome(false, "优享蓝奏登录失败：" + (it.message ?: "账号或密码不正确"))
        }
        saveNew(
            DriveAccount(
                id = "ILANZOU", platform = DriveId.ILANZOU.name,
                nickname = entity.nickname.takeIf { it.isNotBlank() } ?: account.trim(),
                accessToken = entity.appToken, deviceId = entity.uuid,
            )
        )
        return LoginOutcome(true, "优享蓝奏登录成功：" + (entity.nickname.ifBlank { account.trim() }))
    }

    suspend fun save(id: String, values: Map<String, String>): LoginOutcome {
        val account = values["account"].orEmpty()
        val password = values["password"].orEmpty()
        if (account.isNotBlank() && password.isNotBlank()) {
            return when (id) {
                    DriveId.GUANGYA.name -> saveGuangYaPassword(account, password)
                DriveId.LANZOU.name -> saveLanzouPassword(account, password)
                DriveId.ILANZOU.name -> saveILanzouPassword(account, password)
                else -> LoginOutcome(false, "该平台暂不支持账号密码登录，请粘贴 Cookie / Token")
            }
        }
        return when (id) {
            DriveId.QUARK.name -> saveQuark(values["raw"].orEmpty())
            DriveId.UC.name -> saveUC(values["raw"].orEmpty())
            DriveId.BAIDU.name -> saveBaidu(values["raw"].orEmpty())
            DriveId.C139.name -> saveC139(values["raw"].orEmpty())
            DriveId.PAN123.name -> savePan123(values["raw"].orEmpty())
            DriveId.XUNLEI.name -> saveXunleiTokens(values["access"].orEmpty(), values["refresh"].orEmpty())
            DriveId.PAN115.name -> savePan115(values["raw"].orEmpty())
        DriveId.GUANGYA.name -> saveGuangYa(values["raw"].orEmpty())
            DriveId.LANZOU.name -> saveLanzou(values["raw"].orEmpty())
            DriveId.ILANZOU.name -> LoginOutcome(false, "优享蓝奏请用「账号密码」方式登录")
            else -> LoginOutcome(false, "未知平台")
        }
    }

    fun logout(id: String) = store.remove(id)
}
