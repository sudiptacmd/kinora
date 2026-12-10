package io.github.sudiptacmd.kinora.ui.player

import android.app.Activity
import android.content.Context
import android.content.pm.ActivityInfo
import android.media.AudioManager
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.drag
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Shadow
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.unit.sp
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.unit.dp
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import io.github.sudiptacmd.kinora.R
import io.github.sudiptacmd.kinora.core.PlayState
import io.github.sudiptacmd.kinora.core.PlayerController
import io.github.sudiptacmd.kinora.ui.KIcon
import io.github.sudiptacmd.kinora.ui.theme.KinoraColors
import kotlinx.coroutines.delay
import kotlin.math.abs

private const val AUTOHIDE_MS = 2500L
private const val SKIP_US = 10_000_000L

/** Rotation lock for this app run: it holds across videos until the user unlocks it. */
private var rotationLockedThisRun by mutableStateOf(false)

@Composable
fun PlayerScreen(player: PlayerController, together: io.github.sudiptacmd.kinora.core.TogetherController, onClose: () -> Unit) {
    val room by together.state.collectAsState()
    var roomSheet by remember { mutableStateOf(false) }
    val state by player.state.collectAsState()
    val view = LocalView.current
    val context = LocalContext.current
    val activity = context as? Activity

    var controlsVisible by remember { mutableStateOf(true) }
    var locked by remember { mutableStateOf(false) }
    var fill by remember { mutableStateOf(false) }
    var sheet by remember { mutableStateOf<Sheet?>(null) }
    var scrubbing by remember { mutableStateOf(false) }
    var scrubFraction by remember { mutableFloatStateOf(0f) }
    var rotationLocked by remember { mutableStateOf(rotationLockedThisRun) }
    var hud by remember { mutableStateOf<String?>(null) }
    var hudTick by remember { mutableLongStateOf(0) }
    var boost by remember { mutableStateOf(false) }

    val playing = state.state == PlayState.Playing || state.state == PlayState.Buffering
    val ratio = if (state.videoWidth > 0 && state.videoHeight > 0) state.videoWidth.toFloat() / state.videoHeight else 16f / 9f

    // Immersive while watching; keep the screen on only while playing.
    DisposableEffect(Unit) {
        val window = activity?.window
        val controller = window?.let { WindowCompat.getInsetsController(it, view) }
        controller?.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        player.setVisible(true)
        onDispose {
            controller?.show(WindowInsetsCompat.Type.systemBars())
            view.keepScreenOn = false
            player.setVisible(false)
        }
    }
    LaunchedEffect(controlsVisible, locked) {
        val window = activity?.window ?: return@LaunchedEffect
        val controller = WindowCompat.getInsetsController(window, view)
        if (controlsVisible && !locked) controller.show(WindowInsetsCompat.Type.systemBars())
        else controller.hide(WindowInsetsCompat.Type.systemBars())
    }
    // Rotation lock: freeze the screen in the orientation it has now; unlocking (or leaving the player) goes back
    // to whatever the activity had before.
    DisposableEffect(Unit) {
        val original = activity?.requestedOrientation ?: ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        onDispose { activity?.requestedOrientation = original }
    }
    LaunchedEffect(rotationLocked) {
        rotationLockedThisRun = rotationLocked
        activity?.requestedOrientation =
            if (rotationLocked) ActivityInfo.SCREEN_ORIENTATION_LOCKED else ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
    }
    LaunchedEffect(playing) { view.keepScreenOn = playing }
    LaunchedEffect(controlsVisible, playing, sheet, scrubbing, hudTick) {
        if (controlsVisible && playing && sheet == null && !roomSheet && !scrubbing) {
            delay(AUTOHIDE_MS)
            controlsVisible = false
        }
    }
    LaunchedEffect(hudTick) {
        if (hud != null) { delay(900); hud = null }
    }
    LaunchedEffect(state.noticeSerial) {
        state.notice?.let { hud = it; hudTick++ }
    }

    val audio = remember { context.getSystemService(Context.AUDIO_SERVICE) as AudioManager }
    fun flash(text: String) { hud = text; hudTick++ }

    Box(Modifier.fillMaxSize().background(Color.Black)) {
        // Video
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            AndroidView(
                factory = { ctx ->
                    SurfaceView(ctx).also { sv ->
                        sv.holder.addCallback(object : SurfaceHolder.Callback {
                            override fun surfaceCreated(h: SurfaceHolder) = player.attachSurface(h.surface)
                            override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, hgt: Int) = player.attachSurface(h.surface)
                            override fun surfaceDestroyed(h: SurfaceHolder) = player.attachSurface(null)
                        })
                    }
                },
                modifier = if (fill) Modifier.fillMaxSize() else Modifier.fillMaxWidth().aspectRatio(ratio),
            )
        }

        // Gestures
        Box(
            Modifier
                .fillMaxSize()
                .pointerInput(locked) {
                    detectTapGestures(
                        onTap = { controlsVisible = !controlsVisible },
                        onDoubleTap = { offset ->
                            if (locked) return@detectTapGestures
                            val forward = offset.x > size.width / 2
                            player.seekBy(if (forward) SKIP_US else -SKIP_US)
                            flash(if (forward) "+10 s" else "−10 s")
                        },
                        onLongPress = {
                            if (locked) return@detectTapGestures
                            boost = true
                            player.setRate(2f)
                            flash("2× speed")
                        },
                        onPress = {
                            tryAwaitRelease()
                            if (boost) { boost = false; player.setRate(1f) }
                        },
                    )
                }
                .pointerInput(locked) {
                    // Vertical: left half brightness, right half volume. Horizontal: scrub.
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        if (locked) return@awaitEachGesture
                        var axis = 0 // 0 undecided, 1 horizontal, 2 vertical
                        var total = androidx.compose.ui.geometry.Offset.Zero
                        val startPos = player.positionUs()
                        var pendingSeek: Long? = null
                        val left = down.position.x < size.width / 2
                        val startVolume = audio.getStreamVolume(AudioManager.STREAM_MUSIC)
                        val maxVolume = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC)
                        val startBrightness = activity?.window?.attributes?.screenBrightness?.takeIf { it >= 0 } ?: 0.5f
                        drag(down.id) { change ->
                            total += change.positionChange()
                            if (axis == 0 && (abs(total.x) > viewConfiguration.touchSlop || abs(total.y) > viewConfiguration.touchSlop)) {
                                axis = if (abs(total.x) > abs(total.y)) 1 else 2
                            }
                            when (axis) {
                                1 -> {
                                    change.consume()
                                    val dur = state.durationUs
                                    if (dur > 0) {
                                        val target = (startPos + (total.x / size.width * 120_000_000L).toLong()).coerceIn(0, dur)
                                        // A guest's seek is a request to the host: send it once on release, not per move.
                                        if (player.guestLocked) pendingSeek = target else player.seekTo(target)
                                        flash(formatTime(target) + " / " + formatTime(dur))
                                    }
                                }
                                2 -> {
                                    change.consume()
                                    val delta = -total.y / size.height * 1.4f
                                    if (left) {
                                        val b = (startBrightness + delta).coerceIn(0.02f, 1f)
                                        activity?.window?.let { w -> w.attributes = w.attributes.also { it.screenBrightness = b } }
                                        flash("Brightness ${(b * 100).toInt()}%")
                                    } else {
                                        val v = ((startVolume + delta * maxVolume).toInt()).coerceIn(0, maxVolume)
                                        audio.setStreamVolume(AudioManager.STREAM_MUSIC, v, 0)
                                        flash("Volume ${v * 100 / maxVolume}%")
                                    }
                                }
                            }
                        }
                        pendingSeek?.let { player.seekTo(it) }
                    }
                },
        )

        io.github.sudiptacmd.kinora.ui.together.CameraTiles()
        io.github.sudiptacmd.kinora.ui.together.ReactionOverlay(together)

        // Subtitles
        SubtitleOverlay(player, controlsVisible && !locked, Modifier.align(Alignment.BottomCenter))

        // Buffering / loading
        if (state.state == PlayState.Loading || state.buffering) {
            CircularProgressIndicator(Modifier.align(Alignment.Center).size(44.dp), color = KinoraColors.Accent, strokeWidth = 3.dp)
        }

        // HUD
        AnimatedVisibility(hud != null, Modifier.align(Alignment.TopCenter).statusBarsPadding().padding(top = 56.dp), enter = fadeIn(), exit = fadeOut()) {
            Text(
                hud ?: "",
                Modifier.clip(RoundedCornerShape(20.dp)).background(Color(0xCC101218)).padding(horizontal = 16.dp, vertical = 8.dp),
                style = MaterialTheme.typography.labelLarge,
                color = KinoraColors.Text,
            )
        }

        // Error
        if (state.state == PlayState.Error) {
            Column(Modifier.align(Alignment.Center).padding(32.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                Text("Can't play this file", style = MaterialTheme.typography.titleMedium, color = KinoraColors.Text)
                Spacer(Modifier.size(8.dp))
                Text(state.error ?: "Unknown error", style = MaterialTheme.typography.bodyMedium, color = KinoraColors.TextMuted, textAlign = TextAlign.Center)
            }
        }

        // Lock overlay
        if (locked) {
            AnimatedVisibility(controlsVisible, Modifier.align(Alignment.CenterEnd).padding(24.dp), enter = fadeIn(), exit = fadeOut()) {
                RoundButton(R.drawable.ic_lock, "Unlock controls") { locked = false }
            }
        }

        // Controls
        AnimatedVisibility(controlsVisible && !locked, enter = fadeIn(), exit = fadeOut()) {
            Box(Modifier.fillMaxSize()) {
                Box(Modifier.fillMaxWidth().height(140.dp).background(Brush.verticalGradient(listOf(Color(0xE6101218), Color.Transparent))))
                Box(Modifier.align(Alignment.BottomCenter).fillMaxWidth().height(200.dp).background(Brush.verticalGradient(listOf(Color.Transparent, Color(0xEB101218)))))

                // Top bar
                Row(
                    Modifier.fillMaxWidth().statusBarsPadding().padding(horizontal = 8.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    IconTap(R.drawable.ic_close, "Close player") { onClose() }
                    Text(
                        state.title ?: "",
                        Modifier.weight(1f).padding(horizontal = 4.dp),
                        style = MaterialTheme.typography.titleSmall,
                        color = KinoraColors.Text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Box {
                        IconTap(R.drawable.ic_users, "Watch together") { roomSheet = true }
                        if (room.unread > 0 || room.prompts.isNotEmpty()) {
                            Box(Modifier.align(Alignment.TopEnd).padding(10.dp).size(10.dp).clip(CircleShape).background(KinoraColors.Accent))
                        }
                    }
                    IconTap(if (fill) R.drawable.ic_fit else R.drawable.ic_maximize, if (fill) "Fit to screen" else "Fill screen") { fill = !fill }
                }

                // Center transport
                Row(Modifier.align(Alignment.Center), horizontalArrangement = Arrangement.spacedBy(28.dp), verticalAlignment = Alignment.CenterVertically) {
                    IconTap(R.drawable.ic_skip_back_10, "Back 10 seconds", size = 56.dp) { player.seekBy(-SKIP_US); controlsVisible = true; hudTick++ }
                    Box(
                        Modifier.size(72.dp).clip(CircleShape).background(Color(0x33FFFFFF))
                            .clickable(role = Role.Button, onClickLabel = if (playing) "Pause" else "Play") { player.toggle(); hudTick++ },
                        contentAlignment = Alignment.Center,
                    ) {
                        KIcon(if (playing) R.drawable.ic_pause else R.drawable.ic_play, if (playing) "Pause" else "Play", tint = KinoraColors.Text, size = 36.dp)
                    }
                    IconTap(R.drawable.ic_skip_fwd_10, "Forward 10 seconds", size = 56.dp) { player.seekBy(SKIP_US); controlsVisible = true; hudTick++ }
                }

                // Bottom: seek bar + actions
                Column(Modifier.align(Alignment.BottomCenter).navigationBarsPadding().padding(horizontal = 16.dp).padding(bottom = 4.dp)) {
                    var tick by remember { mutableLongStateOf(0) }
                    LaunchedEffect(playing, scrubbing) {
                        while (true) { tick++; delay(if (playing) 250 else 1000) }
                    }
                    val position = if (scrubbing) (scrubFraction * state.durationUs).toLong() else remember(tick, state.positionUs) { player.positionUs() }
                    val fraction = if (state.durationUs > 0) position.toFloat() / state.durationUs else 0f
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                        Text(formatTime(position), style = MaterialTheme.typography.labelMedium, color = KinoraColors.Text)
                        Text(if (state.durationUs > 0) formatTime(state.durationUs) else "", style = MaterialTheme.typography.labelMedium, color = KinoraColors.TextMuted)
                    }
                    SeekBar(
                        fraction = fraction,
                        bufferedFraction = 0f,
                        chapters = state.info?.chapters.orEmpty(),
                        durationUs = state.durationUs,
                        fetched = if (room.isGuest && !room.syncOnly) room.ranges else emptyList(),
                        onSeekStart = { scrubbing = true },
                        onSeek = { scrubFraction = it },
                        onSeekDone = { f ->
                            scrubbing = false
                            if (state.durationUs > 0) player.seekTo((f * state.durationUs).toLong())
                        },
                    )
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                        Row {
                            IconTap(R.drawable.ic_lock, "Lock controls") { locked = true; controlsVisible = false }
                            IconTap(
                                R.drawable.ic_rotate,
                                if (rotationLocked) "Unlock rotation" else "Lock rotation",
                                tint = if (rotationLocked) KinoraColors.Accent else KinoraColors.Text,
                            ) { rotationLocked = !rotationLocked; flash(if (rotationLocked) "Rotation locked" else "Rotation unlocked") }
                            IconTap(R.drawable.ic_speed, "Playback speed") { sheet = Sheet.Speed }
                        }
                        Row {
                            IconTap(R.drawable.ic_subtitles, "Subtitles") { sheet = Sheet.Subtitles }
                            if ((state.info?.audioTracks?.size ?: 0) > 1)
                                IconTap(R.drawable.ic_audio_track, "Audio track") { sheet = Sheet.Audio }
                        }
                    }
                }
            }
        }

        if (roomSheet) io.github.sudiptacmd.kinora.ui.together.TogetherSheet(together, canHost = player.localPath() != null, onDismiss = { roomSheet = false })
        sheet?.let { s -> TrackSheet(s, player, onDismiss = { sheet = null }) }
    }
}

