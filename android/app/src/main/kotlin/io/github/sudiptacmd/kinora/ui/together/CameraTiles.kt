package io.github.sudiptacmd.kinora.ui.together

import android.Manifest
import android.content.pm.PackageManager
import android.graphics.Bitmap
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import io.github.sudiptacmd.kinora.KinoraApp
import io.github.sudiptacmd.kinora.R
import io.github.sudiptacmd.kinora.core.CamPerson
import io.github.sudiptacmd.kinora.core.CameraController
import io.github.sudiptacmd.kinora.core.NativeCamera
import io.github.sudiptacmd.kinora.ui.KIcon
import io.github.sudiptacmd.kinora.ui.theme.KinoraColors
import kotlinx.coroutines.delay
import kotlin.math.roundToInt

@Composable
fun rememberCameraController(): CameraController = (LocalContext.current.applicationContext as KinoraApp).camera

private val SMALL = 112.dp
private val LARGE = 224.dp

/**
 * Draggable camera tiles over the player: everyone whose camera is on (and I did not hide) plus my own, mirrored.
 * Tap enlarges or shrinks a tile; a tile's eye button hides that camera for me, which also stops receiving it.
 */
@Composable
fun CameraTiles(modifier: Modifier = Modifier) {
    val camera = rememberCameraController()
    val ui by camera.state.collectAsState()
    if (!ui.inRoom) return
    val shown = ui.people.filter { it.cam && it.id !in ui.hidden }
    if (shown.isEmpty()) return
    val density = LocalDensity.current
    BoxWithConstraints(modifier.fillMaxSize()) {
        val boundsW = with(density) { maxWidth.toPx() }
        val boundsH = with(density) { maxHeight.toPx() }
        shown.forEachIndexed { index, person ->
            androidx.compose.runtime.key(person.id) {
                CamTile(camera, person, index, boundsW, boundsH, mirror = person.you && ui.front)
            }
        }
    }
}

