package app.stripes

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.os.Build.VERSION.SDK_INT
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Choreographer
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.MotionEvent
import android.view.PointerIcon
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import java.nio.ByteBuffer
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * The PC's picture and cursor, and the one place that talks to Rust while a session is open.
 *
 * The decoder writes straight into the SurfaceView's buffers; no picture passes through the app. Zooming
 * and panning only change the translation and scale of that view. Since Android 7 the render thread hands
 * both to the system together with the app's own next picture. So nothing is laid out, the surface stays
 * the same, and picture and cursor move in the same instant. A TextureView could be moved as well, but would
 * copy every picture through the app, a whole refresh later.
 */
@SuppressLint("ViewConstructor", "ClickableViewAccessibility")
class PcScreen(context: Context) : ViewGroup(context), SurfaceHolder.Callback, Choreographer.FrameCallback {
    /** See Native.STATUS. Not called for the "connecting" right after `open`. */
    var onStatus: (Int) -> Unit = {}
    /** The bits of Native.MODIFIERS_SHIFT, moved down to bit 0. */
    var onModifiers: (Int) -> Unit = {}
    /** A click, so the PC's caret is probably somewhere else now. */
    var onClick: () -> Unit = {}

    var status = 0
        private set
    var modifiers = 0
        private set
    /** Pictures per second of this phone's display. Set it before `open`. */
    var refreshRate = 60f

    private var handle = 0L
    private var surface: Surface? = null
    private val out = FloatArray(Native.OUT_SIZE)

    private val video = SurfaceView(context)

    /**
     * Draws nothing, but says that it does. Android works out only at a layout where the window lets the
     * video through and may leave out what is drawn there later. The cursor moves without one.
     */
    private val glass = View(context)
    private val cursor = CursorView(context)
    private var cursorShown = false
    private var shapeId = 0

    private var screenW = 0f
    private var screenH = 0f
    /** Pixels on the phone for one of the PC without zoom, which is how large `video` is laid out. */
    private var fit = 0f
    private var covered = 0

    init {
        for (v in arrayOf(video, cursor)) {
            v.pivotX = 0f
            v.pivotY = 0f
        }
        cursor.visibility = INVISIBLE
        addView(video)
        addView(glass)
        addView(cursor)
        video.holder.addCallback(this)
        isFocusable = true
        isFocusableInTouchMode = true
        defaultFocusHighlightEnabled = false
        contentDescription = context.getString(R.string.session_screen)
        // The PC's cursor is drawn where the mouse points.
        pointerIcon = PointerIcon.getSystemIcon(context, PointerIcon.TYPE_NULL)
        // Otherwise Android may save power by drawing something this small less often.
        if (SDK_INT >= 35) cursor.requestedFrameRate = REQUESTED_FRAME_RATE_CATEGORY_HIGH
    }

    private class CursorView(context: Context) : View(context) {
        var picture: Bitmap? = null
            private set
        private val paint = Paint(Paint.FILTER_BITMAP_FLAG)

        /** The new size needs no layout pass, because nothing else depends on it. */
        fun show(b: Bitmap?) {
            picture = b
            right = left + (b?.width ?: 0)
            bottom = top + (b?.height ?: 0)
            invalidate()
        }

        override fun onDraw(canvas: Canvas) {
            picture?.let { canvas.drawBitmap(it, 0f, 0f, paint) }
        }

        override fun hasOverlappingRendering() = false
    }

    // The session

    fun open(pc: Pc, key: ByteArray, prefs: Prefs) {
        close()
        touchMode = prefs.touchMode
        naturalScroll = prefs.naturalScroll
        speed = prefs.speed
        val d = Decoders.best
        // The new session starts without zoom. A surface created meanwhile must not get the old one.
        video.scaleX = 1f
        video.scaleY = 1f
        handle = Native.open(
            key, pc.port, pc.addresses.toTypedArray(),
            prefs.maxKbps, prefs.maxWidth, prefs.hevc,
            touchMode || mouse, naturalScroll, speed,
            resources.displayMetrics.density, refreshRate,
            d.avc, d.hevc, d.lowLatency, SDK_INT, wake,
        )
        if (handle == 0L) return
        surface?.let { Native.surface(handle, it) }
        tellLayout()
    }

