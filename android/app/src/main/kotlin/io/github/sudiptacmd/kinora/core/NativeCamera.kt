package io.github.sudiptacmd.kinora.core

import java.nio.ByteBuffer

/** JNI bridge for Watch Together webcams (`crates/kinora-android/src/camera_jni.rs`). */
object NativeCamera {
    init {
        System.loadLibrary("kinora_android")
    }

    const val NOT_WANTED = 0
    const val ACCEPTED = 1
    const val SKIPPED = 2

    /**
     * One `YUV_420_888` frame. The planes are copied (and rotated upright by [rotation], clockwise degrees) before this
     * returns, so the `Image` may be closed right after. Returns [NOT_WANTED], [ACCEPTED] or [SKIPPED].
     */
    @JvmStatic external fun nativePush(
        width: Int, height: Int, y: ByteBuffer, u: ByteBuffer, v: ByteBuffer,
        yRowStride: Int, uvRowStride: Int, uvPixelStride: Int, rotation: Int,
    ): Int

    /** Turn the camera on or off in the room. Returns why it could not be turned on, or null. */
    @JvmStatic external fun nativeSet(handle: Long, on: Boolean): String?

    /** Participant ids (comma separated) whose cameras are not received. */
    @JvmStatic external fun nativeHide(handle: Long, ids: String)

    /** The room's cameras as JSON. */
    @JvmStatic external fun nativeState(handle: Long): String?

    /** Draw a participant's newest picture into [out] (ARGB). Returns its serial, [last] if unchanged, 0 if none. */
    @JvmStatic external fun nativeFrame(id: Int, last: Long, width: Int, height: Int, out: IntArray): Long
}
