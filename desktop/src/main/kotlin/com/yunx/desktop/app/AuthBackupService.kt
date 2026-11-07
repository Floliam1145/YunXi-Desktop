/*
 * YunX Desktop - AGPL-3.0.
 * 认证信息备份服务：把网盘账号（dataDir()/accounts.json）与视频平台 Cookie
 * （dataDir()/prefs/video_accounts.json）打包成一份 JSON，经 AuthCrypto（AES-GCM + PBKDF2）
 * 加密后落盘；导入时解密 → 校验结构 → 先备份原文件再写回。
 *
 * JSON 结构与上游 YunX Android v1.3.1 的 AuthBackupManager 同构，两端备份可互相导入：
 *   { "app": "yunx_auth_backup", "version": 1, "exportedAt": <毫秒>,
 *     "accounts": [ { "platform": "quark", "cookie": "...", "nickname": "...", "updatedAt": ... },
 *                   { "platform": "video:BILIBILI", "cookie": "...", "updatedAt": ... } ] }
 * 网盘账号与视频 Cookie 混在同一个 accounts 数组里，靠 platform 前缀 "video:" 区分（与上游一致；
 * "video:" 不会与任何网盘 platform 撞名）。
 *
 * 与上游的差异（桌面端存储不同，不是加密方案差异）：
 * - 上游写 Room 的多张 DAO 表、且额外备份 githubToken（Keystore）；桌面端只有两个 JSON 文件，无 GitHub Token；
 * - 上游网盘实体还有 authorization / deviceSign / account / uuid / password / authType / isPrimary / remark
 *   等平台专属字段，桌面端 DriveAccount 没有对应槽位，导入时忽略这些多余字段、导出也不产生它们；
 * - 视频平台桌面端每个平台只存一条 Cookie（键名 cookie_<平台枚举名小写>），不支持同平台多账号。
 *
 * 【重要：写回后的内存缓存】本服务直接改文件；DriveAccountStore（StateFlow）与 AppEnv.prefs（内存 Map）
 * 都持有自己的缓存，下一轮接设置页 UI 时，导入成功后必须让二者重新加载（或提示用户重启应用），
 * 否则界面仍显示导入前的账号，且下一次 set() 会把文件覆盖回旧内容。
 */
package com.yunx.desktop.app

import com.yunx.app.data.backup.AuthCrypto
import com.yunx.app.data.network.video.VideoPlatform
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * 导入结果。
 * @param ok 是否导入成功（解密失败 / 结构不合法 / 文件不存在均为 false）
 * @param driveCount 写回的网盘账号条数
 * @param videoCount 写回的视频平台 Cookie 条数
 * @param message 可直接展示给用户的中文原因 / 摘要（不含口令）
 */
data class ImportResult(
    val ok: Boolean,
    val driveCount: Int = 0,
    val videoCount: Int = 0,
    val message: String = "",
)

/**
 * 认证备份服务。
 * @param accountsFile 网盘账号文件，实际传 AppServices.dataDir()/accounts.json
 * @param videoAccountsFile 视频 Cookie 文件，实际传 AppServices.dataDir()/prefs/video_accounts.json
 */
