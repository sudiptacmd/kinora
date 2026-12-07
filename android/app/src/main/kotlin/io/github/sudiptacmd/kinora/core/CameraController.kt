package io.github.sudiptacmd.kinora.core

import android.content.Context
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.ui.geometry.Offset
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.json.JSONObject

data class CamPerson(
    val id: Int,
    val name: String,
    val host: Boolean,
    val you: Boolean,
    val cam: Boolean,
    /** `live`, `muted` or `off`. */
    val mic: String,
    val speaking: Boolean,
    val camAllowed: Boolean,
)

data class CamUi(
    val inRoom: Boolean = false,
    val available: Boolean = false,
    /** My camera is on (Rust decides; Kotlin captures while this is true). */
    val on: Boolean = false,
    val allowed: Boolean = true,
    val reason: String? = null,
    /** The host's bandwidth governor paused sending my camera. */
    val paused: Boolean = false,
    val me: Int = -1,
    val people: List<CamPerson> = emptyList(),
    val front: Boolean = true,
    val canFlip: Boolean = false,
    /** Cameras I chose not to receive. */
    val hidden: Set<Int> = emptySet(),
    val message: String? = null,
    val messageSerial: Int = 0,
)

/**
 * Webcams in a Watch Together room. Rust owns the truth (is my camera on, who has a camera, what the host allows); this
 * class polls it, runs Camera2 while Rust says the camera is on, and tells Rust which cameras are not wanted.
 */
class CameraController(
    context: Context,
    private val player: PlayerController,
    private val together: TogetherController,
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val capture = CameraCapture(context.applicationContext) { text -> scope.launch { fail(text) } }

    private val _state = MutableStateFlow(CamUi())
    val state: StateFlow<CamUi> = _state.asStateFlow()

    /** Tile layout survives closing the room sheet and rotating the phone. */
    val tilePositions = mutableStateMapOf<Int, Offset>()
    val enlarged = mutableStateMapOf<Int, Boolean>()

    private var visible = true
    private var sentHidden = ""

    init {
        scope.launch {
            while (true) {
                if (together.state.value.active) poll() else if (_state.value.inRoom) reset()
                delay(if (_state.value.inRoom) 300 else 700)
            }
        }
    }

    private fun reset() {
        capture.stop()
        sentHidden = ""
        _state.update { CamUi(front = it.front, hidden = emptySet()) }
    }

    private fun poll() {
        val raw = NativeCamera.nativeState(player.nativeHandle) ?: return
        val json = runCatching { JSONObject(raw) }.getOrNull() ?: return
        if (!json.optBoolean("room")) {
            if (_state.value.inRoom) reset()
            return
        }
        val people = json.optJSONArray("people")?.let { a ->
            (0 until a.length()).map { i ->
                a.getJSONObject(i).let {
                    CamPerson(
                        it.getInt("id"), it.optString("name"), it.optBoolean("host"), it.optBoolean("you"), it.optBoolean("cam"),
                        it.optString("mic", "off"), it.optBoolean("speaking"), it.optBoolean("camAllowed", true),
                    )
                }
            }
        }.orEmpty()
        val on = json.optBoolean("on")
        val error = if (json.isNull("error")) null else json.optString("error")
        _state.update {
            it.copy(
                inRoom = true,
                available = json.optBoolean("available"),
                on = on,
                allowed = json.optBoolean("allowed", true),
                reason = if (json.isNull("reason")) null else json.optString("reason"),
                paused = json.optBoolean("paused"),
                me = json.optInt("me", -1),
                people = people,
                canFlip = capture.hasBoth(),
                message = error ?: it.message,
                messageSerial = if (error != null) it.messageSerial + 1 else it.messageSerial,
            )
        }
        // Camera2 runs exactly while the room says my camera is on and the app is in the foreground.
        if (on && visible && !capture.running) capture.start(_state.value.front)
        if (!on && capture.running) capture.stop()
        pushHidden()
    }

    /** Turn my camera on (the caller holds the CAMERA permission) or off. */
    fun setEnabled(on: Boolean) {
        if (!on) {
            NativeCamera.nativeSet(player.nativeHandle, false)
            capture.stop()
            _state.update { it.copy(on = false) }
            return
        }
        val why = NativeCamera.nativeSet(player.nativeHandle, true)
        if (why != null) {
            say(why)
            return
        }
        _state.update { it.copy(on = true) }
        capture.start(_state.value.front)
    }

    fun flip() {
        val front = !_state.value.front
        _state.update { it.copy(front = front) }
        if (capture.running) capture.start(front)
    }

    fun clearMessage() = _state.update { it.copy(message = null) }

    private fun say(text: String) = _state.update { it.copy(message = text, messageSerial = it.messageSerial + 1) }

    private fun fail(text: String) {
        NativeCamera.nativeSet(player.nativeHandle, false)
        capture.stop()
        _state.update { it.copy(on = false) }
        say(text)
    }

    fun permissionDenied() = say("Camera access was denied. Allow Kinora to use the camera in Settings.")

    /** Show or hide one person's camera for me only; a hidden camera is not even received. */
    fun setHidden(id: Int, hide: Boolean) {
        _state.update { it.copy(hidden = if (hide) it.hidden + id else it.hidden - id) }
        pushHidden()
    }

    /** The app is in the background: stop my camera and stop receiving others (nothing is shown). */
    fun onBackground() {
        visible = false
        if (_state.value.on) {
            setEnabled(false)
            say("Camera turned off because Kinora went to the background.")
        }
        pushHidden()
    }

    fun onForeground() {
        visible = true
        pushHidden()
    }

    private fun pushHidden() {
        val s = _state.value
        if (!s.inRoom) return
        val ids = if (visible) s.hidden else s.people.filter { !it.you }.map { it.id }.toSet() + s.hidden
        val csv = ids.sorted().joinToString(",")
        if (csv != sentHidden) {
            sentHidden = csv
            NativeCamera.nativeHide(player.nativeHandle, csv)
        }
    }
}
