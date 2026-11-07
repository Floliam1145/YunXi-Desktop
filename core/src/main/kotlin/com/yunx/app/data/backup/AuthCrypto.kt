/*
 * YunX Desktop - AGPL-3.0.
 * 认证备份的 AES 加密/解密：纯 JDK 实现（javax.crypto / java.security / java.util.Base64），
 * 不依赖 Android Context / MediaStore，可直接被 core 与 desktop 两个模块共用。
 *
 * 与上游 YunX Android v1.3.1 `app/src/main/kotlin/com/yunx/app/data/backup/AuthCrypto.kt`
 * 算法参数**逐项一致**，因此两端的 .yunx / .yunxauth 备份文件可互相加解密：
 * - 密钥派生：PBKDF2WithHmacSHA256(password, salt, 210000 次迭代) → 256 位密钥；
 * - 加密：AES/GCM/NoPadding，GCM tag 128 位（认证加密，密文被篡改或口令错误时解密必然失败）；
 * - 盐：16 字节 SecureRandom；IV：12 字节 SecureRandom，每个文件独立生成，随密文一起存放；
 * - 输出：Base64(魔数 "YUNX_AUTH_V2" + salt(16) + iv(12) + ciphertext||tag)，单行无换行；
 * - 兼容旧版 V1 备份：魔数 "YUNX_AUTH_V1" 使用 10000 次迭代。
 *
 * 【与上游唯一的实现差异】上游用 `android.util.Base64` 的 NO_WRAP 编解码；这里换成 JDK 的
 * `java.util.Base64`：基本编码器默认不插入换行（与 NO_WRAP 等价、产物字节完全相同），
 * 解码用 MIME 解码器，额外容忍文件被换行/空白断开的情况（Android 的 NO_WRAP 解码不接受换行）。
 *
 * 【口令错误的语义】解密失败一律 **抛异常**，不返回 null：
 * - 口令错误或密文被篡改 → `javax.crypto.AEADBadTagException`（GCM 认证失败）；
 * - 非备份内容 → `IllegalArgumentException("不是有效的加密备份文件")`。
 * 调用方（AuthBackupService.import）负责把异常翻译成用户可见的失败结果。
 * 口令只以 char[] 形式交给 PBEKeySpec 并在派生后 clearPassword()，不写文件、不打印日志。
 */
package com.yunx.app.data.backup

import java.security.SecureRandom
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.SecretKey
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.PBEKeySpec

object AuthCrypto {

    private const val MAGIC_V1 = "YUNX_AUTH_V1"
    private const val MAGIC_V2 = "YUNX_AUTH_V2"
    private const val ITERATIONS_V1 = 10_000
    private const val ITERATIONS_V2 = 210_000
    private const val KEY_LENGTH = 256
    private const val SALT_SIZE = 16
    private const val IV_SIZE = 12
    private const val GCM_TAG_BITS = 128

    /** 加密明文（JSON 等），返回 Base64 单行密文（含魔数头部）；口令不足 8 位直接拒绝 */
    fun encrypt(plainText: String, password: String): String {
        require(password.length >= 8) { "备份口令至少 8 位" }
        val salt = ByteArray(SALT_SIZE).also { SecureRandom().nextBytes(it) }
        val iv = ByteArray(IV_SIZE).also { SecureRandom().nextBytes(it) }
        val key = deriveKey(password, salt, ITERATIONS_V2)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))
        val ciphertext = cipher.doFinal(plainText.toByteArray(Charsets.UTF_8))
        val magic = MAGIC_V2.toByteArray(Charsets.UTF_8)
        val payload = ByteArray(magic.size + SALT_SIZE + IV_SIZE + ciphertext.size)
        System.arraycopy(magic, 0, payload, 0, magic.size)
        System.arraycopy(salt, 0, payload, magic.size, SALT_SIZE)
        System.arraycopy(iv, 0, payload, magic.size + SALT_SIZE, IV_SIZE)
        System.arraycopy(ciphertext, 0, payload, magic.size + SALT_SIZE + IV_SIZE, ciphertext.size)
        return Base64.getEncoder().encodeToString(payload)
    }

    /** 解密 Base64 密文并返回明文 UTF-8 字符串；口令错误 / 内容被篡改 / 非备份文件 → 抛异常 */
    fun decrypt(cipherText: String, password: String): String {
        val payload = Base64.getMimeDecoder().decode(cipherText.trim())
        val (magic, iterations) = when {
            payload.hasPrefix(MAGIC_V2) -> MAGIC_V2.toByteArray(Charsets.UTF_8) to ITERATIONS_V2
            payload.hasPrefix(MAGIC_V1) -> MAGIC_V1.toByteArray(Charsets.UTF_8) to ITERATIONS_V1
            else -> throw IllegalArgumentException("不是有效的加密备份文件")
        }
        require(payload.size >= magic.size + SALT_SIZE + IV_SIZE) { "加密备份文件已损坏" }
        val salt = payload.copyOfRange(magic.size, magic.size + SALT_SIZE)
        val iv = payload.copyOfRange(magic.size + SALT_SIZE, magic.size + SALT_SIZE + IV_SIZE)
        val data = payload.copyOfRange(magic.size + SALT_SIZE + IV_SIZE, payload.size)
        val key = deriveKey(password, salt, iterations)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))
        return String(cipher.doFinal(data), Charsets.UTF_8)
    }

    /** 内容是否为加密备份（只看魔数头部，不解密） */
    fun isEncrypted(data: String): Boolean = runCatching {
        Base64.getMimeDecoder().decode(data.trim()).let { it.hasPrefix(MAGIC_V1) || it.hasPrefix(MAGIC_V2) }
    }.getOrDefault(false)

    private fun deriveKey(password: String, salt: ByteArray, iterations: Int): SecretKey {
        val spec = PBEKeySpec(password.toCharArray(), salt, iterations, KEY_LENGTH)
        return try {
            SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256").generateSecret(spec)
        } finally {
            spec.clearPassword()
        }
    }

    private fun ByteArray.hasPrefix(magic: String): Boolean {
        val expected = magic.toByteArray(Charsets.UTF_8)
        if (size < expected.size) return false
        return expected.indices.all { this[it] == expected[it] }
    }
}
