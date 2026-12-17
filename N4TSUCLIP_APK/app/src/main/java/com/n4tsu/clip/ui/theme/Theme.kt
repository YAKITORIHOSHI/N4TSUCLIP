package com.n4tsu.clip.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import com.n4tsu.clip.R

private val palette = darkColorScheme(
    primary = Color(0xFFC3BBFF),
    onPrimary = Color(0xFF241B55),
    primaryContainer = Color(0xFF3F4275),
    onPrimaryContainer = Color(0xFFF4F1FF),
    secondary = Color(0xFFB4A8F5),
    tertiary = Color(0xFF60E2B2),
    background = Color(0xFF1A1E39),
    onBackground = Color(0xFFF6F3FF),
    surface = Color(0xFF1E2242),
    onSurface = Color(0xFFF6F3FF),
    surfaceVariant = Color(0xFF292E52),
    onSurfaceVariant = Color(0xFFC3C6E1),
    outline = Color(0xFF8E94B7),
    outlineVariant = Color(0xFF434970),
)

private val montserrat = FontFamily(
    Font(R.font.montserrat_regular),
    Font(R.font.montserrat_bold, FontWeight.Bold),
)

private val type = Typography().run {
    Typography(
        displayLarge = displayLarge.copy(fontFamily = montserrat),
        displayMedium = displayMedium.copy(fontFamily = montserrat),
        displaySmall = displaySmall.copy(fontFamily = montserrat),
        headlineLarge = headlineLarge.copy(fontFamily = montserrat, fontWeight = FontWeight.Bold),
        headlineMedium = headlineMedium.copy(fontFamily = montserrat, fontWeight = FontWeight.Bold),
        headlineSmall = headlineSmall.copy(fontFamily = montserrat, fontWeight = FontWeight.Bold),
        titleLarge = titleLarge.copy(fontFamily = montserrat, fontWeight = FontWeight.Bold),
        titleMedium = titleMedium.copy(fontFamily = montserrat, fontWeight = FontWeight.Bold),
        titleSmall = titleSmall.copy(fontFamily = montserrat, fontWeight = FontWeight.Bold),
        bodyLarge = bodyLarge.copy(fontFamily = montserrat),
        bodyMedium = bodyMedium.copy(fontFamily = montserrat),
        bodySmall = bodySmall.copy(fontFamily = montserrat),
        labelLarge = labelLarge.copy(fontFamily = montserrat, fontWeight = FontWeight.Bold),
        labelMedium = labelMedium.copy(fontFamily = montserrat, fontWeight = FontWeight.Bold),
        labelSmall = labelSmall.copy(fontFamily = montserrat, fontWeight = FontWeight.Bold),
    )
}

@Composable
fun N4TSUCLIPTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = palette, typography = type, content = content)
}
