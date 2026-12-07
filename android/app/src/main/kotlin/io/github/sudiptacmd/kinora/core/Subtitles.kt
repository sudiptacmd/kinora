package io.github.sudiptacmd.kinora.core

import org.json.JSONObject

data class SubSpan(val text: String, val italic: Boolean, val bold: Boolean)

data class Cue(val startUs: Long, val endUs: Long, val spans: List<SubSpan>) {
    val text: String get() = spans.joinToString("") { it.text }
}

/** Parses the cue JSON produced by `crates/kinora-android/src/subs.rs`. */
internal fun parseCues(json: String): Pair<Long, List<Cue>> {
    val root = JSONObject(json)
    val array = root.getJSONArray("cues")
    val cues = List(array.length()) { i ->
        val c = array.getJSONObject(i)
        val spans = c.getJSONArray("spans")
        Cue(
            c.getLong("s"),
            c.getLong("e"),
            List(spans.length()) { j ->
                val span = spans.getJSONArray(j)
                val flags = span.getInt(1)
                SubSpan(span.getString(0), flags and 1 != 0, flags and 2 != 0)
            },
        )
    }
    return root.optLong("gen") to cues
}

/**
 * The cues of the active subtitle source: embedded events streamed from the engine (dropped on seek and
 * track switch, signalled by a generation bump) or a whole external file.
 */
class SubtitleCues {
    private var embedded = ArrayList<Cue>()
    private var generation = -1L
    private var external: List<Cue>? = null

    @Synchronized fun absorb(json: String) {
        val (gen, cues) = parseCues(json)
        if (gen != generation) {
            generation = gen
            embedded = ArrayList()
        }
        embedded.addAll(cues)
        // Bound memory: keep the newest few hundred.
        if (embedded.size > 600) embedded = ArrayList(embedded.subList(embedded.size - 400, embedded.size))
    }

    @Synchronized fun useExternal(cues: List<Cue>?) {
        external = cues
        embedded = ArrayList()
    }

    @Synchronized fun clear() {
        embedded = ArrayList()
        external = null
        generation = -1
    }

    @Synchronized fun hasExternal() = external != null

    /** The cue showing at `positionUs` (+ `delayUs`), if any. */
    @Synchronized fun at(positionUs: Long, delayUs: Long = 0): Cue? {
        val t = positionUs - delayUs
        val list: List<Cue> = external ?: embedded
        // Newest-first scan is enough for embedded; external lists are sorted by start, so bisect.
        if (external != null) {
            var lo = 0
            var hi = list.size
            while (lo < hi) {
                val mid = (lo + hi) ushr 1
                if (list[mid].startUs <= t) lo = mid + 1 else hi = mid
            }
            var i = lo - 1
            var checked = 0
            while (i >= 0 && checked < 8) {
                if (list[i].endUs > t) return list[i]
                i--; checked++
            }
            return null
        }
        for (i in list.indices.reversed()) {
            val c = list[i]
            if (c.startUs <= t && t < c.endUs) return c
        }
        return null
    }
}
