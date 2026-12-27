package app.stripes

import android.view.Surface

/**
 * The Rust side, android/core. Except for `parse`, call everything from the main thread.
 *
 * Times are SystemClock.uptimeMillis() / 1000.0, the clock of MotionEvent. Lengths are pixels.
 * Functions with `out` fill it as described at the constants below and return flags.
 */
object Native {
    init {
        System.loadLibrary("stripes_core")
    }

    fun interface Wake {
        /** Called on a Rust thread: post to the main thread and call `news` there. */
        fun wake()
    }

    // Places in `out`
    const val VIDEO_X = 0
    const val VIDEO_Y = 1
    /** Pixels on the phone for one pixel of the PC. The video is SCREEN_W * SCALE wide. */
    const val SCALE = 2
    const val CURSOR_X = 3
    const val CURSOR_Y = 4
    /** 0 or 1. */
    const val CURSOR_VISIBLE = 5
    /** Milliseconds after which to call `tick`, or -1. Replaces any earlier wish. */
    const val TICK_MS = 6
    /** Size of the PC's screen, 0 until known. */
    const val SCREEN_W = 7
    const val SCREEN_H = 8
    /** 0 connecting, 1 connected, 2 reconnecting, 3 no answer but still trying. */
    const val STATUS = 9
    /** Goes up with every new cursor picture. Then call `shape`; its size is SHAPE_W x SHAPE_H. */
    const val SHAPE_ID = 10
    const val SHAPE_W = 11
    const val SHAPE_H = 12
    const val OUT_SIZE = 13

    // Flags
    const val CLICKED = 1
    const val DRAGGING = 2
    /** Call `animate` before every picture the phone draws, until a call returns without this. */
    const val ANIMATE = 4
    /** Two bits for each of Ctrl, Alt, Shift, Win: 0 off, 1 for the next key, 2 locked. */
    const val MODIFIERS_SHIFT = 8

    // Kinds of touch
    const val DOWN = 0
    const val MOVE = 1
    const val UP = 2
    const val CANCEL = 3

    /**
     * Reads a pairing code. One element, "1", "2" or "3", if it is no Stripes code, from a newer
     * version, or damaged. Otherwise name, port, key as 64 hex digits, address, address...
     */
    external fun parse(text: String): Array<String>

    /**
     * Starts connecting and returns a handle. `hosts` are IPv4 addresses or names.
     * `avc` and `hevc` are the decoders to use, or "" for Android's choice.
     * `lowLatency`: bit 0 if the H.264 decoder has FEATURE_LowLatency, bit 1 if the HEVC one has.
     */
    external fun open(
        key: ByteArray, port: Int, hosts: Array<String>,
        maxKbps: Int, maxWidth: Int, useHevc: Boolean,
        touchMode: Boolean, naturalScroll: Boolean, speed: Float,
        density: Float, refreshHz: Float,
        avc: String, hevc: String, lowLatency: Int, sdk: Int, wake: Wake,
    ): Long

    /** Lets go of everything held on the PC, says goodbye and frees the handle. */
    external fun close(handle: Long)

    /** Both take effect while streaming. */
    external fun stream(handle: Long, maxKbps: Int, maxWidth: Int, useHevc: Boolean)
    external fun input(handle: Long, touchMode: Boolean, naturalScroll: Boolean, speed: Float)

    /** The video goes straight to this surface. With null, returns once nothing uses the old one. */
    external fun surface(handle: Long, surface: Surface?)

    /** Size of the whole screen, and top and bottom of the part no keyboard covers. */
    external fun layout(handle: Long, width: Int, height: Int, clearTop: Int, clearBottom: Int, out: FloatArray): Int

    external fun news(handle: Long, time: Double, out: FloatArray): Int

    /** `ids` and `xy` (x, y, x, y...): the finger that landed or left, or for MOVE all `count` fingers. */
    external fun touch(handle: Long, kind: Int, ids: IntArray, xy: FloatArray, count: Int, time: Double, out: FloatArray): Int
    external fun tick(handle: Long, time: Double, out: FloatArray): Int
    external fun animate(handle: Long, time: Double, out: FloatArray): Int

    /** `code` is a Windows virtual key. Repeated presses without letting go are key repeats. */
    external fun key(handle: Long, code: Int, down: Boolean, out: FloatArray): Int
    /** 0 Ctrl, 1 Alt, 2 Shift, 3 Win. */
    external fun modifier(handle: Long, index: Int, time: Double, out: FloatArray): Int
    /** Text the phone's keyboard may still change. Only the difference is typed on the PC. */
    external fun compose(handle: Long, text: String, out: FloatArray): Int
    /** Final text. Replaces what was being composed. */
    external fun commit(handle: Long, text: String, out: FloatArray): Int
    external fun finishComposing(handle: Long)
    external fun erase(handle: Long, characters: Int, out: FloatArray): Int

    /** The app was covered: let go of keys and buttons, stop scrolling. */
    external fun letGo(handle: Long, time: Double, out: FloatArray): Int

    /** The cursor picture, RGBA with premultiplied alpha, as Bitmap.copyPixelsFromBuffer wants it. */
    external fun shape(handle: Long): ByteArray?

    /**
     * Since the last call: pictures per second, Mbit/s, round trip ms, delay from the PC's screen to
     * this one in ms, time in the decoder in ms, and 1 if Android confirmed when pictures were visible.
     */
    external fun stats(handle: Long, out: DoubleArray)
}
