package dev.echochamber

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.webkit.MimeTypeMap
import java.io.File

/**
 * Host entry points called by Rust through JNI from `echochamber-android`.
 *
 * Holds the application context installed by [EchoChamberActivity] so background/worker callers
 * can hand cached server files to Android's system file handlers.
 */
object AndroidHost {
    @Volatile
    private var appContext: Context? = null

    @JvmStatic
    fun install(context: Context) {
        appContext = context.applicationContext
    }

    internal fun openFilesRoot(context: Context): File =
        File(File(context.cacheDir, "dev.echochamber"), "open-files")

    /**
     * Opens a cached file in the system app for its MIME type via a granted `content://` URI.
     * Returns `null` on success, or an error message for the Rust side to show.
     */
    @JvmStatic
    fun openFile(path: String, mime: String): String? {
        val context = appContext ?: return "Android host is not ready"
        val file = File(path)
        if (!file.isFile) return "File is missing"

        val root = openFilesRoot(context).canonicalFile
        val canonical = file.canonicalFile
        val rootPrefix = root.path + File.separator
        if (!canonical.path.startsWith(rootPrefix)) {
            return "File is outside the app cache"
        }
        val segments = canonical.relativeTo(root).invariantSeparatorsPath.split('/')
        if (segments.isEmpty() || segments.any { it.isEmpty() || it == "." || it == ".." }) {
            return "Invalid cached file path"
        }

        val builder = Uri.Builder()
            .scheme("content")
            .authority(context.packageName + ".files")
        for (segment in segments) {
            builder.appendPath(segment)
        }
        val uri = builder.build()

        val resolvedMime = mime.ifBlank {
            MimeTypeMap.getSingleton()
                .getMimeTypeFromExtension(canonical.extension.lowercase())
                ?: "application/octet-stream"
        }
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, resolvedMime)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            clipData = ClipData.newRawUri("", uri)
        }
        return try {
            context.startActivity(intent)
            null
        } catch (_: ActivityNotFoundException) {
            "no app opens this file type"
        } catch (error: RuntimeException) {
            error.message ?: error.javaClass.simpleName
        }
    }
}
