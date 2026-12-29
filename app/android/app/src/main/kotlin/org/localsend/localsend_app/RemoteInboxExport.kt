package org.localsend.localsend_app

import android.app.Activity
import android.content.ContentValues
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.system.Os
import android.system.OsConstants
import android.webkit.MimeTypeMap
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.util.Locale
import kotlin.concurrent.thread

// Only address a completed, single-link regular file directly inside the private inbox.
internal fun remoteInboxFile(filesDir: File, name: String?): File {
    require(!name.isNullOrEmpty() && name != "." && name != ".." &&
        !name.equals(".remotesend-v1", ignoreCase = true) &&
        name.none { it == '/' || it == '\\' || it.isISOControl() })
    val inbox = File(filesDir, "RemoteSend")
    val file = File(inbox, name)
    require(OsConstants.S_ISDIR(Os.lstat(inbox.path).st_mode))
    val stat = Os.lstat(file.path)
    require(OsConstants.S_ISREG(stat.st_mode) && stat.st_nlink == 1L)
    require(file.canonicalFile.parentFile == inbox.canonicalFile)
    return file
}

/** User-initiated export. Keep bulk data off the Flutter channel and UI thread. */
internal class RemoteInboxExport(private val activity: Activity, private val requestCode: Int) {
    private class Job(val file: File, val mime: String, val reply: MethodChannel.Result)
    private var current: Job? = null

    fun save(name: String?, result: MethodChannel.Result) {
        if (current != null) {
            result.error("BUSY", "An export is in progress", null)
            return
        }
        try {
            val file = remoteInboxFile(activity.filesDir, name)
            val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase(Locale.ROOT))
                ?: "application/octet-stream"
            val job = Job(file, mime, result)
            current = job
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                export(job, null)
            } else {
                activity.startActivityForResult(Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = mime
                    putExtra(Intent.EXTRA_TITLE, file.name)
                }, requestCode)
            }
        } catch (_: Exception) {
            current = null
            result.error("FILE_UNAVAILABLE", "Could not export this inbox file", null)
        }
    }

    fun picked(resultCode: Int, uri: Uri?) {
        val job = current ?: return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) return
        if (resultCode == Activity.RESULT_OK && uri?.scheme == "content") {
            export(job, uri)
        } else {
            current = null
            if (resultCode == Activity.RESULT_CANCELED) job.reply.success(false)
            else job.reply.error("FILE_UNAVAILABLE", "No destination selected", null)
        }
    }

    private fun export(job: Job, pickedUri: Uri?) {
        thread(name = "RemoteSend export") {
            val resolver = activity.contentResolver
            var pending: Uri? = null
            val succeeded = try {
                val file = remoteInboxFile(activity.filesDir, job.file.name)
                val uri = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    // A fresh row avoids replacing a previous export. Publish after close.
                    val values = ContentValues().apply {
                        put(MediaStore.MediaColumns.DISPLAY_NAME, file.name)
                        put(MediaStore.MediaColumns.MIME_TYPE, job.mime)
                        put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/RemoteSend")
                        put(MediaStore.MediaColumns.IS_PENDING, 1)
                    }
                    requireNotNull(resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values))
                        .also { pending = it }
                } else {
                    requireNotNull(pickedUri)
                }
                file.inputStream().use { input ->
                    requireNotNull(resolver.openOutputStream(uri, "w")).use { output ->
                        check(input.copyTo(output, 256 * 1024) == input.channel.size())
                    }
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    val ready = ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }
                    check(resolver.update(uri, ready, null, null) == 1)
                }
                true
            } catch (_: Exception) {
                // Never delete a URI supplied by the system picker.
                pending?.let { runCatching { resolver.delete(it, null, null) } }
                false
            }
            activity.runOnUiThread {
                current = null
                if (succeeded) job.reply.success(true)
                else job.reply.error("EXPORT_FAILED", "Could not save a copy", null)
            }
        }
    }
}
