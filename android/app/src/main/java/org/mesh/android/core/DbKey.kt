package org.mesh.android.core

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import java.io.File
import java.io.FileOutputStream
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * The SQLCipher key (§9): 32 random bytes, stored only wrapped by an
 * AES-256-GCM key that never leaves the Android Keystore. Without the
 * Keystore key (a different device, or app data restored elsewhere) the
 * file is useless.
 *
 * File layout: 12-byte GCM IV, then ciphertext + 16-byte tag.
 */
/**
 * The database key is gone for good on this phone: its file is missing or
 * damaged, or the Keystore key that wraps it no longer works. Unlike other
 * start-up failures, trying again can't help; only erase (and restore a
 * backup) can.
 */
class DbKeyLostException(message: String, cause: Throwable? = null) : Exception(message, cause)

object DbKey {
    private const val ALIAS = "mesh.db.wrap.v1"
    private const val FILE = "db.key.enc"
    private const val IV_LEN = 12
    /** The core's database, under noBackupFilesDir (see MeshRepository). */
    const val DATABASE = "mesh"

    fun load(context: Context): ByteArray {
        val file = File(context.noBackupFilesDir, FILE)
        if (!file.exists() && File(context.noBackupFilesDir, DATABASE).exists()) {
            // A new key would only fail to open the old database.
            throw DbKeyLostException("the database key file is missing")
        }
        // Not mapped to DbKeyLostException: the Keystore also reports passing
        // trouble (busy, a system error) as UnrecoverableKeyException. A key
        // that is really gone shows up below as AEADBadTagException.
        val wrap = keystoreKey(ALIAS)
        if (file.exists()) {
            val blob = file.readBytes()
            if (blob.size <= IV_LEN) throw DbKeyLostException("the wrapped database key is corrupt")
            return try {
                val cipher = Cipher.getInstance("AES/GCM/NoPadding")
                cipher.init(Cipher.DECRYPT_MODE, wrap, GCMParameterSpec(128, blob.copyOfRange(0, IV_LEN)))
                cipher.doFinal(blob, IV_LEN, blob.size - IV_LEN)
            } catch (e: KeyPermanentlyInvalidatedException) {
                throw DbKeyLostException("the Keystore key was invalidated", e)
            } catch (e: AEADBadTagException) {
                throw DbKeyLostException("the wrapped database key doesn't match the Keystore key", e)
            }
        }
        val key = ByteArray(32).also { SecureRandom().nextBytes(it) }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, wrap)
        val blob = cipher.iv + cipher.doFinal(key)
        val tmp = File(context.noBackupFilesDir, "$FILE.tmp")
        // On disk before the rename, so a crash can't leave an empty key
        // file behind a database it no longer opens (R15).
        FileOutputStream(tmp).use { out ->
            out.write(blob)
            out.fd.sync()
        }
        check(tmp.renameTo(file)) { "could not save the wrapped database key" }
        return key
    }

    /** The AES-256-GCM key called [alias] in the Android Keystore, made when it isn't there yet. */
    internal fun keystoreKey(alias: String): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(alias, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }
}
