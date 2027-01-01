package dev.syncclip

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties
import java.security.GeneralSecurityException
import java.security.InvalidKeyException
import java.security.KeyStore
import java.security.KeyStoreException
import java.security.UnrecoverableKeyException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.GCMParameterSpec

/** The private AES key never leaves AndroidKeyStore. Only the random IV
 * and authenticated ciphertext travel to the envelope on disk. */
object DeviceKey {
    private const val STORE = "AndroidKeyStore"
    private const val LEGACY = "dev.syncclip.local.v1"
    @Volatile private var alias = LEGACY

    internal fun aliasFor(id: String) = if (id == ProfileStore.DEFAULT) LEGACY else "$LEGACY.$id"

    @Synchronized internal fun selectProfile(id: String) {
        alias = aliasFor(id)
    }

    @Synchronized internal fun removeProfile(id: String) {
        runCatching { store().deleteEntry(aliasFor(id)) }
    }
    private const val CIPHER = "AES/GCM/NoPadding"
    private const val IV = 12

    private fun store() = KeyStore.getInstance(STORE).apply { load(null) }

    @Suppress("DEPRECATION")
    private fun key(store: KeyStore, create: Boolean): SecretKey {
        val key = store.getKey(alias, null) as? SecretKey ?: run {
            check(create)
            KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE).apply {
                init(KeyGenParameterSpec.Builder(alias,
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

    private fun GeneralSecurityException.staleKey() =
        this is KeyStoreException || this is InvalidKeyException || this is UnrecoverableKeyException

    @Synchronized fun available() = runCatching {
        val store = store()
        try {
            key(store, true)
            true
        } catch (e: GeneralSecurityException) {
            // Offer a retry without deleting an alias during a capability probe.
            e.staleKey() && store.containsAlias(alias)
        }
    }.getOrDefault(false)

    // Only KeyEnvelope.add_os calls wrap, after verifying no live OS slot
    // depends on this alias. Never regenerate during unlock.
    internal fun wrapWithRetry(existing: Boolean, retire: () -> Unit, encrypt: () -> ByteArray): ByteArray {
        return try { encrypt() } catch (e: GeneralSecurityException) {
            if (!existing || !e.staleKey()) throw e
            retire()
            encrypt()
        }
    }

    @Synchronized internal fun wrap(input: ByteArray): ByteArray? = try {
        require(input.size == 32)
        val store = store()
        wrapWithRetry(store.containsAlias(alias), { store.deleteEntry(alias) }) {
            val cipher = Cipher.getInstance(CIPHER)
            cipher.init(Cipher.ENCRYPT_MODE, key(store, true))
            require(cipher.iv.size == IV)
            cipher.iv + cipher.doFinal(input)
        }
    } catch (_: Exception) {
        null
    } finally {
        input.fill(0)
    }

    @Synchronized internal fun unwrap(blob: ByteArray): ByteArray? = try {
        require(blob.size == IV + 32 + 16)
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, key(store(), false), GCMParameterSpec(128, blob, 0, IV))
        cipher.doFinal(blob, IV, blob.size - IV)
    } catch (_: Exception) {
        null
    } finally {
        blob.fill(0)
    }

    @Synchronized fun setEnabled(enable: Boolean, pass: ByteArray): Boolean {
        if (!Native.setKeystore(enable, pass)) return false
        // Retire the key only after Rust durably committed the fallback slot.
        if (!enable) runCatching { store().deleteEntry(alias) }
        return true
    }
}
