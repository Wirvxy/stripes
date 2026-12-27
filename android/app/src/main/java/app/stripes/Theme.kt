package app.stripes

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.BitmapShader
import android.graphics.Canvas
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.Shader
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build.VERSION.SDK_INT
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.Button
import android.widget.ImageButton
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/** The look of the Stripes window on the PC: the painting, plum, paper, and red only for danger. */
object Theme {
    const val PLUM = 0xFF200B21.toInt()
    const val PAPER = 0xFFF2EFE4.toInt()
    const val RED = 0xFFA2362A.toInt()

    /** Paper over plum, for longer text, for hints and for lines. */
    const val SOFT = 0xCCF2EFE4.toInt()
    const val HINT = 0x99F2EFE4.toInt()
    const val LINE = 0x33F2EFE4
    const val FAINT = 0x1AF2EFE4

    /** Roboto Condensed: the closest every phone has to the letters on the PC. */
    val CONDENSED: Typeface = Typeface.create("sans-serif-condensed-medium", Typeface.NORMAL)

    fun dp(c: Context, v: Float): Int = (v * c.resources.displayMetrics.density).roundToInt()

    fun heading(c: Context, text: CharSequence, sizeSp: Float = 27f): TextView = TextView(c).apply {
        this.text = text
        typeface = CONDENSED
        setTextSize(TypedValue.COMPLEX_UNIT_SP, sizeSp)
        setTextColor(PAPER)
        textAlignment = View.TEXT_ALIGNMENT_VIEW_START
        if (SDK_INT >= 28) isAccessibilityHeading = true
    }

    fun body(c: Context, text: CharSequence): TextView = TextView(c).apply {
        this.text = text
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
        setTextColor(SOFT)
        setLineSpacing(0f, 1.15f)
        textAlignment = View.TEXT_ALIGNMENT_VIEW_START
    }

    /** At least 48 dp high. Only one on each screen is the primary one. */
    fun button(c: Context, text: CharSequence, primary: Boolean, onClick: () -> Unit): Button =
        Button(c, null, 0).apply {
            this.text = text
            typeface = CONDENSED
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            setTextColor(if (primary) PLUM else PAPER)
            gravity = Gravity.CENTER
            minHeight = dp(c, 52f)
            minWidth = dp(c, 48f)
            setPadding(dp(c, 18f), dp(c, 10f), dp(c, 18f), dp(c, 10f))
            background = if (primary) plate(c, PAPER) else plate(c, 0, HINT)
            isFocusable = true
            setOnClickListener { onClick() }
        }

    /** A flat surface that answers to touch. */
    fun plate(c: Context, fill: Int, line: Int = 0): Drawable {
        fun shape(color: Int) = GradientDrawable().apply {
            cornerRadius = dp(c, 6f).toFloat()
            setColor(color)
        }
        val face = shape(fill)
        if (line != 0) face.setStroke(max(1, dp(c, 1.25f)), line)
        val touch = if (fill == PAPER) 0x40200B21 else LINE
        return RippleDrawable(ColorStateList.valueOf(touch), face, shape(PAPER))
    }

    fun icon(c: Context, drawable: Int, description: CharSequence, onClick: (View) -> Unit): ImageButton =
        ImageButton(c, null, 0).apply {
            setImageResource(drawable)
            contentDescription = description
            tooltipText = description
            scaleType = android.widget.ImageView.ScaleType.CENTER
            minimumWidth = dp(c, 48f)
            minimumHeight = dp(c, 48f)
            background = plate(c, 0)
            isFocusable = true
            setOnClickListener(onClick)
        }

    /** Makes the button that cannot be undone red. Call after `show`. */
    fun danger(dialog: AlertDialog) {
        val b = dialog.getButton(AlertDialog.BUTTON_POSITIVE) ?: return
        b.background = plate(b.context, RED)
        val side = dp(b.context, 16f)
        b.setPadding(side, b.paddingTop, side, b.paddingBottom)
    }

