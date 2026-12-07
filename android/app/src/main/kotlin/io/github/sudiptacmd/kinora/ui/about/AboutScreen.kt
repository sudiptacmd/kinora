package io.github.sudiptacmd.kinora.ui.about

import android.content.Intent
import android.net.Uri
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import io.github.sudiptacmd.kinora.BuildConfig
import io.github.sudiptacmd.kinora.R
import io.github.sudiptacmd.kinora.ui.KIcon
import io.github.sudiptacmd.kinora.ui.theme.KinoraColors

private const val REPO = "https://github.com/sudiptacmd/kinora"

@Composable
fun AboutScreen(onClose: () -> Unit) {
    val context = LocalContext.current
    fun open(url: String) = context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))
    Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
        Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().verticalScroll(rememberScrollState()).padding(horizontal = 20.dp, vertical = 8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(
                    Modifier.size(48.dp).clip(CircleShape).clickable(role = Role.Button, onClickLabel = "Back", onClick = onClose),
                    contentAlignment = Alignment.Center,
                ) { KIcon(R.drawable.ic_chevron_down, "Back", tint = KinoraColors.Text, modifier = Modifier.rotate(90f)) }
                Text("About Kinora", style = MaterialTheme.typography.titleLarge)
            }
            Spacer(Modifier.height(12.dp))
            Text("Kinora ${BuildConfig.VERSION_NAME}", style = MaterialTheme.typography.headlineSmall)
            Text(
                "A fast, light media player and photo viewer with Watch Together. Open source under the MPL-2.0 license.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 6.dp, bottom = 16.dp),
            )
            LinkRow("Source code and issues", "github.com/sudiptacmd/kinora") { open(REPO) }
            LinkRow("Privacy", "No accounts, no analytics. Watch Together connects peer to peer.") { open("$REPO/blob/main/SECURITY.md") }
            Spacer(Modifier.height(20.dp))
            Text("Open-source components", style = MaterialTheme.typography.titleMedium)
            Spacer(Modifier.height(8.dp))
            Notice(
                "FFmpeg 9.1",
                "LGPL-2.1-or-later. Built as shared libraries (libavcodec, libavformat, libavutil, libswscale, libswresample, " +
                    "libavfilter) with no GPL or non-free parts; you can replace them. Source and build flags: $REPO/tree/main/android",
            ) { open("https://github.com/FFmpeg/FFmpeg/tree/n9.1") }
            Notice("libvpx 1.15.0", "BSD-3-Clause with patent grant. Statically linked into FFmpeg for webcam video.") { open("https://github.com/webmproject/libvpx") }
            Notice("Manrope", "SIL Open Font License 1.1.") { open("https://github.com/sharanda/manrope") }
            Notice("Rust crates", "iroh, tokio, cpal, rubato, opus and others under MIT, Apache-2.0 and similar licenses. Full list: THIRD_PARTY_NOTICES.md.") {
                open("$REPO/blob/main/THIRD_PARTY_NOTICES.md")
            }
            Notice("Jetpack Compose and AndroidX", "Apache-2.0.") { open("https://developer.android.com/jetpack/androidx") }
        }
    }
}

@Composable
private fun LinkRow(title: String, subtitle: String, onClick: () -> Unit) {
    Column(Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).padding(vertical = 10.dp)) {
        Text(title, style = MaterialTheme.typography.titleSmall)
        Text(subtitle, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun Notice(name: String, text: String, onClick: () -> Unit) {
    Column(Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).padding(vertical = 8.dp)) {
        Text(name, style = MaterialTheme.typography.titleSmall)
        Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}
