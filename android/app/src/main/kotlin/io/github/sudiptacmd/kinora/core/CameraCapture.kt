package io.github.sudiptacmd.kinora.core

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.ImageFormat
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.display.DisplayManager
import android.media.ImageReader
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import android.util.Range
import android.view.Display

/**
 * Camera2 capture into the Rust webcam engine: `YUV_420_888` frames from an [ImageReader] go straight to
 * [NativeCamera.nativePush] (direct buffers, no per-frame allocations on this side). No preview surface: the
 * self view comes back from the encoder. Camera2 has no dependency, which keeps the APK small.
 */
class CameraCapture(private val context: Context, private val onProblem: (String) -> Unit) {
    private val manager = context.getSystemService(Context.CAMERA_SERVICE) as CameraManager
    private val displays = context.getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
    private var thread: HandlerThread? = null
    private var device: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var reader: ImageReader? = null
    private var generation = 0

    @Volatile private var displayDegrees = 0
    @Volatile private var displayCheckedAt = 0L

    val running get() = thread != null

    /** The best camera for [front] (any camera if the phone has no such lens). */
    private fun pick(front: Boolean): String? {
        val want = if (front) CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK
        val ids = manager.cameraIdList
        return ids.firstOrNull { manager.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) == want } ?: ids.firstOrNull()
    }

    fun hasBoth(): Boolean = runCatching {
        val facings = manager.cameraIdList.map { manager.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) }
        CameraCharacteristics.LENS_FACING_FRONT in facings && CameraCharacteristics.LENS_FACING_BACK in facings
    }.getOrDefault(false)

    @SuppressLint("MissingPermission") // The caller asks for CAMERA before turning the camera on.
    fun start(front: Boolean) {
        stop()
        val id = runCatching { pick(front) }.getOrNull()
        if (id == null) {
            onProblem("No camera found on this device.")
            return
        }
        val chars = manager.getCameraCharacteristics(id)
        val facingFront = chars.get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_FRONT
        val sensor = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
        val sizes = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)?.getOutputSizes(ImageFormat.YUV_420_888).orEmpty()
        // Smallest size that still covers the Standard tier (640x360) in either orientation.
        val size = sizes.filter { maxOf(it.width, it.height) >= 640 && minOf(it.width, it.height) >= 360 }
            .minByOrNull { it.width.toLong() * it.height } ?: sizes.maxByOrNull { it.width.toLong() * it.height }
        if (size == null) {
            onProblem("This camera cannot deliver video.")
            return
        }
        val fpsRange = chars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?.filter { it.lower <= 15 && it.upper >= 15 }?.minByOrNull { it.upper }
        val mine = ++generation
        val worker = HandlerThread("kinora-camera").also { it.start() }
        thread = worker
        val handler = Handler(worker.looper)
        val imageReader = ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2)
        reader = imageReader
        imageReader.setOnImageAvailableListener({ r ->
            val image = runCatching { r.acquireLatestImage() }.getOrNull() ?: return@setOnImageAvailableListener
            try {
                val planes = image.planes
                val rotation = rotationFor(sensor, facingFront)
                val result = NativeCamera.nativePush(
                    image.width, image.height, planes[0].buffer, planes[1].buffer, planes[2].buffer,
                    planes[0].rowStride, planes[1].rowStride, planes[1].pixelStride, rotation,
                )
                if (result == NativeCamera.NOT_WANTED && mine == generation) handler.post { if (mine == generation) stop() }
            } finally {
                image.close()
            }
        }, handler)
        try {
            manager.openCamera(id, object : CameraDevice.StateCallback() {
                override fun onOpened(camera: CameraDevice) {
                    if (mine != generation) { camera.close(); return }
                    device = camera
                    openSession(camera, imageReader, handler, fpsRange, mine)
                }

                override fun onDisconnected(camera: CameraDevice) {
                    camera.close()
                    if (mine == generation) problem("The camera was disconnected.")
                }

                override fun onError(camera: CameraDevice, error: Int) {
                    camera.close()
                    if (mine == generation) problem("The camera could not be opened (error $error).")
                }
            }, handler)
        } catch (e: SecurityException) {
            problem("Camera access was denied.")
        } catch (e: CameraAccessException) {
            problem("The camera is not available right now.")
        }
    }

    @Suppress("DEPRECATION")
    private fun openSession(camera: CameraDevice, imageReader: ImageReader, handler: Handler, fps: Range<Int>?, mine: Int) {
        try {
            val request = camera.createCaptureRequest(CameraDevice.TEMPLATE_RECORD).apply {
                addTarget(imageReader.surface)
                set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO)
                if (fps != null) set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, fps)
            }.build()
            camera.createCaptureSession(listOf(imageReader.surface), object : CameraCaptureSession.StateCallback() {
                override fun onConfigured(s: CameraCaptureSession) {
                    if (mine != generation) { s.close(); return }
                    session = s
                    runCatching { s.setRepeatingRequest(request, null, handler) }.onFailure { problem("The camera stopped.") }
                }

                override fun onConfigureFailed(s: CameraCaptureSession) = problem("The camera could not start.")
            }, handler)
        } catch (e: Exception) {
            problem("The camera could not start.")
        }
    }

    private fun problem(text: String) {
        Log.w("KinoraCamera", text)
        stop()
        onProblem(text)
    }

    /** Clockwise degrees that make the sensor image upright for the way the screen is held. */
    private fun rotationFor(sensor: Int, front: Boolean): Int {
        val now = SystemClock.elapsedRealtime()
        if (now - displayCheckedAt > 500) {
            displayCheckedAt = now
            displayDegrees = when (displays.getDisplay(Display.DEFAULT_DISPLAY)?.rotation) {
                android.view.Surface.ROTATION_90 -> 90
                android.view.Surface.ROTATION_180 -> 180
                android.view.Surface.ROTATION_270 -> 270
                else -> 0
            }
        }
        return if (front) (sensor + displayDegrees) % 360 else (sensor - displayDegrees + 360) % 360
    }

    fun stop() {
        generation++
        runCatching { session?.close() }
        runCatching { device?.close() }
        runCatching { reader?.close() }
        session = null
        device = null
        reader = null
        thread?.quitSafely()
        thread = null
    }
}