    /** Draws behind the system bars. */
    @Suppress("DEPRECATION")
    fun fullScreen(a: Activity) {
        val w = a.window
        if (SDK_INT >= 30) {
            w.setDecorFitsSystemWindows(false)
        } else {
            w.decorView.systemUiVisibility = w.decorView.systemUiVisibility or
                View.SYSTEM_UI_FLAG_LAYOUT_STABLE or
                View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION or
                View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
        }
        if (SDK_INT >= 28) {
            w.attributes = w.attributes.apply {
                layoutInDisplayCutoutMode =
                    if (SDK_INT >= 30) WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                    else WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
    }

    /** Clock and battery: dark on the painting, light on plum. */
    @Suppress("DEPRECATION")
    fun darkStatus(a: Activity, dark: Boolean) {
        if (SDK_INT >= 30) {
            val flag = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
            a.window.insetsController?.setSystemBarsAppearance(if (dark) flag else 0, flag)
        } else {
            val v = a.window.decorView
            val flag = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
            val now = if (dark) v.systemUiVisibility or flag else v.systemUiVisibility and flag.inv()
            if (now != v.systemUiVisibility) v.systemUiVisibility = now
        }
    }

    /** What system bars, camera hole and keyboard cover on each side. */
    @Suppress("DEPRECATION")
    fun covered(i: WindowInsets): Rect {
        if (SDK_INT >= 30) {
            val all = WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or WindowInsets.Type.ime()
            return i.getInsets(all).let { Rect(it.left, it.top, it.right, it.bottom) }
        }
        val r = Rect(
            i.systemWindowInsetLeft, i.systemWindowInsetTop, i.systemWindowInsetRight, i.systemWindowInsetBottom,
        )
        val hole = if (SDK_INT >= 28) i.displayCutout else null
        if (SDK_INT >= 28 && hole != null) {
            r.set(
                max(r.left, hole.safeInsetLeft), max(r.top, hole.safeInsetTop),
                max(r.right, hole.safeInsetRight), max(r.bottom, hole.safeInsetBottom),
            )
        }
        return r
    }
}

/** The painting, always cut by the edges of its place. */
class TigerView(c: Context, private val part: Part) : View(c) {
    enum class Part { WHOLE, FACE, TAIL }

    /** What the status bar covers at the top. */
    var covered = 0
        set(v) {
            if (field != v) {
                field = v
                place()
            }
        }

    // Beyond its edge the paper goes on as in a mirror.
    private val paint = Paint(Paint.FILTER_BITMAP_FLAG).apply {
        shader = BitmapShader(painting(c), Shader.TileMode.MIRROR, Shader.TileMode.MIRROR)
    }

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) = place()

    /** Lengths in the painting are of 1024. The tiger goes from 191, 78 to 833, 948. */
    private fun place() {
        val w = width.toFloat()
        val h = height.toFloat()
        if (w <= 0 || h <= 0) return
        val scale: Float
        val x: Float // of the painting, in the middle of this view
        val top: Float // of the painting, at the top of this view
        when (part) {
            Part.WHOLE -> {
                val free = h - covered
                // All of it if there is room, but never so small that the mirror shows a second one.
                scale = max(min(w / 700, free / 905), w / 1200)
                x = 512f
                val spare = max(0f, free / scale - 905)
                top = 62 - spare / 2 - covered / scale
            }
            Part.FACE -> {
                val wide = w / resources.displayMetrics.density
                scale = max(w / (490 + (wide - 400).coerceIn(0f, 500f) * .5f), h / 860)
                x = 396f
                top = (610 - h / scale / 2).coerceIn(185f, max(185f, 1010 - h / scale))
            }
            Part.TAIL -> {
                scale = w / 590
                x = 588f
                top = 64f
            }
        }
        paint.shader.setLocalMatrix(Matrix().apply {
            setTranslate(-x, -top)
            postScale(scale, scale)
            postTranslate(w / 2, 0f)
        })
        invalidate()
    }

    override fun onDraw(canvas: Canvas) = canvas.drawRect(0f, 0f, width.toFloat(), height.toFloat(), paint)

    private companion object {
        private var shared: Bitmap? = null

        /** Kept for all screens. */
        fun painting(c: Context): Bitmap =
            shared ?: BitmapFactory.decodeResource(c.resources, R.drawable.tiger).also { shared = it }
    }
}

/** One under the other, no wider than is good to read, in the middle of what is left. */
class Column(c: Context, maxWidthDp: Float) : LinearLayout(c) {
    private val most = Theme.dp(c, maxWidthDp)

