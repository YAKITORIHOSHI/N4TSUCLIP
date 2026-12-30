package com.n4tsu.clip

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp

private val tabs = listOf("Chats", "Clipboard", "Devices")

@Composable
internal fun MobileTabs(screen: String, open: (String) -> Unit) {
    val position by animateFloatAsState(tabs.indexOf(screen).toFloat(), tween(240), label = "Active tab")
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        val gap = 8.dp
        val width = (maxWidth - gap * (tabs.size - 1)) / tabs.size
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(gap)) {
            for (tab in tabs) {
                val active = tab == screen
                val modifier = Modifier.weight(1f).semantics { selected = active }
                if (active) Button({}, modifier) { Text(tab) }
                else OutlinedButton({ open(tab) }, modifier) { Text(tab) }
            }
        }
        Box(
            Modifier.align(Alignment.BottomStart)
                .offset(x = (width + gap) * position + (width - 18.dp) / 2)
                .width(18.dp).height(3.dp)
                .background(MaterialTheme.colorScheme.primary, CircleShape),
        )
    }
}

@Composable
internal fun MobileTabContent(screen: String, peer: String?, modifier: Modifier, content: @Composable ColumnScope.() -> Unit) {
    val pages = rememberSaveableStateHolder()
    val destination = screen to peer
    val slide = with(LocalDensity.current) { 30.dp.roundToPx() } *
        if (LocalLayoutDirection.current == LayoutDirection.Ltr) 1 else -1
    AnimatedContent(
        targetState = destination,
        modifier = modifier.fillMaxWidth().clipToBounds(),
        transitionSpec = {
            val forward = if (targetState.first == initialState.first) targetState.second != null
            else tabs.indexOf(targetState.first) > tabs.indexOf(initialState.first)
            val enter = fadeIn(tween(200), initialAlpha = 0.45f) +
                slideInHorizontally(tween(260, easing = FastOutSlowInEasing)) { if (forward) slide else -slide }
            (enter togetherWith ExitTransition.None).using(null)
        },
        label = "Screen transition",
    ) { page ->
        // Only the active page handles input and marks messages as seen during a transition.
        if (page == destination) {
            val pane: @Composable () -> Unit = {
                Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(10.dp), content = content)
            }
            if (peer == null) pages.SaveableStateProvider(screen, pane) else pane()
        }
    }
}

@Composable
internal fun Modifier.scrollFades(state: LazyListState, reverse: Boolean = false): Modifier {
    val above = if (reverse) state.canScrollForward else state.canScrollBackward
    val below = if (reverse) state.canScrollBackward else state.canScrollForward
    val topAlpha by animateFloatAsState(if (above) 0.85f else 0f, tween(150), label = "Upper scroll edge")
    val bottomAlpha by animateFloatAsState(if (below) 0.85f else 0f, tween(150), label = "Lower scroll edge")
    val background = MaterialTheme.colorScheme.background
    return drawWithCache {
        val fade = minOf(14.dp.toPx(), size.height / 2)
        val edge = Size(size.width, fade)
        val bottomStart = size.height - fade
        val top = Brush.verticalGradient(listOf(background, Color.Transparent), endY = fade)
        val bottom = Brush.verticalGradient(listOf(Color.Transparent, background), startY = bottomStart, endY = size.height)
        onDrawWithContent {
            drawContent()
            if (topAlpha > 0f) drawRect(top, size = edge, alpha = topAlpha)
            if (bottomAlpha > 0f) drawRect(bottom, topLeft = Offset(0f, bottomStart), size = edge, alpha = bottomAlpha)
        }
    }
}