    /** Leaves the PC. Harmless if there is no session. */
    fun close() {
        val old = handle
        if (old == 0L) return
        handle = 0L
        messages.removeCallbacksAndMessages(null)
        choreographer.removeFrameCallback(this)
        animating = false
        tickAt = NEVER
        queuedAt = NEVER
        hovering = false
        dragging = false
        Native.close(old)
        out.fill(0f)
        place()
        status = 0
        tellModifiers(0)
    }

    /** What the keyboard and its bar cover at the bottom. */
    fun cover(bottom: Int) {
        if (covered == bottom) return
        covered = bottom
        tellLayout()
    }

    fun point(touchMode: Boolean) {
        this.touchMode = touchMode
        tellInput()
    }

    fun letGo() {
        if (handle == 0L) return
        hovering = false
        dragging = false
        apply(Native.letGo(handle, now(), out))
    }

    fun stats(into: DoubleArray) {
        if (handle != 0L) Native.stats(handle, into)
    }

    // Keys and text

    fun key(code: Int, down: Boolean) {
        if (handle != 0L) apply(Native.key(handle, code, down, out))
    }

    fun tap(code: Int) {
        key(code, true)
        key(code, false)
    }

    fun modifier(index: Int) {
        if (handle != 0L) apply(Native.modifier(handle, index, now(), out))
    }

    fun type(text: String) {
        if (handle != 0L && text.isNotEmpty()) apply(Native.commit(handle, text, out))
    }

    fun erase(characters: Int) {
        if (handle != 0L && characters > 0) apply(Native.erase(handle, characters, out))
    }

    // After every call to Rust

    private fun now() = System.nanoTime() / 1e9

    private fun apply(flags: Int) {
        place()
        val wait = out[Native.TICK_MS]
        tickAt = if (wait < 0f || wait > 1e6f) NEVER else SystemClock.uptimeMillis() + wait.toLong() + 1
        if (tickAt < queuedAt) queueTick()
        if (flags and Native.ANIMATE != 0 && !animating) {
            animating = true
            choreographer.postFrameCallback(this)
        }
        if (flags and (Native.CLICKED or Native.DRAGGING) != 0) {
            if (!mouse) {
                val strong = flags and Native.DRAGGING != 0
                performHapticFeedback(
                    if (strong) HapticFeedbackConstants.LONG_PRESS else HapticFeedbackConstants.CONTEXT_CLICK
                )
            }
            onClick()
        }
        tellModifiers(flags ushr Native.MODIFIERS_SHIFT)
        val s = out[Native.STATUS].toInt()
        if (s != status) {
            status = s
            onStatus(s)
        }
    }

    private fun tellModifiers(bits: Int) {
        if (bits == modifiers) return
        modifiers = bits
        onModifiers(bits)
    }

    /** Runs for every movement of a finger: changes properties of views, no layout, nothing allocated. */
    private fun place() {
        val w = out[Native.SCREEN_W]
        val h = out[Native.SCREEN_H]
        val scale = out[Native.SCALE]
        if (w > 0f && h > 0f) {
            if (w != screenW || h != screenH) {
                screenW = w
                screenH = h
                requestLayout()
            }
            if (fit > 0f) {
                // Exactly 1 without zoom. Then Android aligns the picture to whole pixels.
                val zoom = scale / fit
                val exact = if (abs(zoom - 1f) < 0.0005f) 1f else zoom
                video.scaleX = exact
                video.scaleY = exact
                video.translationX = out[Native.VIDEO_X]
                video.translationY = out[Native.VIDEO_Y]
            }
        }
        val id = out[Native.SHAPE_ID].toInt()
        if (id != shapeId) newShape(id)
        val visible = out[Native.CURSOR_VISIBLE] != 0f && cursor.picture != null
        if (visible) {
            cursor.scaleX = scale
            cursor.scaleY = scale
            cursor.translationX = out[Native.CURSOR_X]
            cursor.translationY = out[Native.CURSOR_Y]
        }
        if (visible != cursorShown) {
            cursorShown = visible
            cursor.visibility = if (visible) VISIBLE else INVISIBLE
        }
    }

