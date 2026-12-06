package io.github.sudiptacmd.kinora.core

import android.content.Context
import android.net.Uri
import org.json.JSONArray
import org.json.JSONObject

data class Recent(
    val uri: String,
    val title: String,
    val positionUs: Long,
    val durationUs: Long,
    val playedAt: Long,
) {
    val progress: Float get() = if (durationUs > 0) (positionUs.toFloat() / durationUs).coerceIn(0f, 1f) else 0f
    /** Near the end counts as finished: start over next time. */
    val resumePositionUs: Long get() = if (durationUs > 0 && positionUs > durationUs - 10_000_000) 0 else positionUs
}

/** Recently played media and per-file resume positions; small JSON in SharedPreferences. */
class RecentStore(context: Context) {
    private val prefs = context.getSharedPreferences("recents", Context.MODE_PRIVATE)

    fun all(): List<Recent> {
        val json = prefs.getString("items", null) ?: return emptyList()
        return runCatching {
            val array = JSONArray(json)
            List(array.length()) { i ->
                val o = array.getJSONObject(i)
                Recent(o.getString("uri"), o.getString("title"), o.optLong("pos"), o.optLong("dur"), o.optLong("at"))
            }
        }.getOrDefault(emptyList())
    }

    fun find(uri: Uri): Recent? = all().firstOrNull { it.uri == uri.toString() }

    fun update(uri: Uri, title: String, positionUs: Long, durationUs: Long) {
        val items = all().filterNot { it.uri == uri.toString() }.toMutableList()
        items.add(0, Recent(uri.toString(), title, positionUs, durationUs, System.currentTimeMillis()))
        save(items.take(MAX))
    }

    fun remove(uri: String) = save(all().filterNot { it.uri == uri })

    private fun save(items: List<Recent>) {
        val array = JSONArray()
        items.forEach {
            array.put(JSONObject().put("uri", it.uri).put("title", it.title).put("pos", it.positionUs).put("dur", it.durationUs).put("at", it.playedAt))
        }
        prefs.edit().putString("items", array.toString()).apply()
    }

    private companion object { const val MAX = 40 }
}