enum class Sheet { Speed, Subtitles, Audio }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun TrackSheet(sheet: Sheet, player: PlayerController, onDismiss: () -> Unit) {
    val state by player.state.collectAsState()
    val pickSubtitle = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null && player.loadSubtitleFile(uri)) onDismiss()
    }
    ModalBottomSheet(onDismissRequest = onDismiss, containerColor = MaterialTheme.colorScheme.surface) {
        Column(Modifier.navigationBarsPadding().padding(bottom = 16.dp)) {
            Text(
                when (sheet) { Sheet.Speed -> "Playback speed"; Sheet.Subtitles -> "Subtitles"; Sheet.Audio -> "Audio" },
                Modifier.padding(horizontal = 24.dp, vertical = 8.dp),
                style = MaterialTheme.typography.titleMedium,
            )
            when (sheet) {
                Sheet.Speed -> listOf(0.5f, 0.75f, 1f, 1.25f, 1.5f, 2f).forEach { r ->
                    SheetRow(if (r == 1f) "Normal" else "${r}×", selected = state.rate == r) { player.setRate(r); onDismiss() }
                }
                Sheet.Subtitles -> {
                    SheetRow("Off", selected = state.subtitleTrack == null && state.externalSubtitle == null) { player.selectSubtitle(null); onDismiss() }
                    state.externalSubtitle?.let { SheetRow(it, selected = true) { onDismiss() } }
                    state.info?.subtitleTracks.orEmpty().forEach { t ->
                        SheetRow(t.label, selected = state.subtitleTrack == t.id) { player.selectSubtitle(t.id); onDismiss() }
                    }
                    SheetRow("Load subtitle file…", selected = false) { pickSubtitle.launch(arrayOf("*/*")) }
                    SheetRow("Delay: ${state.subtitleDelayMs} ms  (tap: +100, long: reset)", selected = false) {
                        player.setSubtitleDelay(player.subtitleDelayUs + 100_000)
                    }
                }
                Sheet.Audio -> state.info?.audioTracks.orEmpty().forEach { t ->
                    SheetRow(t.label, selected = (state.audioTrack ?: state.info?.audioTracks?.firstOrNull { it.default }?.id ?: state.info?.audioTracks?.firstOrNull()?.id) == t.id) {
                        player.selectAudio(t.id); onDismiss()
                    }
                }
            }
        }
    }
}