@Composable
private fun CamTile(camera: CameraController, person: CamPerson, index: Int, boundsW: Float, boundsH: Float, mirror: Boolean) {
    val density = LocalDensity.current
    val big = camera.enlarged[person.id] == true
    val width = if (big) LARGE else SMALL
    val wPx = with(density) { width.toPx() }
    val hPx = wPx * 9f / 16f
    val margin = with(density) { 8.dp.toPx() }
    val start = camera.tilePositions[person.id] ?: Offset(boundsW - wPx - margin, with(density) { TILE_TOP.toPx() } + index * (hPx + margin))
    val pos = Offset(start.x.coerceIn(0f, (boundsW - wPx).coerceAtLeast(0f)), start.y.coerceIn(0f, (boundsH - hPx).coerceAtLeast(0f)))

    // Pixels to decode into: the tile's own size (a small tile costs less), never more than a 640x360 picture.
    val pw = wPx.roundToInt().coerceIn(32, 640) and 1.inv()
    val ph = (pw * 9 / 16) and 1.inv()
    val bitmap = remember(pw, ph) { Bitmap.createBitmap(pw, ph, Bitmap.Config.ARGB_8888) }
    val pixels = remember(pw, ph) { IntArray(pw * ph) }
    var serial by remember(person.id) { mutableLongStateOf(0L) }
    var frames by remember(pw, ph) { mutableIntStateOf(0) }
    LaunchedEffect(person.id, pw, ph) {
        var last = 0L
        while (true) {
            val s = NativeCamera.nativeFrame(person.id, last, pw, ph, pixels)
            if (s != 0L && s != last) {
                bitmap.setPixels(pixels, 0, pw, 0, 0, pw, ph)
                last = s
                serial = s
                frames++
            }
            delay(33)
        }
    }

    val label = person.name.ifBlank { if (person.you) "You" else "Guest" }
    val description = "$label, camera on" + if (person.mic != "live") ", microphone off" else ""
    Box(
        Modifier
            .offset { IntOffset(pos.x.roundToInt(), pos.y.roundToInt()) }
            .size(width, width * 9 / 16)
            .clip(RoundedCornerShape(10.dp))
            .background(Color(0xFF16181D))
            .border(BorderStroke(if (person.speaking) 2.dp else 1.dp, if (person.speaking) KinoraColors.Accent else Color.White.copy(alpha = 0.16f)), RoundedCornerShape(10.dp))
            .semantics { contentDescription = description }
            .pointerInput(person.id) { detectTapGestures(onTap = { camera.enlarged[person.id] = !big }) }
            .pointerInput(person.id) {
                var at = pos
                detectDragGestures(onDragStart = { at = pos }) { change, drag ->
                    change.consume()
                    at += drag
                    camera.tilePositions[person.id] = at
                }
            },
    ) {
        if (serial == 0L) {
            Text(label.take(1).uppercase(), Modifier.align(Alignment.Center), fontSize = 28.sp, color = KinoraColors.TextMuted)
        } else {
            Canvas(Modifier.fillMaxSize().graphicsLayer { scaleX = if (mirror) -1f else 1f }) {
                frames // read so every new picture redraws
                drawImage(bitmap.asImageBitmap(), dstSize = IntSize(size.width.roundToInt(), size.height.roundToInt()))
            }
        }
        Row(
            Modifier.align(Alignment.BottomStart).fillMaxWidth().background(Brush.verticalGradient(listOf(Color.Transparent, Color.Black.copy(alpha = 0.7f))))
                .padding(horizontal = 6.dp, vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            if (person.mic != "live") KIcon(R.drawable.ic_mic_off, null, size = 12.dp, tint = Color.White)
            Text(if (person.you) "You" else label, color = Color.White, fontSize = 11.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        if (!person.you) {
            Box(
                Modifier.align(Alignment.TopEnd).padding(2.dp).size(28.dp).clip(RoundedCornerShape(14.dp)).background(Color.Black.copy(alpha = 0.45f))
                    .clickable(onClickLabel = "Hide $label's camera") { camera.setHidden(person.id, true) },
                contentAlignment = Alignment.Center,
            ) { KIcon(R.drawable.ic_eye_off, null, size = 14.dp, tint = Color.White) }
        }
    }
}

/** Camera on/off and flip, plus the roster with each person's camera and microphone, for the room sheet. */
@Composable
fun CameraControls() {
    val camera = rememberCameraController()
    val ui by camera.state.collectAsState()
    val context = LocalContext.current
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) camera.setEnabled(true) else camera.permissionDenied()
    }
    if (!ui.inRoom || !ui.available) return
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            OutlinedButton(
                onClick = {
                    if (ui.on) camera.setEnabled(false)
                    else if (ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) camera.setEnabled(true)
                    else permission.launch(Manifest.permission.CAMERA)
                },
                enabled = ui.on || ui.allowed,
                modifier = Modifier.weight(1f).height(48.dp),
                shape = RoundedCornerShape(12.dp),
                border = BorderStroke(1.dp, if (ui.on) KinoraColors.Accent else MaterialTheme.colorScheme.outline),
            ) {
                KIcon(if (ui.on) R.drawable.ic_cam else R.drawable.ic_cam_off, null, tint = if (ui.on) KinoraColors.Accent else MaterialTheme.colorScheme.onBackground)
                Spacer(Modifier.width(8.dp))
                Text(if (ui.on) "Camera on" else "Camera off", color = if (ui.on) KinoraColors.Accent else MaterialTheme.colorScheme.onBackground)
            }
            if (ui.on && ui.canFlip) {
                OutlinedButton(onClick = { camera.flip() }, Modifier.height(48.dp), shape = RoundedCornerShape(12.dp)) {
                    KIcon(R.drawable.ic_flip, "Switch camera", tint = MaterialTheme.colorScheme.onBackground)
                    Spacer(Modifier.width(8.dp))
                    Text(if (ui.front) "Rear" else "Front", color = MaterialTheme.colorScheme.onBackground)
                }
            }
        }
        if (!ui.allowed) Text(ui.reason ?: "The host has turned cameras off.", style = MaterialTheme.typography.bodySmall, color = KinoraColors.TextMuted)
        else if (ui.paused) Text("Your camera is paused while the connection is weak.", style = MaterialTheme.typography.bodySmall, color = KinoraColors.TextMuted)
        ui.message?.let {
            Text(it, style = MaterialTheme.typography.bodySmall, color = KinoraColors.TextMuted, modifier = Modifier.clickable { camera.clearMessage() })
        }
        if (ui.people.size > 1 || ui.on) {
            ui.people.forEach { p ->
                Row(Modifier.fillMaxWidth().height(40.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(
                        (p.name.ifBlank { if (p.host) "Host" else "Guest" }) + if (p.you) " (you)" else if (p.host) " · host" else "",
                        Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    )
                    KIcon(if (p.mic == "live") R.drawable.ic_mic else R.drawable.ic_mic_off, if (p.mic == "live") "Microphone on" else "Microphone off", size = 18.dp, tint = if (p.mic == "live") KinoraColors.Accent else KinoraColors.TextMuted)
                    KIcon(if (p.cam) R.drawable.ic_cam else R.drawable.ic_cam_off, if (p.cam) "Camera on" else "Camera off", size = 18.dp, tint = if (p.cam) KinoraColors.Accent else KinoraColors.TextMuted)
                    if (!p.you && p.cam) {
                        val hidden = p.id in ui.hidden
                        Box(
                            Modifier.size(40.dp).clip(RoundedCornerShape(20.dp)).clickable(onClickLabel = if (hidden) "Show camera" else "Hide camera") { camera.setHidden(p.id, !hidden) },
                            contentAlignment = Alignment.Center,
                        ) { KIcon(if (hidden) R.drawable.ic_eye_off else R.drawable.ic_eye, null, size = 18.dp, tint = MaterialTheme.colorScheme.onBackground) }
                    }
                }
            }
        }
    }
}

/** Tiles start below the player's top bar (title, room and picture-in-picture buttons) so they never cover it. */
private val TILE_TOP = 96.dp
