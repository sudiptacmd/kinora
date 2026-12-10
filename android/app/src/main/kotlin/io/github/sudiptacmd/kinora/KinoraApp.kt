package io.github.sudiptacmd.kinora

import android.app.Application
import io.github.sudiptacmd.kinora.core.NativePlayer
import io.github.sudiptacmd.kinora.core.PlayerController

class KinoraApp : Application() {
    /** The one player, shared by the UI and the media-session service. */
    val player: PlayerController by lazy { PlayerController(this) }

    val together: io.github.sudiptacmd.kinora.core.TogetherController by lazy { io.github.sudiptacmd.kinora.core.TogetherController(player, this) }

    val camera: io.github.sudiptacmd.kinora.core.CameraController by lazy { io.github.sudiptacmd.kinora.core.CameraController(this, player, together) }

    override fun onCreate() {
        super.onCreate()
        NativePlayer.nativeInit(this)
        // Prefetched movie data lives under the cache directory, so the system can reclaim it.
        NativePlayer.nativeTogetherSetCacheDir(java.io.File(cacheDir, "together").apply { mkdirs() }.path)
    }
}
