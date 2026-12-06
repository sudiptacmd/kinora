package io.github.sudiptacmd.kinora.core

import org.json.JSONObject

data class TrackInfo(
    val id: Int,
    val kind: String,
    val codec: String,
    val language: String?,
    val title: String?,
    val default: Boolean,
    val forced: Boolean,
    val channels: Int?,
) {
    /** A short label for menus: "English · AC3 5.1". */
    val label: String
        get() {
            val lang = language?.let { languageName(it) }
            val parts = listOfNotNull(
                title?.takeIf { it.isNotBlank() } ?: lang,
                codec.uppercase().takeIf { kind == "audio" },
                channelLabel(),
            )
            return parts.joinToString(" · ").ifEmpty { "Track ${id + 1}" }
        }

    private fun channelLabel() = when (channels) {
        null, 0 -> null
        1 -> "mono"
        2 -> "stereo"
        6 -> "5.1"
        8 -> "7.1"
        else -> "$channels ch"
    }
}

data class Chapter(val startUs: Long, val endUs: Long, val title: String)

data class MediaInfo(
    val title: String?,
    val durationUs: Long?,
    val width: Int,
    val height: Int,
    val frameRate: Double?,
    val seekable: Boolean,
    val tracks: List<TrackInfo>,
    val chapters: List<Chapter>,
) {
    val hasVideo get() = tracks.any { it.kind == "video" }
    val audioTracks get() = tracks.filter { it.kind == "audio" }
    val subtitleTracks get() = tracks.filter { it.kind == "subtitle" }

    companion object {
        fun parse(json: String): MediaInfo {
            val o = JSONObject(json)
            val tracks = o.getJSONArray("tracks")
            val chapters = o.getJSONArray("chapters")
            return MediaInfo(
                title = o.optString("title").takeIf { it.isNotEmpty() && it != "null" },
                durationUs = if (o.isNull("duration")) null else o.getLong("duration"),
                width = o.optInt("width"),
                height = o.optInt("height"),
                frameRate = if (o.isNull("frameRate")) null else o.getDouble("frameRate"),
                seekable = o.optBoolean("seekable"),
                tracks = List(tracks.length()) { i ->
                    val t = tracks.getJSONObject(i)
                    TrackInfo(
                        id = t.getInt("id"),
                        kind = t.getString("kind"),
                        codec = t.getString("codec"),
                        language = t.optString("language").takeIf { it.isNotEmpty() && it != "null" },
                        title = t.optString("title").takeIf { it.isNotEmpty() && it != "null" },
                        default = t.optBoolean("default"),
                        forced = t.optBoolean("forced"),
                        channels = if (t.isNull("channels")) null else t.getInt("channels"),
                    )
                },
                chapters = List(chapters.length()) { i ->
                    val c = chapters.getJSONObject(i)
                    Chapter(c.getLong("start"), c.getLong("end"), c.getString("title"))
                },
            )
        }
    }
}

internal fun languageName(code: String): String =
    java.util.Locale.forLanguageTag(code).displayLanguage.takeIf { it.isNotBlank() } ?: code
