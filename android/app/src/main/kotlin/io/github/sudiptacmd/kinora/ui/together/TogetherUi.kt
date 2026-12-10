package io.github.sudiptacmd.kinora.ui.together

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.key
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.github.sudiptacmd.kinora.R
import io.github.sudiptacmd.kinora.core.PREFETCH_CHOICES
import io.github.sudiptacmd.kinora.core.Phase
import io.github.sudiptacmd.kinora.core.RELAY_CHOICES
import io.github.sudiptacmd.kinora.core.prefetchLabel
import io.github.sudiptacmd.kinora.core.RoomState
import io.github.sudiptacmd.kinora.core.TogetherController
import io.github.sudiptacmd.kinora.ui.KIcon
import io.github.sudiptacmd.kinora.ui.theme.KinoraColors

private val REACTIONS = listOf("👍", "❤️", "😂", "😮", "👏", "🔥")

private fun clipboardText(context: Context): String? {
    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    return cm.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(context)?.toString()?.trim()
}

/** The room panel on the player: start or join, invite, approve guests, chat and react. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TogetherSheet(together: TogetherController, canHost: Boolean, onDismiss: () -> Unit) {
    val room by together.state.collectAsState()
    val context = LocalContext.current
    DisposableEffect(Unit) {
        together.setChatOpen(true)
        onDispose { together.setChatOpen(false) }
    }
    ModalBottomSheet(onDismissRequest = onDismiss, containerColor = MaterialTheme.colorScheme.surface) {
        Column(Modifier.navigationBarsPadding().verticalScroll(androidx.compose.foundation.rememberScrollState()).padding(horizontal = 24.dp).padding(bottom = 16.dp)) {
            Text("Watch together", style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(bottom = 12.dp))
            when (room.phase) {
                Phase.Idle -> IdlePanel(together, canHost)
                Phase.Starting -> Status("Starting the room…")
                Phase.Joining -> Status("Waiting for the host to let you in…") { OutlinedButton(onClick = { together.end() }) { Text("Cancel") } }
                Phase.Hosting, Phase.Guest -> RoomPanel(together, room, context)
            }
            room.message?.let {
                Text(it, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.bodyMedium, color = KinoraColors.TextMuted)
            }
        }
    }
}

@Composable
private fun Status(text: String, extra: @Composable () -> Unit = {}) {
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(text, style = MaterialTheme.typography.bodyLarge, color = KinoraColors.TextMuted)
        extra()
    }
}

@Composable
private fun IdlePanel(together: TogetherController, canHost: Boolean) {
    val context = LocalContext.current
    var ticket by remember { mutableStateOf("") }
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        if (canHost) {
            Button(onClick = { together.host() }, Modifier.fillMaxWidth().height(52.dp), shape = RoundedCornerShape(14.dp)) {
                KIcon(R.drawable.ic_users, null, tint = MaterialTheme.colorScheme.onPrimary)
                Spacer(Modifier.size(10.dp))
                Text("Start a room with this video", style = MaterialTheme.typography.titleSmall)
            }
            Text(
                "Friends join with an invite and watch in sync. Your video streams to them directly; nothing is uploaded to a server.",
                style = MaterialTheme.typography.bodySmall,
                color = KinoraColors.TextMuted,
            )
        }
        JoinField(ticket, { ticket = it }, { together.join(ticket) }, onPaste = { clipboardText(context)?.let { ticket = it } })
        FetchAheadPicker(together)
        NetworkPicker(together, net = null, inRoom = false)
    }
}

/** Guest: how far ahead of the playhead the video is fetched. Applies to the room now and to later ones. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun FetchAheadPicker(together: TogetherController) {
    val prefs by together.prefs.collectAsState()
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text("Fetch ahead", style = MaterialTheme.typography.labelLarge, color = KinoraColors.TextMuted)
        Row(Modifier.fillMaxWidth().horizontalScroll(androidx.compose.foundation.rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            PREFETCH_CHOICES.forEach { m ->
                FilterChip(selected = prefs.prefetchMin == m, onClick = { together.setPrefetch(m) }, label = { Text(prefetchLabel(m)) })
            }
        }
        Text(
            if (prefs.prefetchMin == 0) "Downloads the whole movie while you watch, so it keeps playing if the connection drops. Uses storage."
            else "Keeps about ${prefs.prefetchMin} minutes ahead of where you are and frees the rest.",
            style = MaterialTheme.typography.bodySmall,
            color = KinoraColors.TextMuted,
        )
    }
}

/**
 * Relay and connection mode. In a room only the host sees it and a change applies at once (guests reconnect by
 * themselves); outside a room it sets what the next room uses, host or guest.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun NetworkPicker(together: TogetherController, net: io.github.sudiptacmd.kinora.core.NetState?, inRoom: Boolean) {
    val prefs by together.prefs.collectAsState()
    val relay = if (inRoom && net != null) net.relay else prefs.relay
    val direct = if (inRoom && net != null) net.direct else prefs.direct
    val busy = net?.busy == true
    var url by remember(prefs.customUrl, net?.custom) { mutableStateOf(net?.custom ?: prefs.customUrl) }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text("Relay", style = MaterialTheme.typography.labelLarge, color = KinoraColors.TextMuted)
        Row(Modifier.fillMaxWidth().horizontalScroll(androidx.compose.foundation.rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            RELAY_CHOICES.forEach { (key, label) ->
                FilterChip(
                    selected = relay == key,
                    enabled = !busy && !direct,
                    onClick = { if (key != "custom") together.setRelay(key) else together.setRelay("custom", url.ifBlank { prefs.customUrl }) },
                    label = { Text(label) },
                )
            }
        }
        if (relay == "custom") {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = url,
                    onValueChange = { url = it.take(300) },
                    modifier = Modifier.weight(1f),
                    singleLine = true,
                    placeholder = { Text("https://relay.example.net") },
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done, keyboardType = androidx.compose.ui.text.input.KeyboardType.Uri),
                    keyboardActions = KeyboardActions(onDone = { together.setRelay("custom", url) }),
                    shape = RoundedCornerShape(12.dp),
                )
                Button(onClick = { together.setRelay("custom", url) }, enabled = url.isNotBlank() && !busy, shape = RoundedCornerShape(12.dp)) { Text("Apply") }
            }
            Text(
                "For traffic that stays in your country, the host and every guest need to use this same relay.",
                style = MaterialTheme.typography.bodySmall,
                color = KinoraColors.TextMuted,
            )
        }
        Row(Modifier.fillMaxWidth().heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("Direct connections only", style = MaterialTheme.typography.bodyMedium)
                Text(
                    "No relay. Works on the same network, or when both of you are reachable. Guests reconnect when you change this.",
                    style = MaterialTheme.typography.bodySmall,
                    color = KinoraColors.TextMuted,
                )
            }
            androidx.compose.material3.Switch(checked = direct, enabled = !busy, onCheckedChange = { together.setDirectOnly(it) })
        }
        if (busy) Text("Applying the network change…", style = MaterialTheme.typography.bodySmall, color = KinoraColors.Accent)
    }
}

@Composable
fun JoinField(ticket: String, onChange: (String) -> Unit, onJoin: () -> Unit, onPaste: () -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedTextField(
            value = ticket,
            onValueChange = onChange,
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
            label = { Text("Room code or ticket") },
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Go),
            keyboardActions = KeyboardActions(onGo = { if (ticket.isNotBlank()) onJoin() }),
            shape = RoundedCornerShape(12.dp),
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(onClick = onPaste, Modifier.weight(1f).height(48.dp), shape = RoundedCornerShape(12.dp)) { Text("Paste") }
            Button(onClick = onJoin, enabled = ticket.isNotBlank(), modifier = Modifier.weight(1f).height(48.dp), shape = RoundedCornerShape(12.dp)) { Text("Join") }
        }
    }
}

@Composable
private fun RoomPanel(together: TogetherController, room: RoomState, context: Context) {
    val listState = rememberLazyListState()
    var draft by remember { mutableStateOf("") }
    LaunchedEffect(room.chat.size) { if (room.chat.isNotEmpty()) listState.animateScrollToItem(room.chat.lastIndex) }
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        if (room.phase == Phase.Hosting) {
            room.ticket?.let { ticket ->
                fun copy(label: String, text: String) {
                    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    cm.setPrimaryClip(ClipData.newPlainText(label, text))
                }
                fun share(text: String) {
                    val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text)
                    context.startActivity(Intent.createChooser(send, "Share invite").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }
                val code = room.code
                if (code != null) {
                    Text("Room code", style = MaterialTheme.typography.labelLarge, color = KinoraColors.TextMuted)
                    Text(
                        code,
                        Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).background(MaterialTheme.colorScheme.surfaceVariant).padding(12.dp),
                        style = MaterialTheme.typography.headlineMedium,
                        fontFamily = FontFamily.Monospace,
                    )
                } else {
                    Text(
                        when (room.codeState) {
                            "pending" -> "Getting a room code..."
                            "failed" -> "Room code unavailable. Share the full ticket instead."
                            else -> "Invite"
                        },
                        style = MaterialTheme.typography.labelLarge,
                        color = KinoraColors.TextMuted,
                    )
                    Text(
                        ticket,
                        Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).background(MaterialTheme.colorScheme.surfaceVariant).padding(12.dp),
                        style = MaterialTheme.typography.bodySmall,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                val primary = code ?: ticket
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(
                        onClick = { copy("Kinora invite", primary) },
                        Modifier.weight(1f).height(48.dp),
                        shape = RoundedCornerShape(12.dp),
                    ) { KIcon(R.drawable.ic_copy, null, tint = MaterialTheme.colorScheme.onBackground); Spacer(Modifier.size(8.dp)); Text("Copy") }
                    Button(
                        onClick = { share(primary) },
                        Modifier.weight(1f).height(48.dp),
                        shape = RoundedCornerShape(12.dp),
                    ) { KIcon(R.drawable.ic_send, null, tint = MaterialTheme.colorScheme.onPrimary); Spacer(Modifier.size(8.dp)); Text("Share") }
                }
                if (code != null) {
                    TextButton(onClick = { copy("Kinora ticket", ticket) }) {
                        Text("Copy full ticket", color = KinoraColors.TextMuted)
                    }
                }
            }
            room.prompts.forEach { p ->
                Row(
                    Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).background(MaterialTheme.colorScheme.surfaceVariant).padding(start = 14.dp, end = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("${p.label} wants to join", Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                    TextButton(onClick = { together.deny(p.id) }) { Text("Deny", color = KinoraColors.TextMuted) }
                    TextButton(onClick = { together.approve(p.id) }) { Text("Allow") }
                }
            }
            Row(Modifier.fillMaxWidth().heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("Guests can control playback", style = MaterialTheme.typography.bodyMedium)
                    Text("They can play, pause and seek. You stay in charge of speed.", style = MaterialTheme.typography.bodySmall, color = KinoraColors.TextMuted)
                }
                androidx.compose.material3.Switch(checked = room.anyoneControls, onCheckedChange = { together.setAnyoneControls(it) })
            }
            Text(
                if (room.guests == 0) "No one has joined yet" else "${room.guests} watching with you",
                style = MaterialTheme.typography.bodyMedium,
                color = KinoraColors.TextMuted,
            )
            // Loopback rooms (tests) have no network to change.
            room.net?.let { NetworkPicker(together, it, inRoom = true) }
        } else {
            Text(
                if (room.reconnecting) "Reconnecting to the host…"
                else (if (room.inSync) "In sync with the host" else "Syncing with the host…") + (room.rttMs?.let { " · $it ms" } ?: ""),
                style = MaterialTheme.typography.bodyMedium,
                color = if (room.inSync && !room.reconnecting) KinoraColors.Accent else KinoraColors.TextMuted,
            )
            if (!room.syncOnly) {
                FetchAheadPicker(together)
                if (room.diskLimited) {
                    Text("Storage is nearly full, so only a short stretch ahead is being fetched.", style = MaterialTheme.typography.bodySmall, color = KinoraColors.TextMuted)
                }
            }
        }

        // Voice
        val micPermission = androidx.activity.compose.rememberLauncherForActivityResult(
            androidx.activity.result.contract.ActivityResultContracts.RequestPermission(),
        ) { granted -> if (granted) together.setMic(true) }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            OutlinedButton(
                onClick = {
                    if (room.mic) together.setMic(false)
                    else if (androidx.core.content.ContextCompat.checkSelfPermission(context, android.Manifest.permission.RECORD_AUDIO) == android.content.pm.PackageManager.PERMISSION_GRANTED) together.setMic(true)
                    else micPermission.launch(android.Manifest.permission.RECORD_AUDIO)
                },
                Modifier.weight(1f).height(48.dp),
                shape = RoundedCornerShape(12.dp),
                border = androidx.compose.foundation.BorderStroke(1.dp, if (room.mic) KinoraColors.Accent else MaterialTheme.colorScheme.outline),
            ) {
                KIcon(if (room.mic) R.drawable.ic_mic else R.drawable.ic_mic_off, null, tint = if (room.mic) KinoraColors.Accent else MaterialTheme.colorScheme.onBackground)
                Spacer(Modifier.size(8.dp))
                Text(if (room.mic) "Mic on" else "Mic off", color = if (room.mic) KinoraColors.Accent else MaterialTheme.colorScheme.onBackground)
            }
            OutlinedButton(
                onClick = { together.setDeafened(!room.deafened) },
                Modifier.weight(1f).height(48.dp),
                shape = RoundedCornerShape(12.dp),
            ) { Text(if (room.deafened) "Unmute others" else "Mute others", color = MaterialTheme.colorScheme.onBackground) }
        }
        if (room.speaking > 0) Text("Someone is speaking", style = MaterialTheme.typography.bodySmall, color = KinoraColors.Accent)

        CameraControls()

        // Reactions
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            REACTIONS.forEach { e ->
                Box(
                    Modifier.size(48.dp).clip(CircleShape).clickable(role = Role.Button, onClickLabel = "React $e") { together.react(e) },
                    contentAlignment = Alignment.Center,
                ) { Text(e, fontSize = 24.sp) }
            }
        }

        // Chat
        LazyColumn(Modifier.fillMaxWidth().heightIn(min = 60.dp, max = 200.dp), state = listState, verticalArrangement = Arrangement.spacedBy(6.dp)) {
            items(room.chat.size) { i ->
                val line = room.chat[i]
                Text(
                    androidx.compose.ui.text.buildAnnotatedString {
                        withStyle(androidx.compose.ui.text.SpanStyle(color = if (line.you) KinoraColors.Accent else KinoraColors.TextMuted, fontWeight = androidx.compose.ui.text.font.FontWeight.SemiBold)) { append(line.who) }
                        append("  "); append(line.text)
                    },
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(
                value = draft,
                onValueChange = { draft = it.take(500) },
                modifier = Modifier.weight(1f),
                singleLine = true,
                placeholder = { Text("Message") },
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                keyboardActions = KeyboardActions(onSend = { together.chat(draft); draft = "" }),
                shape = RoundedCornerShape(24.dp),
            )
            Box(
                Modifier.size(48.dp).clip(CircleShape).background(MaterialTheme.colorScheme.primary)
                    .clickable(role = Role.Button, onClickLabel = "Send message") { together.chat(draft); draft = "" },
                contentAlignment = Alignment.Center,
            ) { KIcon(R.drawable.ic_send, "Send", tint = MaterialTheme.colorScheme.onPrimary) }
        }
        OutlinedButton(onClick = { together.end() }, Modifier.fillMaxWidth().height(48.dp), shape = RoundedCornerShape(12.dp)) {
            Text(if (room.phase == Phase.Hosting) "End room" else "Leave room")
        }
    }
}

/** Emoji from friends float up over the video. */
@Composable
fun ReactionOverlay(together: TogetherController, modifier: Modifier = Modifier) {
    val room by together.state.collectAsState()
    BoxWithConstraints(modifier.fillMaxSize()) {
        val h = maxHeight
        room.reactions.takeLast(12).forEach { r ->
            key(r.id) {
                var go by remember { mutableStateOf(false) }
                LaunchedEffect(Unit) { go = true }
                val t by animateFloatAsState(if (go) 1f else 0f, tween(3400, easing = LinearEasing), label = "float")
                if (t < 1f) {
                    Text(
                        r.emoji,
                        Modifier.offset(x = (maxWidth - 56.dp) * (0.1f + 0.8f * r.lane), y = h * (0.85f - 0.6f * t)),
                        fontSize = 34.sp,
                        color = Color.White.copy(alpha = 1f - t * t),
                    )
                }
            }
        }
    }
}

/** Home screen "Join a room" dialog. */
@Composable
fun JoinDialog(onJoin: (String) -> Unit, onDismiss: () -> Unit) {
    var ticket by remember { mutableStateOf("") }
    val context = LocalContext.current
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Join a room") },
        text = { JoinField(ticket, { ticket = it }, { onJoin(ticket) }, onPaste = { clipboardText(context)?.let { ticket = it } }) },
        confirmButton = {},
        dismissButton = { TextButton(onClick = onDismiss) { Text("Close") } },
        containerColor = MaterialTheme.colorScheme.surface,
    )
}
