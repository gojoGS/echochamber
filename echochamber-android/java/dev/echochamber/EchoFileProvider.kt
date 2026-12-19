package dev.echochamber

import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import java.io.File
import java.io.FileNotFoundException

/**
 * Unexported [ContentProvider] serving files downloaded from the OpenCode server into the app
 * cache (`<cacheDir>/dev.echochamber/open-files/<token>/<name>`) so system viewers can read them
 * through a temporary `FLAG_GRANT_READ_URI_PERMISSION` grant.
 */
class EchoFileProvider : ContentProvider() {
    override fun onCreate(): Boolean = true

    override fun getType(uri: Uri): String? {
        val file = resolve(uri) ?: return null
        return MimeTypeMap.getSingleton()
            .getMimeTypeFromExtension(file.extension.lowercase())
            ?: "application/octet-stream"
    }

    @Throws(FileNotFoundException::class)
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") {
            throw SecurityException("EchoFileProvider is read-only")
        }
        val file = resolve(uri) ?: throw FileNotFoundException("No cached file for $uri")
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
    }

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?,
    ): Cursor? {
        val file = resolve(uri) ?: return null
        val columns = if (projection != null && projection.isNotEmpty()) {
            projection
        } else {
            DEFAULT_PROJECTION
        }
        val cursor = MatrixCursor(columns, 1)
        val row = arrayOfNulls<Any>(columns.size)
        for (index in columns.indices) {
            row[index] = when (columns[index]) {
                OpenableColumns.DISPLAY_NAME -> file.name
                OpenableColumns.SIZE -> file.length()
                else -> null
            }
        }
        cursor.addRow(row)
        return cursor
    }

    override fun insert(uri: Uri, values: ContentValues?): Uri? {
        throw UnsupportedOperationException("EchoFileProvider is read-only")
    }

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int {
        throw UnsupportedOperationException("EchoFileProvider is read-only")
    }

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int {
        throw UnsupportedOperationException("EchoFileProvider is read-only")
    }

    private fun resolve(uri: Uri): File? {
        val context = context ?: return null
        if (uri.authority != context.packageName + ".files") return null
        val segments = uri.pathSegments
        if (segments.size < 2) return null
        val root = AndroidHost.openFilesRoot(context).canonicalFile
        val candidate = File(root, segments.joinToString(File.separator)).canonicalFile
        val rootPrefix = root.path + File.separator
        if (!candidate.path.startsWith(rootPrefix)) return null
        return candidate.takeIf { it.isFile }
    }

    companion object {
        private val DEFAULT_PROJECTION = arrayOf(
            OpenableColumns.DISPLAY_NAME,
            OpenableColumns.SIZE,
        )
    }
}
