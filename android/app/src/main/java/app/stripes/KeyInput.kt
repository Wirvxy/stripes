package app.stripes

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Rect
import android.os.Build.VERSION.SDK_INT
import android.text.Editable
import android.text.InputType
import android.text.Selection
import android.text.SpannableStringBuilder
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.ExtractedText
import android.view.inputmethod.ExtractedTextRequest
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import kotlin.math.max
import kotlin.math.min

/**
 * An invisible view that the phone's keyboard types into, and the keys of a real keyboard.
 *
 * Keyboards differ a lot in what they send for the same word: single letters, a growing unfinished word, an
 * old word made unfinished again and then replaced, or key events. All of them expect a text field that can be
 * read. So there is a small one here, which Android's own code changes as the keyboard says. After each
 * change (a batch counts as one) the PC gets the difference between the old and the new text. That is why
 * `Native.compose` is not needed: it knows nothing of words that become unfinished again.
 */
@SuppressLint("ViewConstructor")
class KeyInput(context: Context, private val pc: PcScreen) : View(context) {
    /** What the keyboard believes to be around its cursor. */
    private val text = SpannableStringBuilder()
    /** The same as the PC has it, and where the PC's caret is in it. */
    private var sent = ""
    private var caret = 0
    private var batch = 0
    private var current: Connection? = null

