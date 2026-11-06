/*
 * YunX Desktop - AGPL-3.0.
 * M3 Expressive 令牌与共享列表原语：行高/圆角集中在这里，避免各页面各写一个数字。
 */
package com.yunx.desktop.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.foundation.shape.RoundedCornerShape

/** M3E 尺寸令牌：列表行高 56dp、卡片圆角 28dp（手机版同一套） */
object YunxTokens {
    val ListRowMinHeight: Dp = 56.dp
    val CardCornerRadius: Dp = 28.dp
    val CardShape: Shape = RoundedCornerShape(28.dp)
    val CardPadding: Dp = 14.dp
    val SectionSpacing: Dp = 12.dp
}

/**
 * 分组小标题（下载页「进行中/已完成」、解析页「最近解析」共用）。
 * trailing 放右对齐的动作（清空、计数等），不传则只显示标题。
 */
@Composable
fun SectionHeader(title: String, modifier: Modifier = Modifier, trailing: (@Composable () -> Unit)? = null) {
    Row(
        modifier.fillMaxWidth().padding(vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(
            title,
            style = MaterialTheme.typography.titleSmall,
            fontWeight = FontWeight.SemiBold,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (trailing != null) {
            androidx.compose.foundation.layout.Spacer(Modifier.weight(1f))
            trailing()
        }
    }
}
