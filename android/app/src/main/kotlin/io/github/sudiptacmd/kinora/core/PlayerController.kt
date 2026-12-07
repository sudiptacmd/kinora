package io.github.sudiptacmd.kinora.core

import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.provider.OpenableColumns
import android.view.Surface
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

enum class PlayState { Idle, Loading, Playing, Paused, Buffering, Ended, Error }

data class PlayerState(
    val state: PlayState = PlayState.Idle,
    val positionUs: Long = 0,
    val durationUs: Long = -1,
    val buffering: Boolean = false,
    val videoWidth: Int = 0,
    val videoHeight: Int = 0,
    val rate: Float = 1f,
    val title: String? = null,
    val info: MediaInfo? = null,
    val error: String? = null,
    /** A non-fatal message (e.g. the audio device changed); show it briefly. `noticeSerial` changes for each one. */
    val notice: String? = null,
    val noticeSerial: Int = 0,
    val volume: Float = 1f,
    val muted: Boolean = false,
    val audioTrack: Int? = null,
    val subtitleTrack: Int? = null,
    val externalSubtitle: String? = null,
    val subtitleDelayMs: Int = 0,
) {
    val isPlaying get() = state == PlayState.Playing || (state == PlayState.Buffering)
    val hasMedia get() = state != PlayState.Idle
}

/**
 * Owns the native player and publishes its state. The native side keeps the clock; the UI polls a small
 * snapshot at a low rate and interpolates the position between polls, so an idle screen costs nothing.
 */
