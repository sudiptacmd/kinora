package io.github.sudiptacmd.kinora.core

import android.content.Context
import android.os.SystemClock
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject

enum class Phase { Idle, Starting, Joining, Hosting, Guest }

data class JoinPrompt(val id: String, val label: String, val syncOnly: Boolean)
data class ChatLine(val who: String, val you: Boolean, val text: String)
data class Floating(val id: Long, val emoji: String, val lane: Float, val bornAt: Long)

/** Host: how the running room connects. `relay` is a relay key; `custom` is the URL when it is `custom`. */
data class NetState(val direct: Boolean, val relay: String, val custom: String?, val busy: Boolean)

/** Settings for rooms (also applied live): fetch-ahead minutes (0 = whole movie), relay key, custom relay URL, mode. */
data class TogetherPrefs(val prefetchMin: Int = 0, val relay: String = "nearest", val customUrl: String = "", val direct: Boolean = false)

val PREFETCH_CHOICES = listOf(0, 5, 10, 20, 30, 60)
val RELAY_CHOICES = listOf(
    "nearest" to "Nearest", "iroh" to "iroh default", "us-east" to "US East", "us-west" to "US West",
    "europe" to "Europe", "asia-pacific" to "Asia-Pacific", "custom" to "Custom",
)

fun prefetchLabel(minutes: Int) = if (minutes == 0) "Unlimited" else "$minutes min"

data class RoomState(
    val phase: Phase = Phase.Idle,
    val ticket: String? = null,
    /** The 8-digit room code (`ABCD-1234`) once the rendezvous service published it. */
    val code: String? = null,
    /** `off`, `pending`, `ready` or `failed`. */
    val codeState: String = "off",
    val roomName: String = "",
    val syncOnly: Boolean = false,
    val guests: Int = 0,
    val prompts: List<JoinPrompt> = emptyList(),
    val chat: List<ChatLine> = emptyList(),
    val unread: Int = 0,
    val reactions: List<Floating> = emptyList(),
    val inSync: Boolean = false,
    val mic: Boolean = false,
    val deafened: Boolean = false,
    val voice: Boolean = false,
    val speaking: Int = 0,
    val rttMs: Long? = null,
    val message: String? = null,
    val messageSerial: Int = 0,
    /** Host: guests may play, pause and seek. */
    val anyoneControls: Boolean = false,
    /** Guest: the host currently lets me play, pause and seek. */
    val canControl: Boolean = false,
    /** Host: network of the running room (null on loopback or as a guest). */
    val net: NetState? = null,
    /** Guest: the link dropped and is being re-established. */
    val reconnecting: Boolean = false,
    /** Guest: movie time already fetched, as (start, end) microseconds, for the seek bar. */
    val ranges: List<Pair<Long, Long>> = emptyList(),
    /** Guest: fetching ahead fell back to a short window because the disk is nearly full. */
    val diskLimited: Boolean = false,
) {
    val active get() = phase != Phase.Idle
    val isGuest get() = phase == Phase.Guest
}

/** Watch Together: host or join a room, chat, react. The native side keeps the player in sync. */
class TogetherController(private val player: PlayerController, context: Context) {
    private val prefStore = context.getSharedPreferences("together", Context.MODE_PRIVATE)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var job: Job? = null
    private var reactionId = 0L
    private var chatOpen = false
    /** Debug builds only (test automation). */
    @Volatile var debugAutoApprove = false

    private val _prefs = MutableStateFlow(
        TogetherPrefs(
            prefStore.getInt("prefetchMin", 0).takeIf { it in PREFETCH_CHOICES } ?: 0,
            prefStore.getString("relay", "nearest") ?: "nearest",
            prefStore.getString("customUrl", "") ?: "",
            prefStore.getBoolean("direct", false),
        ),
    )
    val prefs: StateFlow<TogetherPrefs> = _prefs.asStateFlow()

