package app.stripes

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Canvas
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.SurfaceTexture
import android.graphics.Typeface
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.hardware.camera2.CaptureRequest
import android.hardware.display.DisplayManager
import android.media.ImageReader
import android.net.Uri
import android.os.Build.VERSION.SDK_INT
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.provider.Settings
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.util.Size
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import com.google.zxing.BinaryBitmap
import com.google.zxing.LuminanceSource
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

/** Pairing: scan the code from the PC's screen, or paste it. The code itself is never shown, logged or kept. */
class AddActivity : Activity() {
    private lateinit var store: Store
    private lateinit var tiger: TigerView
    private lateinit var camera: CameraView
    private lateinit var problem: TextView
    private lateinit var note: LinearLayout
    private lateinit var field: EditText
    private var asked = false
    private var question: AlertDialog? = null

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        Theme.fullScreen(this)
        hideFromRecents()
        store = Store(this)
        asked = state?.getBoolean(ASKED) ?: false

        tiger = TigerView(this, TigerView.Part.FACE)
        camera = CameraView(this, ::scanned) { showNote(it) }
        val over = FrameLayout(this)
        val back = Theme.icon(this, R.drawable.ic_back, getString(R.string.back)) { finish() }
        back.background = Theme.plate(this, Theme.PLUM)
        val edge = Theme.dp(this, 12f)
        over.addView(back, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.TOP or Gravity.START).apply {
            setMargins(edge, edge, edge, edge)
        })
        val picture = FrameLayout(this).apply {
            addView(tiger)
            addView(camera)
            addView(over)
        }
        setContentView(Split(this, picture, panel(), strip = true) {
            over.setPadding(it.left, it.top, it.right, 0)
            camera.covered(it)
        })
    }

    /** The camera may see the code, so no picture of this screen is kept for the list of recent apps. */
    private fun hideFromRecents() {
        if (SDK_INT >= 33) setRecentsScreenshotEnabled(false)
        else window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
    }

    private fun panel(): View {
        val column = Column(this, 480f)
        column.put(Theme.heading(this, getString(R.string.add_title)))
        column.put(Theme.body(this, getString(R.string.add_text)), 4f)

        val side = Theme.dp(this, 14f)
        problem = Theme.body(this, "").apply {
            setTextColor(Theme.PAPER)
            setPadding(side, side, side, side)
            background = Theme.plate(context, Theme.RED)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_ASSERTIVE
            visibility = View.GONE
        }
        column.put(problem, 16f)

        note = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
        }
        column.put(note, 16f)

        column.put(Theme.heading(this, getString(R.string.or_paste), 19f), 20f)
        field = EditText(this).apply {
            // Dots instead of the code, and nothing for the keyboard to learn or for Android to keep.
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            imeOptions = EditorInfo.IME_ACTION_DONE or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or
                EditorInfo.IME_FLAG_NO_EXTRACT_UI
            typeface = Typeface.DEFAULT // passwords come in a typewriter's letters
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
            isSaveEnabled = false
            hint = getString(R.string.code)
            setHintTextColor(Theme.HINT)
            setTextColor(Theme.PAPER)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            minHeight = Theme.dp(context, 52f)
            background = Theme.plate(context, Theme.FAINT)
            setPadding(side, 0, side, 0)
            textAlignment = View.TEXT_ALIGNMENT_VIEW_START
        }
        val paste = Theme.button(this, getString(R.string.paste), false) { paste() }
        column.put(LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(field, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(paste, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply {
                marginStart = Theme.dp(context, 10f)
            })
        }, 8f)
        val add = Theme.button(this, getString(R.string.add_this), true) { add(field.text.toString()) }
        column.put(add, 10f)
        column.put(Theme.body(this, getString(R.string.code_warning)).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
        }, 12f)

        fun ready() {
            val filled = field.text.isNotBlank()
            add.visibility = if (filled) View.VISIBLE else View.GONE
            problem.visibility = View.GONE
            if (filled) reveal(add)
        }
        ready()
        field.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
            override fun afterTextChanged(s: Editable?) = ready()
        })
        field.setOnEditorActionListener { _, _, _ ->
            if (field.text.isNotBlank()) add(field.text.toString())
            true
        }
        return column
    }

    /** On a small phone the keyboard can cover what has just appeared: scrolls to it. */
    private fun reveal(view: View) {
        view.post { view.requestRectangleOnScreen(Rect(0, 0, view.width, view.height)) }
    }

    // The camera

    override fun onResume() {
        super.onResume()
        if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            note.visibility = View.GONE
            camera.visibility = View.VISIBLE
            camera.start()
        } else if (!packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) {
            showNote(CameraView.Trouble.NONE)
        } else if (!asked) {
            asked = true
            requestPermissions(arrayOf(Manifest.permission.CAMERA), 1)
        } else {
            showNote(null)
        }
    }

    override fun onPause() {
        camera.stop()
        super.onPause()
    }

    override fun onDestroy() {
        question?.dismiss()
        camera.release()
        super.onDestroy()
    }

    override fun onSaveInstanceState(out: Bundle) {
        super.onSaveInstanceState(out)
        out.putBoolean(ASKED, asked)
    }

    /** Why there is no camera picture; null if the user does not allow it. The tiger takes its place. */
    private fun showNote(trouble: CameraView.Trouble?) {
        camera.stop()
        camera.visibility = View.GONE
        note.removeAllViews()
        note.visibility = View.VISIBLE
        fun line(v: View, above: Float) = note.addView(v, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = Theme.dp(note.context, above)
        })
        when (trouble) {
            null -> {
                line(Theme.heading(this, getString(R.string.camera_refused_title), 19f), 0f)
                line(Theme.body(this, getString(R.string.camera_refused_text)), 4f)
                line(Theme.button(this, getString(R.string.camera_allow), false) { allow() }, 12f)
            }
            CameraView.Trouble.NONE -> line(Theme.body(this, getString(R.string.camera_none)), 0f)
            CameraView.Trouble.FAILED -> {
                line(Theme.body(this, getString(R.string.camera_failed)), 0f)
                line(Theme.button(this, getString(R.string.try_again), false) { onRetry() }, 12f)
            }
        }
    }

    private fun onRetry() {
        note.visibility = View.GONE
        camera.visibility = View.VISIBLE
        camera.start()
    }

    /** After a second refusal Android does not ask any more, and only its settings help. */
    private fun allow() {
        if (shouldShowRequestPermissionRationale(Manifest.permission.CAMERA)) {
            requestPermissions(arrayOf(Manifest.permission.CAMERA), 1)
        } else {
            startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)))
        }
    }

    // The code

    private fun scanned(text: String) {
        if (question == null && !isFinishing) add(text)
    }

    private fun paste() {
        val clip = getSystemService(ClipboardManager::class.java).primaryClip
        val text = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)?.toString().orEmpty()
        if (text.isBlank()) return refuse(R.string.problem_clipboard)
        field.setText(text)
        add(text)
    }

    private fun add(text: String) {
        val code = Native.parse(text)
        when (code.singleOrNull()) {
            "1" -> return refuse(R.string.problem_not_a_code)
            "2" -> return refuse(R.string.problem_newer)
            "3" -> return refuse(R.string.problem_damaged)
        }
        val old = store.lookalike(code) ?: return save { store.add(code) }
        question = AlertDialog.Builder(this)
            .setTitle(R.string.replace_title)
            .setMessage(getString(R.string.replace_text, old.name))
            .setPositiveButton(R.string.replace) { _, _ -> save { store.replace(old.id, code) } }
            .setNeutralButton(R.string.add_separate) { _, _ -> save { store.add(code) } }
            .setNegativeButton(R.string.cancel, null)
            .setOnDismissListener { question = null }
            .show()
            .also(Theme::danger)
    }

    private fun save(add: () -> Pc) {
        val pc = try {
            add()
        } catch (_: Exception) {
            // The Keystore throws many kinds, and none of them says anything the user can use.
            return refuse(R.string.problem_not_saved)
        }
        field.performHapticFeedback(
            if (SDK_INT >= 30) HapticFeedbackConstants.CONFIRM else HapticFeedbackConstants.VIRTUAL_KEY
        )
        store.last = pc.id
        camera.stop()
        SessionActivity.start(this, pc.id)
        finish()
    }

    private fun refuse(message: Int) {
        problem.setText(message)
        problem.visibility = View.VISIBLE
        reveal(problem)
        problem.performHapticFeedback(
            if (SDK_INT >= 30) HapticFeedbackConstants.REJECT else HapticFeedbackConstants.LONG_PRESS
        )
    }

    private companion object {
        const val ASKED = "asked"
    }
}