class AuthBackupService(
    private val accountsFile: File,
    private val videoAccountsFile: File,
) {

    private companion object {
        /** 备份 JSON 的 app 标记与版本号，与上游 AuthBackupManager 完全一致 */
        const val APP_TAG = "yunx_auth_backup"
        const val VERSION = 1

        /** 视频平台在备份里的前缀：哔哩哔哩存成 `video:BILIBILI`（与上游 AuthBackupManager 一致） */
        const val VIDEO_PREFIX = "video:"

        /** 桌面端视频 Cookie 的键前缀（见 VideoAccountRepository：`cookie_` + 平台枚举名小写） */
        const val VIDEO_KEY_PREFIX = "cookie_"

        /** 备份文件扩展名；写在网盘账号文件所在的数据目录里 */
        const val BACKUP_SUFFIX = ".yunxauth"

        /** 原文件备份后缀：accounts.json → accounts.json.bak */
        const val ORIGINAL_BAK_SUFFIX = ".bak"

        /** 与 AuthCrypto 一致：口令至少 8 位 */
        const val MIN_PASSWORD_LENGTH = 8
    }

    /** 数据目录 = accounts.json 所在目录（导出的备份文件也写在这里） */
    private val dataDir: File get() = accountsFile.absoluteFile.parentFile ?: File(".")

    /**
     * 导出认证信息：打包 → 加密 → 写入 `dataDir/auth_backup_yyyyMMdd_HHmmss.yunxauth`。
     * @param password 备份口令（至少 8 位，否则返回 null）
     * @param onlyLoggedIn true=只导出凭证可用的平台（网盘要求 cookie/accessToken 非空）；false=导出全部记录
     * @return 写出的文件；口令过短 / IO 异常 / 加密异常一律返回 null
     */
    fun export(password: String, onlyLoggedIn: Boolean): File? {
        if (password.length < MIN_PASSWORD_LENGTH) return null
        return runCatching {
            val encrypted = AuthCrypto.encrypt(buildExportJson(onlyLoggedIn), password)
            val file = File(dataDir, "auth_backup_${timestamp()}$BACKUP_SUFFIX")
            file.parentFile?.mkdirs()
            file.writeText(encrypted, Charsets.UTF_8)
            file
        }.getOrNull()
    }

    /**
     * 导入认证信息：解密 → 校验结构 → 备份原文件 → 合并写回两个存储文件。
     * 解密失败 / 结构不合法时**不改动任何本地文件**，失败原因在 [ImportResult.message]。
     */
    fun import(file: File, password: String): ImportResult {
        if (!file.isFile) return ImportResult(ok = false, message = "备份文件不存在或不可读")

        val plain = runCatching { AuthCrypto.decrypt(file.readText(Charsets.UTF_8), password) }
            .getOrElse { return ImportResult(ok = false, message = "口令错误或备份文件已损坏，解密失败") }

        val root = runCatching { JSONObject(plain) }
            .getOrElse { return ImportResult(ok = false, message = "备份内容不是合法 JSON，文件可能已损坏") }
        if (root.optString("app") != APP_TAG) {
            return ImportResult(ok = false, message = "不是有效的云析认证备份文件")
        }
        val accounts = root.optJSONArray("accounts")
            ?: return ImportResult(ok = false, message = "备份文件缺少 accounts 字段")

        val drives = LinkedHashMap<String, JSONObject>()   // 键 = DriveId.name
        val videos = LinkedHashMap<String, String>()       // 键 = VideoPlatform.name，值 = Cookie
        for (i in 0 until accounts.length()) {
            val obj = accounts.optJSONObject(i) ?: continue
            val platform = obj.optString("platform")
            if (platform.startsWith(VIDEO_PREFIX)) {
                val name = platform.removePrefix(VIDEO_PREFIX)
                // 只恢复本版本仍认识的平台：枚举被改名/删除后，旧备份不会写进谁也读不到的孤儿键
                val video = VideoPlatform.entries.firstOrNull { it.name.equals(name, ignoreCase = true) } ?: continue
                val cookie = obj.optString("cookie")
                if (cookie.isNotBlank()) videos[video.name] = cookie
            } else {
                val drive = DriveId.entries.firstOrNull { it.name.equals(platform, ignoreCase = true) } ?: continue
                val cookie = obj.optString("cookie")
                val token = obj.optString("accessToken")
                if (cookie.isBlank() && token.isBlank()) continue
                drives[drive.name] = JSONObject()
                    .put("id", drive.name)
                    .put("platform", drive.name)
                    .put("nickname", obj.optString("nickname"))
                    .put("cookie", cookie)
                    .put("accessToken", token)
                    .put("refreshToken", obj.optString("refreshToken"))
                    .put("deviceId", obj.optString("deviceId"))
                    .put("captchaToken", obj.optString("captchaToken"))
                    .put("updatedAt", obj.optLong("updatedAt", System.currentTimeMillis()))
            }
        }
        if (drives.isEmpty() && videos.isEmpty()) {
            return ImportResult(ok = false, message = "备份内没有可导入的账号，本地数据未改动")
        }

        // 写回前先备份原文件，避免坏数据把现有账号冲掉
        backupOriginals()
        if (drives.isNotEmpty()) writeDriveAccounts(drives)
        if (videos.isNotEmpty()) writeVideoCookies(videos)

        return ImportResult(
            ok = true,
            driveCount = drives.size,
            videoCount = videos.size,
            message = "已导入 ${drives.size} 个网盘账号、${videos.size} 个视频平台 Cookie" +
                "（原文件已备份为 *$ORIGINAL_BAK_SUFFIX）",
        )
    }

    // ---- 导出：读两个存储文件 → 上游同构 JSON ----

    private fun buildExportJson(onlyLoggedIn: Boolean): String {
        val accounts = JSONArray()
        readDriveAccounts().forEach { a ->
            val cookie = a.optString("cookie")
            val token = a.optString("accessToken")
            // DriveAccount.platform 存 DriveId 枚举名（QUARK…），备份里与上游一致用小写（quark…）
            val platform = a.optString("platform").lowercase()
            if (platform.isBlank()) return@forEach
            if (onlyLoggedIn && cookie.isBlank() && token.isBlank()) return@forEach
            accounts.put(
                JSONObject()
                    .put("platform", platform)
                    .put("cookie", cookie)
                    .put("accessToken", token)
                    .put("refreshToken", a.optString("refreshToken"))
                    .put("deviceId", a.optString("deviceId"))
                    .put("captchaToken", a.optString("captchaToken"))
                    .put("nickname", a.optString("nickname"))
                    .put("updatedAt", a.optLong("updatedAt", System.currentTimeMillis()))
            )
        }
        readVideoCookies().forEach { (platform, cookie) ->
            if (cookie.isBlank()) return@forEach
            accounts.put(
                JSONObject()
                    .put("platform", VIDEO_PREFIX + platform.name)
                    .put("cookie", cookie)
                    .put("updatedAt", System.currentTimeMillis())
            )
        }
        return JSONObject()
            .put("app", APP_TAG)
            .put("version", VERSION)
            .put("exportedAt", System.currentTimeMillis())
            .put("accounts", accounts)
            .toString(2)
    }

    private fun readDriveAccounts(): List<JSONObject> = runCatching {
        val arr = JSONArray(accountsFile.readText(Charsets.UTF_8))
        (0 until arr.length()).mapNotNull { arr.optJSONObject(it) }
    }.getOrDefault(emptyList())

    /** 读视频 Cookie：键名 cookie_<平台枚举名小写> → VideoPlatform + Cookie */
    private fun readVideoCookies(): Map<VideoPlatform, String> = runCatching {
        val json = JSONObject(videoAccountsFile.readText(Charsets.UTF_8))
        buildMap {
            VideoPlatform.entries.forEach { platform ->
                val value = json.optString(VIDEO_KEY_PREFIX + platform.name.lowercase())
                if (value.isNotBlank()) put(platform, value)
            }
        }
    }.getOrDefault(emptyMap())

    // ---- 导入：写回两个存储文件（保留未涉及的其他记录） ----

    /** accounts.json 是 JSONArray，按 id 合并：导入的覆盖同 id 记录，其余记录保持原样 */
    private fun writeDriveAccounts(imported: Map<String, JSONObject>) {
        val merged = LinkedHashMap<String, JSONObject>()
        readDriveAccounts().forEach { a ->
            val id = a.optString("id")
            if (id.isNotBlank()) merged[id] = a
        }
        merged.putAll(imported)
        val arr = JSONArray()
        merged.values.forEach { arr.put(it) }
        accountsFile.parentFile?.mkdirs()
        accountsFile.writeText(arr.toString(2), Charsets.UTF_8)
    }

    /** prefs/video_accounts.json 是扁平 JSONObject（键 cookie_<平台枚举名小写>），按键合并 */
    private fun writeVideoCookies(imported: Map<String, String>) {
        val json = runCatching { JSONObject(videoAccountsFile.readText(Charsets.UTF_8)) }.getOrElse { JSONObject() }
        imported.forEach { (platform, cookie) -> json.put(VIDEO_KEY_PREFIX + platform.lowercase(), cookie) }
        videoAccountsFile.parentFile?.mkdirs()
        videoAccountsFile.writeText(json.toString(2), Charsets.UTF_8)
    }

    /** 把现有存储文件复制成 `<原文件名>.bak`；文件不存在时跳过 */
    private fun backupOriginals() {
        listOf(accountsFile, videoAccountsFile).forEach { f ->
            if (!f.isFile) return@forEach
            runCatching { f.copyTo(File(f.absoluteFile.parentFile, f.name + ORIGINAL_BAK_SUFFIX), overwrite = true) }
        }
    }

    private fun timestamp(): String = SimpleDateFormat("yyyyMMdd_HHmmss", Locale.getDefault()).format(Date())
}
