package dev.echochamber

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Looper
import android.webkit.MimeTypeMap
import java.io.File

/**
 * Host entry points called by Rust through JNI from `echochamber-android`.
 *
 * Holds the application context installed by [EchoChamberActivity] so background/worker callers
 * can hand cached server files to Android's system file handlers.
 */
object AndroidHost {
    private const val CAMERA_PERMISSION_REQUEST = 0xEC01
    private const val NOTIFICATION_PERMISSION_REQUEST = 0xEC02
    private const val NOTIFICATION_CHANNEL_ID = "echochamber-events"
    private const val NOTIFICATION_ID_BASE = 0xEC00

    @Volatile
    private var appContext: Context? = null

    @Volatile
    private var activity: Activity? = null

    private var scanner: PairScanner? = null
    private var cameraPermissionPending = false
    private var notificationPermissionRequested = false
    private var nextNotificationId = 0

    @JvmStatic
    fun install(context: Context) {
        appContext = context.applicationContext
    }

    @JvmStatic
    fun attachActivity(activity: Activity) {
        this.activity = activity
    }

    @JvmStatic
    fun detachActivity(activity: Activity) {
        if (this.activity === activity) {
            scanner?.cancel()
            scanner = null
            cameraPermissionPending = false
            this.activity = null
        }
    }

    @JvmStatic
    fun onPause() {
        scanner?.onHostPause()
    }

    @JvmStatic
    fun onResume() {
        scanner?.onHostResume()
        activity?.let { requestNotificationPermission(it) }
    }

    private fun requestNotificationPermission(current: Activity) {
        if (Build.VERSION.SDK_INT < 33 || notificationPermissionRequested) return
        if (current.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
        ) return
        notificationPermissionRequested = true
        try {
            current.requestPermissions(
                arrayOf(android.Manifest.permission.POST_NOTIFICATIONS),
                NOTIFICATION_PERMISSION_REQUEST,
            )
        } catch (_: RuntimeException) {
        }
    }

    @JvmStatic
    fun onRequestPermissionsResult(requestCode: Int, grantResults: IntArray): Boolean {
        if (requestCode == NOTIFICATION_PERMISSION_REQUEST) return true
        if (requestCode != CAMERA_PERMISSION_REQUEST) return false
        val pending = cameraPermissionPending
        cameraPermissionPending = false
        if (!pending) return true
        val granted = grantResults.isNotEmpty() &&
            grantResults[0] == PackageManager.PERMISSION_GRANTED
        if (granted) {
            val error = startPairScannerOnMain()
            if (error != null) {
                nativePairScanFinished(null, error)
            }
        } else {
            nativePairScanFinished(
                null,
                "Camera permission is required to scan pairing codes",
            )
        }
        return true
    }

    /**
     * Opens the camera QR scanner. Returns `null` on success (or while the camera permission
     * prompt is shown), or an error message for the Rust side to show.
     */
    @JvmStatic
    fun startPairScanner(): String? {
        val current = activity ?: return "Android activity is not ready"
        if (current.isFinishing || current.isDestroyed) return "Android activity is not ready"
        if (Looper.myLooper() != Looper.getMainLooper()) {
            current.runOnUiThread {
                val error = startPairScannerOnMain()
                if (error != null) {
                    nativePairScanFinished(null, error)
                }
            }
            return null
        }
        return startPairScannerOnMain()
    }

    private fun startPairScannerOnMain(): String? {
        val current = activity ?: return "Android activity is not ready"
        if (current.isFinishing || current.isDestroyed) return "Android activity is not ready"
        if (scanner != null || cameraPermissionPending) return null
        if (current.checkSelfPermission(android.Manifest.permission.CAMERA) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            cameraPermissionPending = true
            return try {
                current.requestPermissions(
                    arrayOf(android.Manifest.permission.CAMERA),
                    CAMERA_PERMISSION_REQUEST,
                )
                null
            } catch (error: RuntimeException) {
                cameraPermissionPending = false
                error.message ?: "Could not request camera permission"
            }
        }
        val pairScanner = PairScanner(current) { payload, error ->
            scanner = null
            nativePairScanFinished(payload, error)
        }
        scanner = pairScanner
        val error = pairScanner.start()
        if (error != null) {
            scanner = null
            pairScanner.close()
            return error
        }
        return null
    }

    /** Posts a local notification; returns `null` on success or an error for Rust to log. */
    @JvmStatic
    fun notify(title: String, body: String): String? {
        val context = appContext ?: return "Android host is not ready"
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return "Notification permission is not granted"
        }
        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
            ?: return "Notification service is unavailable"
        val channel = NotificationChannel(
            NOTIFICATION_CHANNEL_ID,
            "EchoChamber",
            NotificationManager.IMPORTANCE_DEFAULT,
        ).apply {
            description = "Turn status and agent questions"
        }
        manager.createNotificationChannel(channel)
        val launch = Intent(context, EchoChamberActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        }
        val pending = PendingIntent.getActivity(
            context,
            0,
            launch,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = Notification.Builder(context, NOTIFICATION_CHANNEL_ID)
            .setSmallIcon(context.applicationInfo.icon)
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(Notification.BigTextStyle().bigText(body))
            .setAutoCancel(true)
            .setContentIntent(pending)
            .setCategory(Notification.CATEGORY_EVENT)
            .build()
        val id = NOTIFICATION_ID_BASE + nextNotificationId
        nextNotificationId = (nextNotificationId + 1) and 0xFFFF
        return try {
            manager.notify(id, notification)
            null
        } catch (error: RuntimeException) {
            error.message ?: "Could not post notification"
        }
    }

    /** Decodes a pairing QR code from an NV21 frame's luma bytes in Rust. */
    @JvmStatic
    external fun decodeQrFrame(data: ByteArray, width: Int, height: Int): String?

    /** Delivers the scanner result to Rust: payload, error, or both null for cancellation. */
    @JvmStatic
    external fun nativePairScanFinished(payload: String?, error: String?)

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
