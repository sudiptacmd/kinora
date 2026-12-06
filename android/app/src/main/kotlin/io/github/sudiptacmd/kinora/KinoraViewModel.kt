package io.github.sudiptacmd.kinora

import android.app.Application
import android.net.Uri
import androidx.lifecycle.AndroidViewModel
import io.github.sudiptacmd.kinora.core.PlayState
import io.github.sudiptacmd.kinora.core.PlayerController
import io.github.sudiptacmd.kinora.core.Recent
import io.github.sudiptacmd.kinora.core.RecentStore
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** App-wide state: the one player, the recent list, and which media is open. */
class KinoraViewModel(app: Application) : AndroidViewModel(app) {
    val player: PlayerController = (app as KinoraApp).player
    private val store = RecentStore(app)
    private var current: Uri? = null

    private val _recents = MutableStateFlow(store.all())
    val recents: StateFlow<List<Recent>> = _recents.asStateFlow()

    /** Open media; resumes where the user left off unless it was nearly finished. */
    fun open(uri: Uri) {
        saveProgress()
        current = uri
        player.open(uri)
        io.github.sudiptacmd.kinora.service.PlaybackService.start(getApplication())
        val resume = store.find(uri)?.resumePositionUs ?: 0
        if (resume > 5_000_000) player.seekTo(resume)
    }

    fun saveProgress() {
        val uri = current ?: return
        val s = player.state.value
        if (s.state == PlayState.Idle || s.state == PlayState.Error) return
        val title = s.title ?: uri.lastPathSegment ?: "Video"
        store.update(uri, title, if (s.state == PlayState.Ended) 0 else player.positionUs(), s.durationUs)
        _recents.value = store.all()
    }

    fun close() {
        saveProgress()
        player.stop()
        current = null
    }

    fun forget(uri: String) {
        store.remove(uri)
        _recents.value = store.all()
    }

    override fun onCleared() {
        saveProgress()
    }
}
