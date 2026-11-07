/*
 * YunX Desktop - AGPL-3.0.
 * 项目内置矢量图标（Material 风格，24dp）：避免引入 36MB 的 material-icons-extended，
 * 同时比"文字圆圈"更清晰美观。
 */
package com.yunx.desktop.ui

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathFillType
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.unit.dp

private fun materialIcon(
    name: String,
    pathData: String,
    // 含内外两条子路径的图标（放大镜这类）必须用 EvenOdd，否则内圈被非零填充糊成实心
    fillType: PathFillType = PathFillType.NonZero,
): ImageVector =
    ImageVector.Builder(
        name = name,
        defaultWidth = 24.dp,
        defaultHeight = 24.dp,
        viewportWidth = 24f,
        viewportHeight = 24f,
    ).addPath(
        pathData = PathParser().parsePathString(pathData).toNodes(),
        fill = SolidColor(Color.White),
        pathFillType = fillType,
    ).build()

/** 描边式图标：放大镜这类「圆环 + 手柄」用描边比双轮廓填充更稳，不会出现缺口或糊成实心 */
private fun strokedIcon(name: String, pathData: String, width: Float = 2f): ImageVector =
    ImageVector.Builder(
        name = name,
        defaultWidth = 24.dp,
        defaultHeight = 24.dp,
        viewportWidth = 24f,
        viewportHeight = 24f,
    ).addPath(
        pathData = PathParser().parsePathString(pathData).toNodes(),
        stroke = SolidColor(Color.White),
        strokeLineWidth = width,
        strokeLineCap = StrokeCap.Round,
    ).build()

object YunxIcons {
    /** 搜索：放大镜（描边：半径 6.5 的圆环 + 45° 手柄） */
    val Search: ImageVector by lazy {
        strokedIcon(
            "YunxSearch",
            "M3.5 10a6.5 6.5 0 1 1 13 0 6.5 6.5 0 0 1-13 0z" +
                "M14.6 14.6L20 20",
        )
    }

    /** 返回：左箭头（覆盖页顶栏用） */
    val Back: ImageVector by lazy {
        materialIcon(
            "YunxBack",
            "M20 11H7.83l5.59-5.59L12 4l-8 8 8 8 1.41-1.41L7.83 13H20v-2z"
        )
    }

    /** 更多：竖三点 */
    val More: ImageVector by lazy {
        materialIcon(
            "YunxMore",
            "M12 8c1.1 0 2-.9 2-2s-.9-2-2-2-2 .9-2 2 .9 2 2 2zm0 2c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm0 6c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2z"
        )
    }

    /** 解析：链接（分享链接解析） */
    val Link: ImageVector by lazy {
        materialIcon(
            "YunxLink",
            "M3.9 12c0-1.71 1.39-3.1 3.1-3.1h4V7H7c-2.76 0-5 2.24-5 5s2.24 5 5 5h4v-1.9H7c-1.71 0-3.1-1.39-3.1-3.1z" +
                "M8 13h8v-2H8v2zm9-6h-4v1.9h4c1.71 0 3.1 1.39 3.1 3.1s-1.39 3.1-3.1 3.1h-4V17h4c2.76 0 5-2.24 5-5s-2.24-5-5-5z"
        )
    }

    /** 下载：向下箭头入托盘 */
    val Download: ImageVector by lazy {
        materialIcon(
            "YunxDownload",
            "M19 9h-4V3H9v6H5l7 7 7-7zM5 18v2h14v-2H5z"
        )
    }

    /** 云盘：云朵 */
    val Cloud: ImageVector by lazy {
        materialIcon(
            "YunxCloud",
            "M19.35 10.04C18.67 6.59 15.64 4 12 4 9.11 4 6.6 5.64 5.35 8.04 2.34 8.36 0 10.91 0 14c0 3.31 2.69 6 6 6h13" +
                "c2.76 0 5-2.24 5-5 0-2.64-2.05-4.78-4.65-4.96z"
        )
    }

    /** 账号：用户 */
    val Account: ImageVector by lazy {
        materialIcon(
            "YunxAccount",
            "M12 12c2.21 0 4-1.79 4-4s-1.79-4-4-4-4 1.79-4 4 1.79 4 4 4zm0 2c-2.67 0-8 1.34-8 4v2h16v-2c0-2.66-5.33-4-8-4z"
        )
    }

    /** 设置：齿轮 */
    val Settings: ImageVector by lazy {
        materialIcon(
            "YunxSettings",
            "M19.14 12.94c.04-.3.06-.61.06-.94 0-.32-.02-.64-.07-.94l2.03-1.58c.18-.14.23-.41.12-.61l-1.92-3.32" +
                "c-.12-.22-.37-.29-.59-.22l-2.39.96c-.5-.38-1.03-.7-1.62-.94l-.36-2.54c-.04-.24-.24-.41-.48-.41h-3.84" +
                "c-.24 0-.43.17-.47.41l-.36 2.54c-.59.24-1.13.57-1.62.94l-2.39-.96c-.22-.08-.47 0-.59.22L2.74 8.87" +
                "c-.12.21-.08.47.12.61l2.03 1.58c-.05.3-.09.63-.09.94s.02.64.07.94l-2.03 1.58c-.18.14-.23.41-.12.61" +
                "l1.92 3.32c.12.22.37.29.59.22l2.39-.96c.5.38 1.03.7 1.62.94l.36 2.54c.05.24.24.41.48.41h3.84" +
                "c.24 0 .44-.17.47-.41l.36-2.54c.59-.24 1.13-.56 1.62-.94l2.39.96c.22.08.47 0 .59-.22l1.92-3.32" +
                "c.12-.22.07-.47-.12-.61l-2.01-1.58zM12 15.6c-1.98 0-3.6-1.62-3.6-3.6s1.62-3.6 3.6-3.6 3.6 1.62 3.6 3.6" +
                "-1.62 3.6-3.6 3.6z"
        )
    }

    /** 关于：信息 */
    val About: ImageVector by lazy {
        materialIcon(
            "YunxAbout",
            "M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 15h-2v-6h2v6zm0-8h-2V7h2v2z"
        )
    }

    /** 最小化：底部一条横杠（自绘标题栏用） */
    val Minimize: ImageVector by lazy {
        materialIcon("YunxMinimize", "M6 19h12v2H6z")
    }

    /** 最大化：空心方框（自绘标题栏用） */
    val Maximize: ImageVector by lazy {
        materialIcon("YunxMaximize", "M3 3h18v18H3V3zm2 2v14h14V5H5z")
    }

    /** 还原：两个错位的空心方框（最大化时替换 Maximize） */
    val Restore: ImageVector by lazy {
        materialIcon("YunxRestore", "M7 3h14v14h-2V5H7V3zM3 7h14v14H3V7zm2 2v10h10V9H5z")
    }

    /** 关闭：叉（悬停变红） */
    val Close: ImageVector by lazy {
        materialIcon(
            "YunxClose",
            "M19 6.41L17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z"
        )
    }
}
