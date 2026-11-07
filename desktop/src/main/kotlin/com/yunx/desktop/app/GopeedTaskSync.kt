/*
 * YunX Desktop - AGPL-3.0.
 * 外部引擎（Gopeed）任务同步：任务交给 Gopeed 之后本机不再参与下载，
 * 只有轮询 GET /api/v1/tasks 才能知道进度、完成与失败，并把结果写回本地任务表。
 *
 * 状态映射（已核实的 Gopeed 任务结构）：
 *   status == "done"            → 本机 STATUS_COMPLETED，savePath = meta.opts.path + 分隔符 + 文件名，弹一次通知
 *   status 含 "error"           → 本机 STATUS_FAILED，errorMsg = "Gopeed 下载失败"
 *   running / pause / 其它      → 保持 STATUS_EXTERNAL，只同步已下载大小与总大小
 *
 * 两个约束：
 *   · 没有 STATUS_EXTERNAL 任务时本轮直接返回，不向引擎发请求；
 *   · 引擎不可用/网络失败时静默跳过本轮，同一个错误只记一条诊断日志（每 3 秒刷屏会把日志淹掉）。
 */
package com.yunx.desktop.app

import com.yunx.app.data.db.DownloadTaskDao
import com.yunx.app.data.db.DownloadTaskEntity
import com.yunx.app.util.DiagnosticLog
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * @param baseUrlProvider 引擎 REST 地址；null = 引擎没起（本轮跳过）
 * @param notifier        Windows 通知（标题, 正文）；由 AppServices 接到托盘气泡上
 * @param tokenProvider   API Token（引擎没开鉴权时为空串）
 */
class GopeedTaskSync(
    private val dao: DownloadTaskDao,
    private val baseUrlProvider: () -> String?,
    private val notifier: (String, String) -> Unit,
    private val tokenProvider: () -> String = { "" },
) {
    private var job: Job? = null

    /** 已经记过日志的错误：同一个错误只记一次，恢复正常后清空 */
    private var lastError: String? = null

    fun start(scope: CoroutineScope) {
        if (job?.isActive == true) return
        job = scope.launch(Dispatchers.IO) {
            while (isActive) {
                try {
                    syncOnce()
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    warnOnce(e.message ?: e.javaClass.simpleName)
                }
                delay(INTERVAL_MS)
            }
        }
    }

    fun stop() {
        job?.cancel()
        job = null
    }

    private suspend fun syncOnce() {
        // 1. 本地取待跟踪任务：没有就跳过，完全不碰引擎接口。
        //    也包含「没有 externalTaskId」的老任务（升级前提交的），下面按文件名兜底认领
        val pending = dao.observeAll().first()
            .filter { it.status == DownloadTaskEntity.STATUS_EXTERNAL }
        if (pending.isEmpty()) return
        val baseUrl = baseUrlProvider()?.takeIf { it.isNotBlank() }
        if (baseUrl == null) {
            warnOnce("Gopeed 引擎未就绪")
            return
        }
        // 2. 一次拿全量任务：优先按 id 匹配，旧任务（没记 id）按文件名兜底
        val remote = GopeedClient(baseUrl, tokenProvider()).tasks().getOrElse { err ->
            warnOnce(err.message ?: err.javaClass.simpleName)
            return
        }
        lastError = null
        val byId = remote.associateBy { it.id }
        val byName = remote.associateBy { it.name }
        pending.forEach { local ->
            val r = byId[local.externalTaskId]
                ?: byName[local.fileName]
                ?: return@forEach
            // 目标目录：meta.opts.path 优先；引擎没回就沿用本机记的目录（提交时写入的「目录 + 分隔符」）
            val dir = r.saveDir.trimEnd(File.separatorChar, '/').ifBlank {
                local.savePath.trimEnd(File.separatorChar, '/')
            }
            val fileName = r.name.ifBlank { local.fileName }
            val downloaded = r.downloaded.coerceAtLeast(0L)
            val total = if (r.totalSize > 0) r.totalSize else local.totalSize
            when {
                r.status == "done" -> {
                    val path = if (dir.isBlank()) fileName else dir + File.separator + fileName
                    dao.complete(local.id, DownloadTaskEntity.STATUS_COMPLETED, path)
                    if (downloaded != local.downloadedSize || total != local.totalSize) {
                        dao.updateProgress(local.id, DownloadTaskEntity.STATUS_COMPLETED, downloaded, total)
                    }
                    // 状态已经离开 STATUS_EXTERNAL，下一轮不会再匹配到 → 天然只通知一次
                    notifier("下载完成", fileName)
                }

                r.status.contains("error", ignoreCase = true) -> {
                    dao.updateStatus(local.id, DownloadTaskEntity.STATUS_FAILED)
                    dao.updateError(local.id, "Gopeed 下载失败")
                }

                else -> if (downloaded != local.downloadedSize || total != local.totalSize) {
                    dao.updateProgress(local.id, DownloadTaskEntity.STATUS_EXTERNAL, downloaded, total)
                }
            }
        }
    }

    private fun warnOnce(message: String) {
        if (message == lastError) return
        lastError = message
        DiagnosticLog.warn(DiagnosticLog.NETWORK, "gopeed_sync_failed", message)
    }

    private companion object {
        /** 轮询间隔：3 秒（完成到界面可见的最坏延时） */
        const val INTERVAL_MS = 3_000L
    }
}
