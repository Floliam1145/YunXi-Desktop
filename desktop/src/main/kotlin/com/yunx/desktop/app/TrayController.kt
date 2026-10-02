/*
 * YunX Desktop - AGPL-3.0.
 * 系统托盘：桌面端常驻下载器的基本盘。
 *   · 关闭窗口时收进托盘（不再直接退出），托盘图标可双击唤回
 *   · 托盘右键菜单：显示主窗口 / 暂停全部下载 / 继续全部下载 / 退出
 *   · 下载完成用托盘气泡通知（点击气泡打开下载目录）
 * 只用 JDK 自带的 java.awt.SystemTray / TrayIcon，不引入任何第三方依赖。
 */
package com.yunx.desktop.app

import java.awt.AWTException
import java.awt.Image
import java.awt.MenuItem
import java.awt.PopupMenu
import java.awt.SystemTray
import java.awt.TrayIcon
import javax.imageio.ImageIO

class TrayController(
    /** 显示主窗口（托盘双击 / 菜单） */
    private val onShow: () -> Unit,
    /** 暂停全部下载 */
    private val onPauseAll: () -> Unit,
    /** 继续全部下载 */
    private val onResumeAll: () -> Unit,
    /** 真正退出程序 */
    private val onExit: () -> Unit,
) {
    private var trayIcon: TrayIcon? = null

    val supported: Boolean get() = SystemTray.isSupported()

    /** 安装托盘图标；系统不支持或已安装时静默跳过（不影响主流程）。 */
    fun install() {
        if (!supported || trayIcon != null) return
        val image = loadTrayImage() ?: return
        runCatching {
            val menu = PopupMenu().apply {
                add(menuItem("显示主窗口") { onShow() })
                addSeparator()
                add(menuItem("暂停全部下载") { onPauseAll() })
                add(menuItem("继续全部下载") { onResumeAll() })
                addSeparator()
                add(menuItem("退出 YunX") { onExit() })
            }
            val icon = TrayIcon(image, "YunX Desktop（云析）", menu).apply {
                isImageAutoSize = true
                addActionListener { onShow() }          // 双击 / 单击图标：唤回窗口
            }
            SystemTray.getSystemTray().add(icon)
            trayIcon = icon
            println("[Tray] 托盘图标已安装（关闭窗口将收进托盘）")
        }.onFailure { e ->
            // 托盘不可用时不影响应用，但留下痕迹便于排查
            println("[Tray] 托盘不可用，已降级为直接退出：" + e.message)
        }
    }

    /** 气泡通知（托盘不可用时静默忽略） */
    fun notify(title: String, body: String) {
        runCatching {
            val icon = trayIcon
            if (icon != null) {
                icon.displayMessage(title, body, TrayIcon.MessageType.INFO)
                println("[Tray] 通知: $title - $body")
            }
        }
    }

    fun dispose() {
        runCatching { trayIcon?.let { SystemTray.getSystemTray().remove(it) } }
        trayIcon = null
    }

    private fun menuItem(label: String, action: () -> Unit) =
        MenuItem(label).apply { addActionListener { action() } }

    private fun loadTrayImage(): Image? = runCatching {
        val stream = TrayController::class.java.getResourceAsStream("/yunx_icon.png") ?: return null
        stream.use { ImageIO.read(it) }
    }.getOrNull()
}
