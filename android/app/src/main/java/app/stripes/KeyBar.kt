package app.stripes

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.Button
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min

/** The keys that the phone's keyboard does not have, in a row that scrolls. */
@SuppressLint("ViewConstructor")
class KeyBar(context: Context) : LinearLayout(context) {
    /** A Windows virtual key goes down or up. */
    var onKey: (Int, Boolean) -> Unit = { _, _ -> }
    /** 0 Ctrl, 1 Alt, 2 Shift, 3 Win. */
    var onModifier: (Int) -> Unit = {}
    var onHide: () -> Unit = {}

    private val row = LinearLayout(context)
    private val modifiers = ArrayList<Key>()
    private val gap = Theme.dp(context, 6f)
    private var held: Key? = null

    init {
        gravity = Gravity.CENTER_VERTICAL
        setBackgroundColor(Theme.PLUM)
        sides(0, 0)

        key("Esc", R.string.session_key_escape, 0x1B)
        key("Tab", R.string.session_key_tab, 0x09)
        modifier("Ctrl", R.string.session_key_control)
        modifier("Alt", R.string.session_key_alt)
        modifier("Shift", R.string.session_key_shift)
        modifier("Win", R.string.session_key_windows)
        arrow(0f, R.string.session_key_left, 0x25)
        arrow(90f, R.string.session_key_up, 0x26)
        arrow(270f, R.string.session_key_down, 0x28)
        arrow(180f, R.string.session_key_right, 0x27)
        key("Del", R.string.session_key_delete, DELETE, repeats = true)
        key("Home", R.string.session_key_home, 0x24)
        key("End", R.string.session_key_end, 0x23)
        key("PgUp", R.string.session_key_page_up, 0x21)
        key("PgDn", R.string.session_key_page_down, 0x22)
        for (n in 1..12) add(Key("F$n", 0, 0f, context.getString(R.string.session_key_f, n), 0x6F + n, false))

        // From here a finger can go to the left without pressing anything: see Key.onTouchEvent.
        val scroll = HorizontalScrollView(context).apply {
            isHorizontalScrollBarEnabled = false
            isHorizontalFadingEdgeEnabled = true
            setFadingEdgeLength(Theme.dp(context, 20f))
            overScrollMode = OVER_SCROLL_NEVER
            addView(row)
        }
        addView(scroll, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f))
        val hide = Key(null, R.drawable.session_hide, 0f, context.getString(R.string.session_hide_keyboard), 0, false)
        hide.tapped = { onHide() }
        addView(hide, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT).apply { marginStart = gap })
        show(0)
    }

    /** Keeps the keys out from under the camera when the phone lies on its side. */
    fun sides(left: Int, right: Int) {
        val edge = Theme.dp(context, 4f)
        setPadding(left + gap, edge, right + gap, edge)
    }

    /** `bits`: two for each modifier, see Native.MODIFIERS_SHIFT. */
    fun show(bits: Int) = modifiers.forEachIndexed { i, k -> k.level(bits shr (2 * i) and 3) }

    /** What misses the keys must not click on the PC. */
    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(e: MotionEvent) = true

    /** Also stops repeating. */
    fun letGo() {
        held?.cancel()
    }

    private fun add(k: Key) {
        row.addView(k, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT).apply {
            if (row.childCount > 0) marginStart = gap
        })
    }

    private fun key(title: String, spoken: Int, code: Int, repeats: Boolean = false) =
        add(Key(title, 0, 0f, context.getString(spoken), code, repeats))

    private fun arrow(turn: Float, spoken: Int, code: Int) =
        add(Key(null, R.drawable.session_arrow, turn, context.getString(spoken), code, true))

    private fun modifier(title: String, spoken: Int) {
        val index = modifiers.size
        val k = Key(title, 0, 0f, context.getString(spoken), 0, false)
        k.tapped = { onModifier(index) }
        modifiers.add(k)
        add(k)
    }

    /**
     * Presses only when the finger leaves, or for keys that repeat, after a moment in which it did not move.
     * If it swipes along the row instead, the row takes the touch away and nothing is pressed.
     */
    private inner class Key(
        private val title: String?, icon: Int, private val turn: Float,
        private val spoken: String, private val code: Int, private val repeats: Boolean,
    ) : View(context), Runnable {
        var tapped: () -> Unit = {
            onKey(code, true)
            onKey(code, false)
        }

        private val least = Theme.dp(context, 48f)
        private val radius = Theme.dp(context, 6f).toFloat()
        private val face = Paint(Paint.ANTI_ALIAS_FLAG)
        private val ink = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            typeface = Theme.CONDENSED
            textAlign = Paint.Align.CENTER
            val m = resources.displayMetrics
            // Follows the user's size, but only as far as the row stays usable.
            textSize = min(TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 16f, m), 26 * m.density)
        }
        private val picture = if (icon == 0) null else context.getDrawable(icon)

        private var level = 0
        private var startX = 0f
        private var startY = 0f
        private var since = 0L
        /** Touched, but not pressed on the PC yet. */
        private var waiting = false
        private var down = false

        init {
            isClickable = true
            contentDescription = spoken
        }

        fun level(new: Int) {
            level = new
            contentDescription = context.getString(
                R.string.session_key_state, spoken,
                context.getString(
                    when (new) {
                        0 -> R.string.session_key_off
                        1 -> R.string.session_key_once
                        else -> R.string.session_key_locked
                    }
                ),
            )
            invalidate()
        }

        override fun onMeasure(widthSpec: Int, heightSpec: Int) {
            val text = if (title == null) 0f else ink.measureText(title) + 24 * resources.displayMetrics.density
            setMeasuredDimension(max(least, text.toInt()), least)
        }

        override fun onDraw(canvas: Canvas) {
            face.color = if (level > 0) Theme.PAPER else if (isPressed) Theme.LINE else Theme.FAINT
            canvas.drawRoundRect(0f, 0f, width.toFloat(), height.toFloat(), radius, radius, face)
            ink.color = if (level > 0) Theme.PLUM else Theme.PAPER
            val x = width / 2f
            val y = height / 2f
            if (title != null) canvas.drawText(title, x, y - (ink.ascent() + ink.descent()) / 2, ink)
            if (level == 2) {
                // Locked: a line below, as phone keyboards show it.
                val half = min(ink.measureText(title ?: ""), width * .7f) / 2
                val top = y + ink.textSize * .72f
                canvas.drawRect(x - half, top, x + half, top + max(2f, radius / 3), ink)
            }
            if (picture != null) {
                val w = picture.intrinsicWidth / 2
                val h = picture.intrinsicHeight / 2
                picture.setBounds(-w, -h, w, h)
                canvas.save()
                canvas.translate(x, y)
                canvas.rotate(turn)
                picture.draw(canvas)
                canvas.restore()
            }
        }

        @SuppressLint("ClickableViewAccessibility")
        override fun onTouchEvent(e: MotionEvent): Boolean {
            when (e.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    isPressed = true
                    if (repeats) {
                        held?.cancel()
                        held = this
                        isPressed = true
                        startX = e.rawX
                        startY = e.rawY
                        since = e.eventTime
                        waiting = true
                        // A mistake costs more with Del than the wait.
                        postDelayed(this, if (code == DELETE) CAREFUL else SOON)
                    }
                }
                MotionEvent.ACTION_MOVE -> {
                    // By now a swipe has moved the finger a little. Then wait until that is certain.
                    if (waiting && hypot(e.rawX - startX, e.rawY - startY) >= gap / 3f) {
                        removeCallbacks(this)
                        postDelayed(this, max(CAREFUL - (e.eventTime - since), 1))
                    }
                }
                MotionEvent.ACTION_UP -> {
                    if (repeats) {
                        // A tap shorter than the wait.
                        if (waiting) press()
                        cancel()
                    } else {
                        isPressed = false
                        if (e.x >= 0 && e.y >= 0 && e.x < width && e.y < height) performClick()
                    }
                }
                MotionEvent.ACTION_CANCEL -> cancel()
            }
            return true
        }

        /** Also what TalkBack calls. */
        override fun performClick(): Boolean {
            super.performClick()
            tapped()
            return true
        }

        private fun press() {
            waiting = false
            down = true
            // From now on the finger may wander.
            parent.requestDisallowInterceptTouchEvent(true)
            onKey(code, true)
        }

        /** Pressing again without letting go is what a real keyboard sends while a key is held. */
        override fun run() {
            if (waiting) {
                press()
                postDelayed(this, 400)
            } else if (down) {
                onKey(code, true)
                postDelayed(this, 45)
            }
        }

        fun cancel() {
            isPressed = false
            waiting = false
            removeCallbacks(this)
            if (held === this) held = null
            if (down) {
                down = false
                onKey(code, false)
            }
        }

        override fun onDetachedFromWindow() {
            super.onDetachedFromWindow()
            cancel()
        }

        override fun drawableStateChanged() {
            super.drawableStateChanged()
            invalidate()
        }

        override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
            super.onInitializeAccessibilityNodeInfo(info)
            info.className = Button::class.java.name
        }
    }

    private companion object {
        const val DELETE = 0x2E
        // Milliseconds
        const val SOON = 70L
        const val CAREFUL = 150L
    }
}