    init {
        orientation = VERTICAL
        gravity = Gravity.CENTER_VERTICAL
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val side = max(0, MeasureSpec.getSize(widthSpec) - most) / 2
        val edge = Theme.dp(context, 24f)
        setPadding(max(edge, side), edge, max(edge, side), edge)
        super.onMeasure(widthSpec, heightSpec)
    }

    fun put(v: View, above: Float = 0f, width: Int = ViewGroup.LayoutParams.MATCH_PARENT) {
        val p = LayoutParams(width, ViewGroup.LayoutParams.WRAP_CONTENT)
        p.topMargin = Theme.dp(context, above)
        addView(v, p)
    }
}

/**
 * A picture on top and a plum panel below, or side by side if the window is wide. The panel gets the height
 * it needs, the picture all the rest. Only if that is too little, the panel scrolls.
 *
 * @param strip keeps the picture below the status bar, for pictures on which one could not read the clock
 */
class Split(
    private val a: Activity,
    private val picture: View,
    content: View,
    private val strip: Boolean,
    /** What is covered of the picture on each side. */
    private val onCovered: (Rect) -> Unit,
) : ViewGroup(a) {
    private val panel = ScrollView(a).apply {
        isFillViewport = true
        addView(content, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
    }
    private var covered = Rect()
    private val onPicture = Rect()
    private val pictureAt = Rect()
    private val panelAt = Rect()
    private var dark: Boolean? = null

    init {
        addView(picture)
        addView(panel)
    }

    override fun onApplyWindowInsets(insets: WindowInsets): WindowInsets {
        val now = Theme.covered(insets)
        if (now != covered) {
            covered = now
            requestLayout()
        }
        return insets
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val w = MeasureSpec.getSize(widthSpec)
        val h = MeasureSpec.getSize(heightSpec)
        setMeasuredDimension(w, h)
        val c = covered
        val sideBySide = w > h && w >= Theme.dp(a, 480f)
        val top = if (strip || sideBySide) c.top else 0
        if (sideBySide) {
            val share = ((w - c.left - c.right) * .42f).toInt()
            if (layoutDirection == LAYOUT_DIRECTION_RTL) {
                pictureAt.set(w - c.right - share, top, w, h)
                panelAt.set(c.left, c.top, pictureAt.left, h - c.bottom)
                onPicture.set(0, 0, c.right, 0)
            } else {
                pictureAt.set(0, top, c.left + share, h)
                panelAt.set(pictureAt.right, c.top, w - c.right, h - c.bottom)
                onPicture.set(c.left, 0, 0, 0)
            }
        } else {
            val inner = w - c.left - c.right
            val free = h - c.bottom
            panel.measure(exactly(inner), MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED))
            val least = top + (free * .24f).toInt()
            val most = max(least, (w * 1.45f).toInt())
            val edge = (free - panel.measuredHeight).coerceIn(least, most)
            pictureAt.set(0, top, w, edge)
            panelAt.set(c.left, edge, w - c.right, free)
            onPicture.set(c.left, if (top == 0) c.top else 0, c.right, 0)
        }
        onCovered(onPicture)
        picture.measure(exactly(pictureAt.width()), exactly(pictureAt.height()))
        panel.measure(exactly(panelAt.width()), exactly(panelAt.height()))
        val now = top == 0 && c.top > 0
        if (now != dark) {
            dark = now
            post { Theme.darkStatus(a, now) }
        }
    }

    private fun exactly(v: Int) = MeasureSpec.makeMeasureSpec(max(0, v), MeasureSpec.EXACTLY)

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        pictureAt.let { picture.layout(it.left, it.top, it.right, it.bottom) }
        panelAt.let { panel.layout(it.left, it.top, it.right, it.bottom) }
    }

    override fun shouldDelayChildPressedState() = false
}
