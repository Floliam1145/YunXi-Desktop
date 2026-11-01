/*
 * YunX Desktop - AGPL-3.0.
 * 上游用 Room DAO 持久化优享蓝奏账号；桌面端改为 AppEnv.prefs（JSON 键值），
 * 对外仍是同样的方法：getAccount() / login() / save() / clear()。
 */
package com.yunx.app.data.repository

import com.yunx.app.data.db.ILanzouAccountEntity
import com.yunx.app.data.network.ILanzouApi
import com.yunx.app.platform.AppEnv
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

class ILanzouAccountRepository(private val api: ILanzouApi = ILanzouApi()) {

    private val prefs = AppEnv.prefs("ilanzou_account")

    /** 读取已保存账号；没登录过返回 null */
    suspend fun getAccount(): ILanzouAccountEntity? = withContext(Dispatchers.IO) {
        val token = prefs.getString(KEY_TOKEN, "").orEmpty()
        val uuid = prefs.getString(KEY_UUID, "").orEmpty()
        val account = prefs.getString(KEY_ACCOUNT, "").orEmpty()
        if (token.isBlank() && account.isBlank()) return@withContext null
        ILanzouAccountEntity(
            appToken = token,
            uuid = uuid,
            account = account,
            userId = prefs.getString(KEY_USER_ID, "").orEmpty(),
            nickname = prefs.getString(KEY_NICKNAME, "").orEmpty(),
            updatedAt = prefs.getString(KEY_UPDATED, "").orEmpty().toLongOrNull() ?: 0L,
        )
    }

    /** 账号密码登录：uuid 复用已保存的值（优享对设备指纹敏感） */
    suspend fun login(account: String, password: String): ILanzouAccountEntity = withContext(Dispatchers.IO) {
        val existing = getAccount()
        val uuid = existing?.uuid?.takeIf { it.isNotBlank() } ?: api.getUuid()
        val token = api.login(account, password, uuid)
        val info = api.fetchAccountInfo(token, uuid)
        val entity = ILanzouAccountEntity(
            appToken = token,
            uuid = uuid,
            account = account,
            userId = info?.userId.orEmpty(),
            nickname = info?.nickname?.takeIf { it.isNotBlank() } ?: account,
            updatedAt = System.currentTimeMillis(),
        )
        save(entity)
        entity
    }

    suspend fun save(entity: ILanzouAccountEntity) = withContext(Dispatchers.IO) {
        prefs.putString(KEY_TOKEN, entity.appToken)
        prefs.putString(KEY_UUID, entity.uuid)
        prefs.putString(KEY_ACCOUNT, entity.account)
        prefs.putString(KEY_USER_ID, entity.userId)
        prefs.putString(KEY_NICKNAME, entity.nickname)
        prefs.putString(KEY_UPDATED, entity.updatedAt.toString())
    }

    suspend fun clear() = withContext(Dispatchers.IO) {
        listOf(KEY_TOKEN, KEY_UUID, KEY_ACCOUNT, KEY_USER_ID, KEY_NICKNAME, KEY_UPDATED)
            .forEach { prefs.remove(it) }
    }

    private companion object {
        const val KEY_TOKEN = "app_token"
        const val KEY_UUID = "uuid"
        const val KEY_ACCOUNT = "account"
        const val KEY_USER_ID = "user_id"
        const val KEY_NICKNAME = "nickname"
        const val KEY_UPDATED = "updated_at"
    }
}
