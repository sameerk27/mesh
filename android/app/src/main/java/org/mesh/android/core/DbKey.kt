package org.mesh.android.core

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.io.FileOutputStream
import java.security.KeyStore
import java.security.SecureRandom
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
object DbKey {
    private const val ALIAS = "mesh.db.wrap.v1"
    private const val FILE = "db.key.enc"
    private const val IV_LEN = 12

    fun load(context: Context): ByteArray {
        val file = File(context.noBackupFilesDir, FILE)
        val wrap = wrappingKey()
        if (file.exists()) {
            val blob = file.readBytes()
            require(blob.size > IV_LEN) { "wrapped database key is corrupt" }
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, wrap, GCMParameterSpec(128, blob.copyOfRange(0, IV_LEN)))
            return cipher.doFinal(blob, IV_LEN, blob.size - IV_LEN)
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

    private fun wrappingKey(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }
}
