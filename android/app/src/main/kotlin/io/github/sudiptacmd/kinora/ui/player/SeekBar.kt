package io.github.sudiptacmd.kinora.ui.player

import androidx.compose.animation.core.animateDpAsState
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.drag
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.unit.dp
import io.github.sudiptacmd.kinora.core.Chapter
import io.github.sudiptacmd.kinora.ui.theme.KinoraColors

/**
 * Thin seek bar that grows under the finger (3 dp -> 5 dp), with an accent fill, buffered range and chapter splits.
 * `fraction` is 0..1; `onSeek` fires continuously while dragging and `onSeekDone` on release.
 */
@Composable
fun SeekBar(
    fraction: Float,
    bufferedFraction: Float,
    chapters: List<Chapter>,
    durationUs: Long,
    /** Guest: movie time already fetched (start, end in microseconds), drawn as a lighter segment behind the progress. */
    fetched: List<Pair<Long, Long>> = emptyList(),
    onSeekStart: () -> Unit,
    onSeek: (Float) -> Unit,
    onSeekDone: (Float) -> Unit,
    modifier: Modifier = Modifier,
) {
    var dragging by remember { mutableStateOf(false) }
    val trackHeight by animateDpAsState(if (dragging) 6.dp else 3.dp, label = "seek-height")
    Box(
        modifier
            .fillMaxWidth()
            .height(40.dp) // 40 dp touch row around a 3-6 dp bar
            .semantics {
                contentDescription = "Seek"
                progressBarRangeInfo = androidx.compose.ui.semantics.ProgressBarRangeInfo(fraction, 0f..1f)
                setProgress { target -> onSeekDone(target.coerceIn(0f, 1f)); true }
            }
            .pointerInput(Unit) {
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    dragging = true
                    onSeekStart()
                    val width = size.width.toFloat().coerceAtLeast(1f)
                    var last = (down.position.x / width).coerceIn(0f, 1f)
                    onSeek(last)
                    drag(down.id) { change ->
                        change.consume()
                        last = (change.position.x / width).coerceIn(0f, 1f)
                        onSeek(last)
                    }
                    dragging = false
                    onSeekDone(last)
                }
            },
    ) {
        Canvas(Modifier.fillMaxWidth().height(40.dp)) {
            val h = trackHeight.toPx()
            val top = (size.height - h) / 2
            val radius = CornerRadius(h / 2)
            drawRoundRect(KinoraColors.SeekTrack.copy(alpha = 0.55f), Offset(0f, top), Size(size.width, h), radius)
            drawRoundRect(KinoraColors.SeekBuffer.copy(alpha = 0.55f), Offset(0f, top), Size(size.width * bufferedFraction.coerceIn(0f, 1f), h), radius)
            if (durationUs > 0) {
                fetched.forEach { (from, to) ->
                    val x0 = size.width * (from.toFloat() / durationUs).coerceIn(0f, 1f)
                    val x1 = size.width * (to.toFloat() / durationUs).coerceIn(0f, 1f)
                    // At least a dot wide, so a short stretch right after a seek is still visible.
                    if (x1 >= x0) drawRoundRect(KinoraColors.SeekBuffer.copy(alpha = 0.8f), Offset(x0, top), Size((x1 - x0).coerceAtLeast(h), h), radius)
                }
            }
            drawRoundRect(KinoraColors.Accent, Offset(0f, top), Size(size.width * fraction.coerceIn(0f, 1f), h), radius)
            if (durationUs > 0) {
                val gap = 2.dp.toPx()
                chapters.drop(1).forEach { chapter ->
                    val x = size.width * (chapter.startUs.toFloat() / durationUs)
                    drawRect(KinoraColors.Background, Offset(x - gap / 2, top), Size(gap, h))
                }
            }
            val knob = if (dragging) 8.dp.toPx() else 0f
            if (knob > 0) drawCircle(KinoraColors.Accent, knob, Offset(size.width * fraction.coerceIn(0f, 1f), size.height / 2))
        }
    }
}
