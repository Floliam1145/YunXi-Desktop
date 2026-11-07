/*
 * YunX Desktop - AGPL-3.0.
 * 窗口位置守卫：
 *   · 夹紧：窗口越出屏幕可用区（已排除任务栏）就立即拉回，标题栏永远拖不丢；
 *   · 吸附：拖动结束（位置静止 250ms）后距左右边缘 ≤24px 贴到边缘。
 * 与 EdgeAutoHide 协同——收起态窗口是被故意摆到屏幕外的，这里必须原样放过。
 */
package com.yunx.desktop.app

import java.awt.Frame
import java.awt.GraphicsEnvironment
import java.awt.MouseInfo
import java.awt.Rectangle
import java.awt.Window
import java.awt.event.ComponentAdapter
import java.awt.event.ComponentEvent
import java.awt.event.WindowAdapter
import java.awt.event.WindowEvent

class WindowSnap(
    private val window: Window,
    private val edgeAutoHide: EdgeAutoHide,
) {
    @Volatile private var running = true
    private var fixing = false      // 防重入：夹紧时 setLocation 会再次触发 componentMoved
    private var lastX = 0
    private var lastY = 0
    private var lastMoveAt = 0L

    private val snapSlack = 24     // 距边缘多少像素内吸附
    private val settleMs = 250L    // 位置静止多久算拖动结束

    private val moveListener = object : ComponentAdapter() {
        override fun componentMoved(e: ComponentEvent) {
            clamp()
        }
    }

    fun start() {
        window.addComponentListener(moveListener)
        window.addWindowListener(object : WindowAdapter() {
            override fun windowClosed(e: WindowEvent) = stop()
        })
        lastX = window.x
        lastY = window.y
        lastMoveAt = System.currentTimeMillis()
        val t = Thread {
            while (running) {
                runCatching { tick() }
                Thread.sleep(60)
            }
        }
        t.isDaemon = true
        t.name = "yunx-window-snap"
        t.start()
        println("[WindowSnap] started snapSlack=" + snapSlack)
    }

    fun stop() {
        running = false
        runCatching { window.removeComponentListener(moveListener) }
    }

    private fun area(): Rectangle =
        GraphicsEnvironment.getLocalGraphicsEnvironment().maximumWindowBounds

    private fun maximized(): Boolean =
        (window as? Frame)?.extendedState?.and(Frame.MAXIMIZED_BOTH) == Frame.MAXIMIZED_BOTH

    /** 这些状态下不碰窗口位置：收起态/最大化/不可见 */
    private fun blocked(): Boolean =
        !running || !window.isVisible || maximized() || edgeAutoHide.isHidden()

    /** 夹紧额外跳过「指针不在窗口内」的时刻：贴边收起正是把窗口滑向屏幕外，指针已在窗外 */
    private fun skipClamp(): Boolean {
        if (blocked()) return true
        val pointer = MouseInfo.getPointerInfo()?.location ?: return true
        return !window.bounds.contains(pointer)
    }

    private fun clamp() {
        if (fixing || skipClamp()) return
        val area = area()
        val b = window.bounds
        val nx = clampAxis(b.x, b.width, area.x, area.width)
        val ny = clampAxis(b.y, b.height, area.y, area.height)
        if (nx == b.x && ny == b.y) return
        fixing = true
        runCatching { window.setLocation(nx, ny) }
        fixing = false
        lastX = nx
        lastY = ny
        lastMoveAt = System.currentTimeMillis()
    }

    private fun clampAxis(pos: Int, size: Int, start: Int, span: Int): Int {
        val max = start + span - size
        return if (max <= start) start else pos.coerceIn(start, max)
    }

    private fun tick() {
        if (blocked()) return
        val loc = window.location
        val now = System.currentTimeMillis()
        if (loc.x != lastX || loc.y != lastY) {
            lastX = loc.x
            lastY = loc.y
            lastMoveAt = now     // 还在动：拖动过程中不吸附
            return
        }
        if (now - lastMoveAt < settleMs) return
        lastMoveAt = now
        snap()
    }

    private fun snap() {
        val area = area()
        val b = window.bounds
        if (b.width >= area.width) return
        val toLeft = b.x - area.x
        val toRight = area.x + area.width - (b.x + b.width)
        val target = when {
            toLeft <= snapSlack -> area.x
            toRight <= snapSlack -> area.x + area.width - b.width
            else -> return
        }
        if (target == b.x) return
        fixing = true
        runCatching { window.setLocation(target, b.y) }
        fixing = false
        lastX = target
    }
}