class PlayerController(private val appContext: Context) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val handle: Long = NativePlayer.nativeCreate()
    private val snapshot = LongArray(NativePlayer.SNAPSHOT_SIZE)
    private var pollJob: Job? = null
    private var fd: ParcelFileDescriptor? = null
    private var lastInfoSerial = 0L
    private var fallbackTitle: String? = null
    val subtitles = SubtitleCues()
    @Volatile var subtitleDelayUs = 0L

    private val _state = MutableStateFlow(PlayerState())
    val state: StateFlow<PlayerState> = _state.asStateFlow()

    /** Position now, interpolated between native snapshots (for the seek bar and gestures). */
    @Volatile private var anchorUs = 0L
    @Volatile private var anchorAt = 0L
    @Volatile private var running = false
    @Volatile private var rate = 1f

    fun positionUs(): Long {
        val s = _state.value
        val base = anchorUs + if (running) ((SystemClock.elapsedRealtime() - anchorAt) * 1000 * rate).toLong() else 0L
        return if (s.durationUs > 0) base.coerceIn(0, s.durationUs) else base.coerceAtLeast(0)
    }

    /** Readable path of the local file now open (for hosting a room or a sync-only join), or null. */
    fun localPath(): String? = fd?.let { "/proc/self/fd/${it.fd}" }

    /** The open local file's display name (with extension), if known. */
    fun localName(): String? = if (fd != null) fallbackTitle else null

    internal val cacheDir: java.io.File get() = appContext.cacheDir
    internal val nativeHandle get() = handle

    /** A Watch Together stream was opened natively: reset the UI state and start following the engine. */
    fun attachRemote(name: String) {
        closeFd()
        fallbackTitle = name
        _state.update { PlayerState(state = PlayState.Loading, title = name, volume = it.volume, muted = it.muted) }
        anchorUs = 0; running = false; rate = 1f; lastInfoSerial = 0
        subtitles.clear(); subtitleDelayUs = 0
        startPolling()
    }

    fun attachSurface(surface: Surface?) = NativePlayer.nativeSetSurface(handle, surface)

    fun setVisible(visible: Boolean) = NativePlayer.nativeSetVisible(handle, visible)

    /** Open a document the user picked (content://) or a plain URL/path. */
    fun open(uri: Uri, autoPlay: Boolean = true) {
        closeFd()
        val path: String
        if (uri.scheme == "content" || uri.scheme == "file") {
            val pfd = runCatching { appContext.contentResolver.openFileDescriptor(uri, "r") }.getOrNull()
            if (pfd == null) {
                _state.update { it.copy(state = PlayState.Error, error = "Couldn't open that file.") }
                return
            }
            fd = pfd
            path = "/proc/self/fd/${pfd.fd}"
            fallbackTitle = displayName(uri)
        } else {
            path = uri.toString()
            fallbackTitle = uri.lastPathSegment
        }
        _state.update { PlayerState(state = PlayState.Loading, title = fallbackTitle, volume = it.volume, muted = it.muted) }
        anchorUs = 0; running = false; rate = 1f; lastInfoSerial = 0
        subtitles.clear(); subtitleDelayUs = 0
        NativePlayer.nativeOpen(handle, path)
        if (autoPlay) NativePlayer.nativeCommand(handle, NativePlayer.PLAY, 0)
        startPolling()
    }

    private fun displayName(uri: Uri): String? =
        runCatching {
            appContext.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                if (it.moveToFirst()) it.getString(0) else null
            }
        }.getOrNull()

    private fun startPolling() {
        pollJob?.cancel()
        pollJob = scope.launch {
            while (isActive) {
                poll()
                val s = _state.value
                delay(if (s.state == PlayState.Playing || s.state == PlayState.Loading || s.state == PlayState.Buffering) 250 else 1000)
            }
        }
    }

    private fun poll() {
        NativePlayer.nativeSnapshot(handle, snapshot)
        val infoSerial = snapshot[6]
        var info = _state.value.info
        if (infoSerial != lastInfoSerial) {
            lastInfoSerial = infoSerial
            NativePlayer.nativeTakeInfo(handle)?.let { info = runCatching { MediaInfo.parse(it) }.getOrNull() }
        }
        NativePlayer.nativePollSubtitles(handle)?.let { runCatching { subtitles.absorb(it) } }
        val error = NativePlayer.nativeTakeError(handle)
        val state = when (snapshot[0].toInt()) {
            1 -> PlayState.Loading
            2 -> PlayState.Playing
            3 -> PlayState.Paused
            4 -> PlayState.Buffering
            5 -> PlayState.Ended
            6 -> PlayState.Error
            else -> PlayState.Idle
        }
        val newRate = snapshot[7] / 1000f
        anchorUs = snapshot[1]
        anchorAt = SystemClock.elapsedRealtime()
        running = state == PlayState.Playing && snapshot[3] == 0L
        rate = newRate
        _state.update {
            it.copy(
                state = state,
                positionUs = snapshot[1],
                durationUs = snapshot[2],
                buffering = snapshot[3] != 0L,
                videoWidth = snapshot[4].toInt(),
                videoHeight = snapshot[5].toInt(),
                rate = newRate,
                info = info,
                title = fallbackTitle?.substringBeforeLast(".")?.takeIf { it.isNotBlank() } ?: info?.title,
                error = if (state == PlayState.Error) (error ?: it.error ?: "Playback failed.") else null,
                notice = if (error != null && state != PlayState.Error) error else it.notice,
                noticeSerial = if (error != null && state != PlayState.Error) it.noticeSerial + 1 else it.noticeSerial,
            )
        }
    }

    private fun send(code: Int, arg: Long = 0) {
        NativePlayer.nativeCommand(handle, code, arg)
    }

    /** True while a guest of a room: only the host controls playback. */
    @Volatile var guestLocked = false

    /** True while the host lets guests play, pause and seek; then those controls become requests. */
    @Volatile var guestMayControl = false

    /** Sends a request (`play`, `pause`, `seek:<us>`, `skip:<us>`) to the host. Set by the room controller. */
    @Volatile var hostRequest: ((String) -> Unit)? = null

    /**
     * Guests follow the host. When the host allows control, [request] goes to the host instead of the player and the
     * host's sync moves this player; otherwise the control is refused with a notice. True when the call was handled.
     */
    private fun blocked(request: String? = null): Boolean {
        if (!guestLocked) return false
        val send = hostRequest
        if (request != null && guestMayControl && send != null) {
            send(request)
            return true
        }
        _state.update { it.copy(notice = "The host controls playback.", noticeSerial = it.noticeSerial + 1) }
        return true
    }

    fun play() { if (blocked("play")) return; send(NativePlayer.PLAY); running = true; anchorAt = SystemClock.elapsedRealtime(); poll() }
    fun pause() { if (blocked("pause")) return; send(NativePlayer.PAUSE); anchorUs = positionUs(); running = false; poll() }
    fun toggle() { if (_state.value.state == PlayState.Playing) pause() else play() }

    fun seekTo(us: Long) {
        if (blocked("seek:$us")) return
        send(NativePlayer.SEEK, us)
        anchorUs = us; anchorAt = SystemClock.elapsedRealtime()
        _state.update { it.copy(positionUs = us) }
    }

    /** A skip is relative to the host's own position, so quick taps and other guests add up. */
    fun seekBy(deltaUs: Long) {
        if (blocked("skip:$deltaUs")) return
        seekTo((positionUs() + deltaUs).coerceAtLeast(0))
    }

    fun setRate(value: Float) {
        if (blocked()) return
        send(NativePlayer.RATE_MILLI, (value * 1000).toLong())
        anchorUs = positionUs(); anchorAt = SystemClock.elapsedRealtime(); rate = value
        _state.update { it.copy(rate = value) }
    }

    fun setVolume(value: Float) {
        send(NativePlayer.VOLUME_MILLI, (value * 1000).toLong())
        _state.update { it.copy(volume = value) }
    }

    fun setMuted(muted: Boolean) {
        send(NativePlayer.MUTE, if (muted) 1 else 0)
        _state.update { it.copy(muted = muted) }
    }

    fun selectAudio(id: Int) { send(NativePlayer.SELECT_AUDIO, id.toLong()); _state.update { it.copy(audioTrack = id) } }
    fun selectSubtitle(id: Int?) {
        subtitles.useExternal(null)
        send(NativePlayer.SELECT_SUBTITLE, (id ?: -1).toLong())
        _state.update { it.copy(subtitleTrack = id, externalSubtitle = null) }
    }

    /** Use a subtitle file (SRT, WebVTT, ASS) the user picked. */
    fun loadSubtitleFile(uri: Uri): Boolean {
        val name = displayName(uri) ?: "Subtitles"
        val pfd = runCatching { appContext.contentResolver.openFileDescriptor(uri, "r") }.getOrNull() ?: return false
        val json = pfd.use { NativePlayer.nativeParseSubtitles("/proc/self/fd/${it.fd}", name.substringAfterLast('.', "")) } ?: return false
        val (_, cues) = runCatching { parseCues(json) }.getOrNull() ?: return false
        if (cues.isEmpty()) return false
        send(NativePlayer.SELECT_SUBTITLE, -1)
        subtitles.useExternal(cues)
        _state.update { it.copy(subtitleTrack = null, externalSubtitle = name) }
        return true
    }

    fun setSubtitleDelay(us: Long) { subtitleDelayUs = us; _state.update { it.copy(subtitleDelayMs = (us / 1000).toInt()) } }
    fun stepFrame(forward: Boolean) = send(if (forward) NativePlayer.STEP_FORWARD else NativePlayer.STEP_BACK)

    fun stop() {
        pollJob?.cancel()
        subtitles.clear()
        send(NativePlayer.STOP)
        running = false
        _state.update { PlayerState(volume = it.volume, muted = it.muted) }
        closeFd()
    }

    private fun closeFd() {
        runCatching { fd?.close() }
        fd = null
    }

    fun release() {
        pollJob?.cancel()
        scope.coroutineContext[Job]?.cancel()
        NativePlayer.nativeDestroy(handle)
        closeFd()
    }
}
