package io.github.sudiptacmd.kinora.ui.home

import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.sudiptacmd.kinora.R
import io.github.sudiptacmd.kinora.core.Recent
import io.github.sudiptacmd.kinora.ui.KIcon
import io.github.sudiptacmd.kinora.ui.theme.KinoraColors

@Composable
fun HomeScreen(
    recents: List<Recent>,
    error: String?,
    onOpen: (Uri) -> Unit,
    onOpenPhotos: (List<Uri>) -> Unit,
    onOpenRecent: (Recent) -> Unit,
    onForget: (Recent) -> Unit,
    onAbout: () -> Unit,
) {
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri -> uri?.let(onOpen) }
    val photoPicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris -> if (uris.isNotEmpty()) onOpenPhotos(uris) }
    Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
        LazyColumn(
            Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding(),
            contentPadding = androidx.compose.foundation.layout.PaddingValues(horizontal = 20.dp, vertical = 16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            item {
                Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(vertical = 8.dp)) {
                    KIcon(R.drawable.ic_film, null, tint = KinoraColors.Accent, size = 28.dp)
                    Spacer(Modifier.size(10.dp))
                    Text("Kinora", Modifier.weight(1f), style = MaterialTheme.typography.headlineSmall, color = MaterialTheme.colorScheme.onBackground)
                    Box(
                        Modifier.size(48.dp).clip(androidx.compose.foundation.shape.CircleShape).clickable(role = Role.Button, onClickLabel = "About and licenses", onClick = onAbout),
                        contentAlignment = Alignment.Center,
                    ) { KIcon(R.drawable.ic_info, "About", tint = KinoraColors.TextMuted) }
                }
            }
            item {
                Text(
                    "Play anything. Watch together.",
                    style = MaterialTheme.typography.bodyLarge,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(bottom = 12.dp),
                )
                Button(
                    onClick = { picker.launch(arrayOf("video/*", "audio/*", "application/x-matroska", "application/octet-stream")) },
                    modifier = Modifier.fillMaxWidth().height(56.dp),
                    shape = RoundedCornerShape(14.dp),
                    colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.primary),
                ) {
                    KIcon(R.drawable.ic_folder_open, null, tint = MaterialTheme.colorScheme.onPrimary)
                    Spacer(Modifier.size(10.dp))
                    Text("Open a video", style = MaterialTheme.typography.titleSmall)
                }
                OutlinedButton(
                    onClick = { photoPicker.launch(arrayOf("image/*")) },
                    modifier = Modifier.fillMaxWidth().height(52.dp).padding(top = 8.dp),
                    shape = RoundedCornerShape(14.dp),
                    border = androidx.compose.foundation.BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                ) {
                    KIcon(R.drawable.ic_slideshow, null, tint = MaterialTheme.colorScheme.onBackground)
                    Spacer(Modifier.size(10.dp))
                    Text("Open photos", style = MaterialTheme.typography.titleSmall, color = MaterialTheme.colorScheme.onBackground)
                }
                if (error != null) {
                    Text(error, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.padding(top = 12.dp))
                }
            }
            if (recents.isNotEmpty()) {
                item {
                    Text(
                        "Continue watching",
                        style = MaterialTheme.typography.titleMedium,
                        color = MaterialTheme.colorScheme.onBackground,
                        modifier = Modifier.padding(top = 20.dp, bottom = 4.dp),
                    )
                }
                items(recents, key = { it.uri }) { recent ->
                    RecentRow(recent, onClick = { onOpenRecent(recent) }, onForget = { onForget(recent) })
                }
            }
        }
    }
}

@Composable
private fun RecentRow(recent: Recent, onClick: () -> Unit, onForget: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(MaterialTheme.colorScheme.surface)
            .clickable(role = Role.Button, onClickLabel = "Play ${recent.title}", onClick = onClick)
            .padding(14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            Modifier.size(48.dp).clip(RoundedCornerShape(10.dp)).background(MaterialTheme.colorScheme.surfaceVariant),
            contentAlignment = Alignment.Center,
        ) { KIcon(R.drawable.ic_play, null, tint = KinoraColors.Accent) }
        Spacer(Modifier.size(14.dp))
        Column(Modifier.weight(1f)) {
            Text(recent.title, style = MaterialTheme.typography.titleSmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
            Spacer(Modifier.height(6.dp))
            Box(Modifier.fillMaxWidth().height(3.dp).clip(RoundedCornerShape(2.dp)).background(KinoraColors.SeekTrack.copy(alpha = 0.45f))) {
                Box(Modifier.fillMaxWidth(recent.progress).height(3.dp).background(KinoraColors.Accent))
            }
        }
        Box(
            Modifier.size(48.dp).clickable(role = Role.Button, onClickLabel = "Remove ${recent.title} from the list", onClick = onForget),
            contentAlignment = Alignment.Center,
        ) { KIcon(R.drawable.ic_close, "Remove", tint = KinoraColors.TextMuted, size = 20.dp) }
    }
}
