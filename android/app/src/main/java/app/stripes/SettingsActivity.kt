package app.stripes

import android.app.Activity
import android.app.AlertDialog
import android.os.Build.VERSION.SDK_INT
import android.os.Bundle
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowInsets
import android.widget.Button
import android.widget.CheckBox
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.SeekBar
import android.widget.TextView
import kotlin.math.min
import kotlin.math.roundToInt

/** The settings for all PCs, saved as they are changed, and the list of gestures. */
class SettingsActivity : Activity() {
    private lateinit var prefs: Prefs

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        Theme.fullScreen(this)
        prefs = Prefs(this)
        setContentView(Page(this, bar(), content()))
    }

    private fun bar() = LinearLayout(this).apply {
        gravity = Gravity.CENTER_VERTICAL
        val edge = Theme.dp(context, 12f)
        setPadding(edge, edge / 2, edge, edge / 2)
        addView(Theme.icon(context, R.drawable.ic_back, getString(R.string.back)) { finish() })
        addView(Theme.heading(context, getString(R.string.settings), 24f), LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply {
            marginStart = edge
        })
    }

    private fun content(): View {
        val c = Column(this, 560f)

        section(c, R.string.section_picture, first = true)
        choice(
            c, R.string.quality,
            listOf(0, 5_000, 10_000, 20_000, 40_000, 80_000),
            { if (it == 0) getString(R.string.automatic) else getString(R.string.mbit, it / 1000) },
            { prefs.maxKbps },
        ) { prefs.maxKbps = it }
        choice(
            c, R.string.width,
            listOf(0, 2_560, 1_920, 1_280),
            { if (it == 0) getString(R.string.width_same) else getString(R.string.pixels, it) },
            { prefs.maxWidth },
        ) { prefs.maxWidth = it }
        choice(
            c, R.string.format,
            listOf(false, true),
            { getString(if (it) R.string.format_hevc else R.string.format_avc) },
            { prefs.hevc },
        ) { prefs.hevc = it }
        note(c, R.string.picture_note)

        section(c, R.string.section_pointer)
        choice(
            c, R.string.one_finger,
            listOf(false, true),
            { getString(if (it) R.string.one_finger_touch else R.string.one_finger_trackpad) },
            { prefs.touchMode },
        ) { prefs.touchMode = it }
        speed(c)
        check(c, R.string.natural, prefs.naturalScroll) { prefs.naturalScroll = it }

        section(c, R.string.section_stats)
        check(c, R.string.stats, prefs.showStats) { prefs.showStats = it }
        note(c, R.string.stats_note)

        section(c, R.string.section_gestures)
        gesture(c, R.string.gesture_tap, R.string.gesture_tap_does)
        gesture(c, R.string.gesture_tap2, R.string.gesture_tap2_does)
        gesture(c, R.string.gesture_drag2, R.string.gesture_drag2_does)
        gesture(c, R.string.gesture_hold, R.string.gesture_hold_does)
        gesture(c, R.string.gesture_pinch, R.string.gesture_pinch_does)
        return c
    }

    private fun section(c: Column, title: Int, first: Boolean = false) =
        c.put(Theme.heading(this, getString(title), 21f), if (first) 0f else 32f)

    private fun note(c: Column, text: Int) =
        c.put(Theme.body(this, getString(text)).apply { setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f) }, 8f)

    private fun label(text: CharSequence) = Theme.body(this, text).apply { setTextColor(Theme.PAPER) }

    /** Name and present choice, one under the other. A tap shows all choices. */
    private fun <T> choice(c: Column, title: Int, all: List<T>, name: (T) -> String, get: () -> T, set: (T) -> Unit) {
        val now = Theme.body(this, name(get()))
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = Theme.dp(context, 64f)
            val v = Theme.dp(context, 8f)
            val h = Theme.dp(context, 14f)
            setPadding(h, v, h, v)
            background = Theme.plate(context, Theme.FAINT)
            addView(label(getString(title)))
            addView(now)
            isFocusable = true
            accessibilityDelegate = Named(Button::class.java)
        }
        row.setOnClickListener {
            val at = all.indexOf(get())
            AlertDialog.Builder(this)
                .setTitle(title)
                .setSingleChoiceItems(all.map(name).toTypedArray(), at) { dialog, i ->
                    set(all[i])
                    now.text = name(all[i])
                    dialog.dismiss()
                }
                .setNegativeButton(R.string.cancel, null)
                .show()
        }
        c.put(row, 10f)
    }

    private fun check(c: Column, title: Int, on: Boolean, set: (Boolean) -> Unit) {
        val box = CheckBox(this).apply {
            text = getString(title)
            isChecked = on
            setButtonDrawable(R.drawable.box)
            buttonTintList = null
            background = Theme.plate(context, 0)
            setTextColor(Theme.PAPER)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            setPaddingRelative(Theme.dp(context, 12f), Theme.dp(context, 8f), 0, Theme.dp(context, 8f))
            minHeight = Theme.dp(context, 52f)
            gravity = Gravity.CENTER_VERTICAL or Gravity.START
            setOnCheckedChangeListener { _, v -> set(v) }
        }
        c.put(box, 6f)
    }

    /** From 0.5 to 3 in steps of a tenth. */
    private fun speed(c: Column) {
        val value = Theme.body(this, "")
        val title = label(getString(R.string.speed))
        val line = LinearLayout(this).apply {
            addView(title, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(value)
        }
        val bar = SeekBar(this).apply {
            id = View.generateViewId()
            min = 5
            max = 30
            progressDrawable = getDrawable(R.drawable.slider)
            thumb = getDrawable(R.drawable.slider_thumb)
            progressTintList = null
            thumbTintList = null
            splitTrack = false
            progress = (prefs.speed * 10).roundToInt()
            minimumHeight = Theme.dp(context, 48f)
            setPadding(Theme.dp(context, 7f), 0, Theme.dp(context, 7f), 0)
            contentDescription = getString(R.string.speed)
        }
        fun show() {
            value.text = getString(R.string.speed_value, bar.progress / 10f)
            if (SDK_INT >= 30) bar.stateDescription = value.text
        }
        show()
        bar.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(b: SeekBar, v: Int, user: Boolean) {
                show()
                if (user) prefs.speed = v / 10f
            }
            override fun onStartTrackingTouch(b: SeekBar) {}
            override fun onStopTrackingTouch(b: SeekBar) {}
        })
        // The slider says both when read aloud.
        line.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        c.put(line, 18f)
        c.put(bar)
    }

    /** What to do on the left and what happens on the right, or below if the letters are large. */
    private fun gesture(c: Column, what: Int, does: Int) {
        val large = resources.configuration.fontScale > 1.3f
        val row = LinearLayout(this).apply {
            orientation = if (large) LinearLayout.VERTICAL else LinearLayout.HORIZONTAL
            val v = Theme.dp(context, 10f)
            setPadding(0, v, 0, v)
            val p = if (large) LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT) else LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f)
            addView(label(getString(what)), p)
            addView(Theme.body(context, getString(does)), LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply {
                if (!large) marginStart = Theme.dp(context, 16f)
            })
            isFocusable = false
            contentDescription = "${getString(what)}: ${getString(does)}"
        }
        c.put(row, 0f)
        c.put(View(this).apply { setBackgroundColor(Theme.LINE) })
        c.getChildAt(c.childCount - 1).layoutParams.height = 1
    }
}

