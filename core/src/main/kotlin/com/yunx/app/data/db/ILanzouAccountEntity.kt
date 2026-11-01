/*
 * YunX Desktop - AGPL-3.0.
 * 上游这里是 Room 实体（@Entity(tableName = "ilanzou_account")）。桌面端没有 Room，
 * 字段与上游保持一致，由 [com.yunx.app.data.repository.ILanzouAccountRepository] 用 JSON 存储。
 */
package com.yunx.app.data.db

data class ILanzouAccountEntity(
    val id: String = "ilanzou",
    val appToken: String = "",
    val uuid: String = "",
    val account: String = "",
    val password: String = "",
    val userId: String = "",
    val nickname: String = "",
    val updatedAt: Long = System.currentTimeMillis(),
    val isPrimary: Boolean = false,
    val remark: String = "",
)
