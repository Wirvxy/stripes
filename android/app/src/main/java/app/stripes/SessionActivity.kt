package app.stripes

import android.annotation.SuppressLint
import android.annotation.TargetApi
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.net.wifi.WifiManager
import android.os.Build.VERSION.SDK_INT
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.TypedValue
import android.util.Log
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.View.INVISIBLE
import android.view.View.VISIBLE
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowInsets
import android.view.WindowInsetsAnimation
import android.view.WindowInsetsController
import android.view.WindowManager
import android.view.accessibility.AccessibilityManager
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/** The PC's screen with everything that floats over it. Connected only while it is visible. */
class SessionActivity : Activity() {
    companion object {
        private const val PC = "pc"

        private const val CONNECTING = 0
        private const val CONNECTED = 1
        private const val NO_ANSWER = 3

        fun start(context: Context, pcId: String) {
            // Both take a moment the first time. It passes while Android opens the screen.
            Thread({
                Decoders.best
                Native.hashCode()
            }, "Stripes start").start()
            context.startActivity(Intent(context, SessionActivity::class.java).putExtra(PC, pcId))
        }
    }

    private lateinit var pc: Pc
    private lateinit var store: Store
    private lateinit var prefs: Prefs

    private lateinit var root: FrameLayout
    private lateinit var screen: PcScreen
    private lateinit var keys: KeyInput
    private lateinit var bar: KeyBar
    private lateinit var top: LinearLayout
    private lateinit var controls: LinearLayout
    private lateinit var handle: View
    private lateinit var keyboardButton: ImageButton
    private lateinit var modeButton: ImageButton
    private lateinit var statsButton: ImageButton
    private lateinit var stats: TextView
    private lateinit var pill: LinearLayout
    private lateinit var pillText: TextView
    /** Where the panel goes: below the controls. */
    private lateinit var middle: FrameLayout
    private var panelTitle: String? = null

    private val ui = Handler(Looper.getMainLooper())
    private var status = CONNECTING
    private var wasConnected = false
    private var started = false

