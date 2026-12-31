package dev.syncclip

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.*
import android.hardware.camera2.*
import android.media.ImageReader
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.view.Surface
import android.view.TextureView
import com.google.zxing.*
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import com.google.zxing.qrcode.QRCodeWriter
import java.nio.ByteBuffer

internal fun qrBitmap(uri: String): Bitmap {
    val matrix = QRCodeWriter().encode(uri, BarcodeFormat.QR_CODE, 768, 768)
    val pixels = IntArray(matrix.width * matrix.height) {
        if (matrix[it % matrix.width, it / matrix.width]) Color.BLACK else Color.WHITE
    }
    return Bitmap.createBitmap(pixels, matrix.width, matrix.height, Bitmap.Config.ARGB_8888)
}

// YUV_420_888's luminance plane has pixel stride one. Camera drivers often
// pad each scan line and can omit padding after the very last row.
internal fun luminance(buffer: ByteBuffer, width: Int, height: Int, stride: Int): ByteArray {
    val start = buffer.position()
    val bytes = ByteArray(width * height)
    for (row in 0 until height) {
        buffer.position(start + row * stride)
        buffer.get(bytes, row * width, width)
    }
    return bytes
}

internal fun readQr(y: ByteArray, w: Int, h: Int): String? {
    val frame = PlanarYUVLuminanceSource(y, w, h, 0, 0, w, h, false)
    return try {
        QRCodeReader().decode(BinaryBitmap(HybridBinarizer(frame))).text
    } catch (_: ReaderException) { null }
}

@Suppress("DEPRECATION")
internal class Scanner(
    context: Context,
    private val result: (String?) -> Unit
) : TextureView(context), TextureView.SurfaceTextureListener {
    private val thread = HandlerThread("offline-qr").apply { start() }
    private val worker = Handler(thread.looper)
    private var device: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var reader: ImageReader? = null
    private var preview: Surface? = null
    private var last = 0L
    @Volatile private var closed = false
    private var delivered = false
    // Only the worker touches opening. Keep its looper alive until Camera2
    // returns the device (or a terminal error), even after view disposal.
    private var opening = false

    init { surfaceTextureListener = this }

    private fun finish(text: String?) {
        if (closed || delivered) return
        delivered = true
        post { if (!closed) result(text) }
    }

    private fun decode(source: ImageReader) {
        if (closed || delivered) return
        source.acquireLatestImage()?.use { frame ->
            val now = SystemClock.elapsedRealtime()
            if (now - last < 180) return
            last = now
            val plane = frame.planes[0]
            val y = luminance(plane.buffer, frame.width, frame.height, plane.rowStride)
            readQr(y, frame.width, frame.height)?.let { finish(it) }
        }
    }

    @SuppressLint("MissingPermission")
    override fun onSurfaceTextureAvailable(texture: SurfaceTexture, width: Int, height: Int) {
        worker.post {
            if (closed) return@post
            runCatching {
                val manager = context.getSystemService(CameraManager::class.java)
                val ids = manager.cameraIdList
                val id = ids.firstOrNull {
                    manager.getCameraCharacteristics(it)[CameraCharacteristics.LENS_FACING] == CameraCharacteristics.LENS_FACING_BACK
                } ?: ids.first()
                val info = manager.getCameraCharacteristics(id)
                val config = checkNotNull(info[CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP])
                val formats = config.getOutputSizes(ImageFormat.YUV_420_888).toSet()
                val size = config.getOutputSizes(SurfaceTexture::class.java)
                    .filter { it in formats }.minBy { kotlin.math.abs(it.width - 1280) }
                texture.setDefaultBufferSize(size.width, size.height)
                val rotation = ((info[CameraCharacteristics.SENSOR_ORIENTATION] ?: 0) -
                    (display?.rotation ?: 0) * 90 + 360) % 360
                post {
                    val ratio = if (rotation % 180 == 0) size.width.toFloat()/size.height else size.height.toFloat()/size.width
                    val factor = ratio * height / width
                    setTransform(Matrix().apply {
                        setScale(maxOf(1f, factor), maxOf(1f, 1f/factor), width/2f, height/2f)
                        postRotate((360 - (display?.rotation ?: 0) * 90).toFloat(), width/2f, height/2f)
                    })
                }
                val imageReader = ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2)
                reader = imageReader
                imageReader.setOnImageAvailableListener({ source ->
                    runCatching { decode(source) }.onFailure { finish(null) }
                }, worker)
                val surface = Surface(texture)
                preview = surface
                val targets = listOf(surface, imageReader.surface)
                opening = true
                manager.openCamera(id, object : CameraDevice.StateCallback() {
                    override fun onOpened(camera: CameraDevice) {
                        opening = false
                        if (closed) {
                            camera.close()
                            releaseOnWorker()
                            return
                        }
                        device = camera
                        runCatching {
                            camera.createCaptureSession(targets, object : CameraCaptureSession.StateCallback() {
                                override fun onConfigured(value: CameraCaptureSession) {
                                    if (closed) { value.close(); return }
                                    session = value
                                    runCatching {
                                        val capture = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
                                        targets.forEach(capture::addTarget)
                                        value.setRepeatingRequest(capture.build(), null, worker)
                                    }.onFailure { finish(null) }
                                }
                                override fun onConfigureFailed(session: CameraCaptureSession) = finish(null)
                            }, worker)
                        }.onFailure { finish(null) }
                    }
                    override fun onDisconnected(camera: CameraDevice) {
                        opening = false
                        camera.close()
                        device = null
                        if (closed) releaseOnWorker() else finish(null)
                    }
                    override fun onError(camera: CameraDevice, error: Int) = onDisconnected(camera)
                }, worker)
            }.onFailure {
                opening = false
                finish(null)
            }
        }
    }

    private fun releaseOnWorker() {
        session?.close()
        session = null
        device?.close()
        device = null
        reader?.close()
        reader = null
        preview?.release()
        preview = null
        if (!opening) thread.quitSafely()
    }

    fun close() {
        if (closed) return
        closed = true
        worker.post { releaseOnWorker() }
    }
    override fun onSurfaceTextureDestroyed(texture: SurfaceTexture): Boolean { close(); return true }
    override fun onSurfaceTextureSizeChanged(texture: SurfaceTexture, width: Int, height: Int) = Unit
    override fun onSurfaceTextureUpdated(texture: SurfaceTexture) = Unit
}
