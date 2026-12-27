package app.stripes

import android.content.Context
import android.content.SharedPreferences

/** The user's settings, the same for all PCs and saved at once. Nothing secret goes in here. */
class Prefs(context: Context) {
    private val saved: SharedPreferences =
        context.applicationContext.getSharedPreferences("settings", Context.MODE_PRIVATE)

    /** 0 = automatic. */
    var maxKbps: Int
        get() = saved.getInt("maxKbps", 0)
        set(v) = saved.edit().putInt("maxKbps", v).apply()

    /** 0 = as wide as the PC. */
    var maxWidth: Int
        get() = saved.getInt("maxWidth", 0)
        set(v) = saved.edit().putInt("maxWidth", v).apply()

    var hevc: Boolean
        get() = saved.getBoolean("hevc", false)
        set(v) = saved.edit().putBoolean("hevc", v).apply()

    /** One finger points where it touches instead of working like a trackpad. */
    var touchMode: Boolean
        get() = saved.getBoolean("touchMode", false)
        set(v) = saved.edit().putBoolean("touchMode", v).apply()

    var naturalScroll: Boolean
        get() = saved.getBoolean("naturalScroll", true)
        set(v) = saved.edit().putBoolean("naturalScroll", v).apply()

    var speed: Float
        get() = saved.getFloat("speed", 1f).coerceIn(0.5f, 3f)
        set(v) = saved.edit().putFloat("speed", v.coerceIn(0.5f, 3f)).apply()

    var showStats: Boolean
        get() = saved.getBoolean("showStats", false)
        set(v) = saved.edit().putBoolean("showStats", v).apply()
}