@Composable
private fun SheetRow(label: String, selected: Boolean, onClick: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().clickable(role = Role.RadioButton, onClick = onClick).padding(horizontal = 24.dp).heightIn(min = 52.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge, color = if (selected) KinoraColors.Accent else KinoraColors.Text)
        if (selected) KIcon(R.drawable.ic_check, "Selected", tint = KinoraColors.Accent)
    }
}

@Composable
private fun IconTap(res: Int, description: String, size: androidx.compose.ui.unit.Dp = 48.dp, tint: Color = KinoraColors.Text, onClick: () -> Unit) {
    Box(
        Modifier.size(size).clip(CircleShape).clickable(role = Role.Button, onClickLabel = description, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) { KIcon(res, description, tint = tint, size = if (size > 48.dp) 32.dp else 24.dp) }
}

@Composable
private fun RoundButton(res: Int, description: String, onClick: () -> Unit) {
    Box(
        Modifier.size(56.dp).clip(CircleShape).background(Color(0x99101218)).clickable(role = Role.Button, onClickLabel = description, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) { KIcon(res, description, tint = KinoraColors.Text) }
}

fun formatTime(us: Long): String {
    val total = (us / 1_000_000).coerceAtLeast(0)
    val h = total / 3600
    val m = total % 3600 / 60
    val s = total % 60
    return if (h > 0) "%d:%02d:%02d".format(h, m, s) else "%d:%02d".format(m, s)
}

/** Draws the current subtitle cue: bold white text with a soft shadow, above the controls when they are showing. */
@Composable
private fun SubtitleOverlay(player: PlayerController, controlsVisible: Boolean, modifier: Modifier) {
    val state by player.state.collectAsState()
    var cue by remember { mutableStateOf<io.github.sudiptacmd.kinora.core.Cue?>(null) }
    val playing = state.state == PlayState.Playing
    LaunchedEffect(playing, state.state, state.positionUs, state.subtitleTrack, state.externalSubtitle) {
        while (true) {
            val next = player.subtitles.at(player.positionUs(), player.subtitleDelayUs)
            if (next != cue) cue = next
            delay(if (playing) 100 else 400)
        }
    }
    val current = cue ?: return
    val text = buildAnnotatedString {
        current.spans.forEach { span ->
            withStyle(
                SpanStyle(
                    fontStyle = if (span.italic) FontStyle.Italic else FontStyle.Normal,
                    fontWeight = if (span.bold) FontWeight.Bold else FontWeight.SemiBold,
                ),
            ) { append(span.text) }
        }
    }
    Text(
        text.text.trim().let { text },
        modifier
            .navigationBarsPadding()
            .padding(horizontal = 24.dp)
            .padding(bottom = if (controlsVisible) 132.dp else 40.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(Color(0x66000000))
            .padding(horizontal = 10.dp, vertical = 4.dp),
        color = Color.White,
        textAlign = TextAlign.Center,
        style = MaterialTheme.typography.bodyLarge.copy(
            fontSize = 18.sp,
            lineHeight = 24.sp,
            shadow = Shadow(Color.Black, Offset(0f, 1f), 4f),
        ),
    )
}
