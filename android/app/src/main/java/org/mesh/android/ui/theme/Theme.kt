package org.mesh.android.ui.theme

import androidx.compose.material3.ColorScheme
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp

/**
 * Colours from the "Mesh App Mockups" canvas, and their dark counterparts.
 * Read while composing or drawing, they follow [dark] by themselves.
 */
object Mesh {
    /** Set by [MeshTheme]. */
    var dark by mutableStateOf(false)
        internal set

    private fun pick(light: Long, night: Long) = Color(if (dark) night else light)

    val Ground get() = pick(0xFFF6F7F5, 0xFF101413)
    val Surface get() = pick(0xFFFFFFFF, 0xFF1A1F1E)
    /** Dialogs and menus. In the dark a shadow says nothing: what floats is lighter. */
    val Raised get() = pick(0xFFFFFFFF, 0xFF232A28)
    val Ink get() = pick(0xFF111418, 0xFFECEFED)
    val Ink2 get() = pick(0xFF33393F, 0xFFCDD3D0)
    val Muted get() = pick(0xFF4A5057, 0xFFA9B1AE)
    val Muted2 get() = pick(0xFF5B6168, 0xFF98A19D)
    val Line get() = pick(0xFFE2E5E1, 0xFF2B3230)
    val LineSoft get() = pick(0xFFEEF0ED, 0xFF232927)
    val Field get() = pick(0xFFD3D8D2, 0xFF3A4340)
    val Outline get() = pick(0xFFC9CFC8, 0xFF4A5451)
    val Segment get() = pick(0xFFE7EAE6, 0xFF262D2B)

    /** Under white: our bubbles, buttons, switches. */
    val Teal get() = pick(0xFF0F6E63, 0xFF14796D)
    /** Teal text and icons on the other colours. */
    val TealDark get() = pick(0xFF0A4F47, 0xFF8FD6CA)
    val TealTint get() = pick(0xFFE3EFEC, 0xFF17332F)
    val OnTealSoft get() = pick(0xFFD4EAE5, 0xFFE6F4F1)

    val AmberBg get() = pick(0xFFFBEEDD, 0xFF3A2A14)
    val AmberInk get() = pick(0xFF7A3E06, 0xFFF0C38E)
    val AmberBadge get() = pick(0xFFF3D9B8, 0xFF4C3718)
    val Red get() = pick(0xFFA12828, 0xFFF28B82)
    val RedLine get() = pick(0xFFE7B9B9, 0xFF6B3A3A)

    val QueuedBg get() = pick(0xFFE6EBE9, 0xFF24302D)
    val QueuedBorder get() = pick(0xFF8A9A95, 0xFF6F807A)
    val OfflineBar get() = pick(0xFF33393F, 0xFF2E3538)

    // The scanner is dark anyway, and QR codes are dark on white: cameras need that.
    val ScanBg = Color(0xFF0E1113)
    val ScanAccent = Color(0xFF7FD1C4)
    val QrInk = Color(0xFF111418)

    private val lightAvatars = listOf(
        Color(0xFFD9ECE7) to Color(0xFF0A4F47),
        Color(0xFFF3E3CF) to Color(0xFF7A3E06),
        Color(0xFFE4E2F2) to Color(0xFF3D3478),
        Color(0xFFDCE7F5) to Color(0xFF1D4374),
        Color(0xFFF2DDE3) to Color(0xFF7A1F3A),
        Color(0xFFE5E8E3) to Color(0xFF33393F),
    )
    private val darkAvatars = listOf(
        Color(0xFF1F3D38) to Color(0xFF9BDACF),
        Color(0xFF43321C) to Color(0xFFF0C38E),
        Color(0xFF2F2B4D) to Color(0xFFC5BEF2),
        Color(0xFF1E3350) to Color(0xFFA9C8F0),
        Color(0xFF47232F) to Color(0xFFF0B3C5),
        Color(0xFF333A37) to Color(0xFFD5DBD8),
    )
    /** Avatar (background, letter) pairs; picked by contact ID. */
    val Avatars get() = if (dark) darkAvatars else lightAvatars

    // The canvas uses Space Grotesk for display and Inter for body text.
    // Until those font files are bundled (res/font), both fall back to the
    // system sans-serif with the same sizes and weights.
    val Display: FontFamily = FontFamily.SansSerif
    val Body: FontFamily = FontFamily.SansSerif
    val Mono: FontFamily = FontFamily.Monospace
}

private fun colors(): ColorScheme {
    val base = if (Mesh.dark) darkColorScheme() else lightColorScheme()
    return base.copy(
        // Text buttons and cursors use it: in the dark that takes the light teal.
        primary = if (Mesh.dark) Mesh.TealDark else Mesh.Teal,
        onPrimary = if (Mesh.dark) Color(0xFF06332D) else Color.White,
        primaryContainer = Mesh.TealTint,
        onPrimaryContainer = Mesh.TealDark,
        secondary = Mesh.TealDark,
        background = Mesh.Ground,
        onBackground = Mesh.Ink,
        surface = Mesh.Surface,
        onSurface = Mesh.Ink,
        surfaceVariant = Mesh.Segment,
        onSurfaceVariant = Mesh.Muted,
        surfaceContainer = Mesh.Raised,
        surfaceContainerHigh = Mesh.Raised,
        outline = Mesh.Outline,
        outlineVariant = Mesh.Line,
        error = Mesh.Red,
    )
}

private val typography = Typography(
    headlineLarge = TextStyle(fontFamily = Mesh.Display, fontWeight = FontWeight.Bold, fontSize = 34.sp, lineHeight = 37.sp, letterSpacing = (-0.02).em),
    headlineMedium = TextStyle(fontFamily = Mesh.Display, fontWeight = FontWeight.Bold, fontSize = 28.sp, letterSpacing = (-0.02).em),
    headlineSmall = TextStyle(fontFamily = Mesh.Display, fontWeight = FontWeight.SemiBold, fontSize = 22.sp),
    titleLarge = TextStyle(fontFamily = Mesh.Display, fontWeight = FontWeight.SemiBold, fontSize = 20.sp),
    titleMedium = TextStyle(fontFamily = Mesh.Body, fontWeight = FontWeight.SemiBold, fontSize = 16.sp),
    bodyLarge = TextStyle(fontFamily = Mesh.Body, fontSize = 16.sp, lineHeight = 24.sp),
    bodyMedium = TextStyle(fontFamily = Mesh.Body, fontSize = 15.sp, lineHeight = 21.sp),
    bodySmall = TextStyle(fontFamily = Mesh.Body, fontSize = 13.sp, lineHeight = 19.sp),
    labelLarge = TextStyle(fontFamily = Mesh.Body, fontWeight = FontWeight.SemiBold, fontSize = 16.sp),
    labelMedium = TextStyle(fontFamily = Mesh.Body, fontWeight = FontWeight.SemiBold, fontSize = 13.sp),
    labelSmall = TextStyle(fontFamily = Mesh.Body, fontSize = 11.sp),
)

@Composable
fun MeshTheme(dark: Boolean, content: @Composable () -> Unit) {
    // Before anything below reads a colour.
    Mesh.dark = dark
    MaterialTheme(colorScheme = remember(dark) { colors() }, typography = typography) {
        // Text without a colour of its own takes this one, which is black outside a Surface.
        CompositionLocalProvider(LocalContentColor provides Mesh.Ink, content = content)
    }
}
