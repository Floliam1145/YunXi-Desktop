/*
 * YunX Desktop - AGPL-3.0.
 * 自绘标题栏：无边框窗口（undecorated = true）下替代系统标题栏。
 * 拖动不交给系统：每次移动都由我们自己算坐标并当场钳制在屏幕可用区内，所以既不会越界也不会抽动。
 */
package com.yunx.desktop.ui

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsHoveredAsState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.WindowPlacement
import androidx.compose.ui.window.WindowState
import com.yunx.desktop.loadAppIcon
import java.awt.GraphicsEnvironment

private val barHeight = 32.dp
private val buttonSize = 32.dp

/**
 * 32dp 自绘标题栏：左侧图标 + 标题，右侧最小化 / 最大化-还原 / 关闭；空白处可拖动、双击最大化。
 */
@Composable
fun WindowTitleBar(
    window: java.awt.Window,
    windowState: WindowState,
    onClose: () -> Unit,
) {
    val maximized = windowState.placement != WindowPlacement.Floating
    val appIcon = remember { loadAppIcon() }
    Column(Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainer)) {
        Row(
            modifier = Modifier.fillMaxWidth().height(barHeight),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            // 按钮以外的整条都是拖动区；双击与拖动各用一个 pointerInput，两个识别器互不吞对方的事件
            Row(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxHeight()
                    .pointerInput(Unit) {
                        detectTapGestures(onDoubleTap = { toggleMaximized(windowState) })
                    }
                    .pointerInput(window, windowState) {
                        // 拖动起点的屏幕指针位置与窗口位置；两者都是 AWT 屏幕绝对坐标，单位一致
                        var dragStartPointer: java.awt.Point? = null
                        var dragStartWindow: java.awt.Point? = null
                        detectDragGestures(
                            onDragStart = {
                                dragStartPointer = java.awt.MouseInfo.getPointerInfo()?.location
                                dragStartWindow = window.location
                            },
                            onDragEnd = {
                                dragStartPointer = null
                                dragStartWindow = null
                            },
                            onDragCancel = {
                                dragStartPointer = null
                                dragStartWindow = null
                            },
                            onDrag = { change, _ ->
                                change.consume()
                                val pointer = java.awt.MouseInfo.getPointerInfo()?.location
                                    ?: return@detectDragGestures
                                val start = dragStartPointer ?: return@detectDragGestures
                                val win0 = dragStartWindow ?: return@detectDragGestures
                                moveWindowTo(
                                    window = window,
                                    windowState = windowState,
                                    targetX = win0.x + (pointer.x - start.x),
                                    targetY = win0.y + (pointer.y - start.y),
                                )
                            },
                        )
                    }
                    .padding(start = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (appIcon != null) {
                    Image(
                        bitmap = appIcon,
                        contentDescription = null,
                        contentScale = ContentScale.Fit,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(Modifier.width(6.dp))
                }
                Text("云析", fontSize = 12.sp)
            }
            TitleBarButton(YunxIcons.Minimize, "最小化") { minimize(windowState) }
            TitleBarButton(
                icon = if (maximized) YunxIcons.Restore else YunxIcons.Maximize,
                description = if (maximized) "还原" else "最大化",
            ) { toggleMaximized(windowState) }
            TitleBarButton(YunxIcons.Close, "关闭", isClose = true, onClick = onClose)
        }
        Spacer(Modifier.fillMaxWidth().height(1.dp).background(MaterialTheme.colorScheme.outlineVariant))
    }
}

@Composable
private fun TitleBarButton(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    description: String,
    isClose: Boolean = false,
    onClick: () -> Unit,
) {
    val interaction = remember { MutableInteractionSource() }
    val hovered by interaction.collectIsHoveredAsState()
    // 与项目其它地方一致：indication = null，悬停改成淡背景，关闭按钮用 error 底色
    val background = when {
        !hovered -> Color.Transparent
        isClose -> MaterialTheme.colorScheme.error.copy(alpha = 0.25f)
        else -> MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.18f)
    }
    Box(
        modifier = Modifier
            .size(buttonSize)
            .background(background)
            .clickable(interactionSource = interaction, indication = null, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            imageVector = icon,
            contentDescription = description,
            tint = if (isClose && hovered) MaterialTheme.colorScheme.error
                   else MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.size(16.dp),
        )
    }
}

/**
 * 最小化：窗口由 Compose 的 WindowState 托管，AWT 侧改 extendedState 会被窗口同步覆盖回去。
 * 但 `minimized` 在 Compose 的 Kotlin 声明里是 internal（跨模块不可见，编译器也给不出可见性），
 * JVM 侧 `setMinimized(boolean)` 是公开方法，故走一次反射调用。
 */
private fun minimize(windowState: WindowState) {
    javax.swing.SwingUtilities.invokeLater {
        runCatching {
            // WindowStateImpl 是包私有类，即便方法 public 也要先开放可访问性，否则 IllegalAccessException
            val m = windowState.javaClass.getMethod("setMinimized", Boolean::class.javaPrimitiveType)
            m.isAccessible = true
            m.invoke(windowState, true)
        }.onFailure { println("[TitleBar] minimize 失败: " + it) }
    }
}

private fun toggleMaximized(windowState: WindowState) {
    windowState.placement =
        if (windowState.placement == WindowPlacement.Maximized) WindowPlacement.Floating
        else WindowPlacement.Maximized
}

/**
 * 拖动：目标位置 = 拖动起点的窗口位置 + 指针的屏幕绝对位移，与窗口自身当前所在位置无关，
 * 因此窗口被 setLocation 移动后指针相对组件的坐标变化不会再被重复计入（不会自激）。
 * 算出的目标位置在 setLocation 之前钳制到可用区（已排除任务栏），最大化/全屏时直接忽略。
 */
private fun moveWindowTo(
    window: java.awt.Window,
    windowState: WindowState,
    targetX: Int,
    targetY: Int,
) {
    if (windowState.placement != WindowPlacement.Floating) return
    val area = GraphicsEnvironment.getLocalGraphicsEnvironment().maximumWindowBounds
    val maxX = maxOf(area.x, area.x + area.width - window.width)
    val maxY = maxOf(area.y, area.y + area.height - window.height)
    val x = targetX.coerceIn(area.x, maxX)
    val y = targetY.coerceIn(area.y, maxY)
    if (x != window.x || y != window.y) window.setLocation(x, y)
}
