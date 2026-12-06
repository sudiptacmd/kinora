package io.github.sudiptacmd.kinora.ui

import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/** A Kinora Line icon (res/drawable/ic_*.xml, generated from docs/design/icons). */
@Composable
fun KIcon(res: Int, description: String?, modifier: Modifier = Modifier, tint: Color = Color.Unspecified, size: Dp = 24.dp) {
    Icon(painterResource(res), description, modifier.size(size), tint)
}
