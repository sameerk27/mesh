package org.mesh.android.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp

/** Colours from the "Mesh App Mockups" canvas. */
object Mesh {
    val Ground = Color(0xFFF6F7F5)
    val Surface = Color(0xFFFFFFFF)
    val Ink = Color(0xFF111418)
    val Ink2 = Color(0xFF33393F)
    val Muted = Color(0xFF4A5057)
    val Muted2 = Color(0xFF5B6168)
    val Line = Color(0xFFE2E5E1)
    val LineSoft = Color(0xFFEEF0ED)
    val Field = Color(0xFFD3D8D2)
    val Outline = Color(0xFFC9CFC8)
    val Segment = Color(0xFFE7EAE6)

    val Teal = Color(0xFF0F6E63)
    val TealDark = Color(0xFF0A4F47)
    val TealTint = Color(0xFFE3EFEC)
    val OnTealSoft = Color(0xFFD4EAE5)

    val AmberBg = Color(0xFFFBEEDD)
    val AmberInk = Color(0xFF7A3E06)
    val AmberBadge = Color(0xFFF3D9B8)
    val Red = Color(0xFFA12828)
    val RedLine = Color(0xFFE7B9B9)

    val QueuedBg = Color(0xFFE6EBE9)
    val QueuedBorder = Color(0xFF8A9A95)
    val OfflineBar = Color(0xFF33393F)

    val ScanBg = Color(0xFF0E1113)
    val ScanAccent = Color(0xFF7FD1C4)

    /** Avatar (background, letter) pairs; picked by contact ID. */
    val Avatars = listOf(
        Color(0xFFD9ECE7) to Color(0xFF0A4F47),
        Color(0xFFF3E3CF) to Color(0xFF7A3E06),
        Color(0xFFE4E2F2) to Color(0xFF3D3478),
        Color(0xFFDCE7F5) to Color(0xFF1D4374),
        Color(0xFFF2DDE3) to Color(0xFF7A1F3A),
        Color(0xFFE5E8E3) to Color(0xFF33393F),
    )

    // The canvas uses Space Grotesk for display and Inter for body text.
    // Until those font files are bundled (res/font), both fall back to the
    // system sans-serif with the same sizes and weights.
    val Display: FontFamily = FontFamily.SansSerif
    val Body: FontFamily = FontFamily.SansSerif
    val Mono: FontFamily = FontFamily.Monospace
}

private val colors = lightColorScheme(
    primary = Mesh.Teal,
    onPrimary = Color.White,
    primaryContainer = Mesh.TealTint,
    onPrimaryContainer = Mesh.TealDark,
    secondary = Mesh.TealDark,
    background = Mesh.Ground,
    onBackground = Mesh.Ink,
    surface = Mesh.Surface,
    onSurface = Mesh.Ink,
    surfaceVariant = Mesh.Segment,
    onSurfaceVariant = Mesh.Muted,
    surfaceContainer = Mesh.Surface,
    surfaceContainerHigh = Mesh.Surface,
    outline = Mesh.Outline,
    outlineVariant = Mesh.Line,
    error = Mesh.Red,
)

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
fun MeshTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = colors, typography = typography, content = content)
}
