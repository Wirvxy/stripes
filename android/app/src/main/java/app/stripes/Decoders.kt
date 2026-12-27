package app.stripes

import android.media.MediaCodecInfo
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build.VERSION.SDK_INT

/** The phone's best video decoders. */
class Decoders private constructor(
    /** "" leaves the choice to Android. */
    val avc: String,
    val hevc: String,
    /** As `Native.open` wants it. */
    val lowLatency: Int,
) {
    private class Candidate(val name: String, val lowLatency: Boolean, val rank: Int)

    companion object {
        /** Asking takes some milliseconds, so it happens once. Any thread may be the first. */
        val best: Decoders by lazy {
            val all = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            val avc = pick(all, MediaFormat.MIMETYPE_VIDEO_AVC)
            val hevc = pick(all, MediaFormat.MIMETYPE_VIDEO_HEVC)
            val bits = (if (avc?.lowLatency == true) 1 else 0) or (if (hevc?.lowLatency == true) 2 else 0)
            Decoders(avc?.name ?: "", hevc?.name ?: "", bits)
        }

        // The first of equals wins: phones list what they prefer first.
        private fun pick(all: Array<MediaCodecInfo>, type: String): Candidate? =
            all.mapNotNull { judge(it, type) }.maxByOrNull { it.rank }

        private fun judge(codec: MediaCodecInfo, type: String): Candidate? {
            if (codec.isEncoder || (SDK_INT >= 29 && codec.isAlias)) return null
            if (codec.supportedTypes.none { it.equals(type, ignoreCase = true) }) return null
            val name = codec.name
            // Only for protected films, or for television sets that bypass the app.
            if (name.endsWith(".secure", true) || name.endsWith(".tunneled", true)) return null
            val can = try {
                codec.getCapabilitiesForType(type)
            } catch (_: IllegalArgumentException) {
                return null
            }
            if (can.isFeatureRequired(CodecCapabilities.FEATURE_SecurePlayback) ||
                can.isFeatureRequired(CodecCapabilities.FEATURE_TunneledPlayback)
            ) return null
            if (can.videoCapabilities?.isSizeSupported(1920, 1080) != true) return null

            val feature = SDK_INT >= 30 && can.isFeatureSupported(CodecCapabilities.FEATURE_LowLatency)
            // Some phones have a second entry for the same chip that never holds pictures back.
            val special = name.contains("low_latency", true) || name.contains("lowlatency", true)
            val rank = (if (hardware(codec)) 8 else 0) + (if (feature) 4 else 0) + (if (special) 2 else 0)
            return Candidate(name, feature, rank)
        }

        private fun hardware(codec: MediaCodecInfo): Boolean {
            if (SDK_INT >= 29) return codec.isHardwareAccelerated
            val name = codec.name.lowercase()
            return SOFTWARE.none { name.startsWith(it) } && !name.contains(".sw.") && !name.endsWith(".sw")
        }

        private val SOFTWARE = arrayOf("omx.google.", "c2.android.", "c2.google.", "omx.ffmpeg.")
    }
}