/** Tells screen readers what kind of control a view is. */
private class Named(private val kind: Class<out View>) : View.AccessibilityDelegate() {
    override fun onInitializeAccessibilityNodeInfo(host: View, info: android.view.accessibility.AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(host, info)
        info.className = kind.name
    }
}

/** A bar that stays, and below it the tiger's tail and the content, which scroll. */
private class Page(a: Activity, private val bar: View, content: View) : LinearLayout(a) {
    private val tail = TigerView(a, TigerView.Part.TAIL)

    init {
        orientation = VERTICAL
        addView(bar)
        val all = LinearLayout(a).apply {
            orientation = VERTICAL
            addView(tail, LayoutParams(MATCH_PARENT, 0))
            addView(content)
        }
        addView(ScrollView(a).apply { addView(all) }, LayoutParams(MATCH_PARENT, 0, 1f))
    }

    override fun onApplyWindowInsets(insets: WindowInsets): WindowInsets {
        val c = Theme.covered(insets)
        setPadding(c.left, c.top, c.right, c.bottom)
        return insets
    }

    /** No tail where height is scarce. */
    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val w = MeasureSpec.getSize(widthSpec) - paddingLeft - paddingRight
        val high = MeasureSpec.getSize(heightSpec) >= Theme.dp(context, 560f)
        val h = if (high) min((w * .2f).toInt(), Theme.dp(context, 130f)) else 0
        if (tail.layoutParams.height != h) tail.layoutParams = tail.layoutParams.also { it.height = h }
        super.onMeasure(widthSpec, heightSpec)
    }
}