    // Coming and going

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        store = Store(this)
        prefs = Prefs(this)
        pc = intent.getStringExtra(PC)?.let(store::find) ?: return finish()
        Theme.fullScreen(this)
        @Suppress("DEPRECATION") // Up to Android 10 this is what makes the system tell the keyboard's height.
        window.setSoftInputMode(
            WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE or WindowManager.LayoutParams.SOFT_INPUT_STATE_HIDDEN
        )
        if (SDK_INT >= 35) window.isFrameRatePowerSavingsBalanced = false
        build()
        setContentView(root)
        hideBars()
        screen.refreshRate = fastest()
        screen.requestFocus()
    }

    override fun onStart() {
        super.onStart()
        val key = store.key(pc.id)
        if (key == null) {
            fade(controls, false)
            help(getString(R.string.missing_title), getString(R.string.missing_text, pc.name))
            return
        }
        started = true
        wasConnected = false
        moving = 0 // An animation that was cut off by leaving does not say that it ended.
        screen.open(pc, key, prefs)
        key.fill(0)
        showMode()
        changed(CONNECTING)
    }

    override fun onStop() {
        super.onStop()
        leave()
    }

    private fun leave() {
        if (!started) return
        started = false
        bar.letGo()
        keys.letGo()
        screen.close()
        ui.removeCallbacksAndMessages(null)
        awake(false)
    }

    /** Says goodbye at once. Android calls `onStop` only when the next screen is there. */
    private fun disconnect() {
        leave()
        finish()
    }

    @Suppress("OVERRIDE_DEPRECATION") // The new way is for apps that announce it in the manifest.
    override fun onBackPressed() {
        if (typing) setTyping(false) else disconnect()
    }

    override fun onWindowFocusChanged(focused: Boolean) {
        super.onWindowFocusChanged(focused)
        if (!::root.isInitialized) return
        if (focused) return hideBars()
        bar.letGo()
        keys.letGo()
        screen.letGo()
    }

    override fun onConfigurationChanged(new: Configuration) {
        super.onConfigurationChanged(new)
        // A folding phone has two displays.
        if (::root.isInitialized) screen.refreshRate = fastest()
    }

    override fun dispatchKeyEvent(e: KeyEvent): Boolean =
        started && status == CONNECTED && keys.hardware(e) || super.dispatchKeyEvent(e)

    @Suppress("DEPRECATION")
    private fun hideBars() {
        if (SDK_INT >= 30) {
            val c = window.insetsController ?: return
            c.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            c.hide(WindowInsets.Type.systemBars())
        } else {
            window.decorView.systemUiVisibility = window.decorView.systemUiVisibility or
                View.SYSTEM_UI_FLAG_FULLSCREEN or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION or
                View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
        }
    }

    /** Asks for the display's quickest mode without changing its resolution. */
    @Suppress("DEPRECATION")
    private fun fastest(): Float {
        val display = (if (SDK_INT >= 30) display else windowManager.defaultDisplay) ?: return 60f
        val now = display.mode
        val best = display.supportedModes
            .filter { it.physicalWidth == now.physicalWidth && it.physicalHeight == now.physicalHeight }
            .maxByOrNull { it.refreshRate } ?: now
        val a = window.attributes
        if (a.preferredDisplayModeId != best.modeId) {
            a.preferredDisplayModeId = best.modeId
            window.attributes = a
        }
        return best.refreshRate
    }

    /** Keeps Wi-Fi from saving power, which delays packets by up to a tenth of a second. */
    private val wifi: WifiManager.WifiLock by lazy {
        @Suppress("DEPRECATION")
        val mode = if (SDK_INT >= 29) WifiManager.WIFI_MODE_FULL_LOW_LATENCY else WifiManager.WIFI_MODE_FULL_HIGH_PERF
        applicationContext.getSystemService(WifiManager::class.java).createWifiLock(mode, "Stripes").apply {
            setReferenceCounted(false)
        }
    }
    private var wifiHeld = false

    private fun awake(on: Boolean) {
        // A PC that does not answer is no reason to keep the phone awake.
        if (on && status != NO_ANSWER) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        val lock = on && status == CONNECTED
        if (lock == wifiHeld) return
        wifiHeld = lock
        if (lock) wifi.acquire() else wifi.release()
    }

    // The connection

    private val tooLong = Runnable { help(helpTitle(), null) }

    private fun helpTitle() =
        getString(if (wasConnected) R.string.session_help_lost else R.string.session_help_connecting, pc.name)

    private fun changed(new: Int) {
        status = new
        if (new == CONNECTED) wasConnected = true
        awake(true)
        keys.forget()
        ui.removeCallbacks(tooLong)
        help(null, null)
        val words = when (new) {
            CONNECTED -> getString(R.string.session_connected)
            CONNECTING -> getString(R.string.session_connecting, pc.name)
            NO_ANSWER -> helpTitle()
            else -> getString(R.string.session_reconnecting)
        }
        when (new) {
            CONNECTED -> {}
            NO_ANSWER -> tooLong.run()
            else -> {
                pillText.text = words
                ui.postDelayed(tooLong, 8000)
            }
        }
        // Usually the PC answers so quickly that the words would only flicker.
        fade(pill, new != CONNECTED && new != NO_ANSWER, 250)
        showControls(true)
        ui.removeCallbacks(tellStats)
        stats.visibility = INVISIBLE
        statsRunning = false
        tellStats.run()
        @Suppress("DEPRECATION") // Until Android 16, which is newer than what this is built for.
        root.announceForAccessibility(words)
    }

    // Controls

    private val hideControls = Runnable { showControls(false) }

    private fun showControls(on: Boolean) {
        val spoken = getSystemService(AccessibilityManager::class.java).isTouchExplorationEnabled
        if (!on && (status != CONNECTED || spoken)) return
        fade(controls, on)
        fade(handle, !on)
        if (on) used()
    }

    /** Every use puts off the hiding. */
    private fun used() {
        ui.removeCallbacks(hideControls)
        if (started) ui.postDelayed(hideControls, 4000)
    }

    private fun fade(v: View, on: Boolean, delay: Long = 0) {
        v.animate().cancel()
        if (on == (v.visibility == VISIBLE) && v.alpha == (if (on) 1f else 0f)) return
        if (on) v.visibility = VISIBLE
        v.animate().alpha(if (on) 1f else 0f).setStartDelay(if (on) delay else 0).setDuration(if (on) 150 else 200)
            .withEndAction { if (!on) v.visibility = INVISIBLE }
    }

    private fun showMode() {
        modeButton.setImageResource(if (prefs.touchMode) R.drawable.session_trackpad else R.drawable.session_touch)
        name(modeButton, if (prefs.touchMode) R.string.session_to_trackpad else R.string.session_to_touch)
        light(statsButton, prefs.showStats)
    }

    private fun name(b: View, text: Int) {
        b.contentDescription = getString(text)
        b.tooltipText = b.contentDescription
    }

    private fun light(b: ImageButton, on: Boolean) {
        b.isSelected = on
        b.background = Theme.plate(this, if (on) Theme.PAPER else 0)
        b.imageTintList = ColorStateList.valueOf(if (on) Theme.PLUM else Theme.PAPER)
    }

    // Statistics

    private val figures = DoubleArray(6)
    private var statsRunning = false

    private val tellStats = object : Runnable {
        override fun run() {
            if (!started || status != CONNECTED || !prefs.showStats) {
                statsRunning = false
                stats.visibility = INVISIBLE
                return
            }
            screen.stats(figures)
            // The first figures would be about the time since the last look.
            if (statsRunning) {
                stats.text = line()
                stats.visibility = VISIBLE
            }
            statsRunning = true
            ui.postDelayed(this, 500)
        }
    }

    private fun line(): String {
        val delay = figures[3]
        val last = when {
            delay <= 0 -> getString(R.string.session_stats_unknown)
            figures[5] != 0.0 -> getString(R.string.session_stats_phone, delay)
            else -> getString(R.string.session_stats_decoder, delay)
        }
        val line = getString(R.string.session_stats, figures[0], figures[1], figures[2], last)
        // For finding out where a phone loses time: adb logcat -s Stripes
        Log.d("Stripes", "$line, ${(figures[4] * 10).toInt() / 10.0} ms of it in the decoder")
        return line
    }

    // Keyboard

    private var typing = false
    private var imeShown = false
    /** What the keyboard covers now, and what it will cover when it is all there. */
    private var ime = 0
    private var imeFull = 0
    /** How many animations of the keyboard are running. */
    private var moving = 0
    /** How much of the bar has come out, 0 to 1. */
    private var barOut = 0f

    /** With a real keyboard no other one comes, and the bar appears alone. */
    private val barAlone = Runnable { if (moving == 0) settleBar() }

    private fun setTyping(on: Boolean) {
        if (on == typing) return
        typing = on
        light(keyboardButton, on)
        name(keyboardButton, if (on) R.string.session_hide_keyboard else R.string.session_show_keyboard)
        ui.removeCallbacks(barAlone)
        if (on) {
            if (!imeShown) keys.show()
            ui.postDelayed(barAlone, 350)
        } else {
            bar.letGo()
            if (imeShown) keys.hide() else screen.requestFocus()
            if (moving == 0 && ime == 0) settleBar()
        }
    }

    private fun settleBar() {
        barOut = if (typing) 1f else 0f
        placeBar()
    }

    /** Follows the keyboard. Moves the bar without a layout, and the picture through Rust. */
    private fun keyboardAt(height: Int) {
        ime = height
        val part = if (imeFull > 0) (height.toFloat() / imeFull).coerceIn(0f, 1f) else 0f
        barOut = when {
            moving == 0 -> if (typing) 1f else 0f
            typing -> max(barOut, part)
            else -> min(barOut, part)
        }
        placeBar()
    }

    private fun placeBar() {
        val out = (bar.height * barOut).roundToInt()
        bar.visibility = if (out > 0) VISIBLE else INVISIBLE
        bar.translationY = (bar.height - out - ime).toFloat()
        screen.cover(ime + out)
    }

    @Suppress("DEPRECATION")
    private fun insets(i: WindowInsets) {
        var holeLeft = 0
        var holeTop = 0
        var holeRight = 0
        if (SDK_INT >= 28) i.displayCutout?.let {
            holeLeft = it.safeInsetLeft
            holeTop = it.safeInsetTop
            holeRight = it.safeInsetRight
        }
        bar.sides(holeLeft, holeRight)
        val edge = Theme.dp(this, 6f)
        top.setPadding(holeLeft, holeTop + edge, holeRight, 0)
        val side = Theme.dp(this, 16f)
        middle.setPadding(holeLeft + side, holeTop + edge + Theme.dp(this, 56f), holeRight + side, side)

        // Before Android 11 the navigation bar is in the same figure, but it is never this high.
        val height = if (SDK_INT >= 30) i.getInsets(WindowInsets.Type.ime()).bottom
        else i.systemWindowInsetBottom.let { if (it > Theme.dp(this, 100f)) it else 0 }
        val shown = height > 0
        if (shown != imeShown) {
            imeShown = shown
            // Also when the user closed the keyboard with its own button.
            setTyping(shown)
            if (!shown) screen.requestFocus()
        }
        if (moving == 0) {
            imeFull = height
            keyboardAt(height)
        }
    }

    @TargetApi(30)
    private inner class Follow : WindowInsetsAnimation.Callback(DISPATCH_MODE_STOP) {
        private fun isKeyboard(a: WindowInsetsAnimation) = a.typeMask and WindowInsets.Type.ime() != 0

        override fun onPrepare(a: WindowInsetsAnimation) {
            if (isKeyboard(a)) moving++
        }

        override fun onStart(a: WindowInsetsAnimation, b: WindowInsetsAnimation.Bounds): WindowInsetsAnimation.Bounds {
            if (isKeyboard(a)) imeFull = b.upperBound.bottom
            return b
        }

        override fun onProgress(i: WindowInsets, running: MutableList<WindowInsetsAnimation>): WindowInsets {
            if (moving > 0) keyboardAt(i.getInsets(WindowInsets.Type.ime()).bottom)
            return i
        }

        override fun onEnd(a: WindowInsetsAnimation) {
            if (!isKeyboard(a)) return
            moving = max(moving - 1, 0)
            if (moving == 0) root.rootWindowInsets?.let(::insets)
        }
    }

    // Views

    private fun build() {
        root = FrameLayout(this)
        screen = PcScreen(this).apply {
            onStatus = ::changed
            onModifiers = { bar.show(it) }
            onClick = { keys.forget() }
        }
        keys = KeyInput(this, screen)
        bar = KeyBar(this).apply {
            visibility = INVISIBLE
            onKey = { code, down ->
                screen.key(code, down)
                if (down) keys.forget()
            }
            onModifier = screen::modifier
            onHide = { setTyping(false) }
            addOnLayoutChangeListener { _, _, t, _, b, _, oldT, _, oldB -> if (b - t != oldB - oldT) placeBar() }
        }
        buildControls()
        buildPill()

        root.addView(screen, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        root.addView(keys, FrameLayout.LayoutParams(1, 1))
        root.addView(pill, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.CENTER))
        middle = FrameLayout(this)
        root.addView(middle, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        root.addView(top, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.TOP))
        root.addView(bar, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.BOTTOM))
        root.setOnApplyWindowInsetsListener { _, i ->
            insets(i)
            i
        }
        if (SDK_INT >= 30) root.setWindowInsetsAnimationCallback(Follow())
    }

    /** Dark enough for paper-coloured letters on any picture. */
    private fun dark(): Drawable = GradientDrawable().apply {
        cornerRadius = Theme.dp(this@SessionActivity, 6f).toFloat()
        setColor(0xEB200B21.toInt())
    }

    private fun buildControls() {
        controls = LinearLayout(this).apply { background = dark() }
        fun button(icon: Int, text: Int, click: () -> Unit): ImageButton {
            val b = Theme.icon(this, icon, getString(text)) {
                used()
                click()
            }
            controls.addView(b, LinearLayout.LayoutParams(Theme.dp(this, 52f), Theme.dp(this, 48f)))
            return b
        }
        keyboardButton = button(R.drawable.session_keyboard, R.string.session_show_keyboard) { setTyping(!typing) }
        modeButton = button(R.drawable.session_touch, R.string.session_to_touch) {
            prefs.touchMode = !prefs.touchMode
            screen.point(prefs.touchMode)
            showMode()
            @Suppress("DEPRECATION")
            root.announceForAccessibility(
                getString(if (prefs.touchMode) R.string.session_touch else R.string.session_trackpad)
            )
        }
        statsButton = button(R.drawable.session_stats, R.string.session_stats_button) {
            prefs.showStats = !prefs.showStats
            showMode()
            ui.removeCallbacks(tellStats)
            statsRunning = false
            tellStats.run()
        }
        button(R.drawable.ic_settings, R.string.settings) {
            startActivity(Intent(this, SettingsActivity::class.java))
        }
        button(R.drawable.session_close, R.string.session_disconnect) { disconnect() }

        // A short line, in a place large enough for a finger.
        val line = GradientDrawable().apply {
            cornerRadius = Theme.dp(this@SessionActivity, 2f).toFloat()
            setColor(0xB3F2EFE4.toInt())
            setStroke(Theme.dp(this@SessionActivity, 1f), 0x80200B21.toInt())
        }
        handle = View(this).apply {
            background = InsetDrawable(
                line, Theme.dp(context, 14f), Theme.dp(context, 2f), Theme.dp(context, 14f), Theme.dp(context, 40f),
            )
            contentDescription = getString(R.string.session_show_controls)
            alpha = 0f
            visibility = INVISIBLE
            setOnClickListener { showControls(true) }
        }

        stats = TextView(this).apply {
            background = dark()
            setTextColor(Theme.PAPER)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            fontFeatureSettings = "tnum"
            gravity = Gravity.CENTER
            val side = Theme.dp(context, 10f)
            setPadding(side, Theme.dp(context, 4f), side, Theme.dp(context, 4f))
            visibility = INVISIBLE
        }

        val place = FrameLayout(this)
        place.addView(controls, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.CENTER_HORIZONTAL))
        place.addView(
            handle,
            FrameLayout.LayoutParams(Theme.dp(this, 72f), Theme.dp(this, 48f), Gravity.CENTER_HORIZONTAL),
        )
        top = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            addView(place, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            addView(stats, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply {
                topMargin = Theme.dp(context, 8f)
            })
            // A fixed width: then new figures need no layout, twice a second and maybe under a finger.
            addOnLayoutChangeListener { _, l, _, r, _, _, _, _, _ ->
                val longest = getString(
                    R.string.session_stats, 888.0, 888.8, 888.8, getString(R.string.session_stats_decoder, 888.0),
                )
                val wish = stats.paint.measureText(longest).toInt() + stats.paddingLeft + stats.paddingRight
                val width = min(wish, r - l - paddingLeft - paddingRight - Theme.dp(context, 16f))
                if (width > 0 && abs(width - stats.maxWidth) > 1) stats.post { stats.width = width }
            }
        }
    }

    private fun spinner(size: Float) = ProgressBar(this).apply {
        indeterminateTintList = ColorStateList.valueOf(Theme.PAPER)
        layoutParams = LinearLayout.LayoutParams(Theme.dp(context, size), Theme.dp(context, size)).apply {
            marginEnd = Theme.dp(context, 12f)
        }
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    private fun buildPill() {
        pillText = Theme.body(this, "").apply { setTextColor(Theme.PAPER) }
        pill = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            background = dark()
            val side = Theme.dp(context, 18f)
            setPadding(side, Theme.dp(context, 12f), side, Theme.dp(context, 12f))
            addView(spinner(20f))
            addView(pillText)
            alpha = 0f
            visibility = INVISIBLE
        }
    }

    /** Explains what to check when the PC does not answer, or just `message`. Without a title it goes. */
    private fun help(title: String?, message: String?) {
        if (title == panelTitle) return
        panelTitle = title
        middle.removeAllViews()
        if (title == null) return
        fade(pill, false)

        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val edge = Theme.dp(context, 20f)
            setPadding(edge, edge, edge, edge)
        }
        fun put(v: View, above: Float, width: Int = MATCH_PARENT) =
            content.addView(v, LinearLayout.LayoutParams(width, WRAP_CONTENT).apply { topMargin = Theme.dp(content.context, above) })

        put(LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            if (message == null) addView(spinner(22f))
            addView(Theme.heading(context, title, 21f), LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        }, 0f)
        if (message != null) {
            put(Theme.body(this, message), 12f)
        } else {
            for ((icon, text) in arrayOf(
                R.drawable.session_pc to R.string.session_check_pc,
                R.drawable.session_wifi to R.string.session_check_network,
                R.drawable.session_shield to R.string.session_check_firewall,
            )) put(Theme.body(this, getString(text)).apply {
                setCompoundDrawablesRelativeWithIntrinsicBounds(icon, 0, 0, 0)
                compoundDrawablePadding = Theme.dp(context, 14f)
            }, 14f)
        }
        put(Theme.button(this, getString(R.string.session_close), true) { disconnect() }, 20f, WRAP_CONTENT)

        val most = Theme.dp(this, 420f)
        val scroll = object : ScrollView(this) {
            override fun onMeasure(widthSpec: Int, heightSpec: Int) =
                super.onMeasure(MeasureSpec.makeMeasureSpec(min(most, MeasureSpec.getSize(widthSpec)), MeasureSpec.EXACTLY), heightSpec)
        }
        scroll.background = GradientDrawable().apply {
            cornerRadius = Theme.dp(this@SessionActivity, 6f).toFloat()
            setColor(Theme.PLUM)
        }
        scroll.addView(content)
        middle.addView(scroll, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.CENTER))
    }
}
