package com.novaportable.app.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

/**
 * Paleta cromática estilo consola portátil de alto contraste (titanio oscuro, ámbar y cian)
 * diseñada para ofrecer profundidad visual y legibilidad en formato horizontal.
 */
object ConsoleColors {
    val ChassisDeep = Color(0xFF0A0F17)
    val ChassisPanel = Color(0xFF121A26)
    val ChassisCard = Color(0xFF192434)
    val ChassisBorder = Color(0xFF2B3B52)
    val AccentAmber = Color(0xFFF59E0B)
    val AccentCyan = Color(0xFF22D3EE)
    val AccentEmerald = Color(0xFF10B981)
    val AccentRose = Color(0xFFF43F5E)
    val TextPrimary = Color(0xFFF1F5F9)
    val TextSecondary = Color(0xFF94A3B8)
}

private val NovaColorScheme = darkColorScheme(
    primary = ConsoleColors.AccentAmber,
    onPrimary = Color(0xFF0A0F17),
    secondary = ConsoleColors.AccentCyan,
    onSecondary = Color(0xFF0A0F17),
    background = ConsoleColors.ChassisDeep,
    onBackground = ConsoleColors.TextPrimary,
    surface = ConsoleColors.ChassisPanel,
    onSurface = ConsoleColors.TextPrimary,
    surfaceVariant = ConsoleColors.ChassisCard,
    onSurfaceVariant = ConsoleColors.TextSecondary,
    outline = ConsoleColors.ChassisBorder,
    error = ConsoleColors.AccentRose
)

@Composable
fun NovaPortableTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = NovaColorScheme,
        content = content
    )
}