    private val manager = context.getSystemService(InputMethodManager::class.java)

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        defaultFocusHighlightEnabled = false
        contentDescription = context.getString(R.string.session_typing)
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO
        fresh()
    }

    fun show() {
        requestFocus()
        manager.showSoftInput(this, 0)
    }

    fun hide() {
        manager.hideSoftInputFromWindow(windowToken, 0)
    }

    override fun onFocusChanged(gained: Boolean, direction: Int, from: Rect?) {
        super.onFocusChanged(gained, direction, from)
        importantForAccessibility = if (gained) IMPORTANT_FOR_ACCESSIBILITY_YES else IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(info: EditorInfo): InputConnection {
        // Exactly what is typed: no corrections, no suggestions, no capitals of its own. Not a password
        // field, because those take away dictation, emoji and most languages.
        info.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
            InputType.TYPE_TEXT_FLAG_MULTI_LINE
        info.imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_ENTER_ACTION or
            EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        fresh()
        batch = 0
        info.initialSelStart = text.length
        info.initialSelEnd = text.length
        if (SDK_INT >= 30) info.setInitialSurroundingText(text)
        return Connection().also { current = it }
    }

    /**
     * The PC's caret went somewhere else, by a click or an arrow key, or the connection was lost. What was
     * typed before must not be corrected any more, or the backspaces for that would hit something else.
     * Rust forgets its own copy in the same situations.
     */
    fun forget() {
        val unfinished = BaseInputConnection.getComposingSpanStart(text) >= 0
        if (batch > 0 || (!unfinished && caret == FILLER.length && sent == FILLER)) return
        fresh()
        if (current == null) return
        // Starting again is the only way to end an unfinished word, but it also turns the keyboard back from
        // digits to letters. So not each time.
        if (unfinished) manager.restartInput(this) else report()
    }

    private fun fresh() {
        text.clear()
        text.clearSpans()
        text.append(FILLER)
        Selection.setSelection(text, text.length)
        sent = FILLER
        caret = FILLER.length
    }

    private fun report() = manager.updateSelection(
        this, Selection.getSelectionStart(text), Selection.getSelectionEnd(text),
        BaseInputConnection.getComposingSpanStart(text), BaseInputConnection.getComposingSpanEnd(text),
    )

    /** Types the difference on the PC. */
    private fun sync() {
        val new = text.toString()
        val from = Selection.getSelectionStart(text)
        val to = Selection.getSelectionEnd(text)
        // Marked text is only marked on the phone. The PC's caret stays until something happens to it.
        val target = if (from == to || new != sent) max(from, to).coerceAtLeast(0) else caret
        val shortcut = pc.modifiers and SHORTCUTS != 0 && (new != sent || target != caret)
        if (new != sent) change(new, target, shortcut) else move(new, caret, target)
        sent = new
        caret = target
        val unfinished = BaseInputConnection.getComposingSpanStart(text) >= 0
        when {
            // Ctrl+C has not typed a c, and Ctrl with an arrow or backspace went further than one letter.
            shortcut -> forget()
            // Something to delete must always be left, or the keyboard stops repeating backspace.
            !unfinished && from == to && (caret < LEAST || text.length > MOST) -> {
                fresh()
                report()
            }
            else -> report()
        }
    }

    private fun change(new: String, target: Int, shortcut: Boolean) {
        val old = sent
        val rest = old.length - caret
        // Nearly always what is behind the caret stays, and then the caret need not move.
        var tail = if (new.length - target == rest && old.regionMatches(caret, new, target, rest)) rest else {
            var n = 0
            val most = min(old.length, new.length)
            while (n < most && old[old.length - 1 - n] == new[new.length - 1 - n]) n++
            n
        }
        val most = min(old.length, new.length) - tail
        var head = 0
        while (head < most && old[head] == new[head]) head++
        // Never half an emoji.
        if (head > 0 && old[head - 1].isHighSurrogate()) head--
        if (tail > 0 && old[old.length - tail].isLowSurrogate()) tail--

        val gone = Character.codePointCount(old, head, old.length - tail)
        val typed = new.substring(head, new.length - tail)
        if (shortcut) {
            when {
                // The backspace key itself, once.
                typed.isEmpty() -> pc.erase(1)
                gone == 0 -> pc.type(typed)
                // The keyboard corrected a word at the same time. With Ctrl, the backspaces for that would
                // each delete a whole word, so only the key that was tapped counts.
                else -> pc.type(typed.substring(typed.offsetByCodePoints(typed.length, -1)))
            }
            return
        }
        move(old, caret, old.length - tail)
        pc.erase(gone)
        pc.type(typed)
        move(new, new.length - tail, target)
    }

    /** With the arrow keys, for keyboards that move the cursor by a swipe over the space bar. */
    private fun move(s: String, from: Int, to: Int) {
        if (from == to) return
        val key = if (to < from) LEFT else RIGHT
        repeat(Character.codePointCount(s, min(from, to), max(from, to))) { pc.tap(key) }
    }

    private inner class Connection : BaseInputConnection(this@KeyInput, true) {
        private val stale: Editable by lazy { SpannableStringBuilder() }

        /** Android closes an old connection after the new one has begun. It must not touch the new text. */
        private val mine get() = current === this

        override fun getEditable(): Editable = if (mine) text else stale

        override fun beginBatchEdit(): Boolean {
            if (mine) batch++
            return mine
        }

        override fun endBatchEdit(): Boolean {
            if (!mine || batch == 0) return false
            if (--batch == 0) sync()
            return batch > 0
        }

        override fun setSelection(start: Int, end: Int): Boolean {
            beginBatchEdit()
            super.setSelection(start, end)
            endBatchEdit()
            return true
        }

        override fun closeConnection() {
            super.closeConnection()
            if (mine) {
                current = null
                batch = 0
            }
        }

        override fun performEditorAction(action: Int): Boolean = commitText("\n", 1)

        /** Many keyboards send backspace and enter like this, and some digits. */
        override fun sendKeyEvent(e: KeyEvent): Boolean {
            if (!mine) return false
            // Some keyboards have a Ctrl key of their own. Then everything goes as keys.
            val alone = !e.isCtrlPressed && !e.isAltPressed && !e.isMetaPressed
            if (alone && e.keyCode == KeyEvent.KEYCODE_DEL) {
                if (e.action == KeyEvent.ACTION_DOWN) backspace()
                return true
            }
            val c = e.unicodeChar
            val sign = c != 0 && c and KeyCharacterMap.COMBINING_ACCENT == 0
            if (!alone || !sign) return hardware(e) || super.sendKeyEvent(e)
            if (e.action == KeyEvent.ACTION_DOWN) commitText(String(Character.toChars(c)), 1)
            return true
        }

        private fun backspace() {
            beginBatchEdit()
            val a = min(Selection.getSelectionStart(text), Selection.getSelectionEnd(text))
            val b = max(Selection.getSelectionStart(text), Selection.getSelectionEnd(text))
            if (a < b) text.delete(a, b) else if (b > 0) text.delete(Character.offsetByCodePoints(text, b, -1), b)
            endBatchEdit()
        }

        override fun getExtractedText(request: ExtractedTextRequest?, flags: Int) = ExtractedText().apply {
            val all = getEditable()
            text = all.toString()
            partialStartOffset = -1
            partialEndOffset = -1
            selectionStart = max(Selection.getSelectionStart(all), 0)
            selectionEnd = max(Selection.getSelectionEnd(all), 0)
        }
    }

    // A real keyboard

    private val held = BooleanArray(256)
    /** An accent waiting for its letter. */
    private var accent = 0

    /** The window is no longer in front, and nobody will tell when the keys go up. */
    fun letGo() {
        held.fill(false)
        accent = 0
        forget()
    }

    /**
     * Keys go to the PC as keys, so that holding W works in a game and Ctrl+C is a real one. Signs go as text
     * instead, because where they are depends on the keyboard's language. False if the phone should have it.
     */
    fun hardware(e: KeyEvent): Boolean {
        // The mouse's back button goes back in the PC's browser, and does not leave the PC.
        val back = e.keyCode == KeyEvent.KEYCODE_BACK && e.isFromSource(InputDevice.SOURCE_MOUSE)
        val code = if (back) BROWSER_BACK else virtualKey(e.keyCode)
        val down = e.action == KeyEvent.ACTION_DOWN
        if (down) {
            val c = sign(e, code)
            if (c != 0) {
                if (c > 0) pc.type(String(Character.toChars(c)))
                forget()
                return true
            }
        }
        if (code == 0) return false
        if (!down && !held[code]) return true
        held[code] = down
        pc.key(code, down)
        if (down && code !in MODIFIER_KEYS) forget()
        return true
    }

    /** The character to type, 0 if it goes as a key, or -1 for an accent that waits. */
    private fun sign(e: KeyEvent, code: Int): Int {
        // The right Alt key makes signs on many keyboards.
        if (e.isCtrlPressed || e.isMetaPressed || e.metaState and KeyEvent.META_ALT_LEFT_ON != 0) return 0
        val c = e.unicodeChar
        if (c and KeyCharacterMap.COMBINING_ACCENT != 0) {
            accent = c and KeyCharacterMap.COMBINING_ACCENT_MASK
            return -1
        }
        if (c < 32) return 0
        if (accent != 0) {
            val both = KeyCharacterMap.getDeadChar(accent, c)
            accent = 0
            if (both != 0) return both
        }
        // On the number pad the key says more than the sign.
        if (code in 0x60..0x6F) return 0
        return if (c < 128 && c.toChar().uppercaseChar().code == code) 0 else c
    }

    private companion object {
        const val LEFT = 0x25
        const val RIGHT = 0x27
        const val BROWSER_BACK = 0xA6
        /** Ctrl, Alt and Win of the bits in `PcScreen.modifiers`. */
        const val SHORTCUTS = 0b11_00_11_11
        val MODIFIER_KEYS = 0xA0..0xA5

        /**
         * Always stands before the cursor, so that there is something to delete. Short words, because some
         * keyboards delete whole words after a while.
         */
        val FILLER = "a ".repeat(500)
        const val LEAST = 200
        const val MOST = 4000
    }
}