/** Live camera picture, filling its place, that reports every new QR code it sees. For the main thread. */
@SuppressLint("ViewConstructor")
private class CameraView(
    c: Context,
    private val onCode: (String) -> Unit,
    private val onTrouble: (Trouble) -> Unit,
) : FrameLayout(c), TextureView.SurfaceTextureListener, DisplayManager.DisplayListener {
    enum class Trouble { NONE, FAILED }

    private val main = Handler(Looper.getMainLooper())
    private val scanner = Scanner(
        c.getSystemService(CameraManager::class.java),
        onSize = { size, turned -> main.post { fit(size, turned) } },
        onCode = { main.post { if (wanted) onCode(it) } },
        onTrouble = { main.post { if (wanted) onTrouble(it) } },
    )
    private val displays = c.getSystemService(DisplayManager::class.java)
    private val live = TextureView(c)
    private val corners = Corners(c)

    /** Hides what lies there until the first picture has come. */
    private val cover = View(c).apply { setBackgroundColor(Theme.PLUM) }
    private var wanted = false

    /** Size of the camera picture on the phone held as its maker meant it, 0 until known. */
    private var upright = Size(0, 0)

    init {
        live.surfaceTextureListener = this
        live.contentDescription = c.getString(R.string.camera)
        addView(live)
        addView(cover)
        addView(corners)
    }

    fun start() {
        wanted = true
        live.surfaceTexture?.let(scanner::start)
    }

    fun stop() {
        wanted = false
        scanner.stop()
        cover.animate().cancel()
        cover.alpha = 1f
    }

    fun release() = scanner.release()

    fun covered(sides: Rect) {
        corners.covered = max(sides.left, sides.right)
    }

    override fun onSurfaceTextureAvailable(t: SurfaceTexture, w: Int, h: Int) {
        if (wanted) scanner.start(t)
    }

    override fun onSurfaceTextureSizeChanged(t: SurfaceTexture, w: Int, h: Int) = fit(upright, null)

    /** The camera thread lets go of it once the camera is closed. */
    override fun onSurfaceTextureDestroyed(t: SurfaceTexture): Boolean {
        scanner.stop(t)
        return false
    }

    override fun onSurfaceTextureUpdated(t: SurfaceTexture) {
        if (cover.alpha == 1f && upright.width > 0 && wanted) cover.animate().alpha(0f).setDuration(150)
    }

    // Turning the phone upside down changes no sizes, only this tells.

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        displays.registerDisplayListener(this, main)
    }

    override fun onDetachedFromWindow() {
        displays.unregisterDisplayListener(this)
        super.onDetachedFromWindow()
    }

    override fun onDisplayAdded(id: Int) {}
    override fun onDisplayRemoved(id: Int) {}
    override fun onDisplayChanged(id: Int) = fit(upright, null)

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        super.onLayout(changed, l, t, r, b)
        fit(upright, null)
    }

    /**
     * The TextureView stretches the picture over itself, upright for a phone held as its maker meant it.
     * Undo the stretching, turn it with the display, and make it just large enough to fill the place.
     */
    private fun fit(size: Size, turned: Boolean?) {
        upright = if (turned == true) Size(size.height, size.width) else size
        val w = live.width.toFloat()
        val h = live.height.toFloat()
        if (w == 0f || h == 0f || upright.width == 0) return
        val pw = upright.width.toFloat()
        val ph = upright.height.toFloat()
        val quarter = live.display?.rotation ?: Surface.ROTATION_0
        val lying = quarter == Surface.ROTATION_90 || quarter == Surface.ROTATION_270
        val scale = if (lying) max(w / ph, h / pw) else max(w / pw, h / ph)
        live.setTransform(Matrix().apply {
            setScale(pw / w, ph / h, w / 2, h / 2)
            postRotate(-90f * quarter, w / 2, h / 2)
            postScale(scale, scale, w / 2, h / 2)
        })
    }
}

