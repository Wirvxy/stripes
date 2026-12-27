package app.stripes

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Build.VERSION.SDK_INT
import android.os.Bundle
import android.text.InputType
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction
import android.view.inputmethod.EditorInfo
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.PopupMenu

/** The start: add the first PC, or tap one to control it. */
class HomeActivity : Activity() {
    private lateinit var store: Store
    private var shown: Pair<List<Pc>, String?>? = null

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        // Opened by an installer's "Open", then again from the icon: Android would put a second home screen
        // over the running session. Leaving at once shows the session again.
        if (!isTaskRoot && intent.action == Intent.ACTION_MAIN && intent.hasCategory(Intent.CATEGORY_LAUNCHER)) {
            finish()
            return
        }
        Theme.fullScreen(this)
        store = Store(this)
    }

    override fun onResume() {
        super.onResume()
        show()
    }

    private fun show() {
        val pcs = store.pcs
        val now = pcs to store.last
        if (now == shown) return
        shown = now
        val column = Column(this, 480f)
        if (pcs.isEmpty()) empty(column) else list(column, pcs)
        val tiger = TigerView(this, if (pcs.isEmpty()) TigerView.Part.WHOLE else TigerView.Part.FACE)
        setContentView(Split(this, tiger, column, strip = pcs.isNotEmpty()) { tiger.covered = it.top })
    }

    private fun empty(column: Column) {
        column.put(top(getString(R.string.home_empty_title), 30f))
        column.put(Theme.body(this, getString(R.string.home_empty_text)), 4f)
        column.put(Theme.button(this, getString(R.string.scan), true) { add() }, 24f)
    }

    private fun list(column: Column, pcs: List<Pc>) {
        column.put(top(resources.getQuantityString(R.plurals.home_title, pcs.size), 27f))
        column.put(Theme.body(this, getString(R.string.home_text)), 2f)
        // The one used last is the main button.
        val main = pcs.find { it.id == store.last } ?: pcs.first()
        pcs.forEachIndexed { i, pc -> column.put(row(pc, pc == main), if (i == 0) 20f else 10f) }
        column.put(Theme.button(this, getString(R.string.add_another), false) { add() }, 10f)
    }

    /** The heading with the way to the settings. */
    private fun top(title: CharSequence, size: Float) = LinearLayout(this).apply {
        gravity = Gravity.CENTER_VERTICAL
        addView(Theme.heading(context, title, size), LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        val settings = Theme.icon(context, R.drawable.ic_settings, getString(R.string.settings)) {
            startActivity(Intent(context, SettingsActivity::class.java))
        }
        // The picture of the button lines up with the edge of the text.
        addView(settings, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply {
            marginEnd = -Theme.dp(context, 12f)
        })
    }

    private fun row(pc: Pc, main: Boolean): View {
        val row = LinearLayout(this)
        val color = if (main) Theme.PLUM else Theme.PAPER
        val more = Theme.icon(this, R.drawable.ic_more, getString(R.string.more_for, pc.name)) { menu(it, pc) }
        more.drawable.mutate().setTint(color)
        val name = Theme.heading(this, pc.name, 21f).apply {
            setTextColor(color)
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
            if (SDK_INT >= 28) isAccessibilityHeading = false
        }
        row.gravity = Gravity.CENTER_VERTICAL
        row.minimumHeight = Theme.dp(this, 68f)
        row.setPaddingRelative(Theme.dp(this, 18f), Theme.dp(this, 8f), Theme.dp(this, 6f), Theme.dp(this, 8f))
        row.background = Theme.plate(this, if (main) Theme.PAPER else Theme.FAINT)
        row.addView(name, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        row.addView(more)
        row.contentDescription = pc.name
        row.isFocusable = true
        row.setOnClickListener { open(pc) }
        row.setOnLongClickListener {
            menu(more, pc)
            true
        }
        row.accessibilityDelegate = object : View.AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                info.className = Button::class.java.name
                info.addAction(AccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK, getString(R.string.action_connect)))
                info.addAction(AccessibilityAction(AccessibilityNodeInfo.ACTION_LONG_CLICK, getString(R.string.action_more)))
            }
        }
        return row
    }

    private fun add() = startActivity(Intent(this, AddActivity::class.java))

    private fun open(pc: Pc) {
        store.last = pc.id
        SessionActivity.start(this, pc.id)
    }

    private fun menu(at: View, pc: Pc) {
        val menu = PopupMenu(this, at, Gravity.END)
        menu.menu.add(R.string.rename).setOnMenuItemClickListener {
            rename(pc)
            true
        }
        menu.menu.add(R.string.remove).setOnMenuItemClickListener {
            remove(pc)
            true
        }
        menu.show()
    }

    private fun rename(pc: Pc) {
        val field = EditText(this).apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_WORDS
            imeOptions = EditorInfo.IME_ACTION_DONE
            isSingleLine = true
            hint = getString(R.string.name)
            setText(pc.name)
            setSelectAllOnFocus(true)
        }
        val side = Theme.dp(this, 20f)
        val frame = FrameLayout(this).apply {
            setPadding(side, Theme.dp(context, 8f), side, 0)
            addView(field, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        fun save() {
            val name = field.text.trim().toString()
            if (name.isNotEmpty()) store.rename(pc.id, name)
            show()
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle(R.string.rename_title)
            .setView(frame)
            .setPositiveButton(R.string.rename) { _, _ -> save() }
            .setNegativeButton(R.string.cancel, null)
            .create()
        field.setOnEditorActionListener { _, _, _ ->
            save()
            dialog.dismiss()
            true
        }
        dialog.window?.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE)
        dialog.show()
        field.requestFocus()
    }

    private fun remove(pc: Pc) {
        val dialog = AlertDialog.Builder(this)
            .setTitle(getString(R.string.remove_title, pc.name))
            .setMessage(R.string.remove_text)
            .setPositiveButton(R.string.remove) { _, _ ->
                store.remove(pc.id)
                show()
            }
            .setNegativeButton(R.string.cancel, null)
            .show()
        Theme.danger(dialog)
    }
}
