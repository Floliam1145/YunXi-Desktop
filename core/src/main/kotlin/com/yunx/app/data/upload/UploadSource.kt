/*
 * YunX Desktop - AGPL-3.0.
 * 桌面版上传源：替代上游基于 SAF（Uri + ContentResolver + ParcelFileDescriptor）的实现。
 * 语义保持一致：可读区间、能报大小、能报文件名与 MIME —— 各家上传协议都必须先知道 size。
 */
package com.yunx.app.data.upload

import java.io.File
import java.io.FilterInputStream
import java.io.InputStream
import java.io.RandomAccessFile

data class UploadSource(
    val file: File,
    val name: String,
    val size: Long,
    val mimeType: String,
) {
    /** 按 [start, end) 区间读取本地文件（阻塞，调用方负责切 IO 线程） */
    fun open(start: Long = 0L, end: Long = size): InputStream {
        val raf = RandomAccessFile(file, "r")
        raf.seek(start)
        return BoundedInputStream(raf, end - start)
    }

    companion object {
        /** 从本地文件构造上传源 */
        fun from(file: File, mimeType: String = guessMime(file.name)): UploadSource =
            UploadSource(file = file, name = file.name, size = file.length(), mimeType = mimeType)

        private fun guessMime(name: String): String {
            val ext = name.substringAfterLast('.', "").lowercase()
            return when (ext) {
                "jpg", "jpeg" -> "image/jpeg"
                "png" -> "image/png"
                "gif" -> "image/gif"
                "webp" -> "image/webp"
                "mp4" -> "video/mp4"
                "mkv" -> "video/x-matroska"
                "mp3" -> "audio/mpeg"
                "flac" -> "audio/flac"
                "pdf" -> "application/pdf"
                "zip" -> "application/zip"
                "apk" -> "application/vnd.android.package-archive"
                "txt", "md", "log" -> "text/plain"
                "json" -> "application/json"
                else -> "application/octet-stream"
            }
        }
    }
}

/** 只允许读出前 [remaining] 个字节：定长请求体/multipart 必须按声明长度收尾 */
private class BoundedInputStream(
    private val raf: RandomAccessFile,
    private var remaining: Long,
) : FilterInputStream(null) {

    override fun read(): Int {
        if (remaining <= 0) return -1
        val value = raf.read()
        if (value >= 0) remaining--
        return value
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        if (remaining <= 0) return -1
        val want = minOf(length.toLong(), remaining).toInt()
        val count = raf.read(buffer, offset, want)
        if (count > 0) remaining -= count
        return count
    }

    override fun close() = raf.close()
}
