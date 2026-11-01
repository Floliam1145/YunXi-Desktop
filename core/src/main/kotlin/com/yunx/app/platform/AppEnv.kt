/*
 * YunX Desktop - AGPL-3.0.
 * 桌面平台环境：替代 Android 的 Context。
 *
 * 上游业务层大量使用 `context.getSharedPreferences(...)` 与 `context.filesDir`。
 * 桌面端把这些收敛到一处：数据目录 + 一个 JSON 文件的键值存储（语义等价于 SharedPreferences，
 * 读改写同步落盘），这样搬运上游文件时只需把 `context` 参数换成 [AppEnv.prefs]。
 */
package com.yunx.app.platform

import java.io.File

object AppEnv {

    @Volatile
    private var installed: File? = null

    /** 应用数据目录；未显式安装时退回 ~/.yunx-desktop（与实际打包路径一致） */
    fun dataDir(): File = installed
        ?: File(System.getProperty("user.home"), ".yunx-desktop").apply { mkdirs() }

    /** 桌面端启动时调用一次，把数据目录交给业务层（幂等） */
    fun install(dir: File) {
        installed = dir.apply { mkdirs() }
    }

    /** 一个具名键值存储，等价于 SharedPreferences 文件 */
    fun prefs(name: String): Prefs = Prefs(File(dataDir(), "prefs/$name.json"))
}

/** 极简键值存储：JSON 对象 + 同步落盘（无第三方依赖） */
class Prefs(private val file: File) {

    private val lock = Any()
    private val values: MutableMap<String, String> = load()

    private fun load(): MutableMap<String, String> = runCatching {
        val text = file.takeIf { it.isFile }?.readText(Charsets.UTF_8) ?: return mutableMapOf()
        val json = org.json.JSONObject(text)
        val out = mutableMapOf<String, String>()
        json.keys().forEach { key -> out[key] = json.optString(key) }
        out
    }.getOrElse { mutableMapOf() }

    fun getString(key: String, def: String? = null): String? = synchronized(lock) { values[key] ?: def }
    fun getBoolean(key: String, def: Boolean = false): Boolean = getString(key)?.toBooleanStrictOrNull() ?: def
    fun getInt(key: String, def: Int = 0): Int = getString(key)?.toIntOrNull() ?: def
    fun getLong(key: String, def: Long = 0L): Long = getString(key)?.toLongOrNull() ?: def
    fun getFloat(key: String, def: Float = 0f): Float = getString(key)?.toFloatOrNull() ?: def
    fun putBoolean(key: String, value: Boolean) = putString(key, value.toString())
    fun putInt(key: String, value: Int) = putString(key, value.toString())
    fun putLong(key: String, value: Long) = putString(key, value.toString())
    fun putFloat(key: String, value: Float) = putString(key, value.toString())

    fun putString(key: String, value: String) = synchronized(lock) { values[key] = value; flush() }

    fun remove(key: String) = synchronized(lock) { values.remove(key); flush() }

    fun contains(key: String): Boolean = synchronized(lock) { values.containsKey(key) }

    private fun flush() {
        runCatching {
            file.parentFile?.mkdirs()
            val json = org.json.JSONObject()
            values.forEach { (k, v) -> json.put(k, v) }
            file.writeText(json.toString(), Charsets.UTF_8)
        }
    }
}