/** Four corners that show where the code belongs. */
private class Corners(c: Context) : View(c) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Theme.PAPER
        style = Paint.Style.STROKE
        strokeWidth = Theme.dp(c, 3f).toFloat()
    }

    /** What the camera hole covers on the side of the back button. */
    var covered = 0
        set(v) {
            field = v
            invalidate()
        }

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    override fun onDraw(canvas: Canvas) {
        // Clear of the back button.
        val half = min(min(width, height) * .36f, max(width / 2 - covered, height / 2) - Theme.dp(context, 72f).toFloat())
        val arm = half * .3f
        val x = width / 2f
        val y = height / 2f
        for (sx in SIDES) for (sy in SIDES) {
            canvas.drawLine(x + sx * half, y + sy * half, x + sx * (half - arm), y + sy * half, paint)
            canvas.drawLine(x + sx * half, y + sy * half, x + sx * half, y + sy * (half - arm), paint)
        }
    }

    private companion object {
        val SIDES = floatArrayOf(-1f, 1f)
    }
}

/** The camera and the reading of codes. Everything happens on one thread, which also makes the reports. */
private class Scanner(
    private val cameras: CameraManager,
    /** Size of the pictures, and whether the camera is built in turned by a quarter. */
    private val onSize: (Size, Boolean) -> Unit,
    private val onCode: (String) -> Unit,
    private val onTrouble: (CameraView.Trouble) -> Unit,
) {
    private val thread = HandlerThread("camera").apply { start() }
    private val work = Handler(thread.looper)
    private var run: Run? = null
    private val reader = CodeReader()

    fun start(texture: SurfaceTexture) {
        work.post {
            if (run == null) {
                val next = Run(texture)
                run = next // first, because opening can already fail
                next.open()
            }
        }
    }

    fun stop(last: SurfaceTexture? = null) {
        val posted = work.post {
            run?.close()
            run = null
            last?.release()
        }
        if (!posted) last?.release() // the thread has ended, and closed the camera before
    }

    fun release() {
        stop()
        thread.quitSafely()
    }

    private fun fail(from: Run, trouble: CameraView.Trouble) {
        if (from !== run) return
        from.close()
        run = null
        onTrouble(trouble)
    }

    /** From opening the camera to closing it once. */
    private inner class Run(private val texture: SurfaceTexture) : CameraDevice.StateCallback() {
        private var closed = false
        private var device: CameraDevice? = null
        private var surface: Surface? = null
        private var images: ImageReader? = null
        private var sharp = CameraMetadata.CONTROL_AF_MODE_OFF

        @SuppressLint("MissingPermission") // only started with the permission; without it this fails as below
        fun open() = guarded {
            val id = pick() ?: return@guarded fail(this, CameraView.Trouble.NONE)
            val about = cameras.getCameraCharacteristics(id)
            val size = size(about) ?: return@guarded fail(this, CameraView.Trouble.NONE)
            val modes = about[CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES] ?: intArrayOf()
            sharp = intArrayOf(CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE, CameraMetadata.CONTROL_AF_MODE_AUTO)
                .firstOrNull { it in modes } ?: CameraMetadata.CONTROL_AF_MODE_OFF
            texture.setDefaultBufferSize(size.width, size.height)
            surface = Surface(texture)
            images = ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2).apply {
                setOnImageAvailableListener(::look, work)
            }
            onSize(size, (about[CameraCharacteristics.SENSOR_ORIENTATION] ?: 90) % 180 == 90)
            cameras.openCamera(id, this, work)
        }

        /** The main camera on the back, or whichever there is. */
        private fun pick(): String? {
            val all = cameras.cameraIdList
            return all.firstOrNull {
                cameras.getCameraCharacteristics(it)[CameraCharacteristics.LENS_FACING] == CameraMetadata.LENS_FACING_BACK
            } ?: all.firstOrNull()
        }

        /** About 1280 x 960: enough for the small squares of the code, and quick to search. */
        private fun size(about: CameraCharacteristics): Size? {
            val map = about[CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP] ?: return null
            val shown = map.getOutputSizes(SurfaceTexture::class.java)?.toSet() ?: return null
            val both = map.getOutputSizes(ImageFormat.YUV_420_888)?.filter { it in shown } ?: return null
            return both.filter { it.width <= 1920 && it.height <= 1088 }
                .minByOrNull { abs(it.width * it.height - 1280 * 960) }
        }

        @Suppress("DEPRECATION") // the newer call needs Android 9
        override fun onOpened(camera: CameraDevice) {
            if (closed) return camera.close()
            device = camera
            guarded {
                val targets = listOfNotNull(surface, images?.surface)
                camera.createCaptureSession(targets, object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(session: CameraCaptureSession) {
                        if (closed) return
                        guarded {
                            val request = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
                            targets.forEach(request::addTarget)
                            request[CaptureRequest.CONTROL_AF_MODE] = sharp
                            session.setRepeatingRequest(request.build(), null, work)
                        }
                    }

                    override fun onConfigureFailed(session: CameraCaptureSession) = fail(this@Run, CameraView.Trouble.FAILED)
                }, work)
            }
        }

        override fun onDisconnected(camera: CameraDevice) {
            camera.close()
            fail(this, CameraView.Trouble.FAILED)
        }

        override fun onError(camera: CameraDevice, error: Int) {
            camera.close()
            fail(this, CameraView.Trouble.FAILED)
        }

        private fun look(from: ImageReader) {
            if (closed) return
            val image = from.acquireLatestImage() ?: return
            image.use {
                val plane = it.planes[0]
                reader.take(plane.buffer, plane.rowStride, it.width, it.height)
            }
            reader.read()?.let(onCode)
        }

        fun close() {
            if (closed) return
            closed = true
            device?.close()
            images?.close()
            surface?.release()
        }

        private inline fun guarded(block: () -> Unit) {
            try {
                block()
            } catch (_: CameraAccessException) {
                fail(this, CameraView.Trouble.FAILED)
            } catch (_: SecurityException) {
                fail(this, CameraView.Trouble.FAILED)
            } catch (_: IllegalArgumentException) {
                fail(this, CameraView.Trouble.FAILED)
            } catch (_: IllegalStateException) {
                fail(this, CameraView.Trouble.FAILED)
            }
        }
    }
}