    init {
        player.hostRequest = ::request
        // Hand the stored settings to the native side for the rooms that start from now on.
        val p = _prefs.value
        NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_PREFETCH, p.prefetchMin.toString())
        NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_NET_MODE, if (p.direct) "direct" else "relay")
        NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_NET_RELAY, relayArg(p))
    }

    private fun relayArg(p: TogetherPrefs) = if (p.relay == "custom") "custom:${p.customUrl}" else p.relay

    /** Fetch-ahead limit in minutes (0 = the whole movie). Applies to a joined guest at once. */
    fun setPrefetch(minutes: Int) {
        _prefs.update { it.copy(prefetchMin = minutes) }
        prefStore.edit().putInt("prefetchMin", minutes).apply()
        NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_PREFETCH, minutes.toString())
    }

    /** Relay key, or `custom` with its URL. A host's running room switches at once. */
    fun setRelay(key: String, customUrl: String = _prefs.value.customUrl) {
        val p = _prefs.value.copy(relay = key, customUrl = customUrl.trim())
        _prefs.value = p
        prefStore.edit().putString("relay", p.relay).putString("customUrl", p.customUrl).apply()
        NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_NET_RELAY, relayArg(p))
    }

    /** `true`: direct connections only (no relay). A host's running room switches at once. */
    fun setDirectOnly(direct: Boolean) {
        _prefs.update { it.copy(direct = direct) }
        prefStore.edit().putBoolean("direct", direct).apply()
        NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_NET_MODE, if (direct) "direct" else "relay")
    }

    private val _state = MutableStateFlow(RoomState())
    val state: StateFlow<RoomState> = _state.asStateFlow()

    /** Host the file that is playing now. Returns false when it is not a local file. */
    fun host(): Boolean {
        val fdPath = player.localPath() ?: return false
        val path = namedLink(fdPath, player.localName())
        val duration = player.state.value.durationUs.coerceAtLeast(0)
        NativePlayer.nativeTogetherHost(player.nativeHandle, path, duration)
        _state.value = RoomState(phase = Phase.Starting)
        startPolling()
        return true
    }

    /**
     * Guests see the file name, which Rust takes from the path. The open descriptor's path is `/proc/self/fd/N`,
     * so share it through a symlink that carries the real name (the descriptor stays open while hosting).
     */
    private fun namedLink(fdPath: String, name: String?): String {
        val clean = name?.replace(Regex("[\\u0000-\\u001f/\\\\]"), "_")?.trim()?.take(120)
        if (clean.isNullOrEmpty() || clean.startsWith(".")) return fdPath
        return runCatching {
            val dir = java.io.File(player.cacheDir, "share").apply { mkdirs(); listFiles()?.forEach { it.delete() } }
            val link = java.io.File(dir, clean)
            android.system.Os.symlink(fdPath, link.path)
            link.path
        }.getOrDefault(fdPath)
    }

    /** Join with an invite. If a local file is open it is offered for a sync-only join. */
    fun join(ticket: String) {
        NativePlayer.nativeTogetherJoin(player.nativeHandle, ticket.trim(), player.localPath())
        _state.value = RoomState(phase = Phase.Joining)
        startPolling()
    }

    fun approve(id: String) = NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_APPROVE, id)
    fun deny(id: String) = NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_DENY, id)

    fun chat(text: String) {
        val t = text.trim().take(500)
        if (t.isNotEmpty()) NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_CHAT, t)
    }

    fun react(emoji: String) {
        NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_REACTION, emoji)
        addReaction(emoji)
    }

    /** The caller must hold the RECORD_AUDIO permission. */
    fun setMic(on: Boolean) = NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_MIC, if (on) "1" else "0")

    fun setDeafened(on: Boolean) = NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_DEAFEN, if (on) "1" else "0")

    /** Host only: let guests play, pause and seek. */
    fun setAnyoneControls(on: Boolean) = NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_ANYONE_CONTROLS, if (on) "1" else "0")

    /** Guest: ask the host to `play`, `pause`, `seek:<us>` or `skip:<us>`. */
    fun request(action: String) = NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_REQUEST, action)

    fun setChatOpen(open: Boolean) {
        chatOpen = open
        if (open) _state.update { it.copy(unread = 0) }
    }

    fun end() {
        NativePlayer.nativeTogetherAct(player.nativeHandle, NativePlayer.OP_END, null)
        job?.cancel()
        player.guestLocked = false
        player.guestMayControl = false
        _state.value = RoomState()
    }

    private fun addReaction(emoji: String) = _state.update {
        val now = SystemClock.elapsedRealtime()
        val lane = (reactionId * 37 % 100) / 100f
        it.copy(reactions = it.reactions.filter { r -> now - r.bornAt < 3600 } + Floating(reactionId++, emoji, lane, now))
    }

    private fun startPolling() {
        job?.cancel()
        job = scope.launch {
            while (isActive) {
                poll()
                val s = _state.value
                delay(if (s.phase == Phase.Idle) 1000 else if (s.phase == Phase.Guest || s.phase == Phase.Hosting) 300 else 500)
                if (s.phase == Phase.Idle && s.message == null) break
            }
        }
    }

    private fun poll() {
        val raw = NativePlayer.nativeTogetherPoll(player.nativeHandle) ?: return
        val json = runCatching { JSONObject(raw) }.getOrNull() ?: return
        val phase = when (json.optString("phase")) {
            "starting" -> Phase.Starting
            "joining" -> Phase.Joining
            "hosting" -> Phase.Hosting
            "guest" -> Phase.Guest
            else -> Phase.Idle
        }
        val opened = str(json, "opened")
        if (opened != null) player.attachRemote(opened)
        val newChat = json.optJSONArray("chat")?.let { a ->
            (0 until a.length()).map { i -> a.getJSONObject(i).let { ChatLine(it.getString("who"), it.optBoolean("you"), it.getString("text")) } }
        }.orEmpty()
        val emojis = json.optJSONArray("reactions")?.let { a -> (0 until a.length()).map { a.getString(it) } }.orEmpty()
        val prompts = json.optJSONArray("prompts")?.let { a ->
            (0 until a.length()).map { i -> a.getJSONObject(i).let { JoinPrompt(it.getString("id"), it.getString("label"), it.optBoolean("syncOnly")) } }
        }.orEmpty()
        val message = str(json, "ended") ?: str(json, "voiceError") ?: str(json, "toast")
        val quality = json.optJSONObject("quality")
        val net = json.optJSONObject("net")?.let { NetState(it.optBoolean("direct"), it.optString("relay", "nearest"), str(it, "custom"), it.optBoolean("busy")) }
        val ranges = json.optJSONArray("ranges")?.let { a ->
            (0 until a.length()).map { i -> a.getJSONArray(i).let { r -> r.getLong(0) to r.getLong(1) } }
        }
        _state.update {
            val base = it.copy(
                phase = phase,
                ticket = str(json, "ticket") ?: it.ticket.takeIf { phase == Phase.Hosting },
                code = if (phase == Phase.Hosting) str(json, "code") else null,
                codeState = if (phase == Phase.Hosting) json.optString("codeState", "off") else "off",
                roomName = json.optString("room", it.roomName),
                syncOnly = json.optBoolean("syncOnly"),
                guests = json.optInt("guests", 0),
                prompts = prompts,
                chat = (it.chat + newChat).takeLast(200),
                unread = if (chatOpen) 0 else it.unread + newChat.count { c -> !c.you },
                inSync = json.optBoolean("inSync"),
                mic = json.optBoolean("mic"),
                deafened = json.optBoolean("deafened"),
                voice = json.optBoolean("voice"),
                speaking = json.optJSONArray("speaking")?.length() ?: 0,
                rttMs = quality?.optLong("rttMs"),
                anyoneControls = json.optBoolean("anyoneControls"),
                canControl = json.optBoolean("canControl"),
                net = net,
                reconnecting = phase == Phase.Guest && json.optBoolean("reconnecting"),
                ranges = if (phase == Phase.Guest) ranges ?: it.ranges else emptyList(),
                diskLimited = phase == Phase.Guest && json.optBoolean("diskLimited"),
                message = message ?: it.message,
                messageSerial = if (message != null) it.messageSerial + 1 else it.messageSerial,
            )
            if (phase == Phase.Idle) base.copy(chat = emptyList(), prompts = emptyList(), ticket = null, guests = 0) else base
        }
        player.guestLocked = phase == Phase.Guest
        player.guestMayControl = phase == Phase.Guest && json.optBoolean("canControl")
        if (debugAutoApprove) {
            prompts.forEach { approve(it.id) }
            str(json, "ticket")?.let { android.util.Log.i("KinoraDebug", "ticket=$it") }
        }
        emojis.forEach(::addReaction)
        if (phase == Phase.Idle && !json.isNull("ended")) {
            // The room is gone (host left, join failed): the player closes if it was a stream.
            if (player.state.value.hasMedia && player.localPath() == null) player.stop()
        }
    }

    private fun str(json: JSONObject, key: String): String? = if (json.isNull(key)) null else json.optString(key).takeIf { it.isNotEmpty() }

    fun clearMessage() = _state.update { it.copy(message = null) }
}
