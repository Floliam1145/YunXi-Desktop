/*
 * YunX Desktop - AGPL-3.0.
 * QQ 式贴边自动收起：
 *   · 窗口被拖到屏幕左/右边缘（16px 内）即视为「停靠」；
 *   · 鼠标离开窗口后，窗口滑出屏幕只留一条 6px 的窄条；
 *   · 鼠标靠近那条窄条时滑回；鼠标再次离开后重新收起。
 * 只动窗口位置，不做无边框重绘，所以系统的最小化/还原/多显示器都能正常工作。
 */
package com.yunx.desktop.app

import java.awt.MouseInfo
import java.awt.Point
import java.awt.Window
import java.awt.GraphicsEnvironment
import kotlin.math.abs

class EdgeAutoHide(
    private val window: Window,
    private val enabled: () -> Boolean,
) {
    private enum class Edge { LEFT, RIGHT }

    @Volatile private var running = true
    @Volatile private var alreadyStarted = false
    private var docked: Edge? = null
    private var hidden = false
    private var savedX = 0
    private var lastInsideAt = 0L
    private var lastLog = ""

    private val strip = 6          // 收起后露在屏幕内的宽度
    private val dockSlack = 16     // 距边缘多少像素算停靠
    private val leaveDelayMs = 600L // 鼠标离开后多久收起（避免误触）

    fun start() {
        if (alreadyStarted) return
        alreadyStarted = true
        println("[EdgeAutoHide] started strip=" + strip + " dockSlack=" + dockSlack)
        val t = Thread {
            while (running) {
                runCatching { tick() }
                Thread.sleep(120)
            }
        }
        t.isDaemon = true
        t.name = "yunx-edge-autohide"
        t.start()
    }

    fun stop() { running = false }

    /** 收起态查询：此刻窗口被故意摆在屏幕外，WindowSnap 据此跳过夹紧/吸附 */
    fun isHidden(): Boolean = hidden

    private fun tick() {
        if (!enabled() || !window.isVisible || window.isActive && false) return
        if (GraphicsEnvironment.getLocalGraphicsEnvironment().screenDevices.isEmpty()) return
        val bounds = window.bounds
        val screen = GraphicsEnvironment.getLocalGraphicsEnvironment().defaultScreenDevice.defaultConfiguration.bounds
        // 最大化时不处理
        if ((window as? java.awt.Frame)?.extendedState?.and(java.awt.Frame.MAXIMIZED_BOTH) == java.awt.Frame.MAXIMIZED_BOTH) {
            if (hidden) restore()
            return
        }
        val pointer = MouseInfo.getPointerInfo()?.location ?: return

        // 1) 停靠判定（仅在窗口完全可见时）
        if (!hidden) {
            val atLeft = bounds.x <= screen.x + dockSlack
            val atRight = bounds.x + bounds.width >= screen.x + screen.width - dockSlack
            val newEdge = when {
                atLeft -> Edge.LEFT
                atRight -> Edge.RIGHT
                else -> null
            }
            if (newEdge != docked) {
                docked = newEdge
                lastInsideAt = System.currentTimeMillis()
                log("docked=" + (newEdge?.name ?: "none"))
            }
            if (docked == null) return

            val inside = bounds.contains(pointer)
            if (inside) {
                lastInsideAt = System.currentTimeMillis()
                return
            }
            if (System.currentTimeMillis() - lastInsideAt < leaveDelayMs) return
            hide(docked!!)
            return
        }

        // 2) 收起态：鼠标靠近窄条就滑回
        val edge = docked ?: return
        val zone = when (edge) {
            Edge.LEFT -> java.awt.Rectangle(screen.x, screen.y, strip + 24, screen.height)
            Edge.RIGHT -> java.awt.Rectangle(screen.x + screen.width - strip - 24, screen.y, strip + 24, screen.height)
        }
        if (zone.contains(pointer)) restore()
    }

    private fun hide(edge: Edge) {
        val screen = GraphicsEnvironment.getLocalGraphicsEnvironment().defaultScreenDevice.defaultConfiguration.bounds
        // 锚点取屏幕边缘（而不是当前 x）：避免收起动画途中被再次触发时把中间位置记成锚点
        savedX = when (edge) {
            Edge.LEFT -> screen.x
            Edge.RIGHT -> screen.x + screen.width - window.width
        }
        val target = when (edge) {
            Edge.LEFT -> screen.x - window.width + strip
            Edge.RIGHT -> screen.x + screen.width - strip
        }
        slideTo(target)
        hidden = true
        log("hidden edge=" + edge.name + " x=" + target)
    }

    private fun restore() {
        slideTo(savedX)
        hidden = false
        lastInsideAt = System.currentTimeMillis()
        log("restored x=" + savedX)
    }

    /** 逐步移动，做出滑动感（120ms 轮询下每帧 18px，约 10 帧完成） */
    private fun slideTo(targetX: Int) {
        val startX = window.location.x
        val steps = (abs(targetX - startX) / 18).coerceIn(1, 14)
        for (i in 1..steps) {
            if (!running) break
            val x = startX + (targetX - startX) * i / steps
            runCatching { window.setLocation(x, window.location.y) }
            Thread.sleep(12)
        }
        runCatching { window.setLocation(targetX, window.location.y) }
    }

    private fun log(msg: String) {
        if (msg == lastLog) return
        lastLog = msg
        println("[EdgeAutoHide] " + msg)
    }
}
