package dev.echochamber

import android.app.Activity
import android.app.Dialog
import android.graphics.Color
import android.graphics.ImageFormat
import android.hardware.Camera
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Gravity
import android.view.KeyEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewGroup
import android.view.Window
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Full-screen camera preview that scans EchoChamber pairing QR codes.
 *
 * Uses the framework camera API so the APK has no AndroidX or Play Services dependency. Decoded
 * frames are passed to Rust through [AndroidHost.decodeQrFrame].
 */
@Suppress("DEPRECATION")
internal class PairScanner(
    private val activity: Activity,
    private val onFinished: (payload: String?, error: String?) -> Unit,
) : SurfaceHolder.Callback {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val decodeExecutor = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "echochamber-pair-scan").apply { isDaemon = true }
    }
    private val decodeBusy = AtomicBoolean(false)
    private val done = AtomicBoolean(false)
    private var dialog: Dialog? = null
    private var surfaceView: SurfaceView? = null
    private var camera: Camera? = null
    private var previewWidth = 0
    private var previewHeight = 0
    private var surfaceReady = false
    private var hostResumed = true
    private var lastScanAt = 0L

    /** Shows the scanner and opens the camera. Returns an error message if setup failed. */
    fun start(): String? {
        val d = Dialog(activity, android.R.style.Theme_DeviceDefault_NoActionBar_Fullscreen)
        d.requestWindowFeature(Window.FEATURE_NO_TITLE)
        d.setCancelable(true)
        d.setOnCancelListener { finish(null, null) }

        val density = activity.resources.displayMetrics.density
        fun dp(value: Int): Int = (value * density).toInt()

        val root = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.BLACK)
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        val title = TextView(activity).apply {
            text = "Scan pairing code"
            textSize = 20f
            setTextColor(Color.WHITE)
            gravity = Gravity.CENTER
            setPadding(dp(20), dp(36), dp(20), dp(6))
        }
        val hint = TextView(activity).apply {
            text = "Point the camera at the QR code shown in EchoChamber on your computer."
            textSize = 14f
            setTextColor(Color.LTGRAY)
            gravity = Gravity.CENTER
            setPadding(dp(24), 0, dp(24), dp(12))
        }
        val previewFrame = FrameLayout(activity).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                0,
                1f,
            )
        }
        val preview = SurfaceView(activity).apply {
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        preview.holder.addCallback(this)
        previewFrame.addView(preview)
        surfaceView = preview
        val cancel = Button(activity).apply {
            text = "Cancel"
            setOnClickListener { finish(null, null) }
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply {
                setMargins(dp(24), dp(12), dp(24), dp(28))
            }
        }
        root.addView(title)
        root.addView(hint)
        root.addView(previewFrame)
        root.addView(cancel)

        d.setContentView(root)
        d.setOnKeyListener { _, keyCode, event ->
            if (keyCode == KeyEvent.KEYCODE_BACK && event.action == KeyEvent.ACTION_UP) {
                finish(null, null)
                true
            } else {
                false
            }
        }
        dialog = d
        try {
            d.show()
            d.window?.apply {
                setLayout(
                    WindowManager.LayoutParams.MATCH_PARENT,
                    WindowManager.LayoutParams.MATCH_PARENT,
                )
                addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
        } catch (error: RuntimeException) {
            close()
            return error.message ?: "Could not open the camera scanner"
        }
        val cameraError = openCamera()
        if (cameraError != null) {
            close()
            return cameraError
        }
        return null
    }

    fun onHostPause() {
        hostResumed = false
        releaseCamera()
    }

    fun onHostResume() {
        if (done.get()) return
        hostResumed = true
        if (dialog?.isShowing == true && camera == null) {
            val error = openCamera()
            if (error != null) {
                mainHandler.post { finish(null, error) }
            }
        }
    }

    /** Cancels the scanner and reports a cancelled outcome to the app. */
    fun cancel() {
        finish(null, null)
    }

    /** Tears down the dialog and camera without invoking the result callback. */
    fun close() {
        done.set(true)
        mainHandler.removeCallbacksAndMessages(null)
        decodeExecutor.shutdownNow()
        surfaceView?.holder?.removeCallback(this)
        surfaceView = null
        releaseCamera()
        val d = dialog
        dialog = null
        if (d != null) {
            try {
                d.setOnCancelListener(null)
                d.setOnKeyListener(null)
                d.dismiss()
            } catch (_: RuntimeException) {
            }
        }
    }

    private fun finish(payload: String?, error: String?) {
        if (!done.compareAndSet(false, true)) return
        close()
        onFinished(payload, error)
    }

    private fun openCamera(): String? {
        if (camera != null) return null
        val cameraId = try {
            pickCameraId()
        } catch (error: RuntimeException) {
            return error.message ?: "No camera available"
        }
        val cam = try {
            Camera.open(cameraId)
        } catch (error: RuntimeException) {
            return error.message ?: "Could not open the camera"
        }
        camera = cam
        try {
            val info = Camera.CameraInfo().also { Camera.getCameraInfo(cameraId, it) }
            val parameters = cam.parameters
            parameters.previewFormat = ImageFormat.NV21
            val size = choosePreviewSize(parameters.supportedPreviewSizes)
            if (size != null) {
                parameters.setPreviewSize(size.width, size.height)
                previewWidth = size.width
                previewHeight = size.height
            }
            val focusModes = parameters.supportedFocusModes
            if (focusModes != null) {
                if (focusModes.contains(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE)) {
                    parameters.focusMode = Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE
                } else if (focusModes.contains(Camera.Parameters.FOCUS_MODE_AUTO)) {
                    parameters.focusMode = Camera.Parameters.FOCUS_MODE_AUTO
                }
            }
            cam.parameters = parameters

            @Suppress("DEPRECATION")
            val displayRotation = when (activity.windowManager.defaultDisplay.rotation) {
                Surface.ROTATION_90 -> 90
                Surface.ROTATION_180 -> 180
                Surface.ROTATION_270 -> 270
                else -> 0
            }
            var displayOrientation = (info.orientation - displayRotation + 360) % 360
            if (info.facing == Camera.CameraInfo.CAMERA_FACING_FRONT) {
                displayOrientation = (360 - displayOrientation) % 360
            }
            cam.setDisplayOrientation(displayOrientation)
            cam.setPreviewCallback { data, _ ->
                if (data != null && previewWidth > 0 && previewHeight > 0) {
                    val now = SystemClock.elapsedRealtime()
                    if (now - lastScanAt >= SCAN_INTERVAL_MS &&
                        decodeBusy.compareAndSet(false, true)
                    ) {
                        lastScanAt = now
                        scanFrame(data, previewWidth, previewHeight)
                    }
                }
            }
            maybeStartPreview()
            return null
        } catch (error: RuntimeException) {
            releaseCamera()
            return error.message ?: "Could not configure the camera"
        }
    }

    private fun scanFrame(data: ByteArray, width: Int, height: Int) {
        val lumaSize = width * height
        val bytes = if (data.size >= lumaSize) data.copyOf(lumaSize) else data.copyOf()
        try {
            decodeExecutor.execute {
                var payload: String? = null
                try {
                    if (!done.get()) {
                        payload = AndroidHost.decodeQrFrame(bytes, width, height)
                    }
                } catch (_: Throwable) {
                    payload = null
                } finally {
                    decodeBusy.set(false)
                }
                val found = payload
                if (found != null && !done.get()) {
                    mainHandler.post { finish(found, null) }
                }
            }
        } catch (_: RuntimeException) {
            decodeBusy.set(false)
        }
    }

    private fun maybeStartPreview() {
        if (done.get() || !surfaceReady || !hostResumed) return
        val cam = camera ?: return
        val holder = surfaceView?.holder ?: return
        try {
            cam.setPreviewDisplay(holder)
            cam.startPreview()
        } catch (error: Exception) {
            mainHandler.post {
                finish(null, error.message ?: "Could not start the camera preview")
            }
        }
    }

    private fun stopPreview() {
        val cam = camera ?: return
        try {
            cam.setPreviewCallback(null)
            cam.stopPreview()
        } catch (_: RuntimeException) {
        }
    }

    private fun releaseCamera() {
        val cam = camera
        camera = null
        if (cam != null) {
            stopPreview()
            try {
                cam.release()
            } catch (_: RuntimeException) {
            }
        }
    }

    private fun pickCameraId(): Int {
        val count = Camera.getNumberOfCameras()
        if (count == 0) throw IllegalStateException("No camera available")
        val info = Camera.CameraInfo()
        for (index in 0 until count) {
            Camera.getCameraInfo(index, info)
            if (info.facing == Camera.CameraInfo.CAMERA_FACING_BACK) return index
        }
        return 0
    }

    private fun choosePreviewSize(sizes: List<Camera.Size>?): Camera.Size? {
        if (sizes.isNullOrEmpty()) return null
        val targetArea = 1280 * 720
        return sizes
            .filter { it.width >= 640 && it.height >= 480 }
            .minByOrNull { kotlin.math.abs(it.width * it.height - targetArea) }
            ?: sizes.minByOrNull { kotlin.math.abs(it.width - 640) }
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        surfaceReady = true
        maybeStartPreview()
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        surfaceReady = false
        stopPreview()
    }

    private companion object {
        const val SCAN_INTERVAL_MS = 200L
    }
}
