package dev.syncclip

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.GCMParameterSpec

/** The private AES key never leaves AndroidKeyStore. Only the random IV
 * and authenticated ciphertext travel to the envelope on disk. */
object DeviceKey {
    private const val STORE = "AndroidKeyStore"
    private const val ALIAS = "dev.syncclip.local.v1"
    private const val CIPHER = "AES/GCM/NoPadding"
    private const val IV = 12

    private fun store() = KeyStore.getInstance(STORE).apply { load(null) }

    @Suppress("DEPRECATION")
    private fun key(create: Boolean): SecretKey {
        val key = store().getKey(ALIAS, null) as? SecretKey ?: run {
            check(create)
            KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE).apply {
                init(KeyGenParameterSpec.Builder(ALIAS,
                    KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build())
            }.generateKey()
        }
        val info = SecretKeyFactory.getInstance(key.algorithm, STORE)
            .getKeySpec(key, KeyInfo::class.java) as KeyInfo
        check(info.isInsideSecureHardware)
        return key
    }

    fun available() = runCatching { key(true) }.isSuccess

    internal fun wrap(input: ByteArray): ByteArray? = try {
        require(input.size == 32)
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.ENCRYPT_MODE, key(true))
        require(cipher.iv.size == IV)
        cipher.iv + cipher.doFinal(input)
    } catch (_: Exception) {
        null
    } finally {
        input.fill(0)
    }

    internal fun unwrap(blob: ByteArray): ByteArray? = try {
        require(blob.size == IV + 32 + 16)
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, key(false), GCMParameterSpec(128, blob, 0, IV))
        cipher.doFinal(blob, IV, blob.size - IV)
    } catch (_: Exception) {
        null
    } finally {
        blob.fill(0)
    }

    fun setEnabled(enable: Boolean, pass: ByteArray): Boolean {
        if (!Native.setKeystore(enable, pass)) return false
        // Retire the key only after Rust durably committed the fallback slot.
        if (!enable) runCatching { store().deleteEntry(ALIAS) }
        return true
    }
}