    private fun newShape(id: Int) {
        shapeId = id
        val w = out[Native.SHAPE_W].toInt()
        val h = out[Native.SHAPE_H].toInt()
        val pixels = if (handle != 0L && w > 0 && h > 0) Native.shape(handle) else null
        if (pixels == null || pixels.size != w * h * 4) return cursor.show(null)
        val b = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
        b.density = Bitmap.DENSITY_NONE
        // Upright, a PC pixel is often less than half a pixel here.
        b.setHasMipMap(true)
        b.copyPixelsFromBuffer(ByteBuffer.wrap(pixels))
        cursor.show(b)
    }

    // Rust's wishes: news, tick and animate

    private val messages = Handler(Looper.getMainLooper()) { m ->
        when (m.what) {
            NEWS -> if (handle != 0L) apply(Native.news(handle, now(), out))
            TICK -> tick()
            REST -> unhover()
        }
        true
    }

    /**
     * In front of everything else, also of the barrier that holds back messages until the next picture is
     * drawn. Messages come from Android's pool, and Rust asks only once until `news` was called.
     */
    private val wake = Native.Wake { messages.sendMessageAtFrontOfQueue(messages.obtainMessage(NEWS)) }

    private var tickAt = NEVER
    private var queuedAt = NEVER

    /**
     * A moving finger puts the tick off with every event. The message in the queue stays and looks at the
     * time when it arrives, so that moving does not touch the queue.
     */
    private fun queueTick() {
        if (queuedAt != NEVER) messages.removeMessages(TICK)
        queuedAt = tickAt
        val m = messages.obtainMessage(TICK)
        m.isAsynchronous = true
        messages.sendMessageAtTime(m, tickAt)
    }

    private fun tick() {
        queuedAt = NEVER
        when {
            handle == 0L || tickAt == NEVER -> {}
            SystemClock.uptimeMillis() < tickAt -> queueTick()
            else -> {
                tickAt = NEVER
                apply(Native.tick(handle, now(), out))
            }
        }
    }

    private val choreographer = Choreographer.getInstance()
    private var animating = false

    override fun doFrame(frameTimeNanos: Long) {
        animating = false
        if (handle != 0L) apply(Native.animate(handle, frameTimeNanos / 1e9, out))
    }

    // Surface and layout

    override fun surfaceCreated(holder: SurfaceHolder) {
        val s = holder.surface
        surface = s
        // Whatever the PC sends, a fast display shows it sooner.
        if (SDK_INT >= 30) s.setFrameRate(refreshRate, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT)
        if (handle != 0L) Native.surface(handle, s)
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        surface = null
        if (handle != 0L) Native.surface(handle, null)
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val w = MeasureSpec.getSize(widthSpec)
        val h = MeasureSpec.getSize(heightSpec)
        setMeasuredDimension(w, h)
        fit = if (screenW > 0f && screenH > 0f) min(w / screenW, h / screenH) else 0f
        // Before the PC has told its size, the surface is made all the same, so that no time is lost.
        val vw = if (fit > 0f) max((screenW * fit).roundToInt(), 1) else w
        val vh = if (fit > 0f) max((screenH * fit).roundToInt(), 1) else h
        video.measure(exactly(vw), exactly(vh))
        glass.measure(exactly(w), exactly(h))
    }

