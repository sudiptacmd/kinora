package io.github.sudiptacmd.kinora.ui.theme

import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.github.sudiptacmd.kinora.R

/** Kinora "Midnight" tokens (crates/kinora-theme/builtin/themes/midnight.toml) as a Material 3 scheme. */
object KinoraColors {
    val Background = Color(0xFF101218)
    val Surface = Color(0xFF191D26)
    val SurfaceAlt = Color(0xFF242A36)
    val Text = Color(0xFFF4F5F8)
    val TextMuted = Color(0xFFA9B2C2)
    val Accent = Color(0xFFF5BD69)
    val AccentText = Color(0xFF1D150B)
    val Border = Color(0xFF3B4557)
    val Focus = Color(0xFF91CCFF)
    val Danger = Color(0xFFFF9993)
    val Success = Color(0xFF8DE3C0)
    val SeekTrack = Color(0xFF707D91)
    val SeekBuffer = Color(0xFF9AA8BA)
}

val Manrope = FontFamily(
    Font(R.font.manrope_medium, FontWeight.Medium),
    Font(R.font.manrope_semibold, FontWeight.SemiBold),
    Font(R.font.manrope_bold, FontWeight.Bold),
)

private val scheme = darkColorScheme(
    primary = KinoraColors.Accent,
    onPrimary = KinoraColors.AccentText,
    secondary = KinoraColors.Focus,
    background = KinoraColors.Background,
    onBackground = KinoraColors.Text,
    surface = KinoraColors.Surface,
    onSurface = KinoraColors.Text,
    surfaceVariant = KinoraColors.SurfaceAlt,
    onSurfaceVariant = KinoraColors.TextMuted,
    outline = KinoraColors.Border,
    error = KinoraColors.Danger,
)

private fun style(size: Int, weight: FontWeight = FontWeight.Medium, line: Int = size + 6) =
    TextStyle(fontFamily = Manrope, fontWeight = weight, fontSize = size.sp, lineHeight = line.sp)

private val typography = Typography(
    displaySmall = style(28, FontWeight.Bold, 34),
    headlineSmall = style(24, FontWeight.Bold, 30),
    titleLarge = style(20, FontWeight.SemiBold, 26),
    titleMedium = style(17, FontWeight.SemiBold, 23),
    titleSmall = style(14, FontWeight.SemiBold, 20),
    bodyLarge = style(16, line = 24),
    bodyMedium = style(14, line = 20),
    bodySmall = style(13, line = 18),
    labelLarge = style(14, FontWeight.SemiBold, 20),
    labelMedium = style(12, FontWeight.SemiBold, 16),
    labelSmall = style(12, line = 16),
)

private val shapes = Shapes(
    small = RoundedCornerShape(6.dp),
    medium = RoundedCornerShape(10.dp),
    large = RoundedCornerShape(16.dp),
)

@Composable
fun KinoraTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = scheme, typography = typography, shapes = shapes, content = content)
}