/** The Windows virtual key for one of Android's, or 0 for those that stay on the phone. */
private fun virtualKey(key: Int): Int = when (key) {
    in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> 0x41 + key - KeyEvent.KEYCODE_A
    in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> 0x30 + key - KeyEvent.KEYCODE_0
    in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> 0x70 + key - KeyEvent.KEYCODE_F1
    in KeyEvent.KEYCODE_NUMPAD_0..KeyEvent.KEYCODE_NUMPAD_9 -> 0x60 + key - KeyEvent.KEYCODE_NUMPAD_0
    KeyEvent.KEYCODE_DEL -> 0x08
    KeyEvent.KEYCODE_TAB -> 0x09
    KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> 0x0D
    KeyEvent.KEYCODE_BREAK -> 0x13
    KeyEvent.KEYCODE_CAPS_LOCK -> 0x14
    KeyEvent.KEYCODE_ESCAPE -> 0x1B
    KeyEvent.KEYCODE_SPACE -> 0x20
    KeyEvent.KEYCODE_PAGE_UP -> 0x21
    KeyEvent.KEYCODE_PAGE_DOWN -> 0x22
    KeyEvent.KEYCODE_MOVE_END -> 0x23
    KeyEvent.KEYCODE_MOVE_HOME -> 0x24
    KeyEvent.KEYCODE_DPAD_LEFT -> 0x25
    KeyEvent.KEYCODE_DPAD_UP -> 0x26
    KeyEvent.KEYCODE_DPAD_RIGHT -> 0x27
    KeyEvent.KEYCODE_DPAD_DOWN -> 0x28
    KeyEvent.KEYCODE_SYSRQ -> 0x2C
    KeyEvent.KEYCODE_INSERT -> 0x2D
    KeyEvent.KEYCODE_FORWARD_DEL -> 0x2E
    KeyEvent.KEYCODE_META_LEFT -> 0x5B
    KeyEvent.KEYCODE_META_RIGHT -> 0x5C
    KeyEvent.KEYCODE_MENU -> 0x5D
    KeyEvent.KEYCODE_NUMPAD_MULTIPLY -> 0x6A
    KeyEvent.KEYCODE_NUMPAD_ADD -> 0x6B
    KeyEvent.KEYCODE_NUMPAD_SUBTRACT -> 0x6D
    KeyEvent.KEYCODE_NUMPAD_DOT -> 0x6E
    KeyEvent.KEYCODE_NUMPAD_DIVIDE -> 0x6F
    KeyEvent.KEYCODE_NUM_LOCK -> 0x90
    KeyEvent.KEYCODE_SCROLL_LOCK -> 0x91
    KeyEvent.KEYCODE_SHIFT_LEFT -> 0xA0
    KeyEvent.KEYCODE_SHIFT_RIGHT -> 0xA1
    KeyEvent.KEYCODE_CTRL_LEFT -> 0xA2
    KeyEvent.KEYCODE_CTRL_RIGHT -> 0xA3
    KeyEvent.KEYCODE_ALT_LEFT -> 0xA4
    // For shortcuts; without one the sign is typed.
    KeyEvent.KEYCODE_SEMICOLON -> 0xBA
    KeyEvent.KEYCODE_EQUALS -> 0xBB
    KeyEvent.KEYCODE_COMMA -> 0xBC
    KeyEvent.KEYCODE_MINUS -> 0xBD
    KeyEvent.KEYCODE_PERIOD -> 0xBE
    KeyEvent.KEYCODE_SLASH -> 0xBF
    KeyEvent.KEYCODE_GRAVE -> 0xC0
    KeyEvent.KEYCODE_LEFT_BRACKET -> 0xDB
    KeyEvent.KEYCODE_BACKSLASH -> 0xDC
    KeyEvent.KEYCODE_RIGHT_BRACKET -> 0xDD
    KeyEvent.KEYCODE_APOSTROPHE -> 0xDE
    else -> 0
}