    private fun exactly(v: Int) = MeasureSpec.makeMeasureSpec(v, MeasureSpec.EXACTLY)

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        tellLayout()
        // A finger may start at the very edge. The first swipe from there only shows the system bars, and
        // the next one goes back, as on the iPhone.
        if (SDK_INT >= 29) systemGestureExclusionRects = listOf(Rect(0, 0, w, h))
    }

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        video.layout(0, 0, video.measuredWidth, video.measuredHeight)
        glass.layout(0, 0, r - l, b - t)
        cursor.layout(0, 0, cursor.picture?.width ?: 0, cursor.picture?.height ?: 0)
        place()
    }

    private fun tellLayout() {
        if (handle != 0L && width > 0 && height > 0) {
            apply(Native.layout(handle, width, height, 0, max(height - covered, 0), out))
        }
    }

    override fun shouldDelayChildPressedState() = false

    // Fingers

    private var touchMode = false
    private var naturalScroll = true
    private var speed = 1f
    private val ids = IntArray(MOST_FINGERS)
    private val xy = FloatArray(MOST_FINGERS * 2)

    override fun onTouchEvent(e: MotionEvent): Boolean {
        if (handle == 0L) return true
        if (e.isFromSource(InputDevice.SOURCE_MOUSE)) {
            mouseTouch(e)
            return true
        }
        useMouse(false)
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                // Until this finger leaves, every movement comes at once and not collected for the next
                // picture. Touchscreens report up to four times as often as the display draws.
                if (e.actionMasked == MotionEvent.ACTION_DOWN) requestUnbufferedDispatch(e)
                oneFinger(Native.DOWN, e)
            }
            MotionEvent.ACTION_MOVE -> {
                // Normally nothing was collected, only if this thread was busy.
                for (i in 0 until e.historySize) allFingers(e, i)
                allFingers(e, -1)
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                val palm = SDK_INT >= 33 && e.flags and MotionEvent.FLAG_CANCELED != 0
                if (palm) touch(Native.CANCEL, 0, time(e)) else oneFinger(Native.UP, e)
            }
            MotionEvent.ACTION_CANCEL -> touch(Native.CANCEL, 0, time(e))
        }
        return true
    }

    private fun oneFinger(kind: Int, e: MotionEvent) {
        val i = e.actionIndex
        ids[0] = e.getPointerId(i)
        xy[0] = e.getX(i)
        xy[1] = e.getY(i)
        touch(kind, 1, time(e))
    }

    /** `past`: which of the collected movements, or -1 for the newest. */
    private fun allFingers(e: MotionEvent, past: Int) {
        val n = min(e.pointerCount, MOST_FINGERS)
        for (i in 0 until n) {
            ids[i] = e.getPointerId(i)
            xy[2 * i] = if (past < 0) e.getX(i) else e.getHistoricalX(i, past)
            xy[2 * i + 1] = if (past < 0) e.getY(i) else e.getHistoricalY(i, past)
        }
        touch(Native.MOVE, n, if (past < 0) time(e) else pastTime(e, past))
    }

    /** Rust sends to the PC before this places the cursor. */
    private fun touch(kind: Int, count: Int, time: Double) = apply(Native.touch(handle, kind, ids, xy, count, time, out))

    private fun time(e: MotionEvent) = if (SDK_INT >= 34) e.eventTimeNanos / 1e9 else e.eventTime / 1e3

    private fun pastTime(e: MotionEvent, i: Int) =
        if (SDK_INT >= 34) e.getHistoricalEventTimeNanos(i) / 1e9 else e.getHistoricalEventTime(i) / 1e3

    // A mouse connected to the phone. Rust knows only fingers, so the mouse is played with those: while it is
    // used, one finger points where it touches. The PC's cursor is then always where the mouse points.

    private var mouse = false
    private var hovering = false
    private var dragging = false
    private var pressX = 0f
    private var pressY = 0f
    private var wheelX = 0f
    private var wheelY = 0f
    private val dp = resources.displayMetrics.density

    private fun useMouse(on: Boolean) {
        if (mouse == on) return
        mouse = on
        hovering = false
        dragging = false
        tellInput()
    }

    private fun tellInput() {
        if (handle != 0L) Native.input(handle, touchMode || mouse, naturalScroll, speed)
    }

    private fun finger(kind: Int, x: Float, y: Float, time: Double, id: Int = 0) {
        ids[0] = id
        xy[0] = x
        xy[1] = y
        touch(kind, 1, time)
    }

    override fun onHoverEvent(e: MotionEvent): Boolean {
        if (handle == 0L || !e.isFromSource(InputDevice.SOURCE_MOUSE)) return super.onHoverEvent(e)
        useMouse(true)
        if (e.actionMasked == MotionEvent.ACTION_HOVER_EXIT) {
            unhover()
        } else {
            finger(if (hovering) Native.MOVE else Native.DOWN, e.x, e.y, time(e))
            hovering = true
            // Then the PC may move the cursor again.
            messages.removeMessages(REST)
            messages.sendEmptyMessageDelayed(REST, 300)
        }
        return true
    }

    /** A finger that is taken away like this does not click. */
    private fun unhover() {
        messages.removeMessages(REST)
        if (!hovering) return
        hovering = false
        touch(Native.CANCEL, 0, now())
    }

    private fun mouseTouch(e: MotionEvent) {
        useMouse(true)
        val t = time(e)
        val left = e.buttonState and MotionEvent.BUTTON_PRIMARY != 0
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                requestUnbufferedDispatch(e)
                unhover()
                dragging = false
                pressX = e.x
                pressY = e.y
                if (e.buttonState and MotionEvent.BUTTON_SECONDARY != 0) {
                    // A tap with two fingers.
                    finger(Native.DOWN, e.x, e.y, t)
                    finger(Native.DOWN, e.x, e.y, t, 1)
                    finger(Native.UP, e.x, e.y, t)
                    finger(Native.UP, e.x, e.y, t, 1)
                    touch(Native.CANCEL, 0, t)
                }
            }
            MotionEvent.ACTION_MOVE -> when {
                dragging -> finger(Native.MOVE, e.x, e.y, t)
                left && hypot(e.x - pressX, e.y - pressY) > 8 * dp -> {
                    // A tap, and a second one that moves: this is how fingers drag.
                    click(t)
                    finger(Native.DOWN, pressX, pressY, t)
                    finger(Native.MOVE, e.x, e.y, t)
                    dragging = true
                }
                // Two fingers on a touchpad look like a mouse that is pressed without a button.
                e.buttonState == 0 -> {
                    scroll(e.x - pressX, e.y - pressY, e.x, e.y, t)
                    pressX = e.x
                    pressY = e.y
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (!dragging && e.actionMasked == MotionEvent.ACTION_UP && pressed == MotionEvent.BUTTON_PRIMARY) click(t)
                dragging = false
                pressed = 0
                // Ends a drag, and forgets the tap, or the next movement would be taken for a drag.
                touch(Native.CANCEL, 0, t)
            }
        }
        if (e.actionMasked == MotionEvent.ACTION_DOWN) pressed = e.buttonState
    }

    /** The buttons at the start, because none is pressed any more when the mouse lets go. */
    private var pressed = 0

    private fun click(t: Double) {
        finger(Native.DOWN, pressX, pressY, t)
        finger(Native.UP, pressX, pressY, t)
    }

    override fun onGenericMotionEvent(e: MotionEvent): Boolean {
        if (handle == 0L || e.actionMasked != MotionEvent.ACTION_SCROLL || !e.isFromSource(InputDevice.SOURCE_MOUSE)) {
            return super.onGenericMotionEvent(e)
        }
        useMouse(true)
        // Three wheel units for a dp and 120 for a notch. The setting for fingers does not count here.
        val notch = (if (naturalScroll) 40 else -40) * dp
        val x = -e.getAxisValue(MotionEvent.AXIS_HSCROLL) * notch
        val y = e.getAxisValue(MotionEvent.AXIS_VSCROLL) * notch
        scroll(x, y, e.x, e.y, time(e))
        return true
    }

    /** Two fingers that travel this far and are gone. */
    private fun scroll(dx: Float, dy: Float, x: Float, y: Float, t: Double) {
        wheelX += dx
        wheelY += dy
        // Shorter ways are not taken for a scroll.
        if (hypot(wheelX, wheelY) < 10 * dp) return
        unhover()
        finger(Native.DOWN, x, y, t)
        finger(Native.DOWN, x, y, t, 1)
        for (i in 0..1) {
            ids[i] = i
            xy[2 * i] = x + wheelX
            xy[2 * i + 1] = y + wheelY
        }
        touch(Native.MOVE, 2, t)
        touch(Native.CANCEL, 0, t)
        wheelX = 0f
        wheelY = 0f
    }

    private companion object {
        const val NEWS = 1
        const val TICK = 2
        const val REST = 3
        const val NEVER = Long.MAX_VALUE
        const val MOST_FINGERS = 16
    }
}
