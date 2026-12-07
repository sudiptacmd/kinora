package io.github.sudiptacmd.kinora

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import io.github.sudiptacmd.kinora.core.PlayState
import io.github.sudiptacmd.kinora.ui.about.AboutScreen
import io.github.sudiptacmd.kinora.ui.home.HomeScreen
import io.github.sudiptacmd.kinora.ui.photo.PhotoScreen
import io.github.sudiptacmd.kinora.ui.player.PlayerScreen
import io.github.sudiptacmd.kinora.ui.theme.KinoraTheme

class MainActivity : ComponentActivity() {
    private val model: KinoraViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) handleIntent(intent)
        setContent { KinoraTheme { KinoraRoot(model) } }
    }

    override fun onStart() {
        super.onStart()
        (application as KinoraApp).camera.onForeground()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleIntent(intent)
    }

    override fun onStop() {
        super.onStop()
        model.saveProgress()
        (application as KinoraApp).camera.onBackground()
    }

    private fun handleIntent(intent: Intent?) {
        // Debug builds only (test automation): `--es join <ticket>` joins a Watch Together room.
        if (applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            intent?.getStringExtra("join")?.let { model.together.join(it); return }
        }
        val uri: Uri = intent?.takeIf { it.action == Intent.ACTION_VIEW }?.data ?: return
        if ((intent?.type ?: contentResolver.getType(uri))?.startsWith("image/") == true) {
            model.openPhotos(listOf(uri))
            return
        }
        model.open(uri)
        // Debug builds only: `--ez host true` starts a room once the video is loaded and approves every guest.
        if (applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE != 0 && intent.getBooleanExtra("host", false)) {
            model.together.debugAutoApprove = true
            lifecycleScope.launch {
                while (model.player.state.value.durationUs <= 0) delay(200)
                model.together.host()
            }
        }
        // Debug builds only (test automation): `--es subs <file>` loads a subtitle file once the media is open.
        if (applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            intent.getStringExtra("subs")?.let { model.player.loadSubtitleFile(Uri.parse(it)) }
        }
    }
}

@Composable
private fun KinoraRoot(model: KinoraViewModel) {
    val state by model.player.state.collectAsState()
    val photos by model.photos.collectAsState()
    val recents by model.recents.collectAsState()
    val context = LocalContext.current
    val room by model.together.state.collectAsState()
    var about by remember { mutableStateOf(false) }
    val photoSet = photos
    if (about) {
        BackHandler { about = false }
        AboutScreen(onClose = { about = false })
    } else if (photoSet != null) {
        BackHandler { model.closePhotos() }
        PhotoScreen(photoSet.uris, photoSet.index, onClose = model::closePhotos)
    } else if (state.hasMedia) {
        BackHandler { model.together.end(); model.close() }
        PlayerScreen(model.player, model.together, onClose = { model.together.end(); model.close() })
    } else {
        HomeScreen(
            recents = recents,
            error = state.error.takeIf { state.state == PlayState.Error },
            onOpen = { uri ->
                runCatching {
                    context.contentResolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
                model.open(uri)
            },
            onOpenPhotos = { uris ->
                uris.forEach { runCatching { context.contentResolver.takePersistableUriPermission(it, Intent.FLAG_GRANT_READ_URI_PERMISSION) } }
                model.openPhotos(uris)
            },
            onOpenRecent = { model.open(Uri.parse(it.uri)) },
            onForget = { model.forget(it.uri) },
            onAbout = { about = true },
            onJoin = { model.together.join(it) },
            room = room,
        )
    }
}