/** Finds a QR code in the brightness of camera pictures, dark on light or light on dark. */
internal class CodeReader {
    private val qr = QRCodeReader()
    private var full = ByteArray(0)
    private var half = ByteArray(0)
    private var stride = 0
    private var width = 0
    private var height = 0
    private var turn = 0
    private var last: String? = null

    fun take(from: java.nio.ByteBuffer, rowStride: Int, w: Int, h: Int) {
        if (full.size < rowStride * h) full = ByteArray(rowStride * h)
        from.get(full, 0, min(from.remaining(), full.size))
        stride = rowStride
        width = w
        height = h
    }

    /**
     * Tries one way for each picture, so that every picture is a fresh one. Half the size is quicker and
     * blurs the pattern a camera sees on screens; full size reads codes that are far away.
     */
    fun read(): String? {
        val side = min(width, height)
        val source = if (turn % 2 == 0) {
            halve(side)
            PlanarYUVLuminanceSource(half, side / 2, side / 2, 0, 0, side / 2, side / 2, false)
        } else {
            PlanarYUVLuminanceSource(full, stride, height, (width - side) / 2, (height - side) / 2, side, side, false)
        }
        val inverted = turn % 4 >= 2
        turn++
        val text = decode(if (inverted) source.invert() else source) ?: return null
        if (text == last) return null
        last = text
        return text
    }

    private fun decode(source: LuminanceSource): String? = try {
        qr.decode(BinaryBitmap(HybridBinarizer(source))).text
    } catch (_: ReaderException) {
        null
    }

    /** The square in the middle, each four pixels made one. */
    private fun halve(side: Int) {
        val n = side / 2
        if (half.size != n * n) half = ByteArray(n * n)
        var row = (height - side) / 2 * stride + (width - side) / 2
        var to = 0
        repeat(n) {
            var at = row
            repeat(n) {
                val sum = (full[at].toInt() and 255) + (full[at + 1].toInt() and 255) +
                    (full[at + stride].toInt() and 255) + (full[at + stride + 1].toInt() and 255)
                half[to++] = (sum shr 2).toByte()
                at += 2
            }
            row += 2 * stride
        }
    }
}
