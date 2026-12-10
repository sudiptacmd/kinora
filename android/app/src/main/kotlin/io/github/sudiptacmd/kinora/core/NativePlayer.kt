package io.github.sudiptacmd.kinora.core

import android.content.Context
import android.view.Surface

/** JNI bridge to the Rust playback engine (`libkinora_android.so`). See `crates/kinora-android`. */
object NativePlayer {
    init {
        System.loadLibrary("kinora_android")
    }

    // Command codes (keep in sync with `player::code` in Rust).
    const val PLAY = 0
    const val PAUSE = 1
    const val TOGGLE = 2
    const val SEEK = 3
    const val SEEK_RELATIVE = 4
    const val RATE_MILLI = 5
    const val VOLUME_MILLI = 6
    const val MUTE = 7
    const val STOP = 8
    const val SELECT_AUDIO = 9
    const val SELECT_SUBTITLE = 10
    const val AUDIO_DELAY_US = 11
    const val STEP_FORWARD = 12
    const val STEP_BACK = 13

    /** Snapshot layout: state, position µs, duration µs (-1 unknown), buffering, width, height, info serial, rate ‰, buffered µs. */
    const val SNAPSHOT_SIZE = 9

    @JvmStatic external fun nativeInit(context: Context)
    @JvmStatic external fun nativeCreate(): Long
    @JvmStatic external fun nativeDestroy(handle: Long)
    @JvmStatic external fun nativeSetSurface(handle: Long, surface: Surface?)
    @JvmStatic external fun nativeOpen(handle: Long, path: String)
    @JvmStatic external fun nativeCommand(handle: Long, code: Int, arg: Long)
    @JvmStatic external fun nativeSnapshot(handle: Long, out: LongArray)
    @JvmStatic external fun nativeTakeInfo(handle: Long): String?
    @JvmStatic external fun nativeTakeError(handle: Long): String?
    @JvmStatic external fun nativeSetVisible(handle: Long, visible: Boolean)
    @JvmStatic external fun nativePollSubtitles(handle: Long): String?
    // Watch Together (see `together.rs`).
    const val OP_APPROVE = 0
    const val OP_DENY = 1
    const val OP_CHAT = 2
    const val OP_REACTION = 3
    const val OP_END = 4
    const val OP_MIC = 5
    const val OP_DEAFEN = 6
    const val OP_ANYONE_CONTROLS = 7
    const val OP_REQUEST = 8
    const val OP_PREFETCH = 9
    const val OP_NET_MODE = 10
    const val OP_NET_RELAY = 11
    @JvmStatic external fun nativeTogetherHost(handle: Long, path: String, durationUs: Long)
    @JvmStatic external fun nativeTogetherJoin(handle: Long, ticket: String, localPath: String?)
    @JvmStatic external fun nativeTogetherAct(handle: Long, op: Int, text: String?)
    @JvmStatic external fun nativeTogetherPoll(handle: Long): String?
    @JvmStatic external fun nativeTogetherSetCacheDir(dir: String)
    @JvmStatic external fun nativeParseSubtitles(path: String, extension: String): String?
}
