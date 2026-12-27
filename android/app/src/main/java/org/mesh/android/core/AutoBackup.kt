package org.mesh.android.core

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.util.Log
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.UUID
import java.util.concurrent.TimeUnit
import javax.crypto.Cipher
import javax.crypto.spec.GCMParameterSpec
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.mesh.android.MeshApp

enum class BackupEvery(val days: Long) { DAY(1), WEEK(7) }

/** The chosen folder is gone, or Mesh may not write there any more. */
private class FolderGoneException(cause: Throwable?) :
    Exception("Mesh can't write to the backup folder any more. Choose it again.", cause)

/**
 * Backups by themselves (screen 14): the same encrypted file as "Create
 * backup", written to a folder the user picked, with the last few kept.
 *
 * The passphrase has to be stored for that. It lies outside Android's own
 * backups, wrapped by a Keystore key that never leaves this phone. Whoever
 * gets past that has the messages on this phone anyway.
 */
class AutoBackup(
    private val context: Context,
    private val notifier: Notifier,
    private val scope: CoroutineScope,
    /** Writes a backup to a document: (where, passphrase, with media). */
    private val export: suspend (Uri, String, Boolean) -> Unit,
) {
    data class State(
        val folder: Uri,
        val every: BackupEvery,
        val media: Boolean,
        /** When the last one was written; 0 if none was yet. */
        val lastMs: Long,
        /** Why the last try failed, until one works. */
        val error: String?,
    )

    private val prefs = context.getSharedPreferences("auto_backup", Context.MODE_PRIVATE)
    private val secret = File(context.noBackupFilesDir, "backup.pass.enc")
    private val resolver get() = context.contentResolver
    private val oneAtATime = Mutex()

    private val _state = MutableStateFlow(read())
    /** Null while automatic backups are off. */
    val state: StateFlow<State?> = _state.asStateFlow()

    private val _running = MutableStateFlow(false)
    val running: StateFlow<Boolean> = _running.asStateFlow()

    private fun read(): State? {
        val folder = prefs.getString(FOLDER, null) ?: return null
        return State(
            Uri.parse(folder),
            runCatching { BackupEvery.valueOf(prefs.getString(EVERY, null) ?: "") }.getOrDefault(BackupEvery.DAY),
            prefs.getBoolean(MEDIA, false),
            prefs.getLong(LAST, 0L),
            prefs.getString(ERROR, null),
        )
    }

    /** The folder picker's answer: it lets us in only until the phone restarts, unless we ask right away. */
    fun keepAccess(folder: Uri) = resolver.takePersistableUriPermission(folder, ACCESS)

    /** Nothing was made of [folder] after all. */
    fun giveUpAccess(folder: Uri) {
        if (folder != _state.value?.folder) runCatching { resolver.releasePersistableUriPermission(folder, ACCESS) }
    }

    /** The same, once no backup is being written there: without access, half of it would stay behind. */
    private fun leave(folder: Uri) {
        scope.launch { oneAtATime.withLock { giveUpAccess(folder) } }
    }

    /** The first one is made at once. */
    suspend fun turnOn(folder: Uri, passphrase: String, media: Boolean) = withContext(Dispatchers.IO) {
        savePassphrase(passphrase)
        prefs.edit().putString(FOLDER, folder.toString()).putBoolean(MEDIA, media).remove(ERROR).apply()
        notifier.backupFailureOver()
        _state.value = read()
        schedule()
    }

    /** Another folder, the same passphrase. */
    fun move(folder: Uri) {
        val old = _state.value?.folder
        prefs.edit().putString(FOLDER, folder.toString()).remove(ERROR).apply()
        notifier.backupFailureOver()
        _state.value = read()
        if (old != null) leave(old)
        schedule()
    }

    /** Counts from now, starting with one. */
    fun setEvery(every: BackupEvery) {
        if (every == _state.value?.every) return
        prefs.edit().putString(EVERY, every.name).apply()
        _state.value = read()
        schedule()
    }

    /** The files stay where they are. */
    fun turnOff() {
        WorkManager.getInstance(context).cancelUniqueWork(WORK)
        val old = _state.value?.folder
        prefs.edit().remove(FOLDER).remove(ERROR).remove(LAST).apply()
        notifier.backupFailureOver()
        secret.delete()
        _state.value = null
        if (old != null) leave(old)
    }

    /** Anew: the first one right away. */
    private fun schedule() {
        val every = _state.value?.every ?: return
        val request = PeriodicWorkRequestBuilder<BackupWorker>(every.days, TimeUnit.DAYS)
            .setConstraints(Constraints.Builder().setRequiresBatteryNotLow(true).setRequiresStorageNotLow(true).build())
            .build()
        WorkManager.getInstance(context).enqueueUniquePeriodicWork(WORK, ExistingPeriodicWorkPolicy.CANCEL_AND_REENQUEUE, request)
    }

    /** Make one now. Whether it worked; [State.error] says why not. */
    suspend fun run(): Boolean = oneAtATime.withLock {
        val now = _state.value
        if (now == null) {
            true
        } else {
            _running.value = true
            try {
                withContext(Dispatchers.IO) { write(now) }
                // Unless it was switched off meanwhile.
                if (_state.value != null) prefs.edit().putLong(LAST, System.currentTimeMillis()).remove(ERROR).apply()
                notifier.backupFailureOver()
                true
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w("MeshBackup", "automatic backup failed", e)
                if (_state.value != null) prefs.edit().putString(ERROR, e.userMessage()).apply()
                false
            } finally {
                _running.value = false
                _state.value = read()
            }
        }
    }

    /** It keeps failing: say so, since nobody looks at the settings every day. */
    fun tellItFails() {
        _state.value?.error?.let(notifier::backupFailed)
    }

    private suspend fun write(s: State) {
        val passphrase = passphrase()
        // Android ended the app in the middle of the last one: that file is no backup.
        prefs.getString(UNFINISHED, null)?.let { delete(Uri.parse(it)) }
        val name = "${prefix()}${SimpleDateFormat("yyyy-MM-dd-HHmm", Locale.US).format(Date())}$BACKUP_SUFFIX"
        val doc = inFolder {
            val dir = DocumentsContract.buildDocumentUriUsingTree(s.folder, DocumentsContract.getTreeDocumentId(s.folder))
            DocumentsContract.createDocument(resolver, dir, "application/octet-stream", name)
        } ?: throw FolderGoneException(null)
        prefs.edit().putString(UNFINISHED, doc.toString()).commit() // on disk before the file grows
        try {
            export(doc, passphrase, s.media)
        } catch (e: Throwable) {
            delete(doc)
            throw e
        } finally {
            prefs.edit().remove(UNFINISHED).apply()
        }
        // The new one is there: not getting rid of an old one is no failure.
        runCatching { tidy(s.folder, doc) }.onFailure { Log.w("MeshBackup", "could not delete old backups", it) }
    }

    private fun tidy(folder: Uri, newest: Uri) {
        val keep = DocumentsContract.getDocumentId(newest)
        val others = HashMap<String, Uri>()
        val children = DocumentsContract.buildChildDocumentsUriUsingTree(folder, DocumentsContract.getTreeDocumentId(folder))
        resolver.query(children, arrayOf(Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME), null, null, null)?.use { c ->
            while (c.moveToNext()) {
                val id = c.getString(0) ?: continue
                val name = c.getString(1) ?: continue
                if (id != keep) others[name] = DocumentsContract.buildDocumentUriUsingTree(folder, id)
            }
        }
        oldBackups(others.keys, prefix(), KEEP - 1).forEach { name -> others[name]?.let(::delete) }
    }

    private fun delete(doc: Uri) {
        runCatching { DocumentsContract.deleteDocument(resolver, doc) }
    }

    private fun <T> inFolder(what: () -> T): T = try {
        what()
    } catch (e: Exception) {
        throw FolderGoneException(e)
    }

    /**
     * Files of this installation only: two phones may write to one folder
     * that is synced between them, and must not delete each other's.
     */
    private fun prefix(): String {
        val tag = prefs.getString(TAG, null)
            ?: UUID.randomUUID().toString().take(4).also { prefs.edit().putString(TAG, it).apply() }
        return "mesh-auto-$tag-"
    }

    /** 12-byte GCM IV, then ciphertext and tag, as in [DbKey]. */
    private fun savePassphrase(passphrase: String) {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, DbKey.keystoreKey(ALIAS))
        val sealed = cipher.doFinal(passphrase.toByteArray())
        val tmp = File(secret.path + ".tmp")
        tmp.writeBytes(cipher.iv + sealed)
        check(tmp.renameTo(secret)) { "could not keep the passphrase" }
    }

    private fun passphrase(): String = try {
        val blob = secret.readBytes()
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, DbKey.keystoreKey(ALIAS), GCMParameterSpec(128, blob, 0, IV_LEN))
        String(cipher.doFinal(blob, IV_LEN, blob.size - IV_LEN))
    } catch (e: Exception) {
        throw IllegalStateException("the stored passphrase can't be read. Turn automatic backup off and on again", e)
    }

    private companion object {
        const val WORK = "auto-backup"
        /** How many files stay in the folder. */
        const val KEEP = 3
        const val ACCESS = Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
        const val ALIAS = "mesh.backup.wrap.v1"
        const val IV_LEN = 12
        const val FOLDER = "folder"
        const val EVERY = "every"
        const val MEDIA = "media"
        const val LAST = "last"
        const val ERROR = "error"
        const val TAG = "tag"
        const val UNFINISHED = "unfinished"
    }
}

