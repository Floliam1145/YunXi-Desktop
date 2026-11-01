/*
 * YunX Desktop - AGPL-3.0.
 * 上传控制器：把上游同步来的 UploadIo / UploadSource 接到桌面 UI 上。
 * 选择本地文件（AWT FileDialog，无需额外依赖）→ 逐文件上传 → 回报进度 / 成功 / 失败。
 */
package com.yunx.desktop.app

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.yunx.app.data.network.BaiduApi
import com.yunx.app.data.network.GuangYaApi
import com.yunx.app.data.network.Pan115Api
import com.yunx.app.data.upload.UploadIo
import com.yunx.app.data.upload.UploadPhase
import com.yunx.app.data.upload.UploadSource
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.awt.FileDialog
import java.awt.Frame
import java.io.File

/** 一个上传条目的可观察状态 */
class UploadItem(
    val id: Long,
    val name: String,
    val size: Long,
) {
    var sent by mutableStateOf(0L)
    var phase by mutableStateOf(UploadPhase.PREPARING)
    var done by mutableStateOf(false)
    var error by mutableStateOf<String?>(null)
}

class UploadController(private val login: DriveLogin) {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    val items = mutableStateListOf<UploadItem>()
    var busy by mutableStateOf(false); private set

    /** 哪些网盘已接入上传（与上游 `*Api.upload` 同步） */
    fun supports(drive: DriveId): Boolean = when (drive) {
        DriveId.PAN115, DriveId.GUANGYA, DriveId.BAIDU, DriveId.LANZOU, DriveId.ILANZOU -> true
        else -> false
    }

    /** 弹系统文件选择框（可多选），把选中的文件上传到 [dirToken] 目录 */
    fun pickAndUpload(drive: DriveId, dirToken: String, onMessage: (String) -> Unit) {
        if (!supports(drive)) { onMessage("该网盘暂不支持上传"); return }
        val files = chooseFiles()
        if (files.isEmpty()) return
        busy = true
        files.forEach { file ->
            val item = UploadItem(System.nanoTime(), file.name, file.length())
            items.add(item)
            scope.launch { runUpload(drive, dirToken, file, item, onMessage) }
        }
    }

    private suspend fun runUpload(
        drive: DriveId,
        dirToken: String,
        file: File,
        item: UploadItem,
        onMessage: (String) -> Unit,
    ) {
        try {
            val source = UploadSource.from(file)
            val io = UploadIo(
                file = source,
                clientProvider = { com.yunx.app.data.network.HttpClients.downloadClient() },
                onProgress = { phase, sent ->
                    item.phase = phase
                    if (sent > 0) item.sent = sent
                },
            )
            val cookie = credential(drive)
            when (drive) {
                DriveId.PAN115 -> Pan115Api().upload(io, source, dirToken.ifBlank { "0" }, cookie)
                DriveId.GUANGYA -> GuangYaApi().upload(io, source, dirToken.ifBlank { "0" }, cookie)
                DriveId.BAIDU -> BaiduApi().upload(io, source, dirToken, cookie)
                DriveId.LANZOU -> {
                    val api = com.yunx.app.data.network.LanzouApi()
                    val params = api.fetchLoginParams(cookie)
                        ?: throw IllegalStateException("获取蓝奏登录参数失败，请重新登录")
                    api.upload(
                        io = io,
                        file = source,
                        parentFolderId = dirToken.ifBlank { com.yunx.app.data.network.LanzouConstants.ROOT_FOLDER_ID },
                        cookie = cookie,
                        uid = params.uid,
                        vei = params.vei,
                    )
                }
                DriveId.ILANZOU -> {
                    val acc = login.account("ILANZOU") ?: throw IllegalStateException("请先登录优享蓝奏")
                    com.yunx.app.data.network.ILanzouApi().upload(
                        io = io,
                        file = source,
                        folderId = dirToken.ifBlank { com.yunx.app.data.network.ILanzouConstants.ROOT_FOLDER_ID },
                        appToken = acc.accessToken,
                        uuid = acc.deviceId,
                    )
                }
                else -> error("unsupported")
            }
            item.done = true
            item.sent = item.size
            withContext(Dispatchers.Default) { onMessage("上传完成：" + file.name) }
        } catch (t: Throwable) {
            item.error = t.message ?: t.javaClass.simpleName
            withContext(Dispatchers.Default) { onMessage("上传失败：" + file.name + " — " + (t.message ?: "")) }
        } finally {
            if (items.all { it.done || it.error != null }) busy = false
        }
    }

    private fun credential(drive: DriveId): String = when (drive) {
        DriveId.PAN115 -> login.account("PAN115")?.cookie.orEmpty()
        DriveId.GUANGYA -> login.account("GUANGYA")?.accessToken.orEmpty()
        DriveId.BAIDU -> login.account("BAIDU")?.cookie.orEmpty()
        DriveId.LANZOU -> login.account("LANZOU")?.cookie.orEmpty()
        DriveId.ILANZOU -> login.account("ILANZOU")?.accessToken.orEmpty()
        else -> ""
    }

    fun clearFinished() = items.removeAll { it.done || it.error != null }

    /** 系统文件选择框（阻塞模态；调用方在 UI 线程点按钮触发） */
    private fun chooseFiles(): List<File> {
        val dialog = FileDialog(null as Frame?, "选择要上传的文件", FileDialog.LOAD)
        dialog.isMultipleMode = true
        dialog.isVisible = true
        return dialog.files?.toList().orEmpty()
    }
}