private const val BACKUP_SUFFIX = ".meshbackup"

/** Which of [names] to delete so that the [keep] latest backups of [prefix] stay. Their names sort by time. */
internal fun oldBackups(names: Collection<String>, prefix: String, keep: Int): List<String> =
    names.filter { it.startsWith(prefix) && it.endsWith(BACKUP_SUFFIX) }.sortedDescending().drop(keep)

/**
 * Whether Chats suggests a backup: from the first contact on, as then there is
 * something to lose, until there is one. "Not now" ([putOffMs]) holds a month.
 */
internal fun remindBackup(hasContacts: Boolean, backedUp: Boolean, putOffMs: Long, nowMs: Long): Boolean =
    hasContacts && !backedUp && (putOffMs == 0L || nowMs - putOffMs !in 0L until REMIND_AGAIN_MS)

private const val REMIND_AGAIN_MS = 30L * 24 * 60 * 60 * 1000

class BackupWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val auto = (applicationContext as MeshApp).repoOrNull()?.autoBackup ?: return Result.failure()
        if (auto.run()) return Result.success()
        if (runAttemptCount < TRIES - 1) return Result.retry()
        auto.tellItFails()
        return Result.failure() // the next one is due in a day or a week all the same
    }

    private companion object {
        const val TRIES = 3
    }
}
