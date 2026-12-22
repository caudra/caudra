package ai.caudra.android

import android.view.Window
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.unit.dp
import androidx.core.view.WindowCompat

private val daylight = lightColorScheme(
    primary = Color(0xFF6142CE), onPrimary = Color.White,
    primaryContainer = Color(0xFFE9E2FF), onPrimaryContainer = Color(0xFF372177),
    secondaryContainer = Color(0xFFE9E4FC), onSecondaryContainer = Color(0xFF3B277C),
    tertiaryContainer = Color(0xFFFFE6CC), onTertiaryContainer = Color(0xFF733809),
    background = Color(0xFFFAF9FF), surface = Color(0xFFFAF9FF),
    surfaceContainerLowest = Color.White, surfaceContainer = Color(0xFFF0EEF7),
    surfaceContainerHigh = Color(0xFFEAE8F1), onSurface = Color(0xFF1E1C28),
    onSurfaceVariant = Color(0xFF5C5969), outlineVariant = Color(0xFFDCD8E6),
)
private val night = darkColorScheme(
    primary = Color(0xFFC9B9FF), onPrimary = Color(0xFF32147F),
    primaryContainer = Color(0xFF43327B), onPrimaryContainer = Color(0xFFEDE5FF),
    secondaryContainer = Color(0xFF403560), onSecondaryContainer = Color(0xFFEDE5FF),
    tertiaryContainer = Color(0xFF53351F), onTertiaryContainer = Color(0xFFFFD8B1),
    background = Color(0xFF131219), surface = Color(0xFF131219),
    surfaceContainerLowest = Color(0xFF1B1A22), surfaceContainer = Color(0xFF24222D),
    surfaceContainerHigh = Color(0xFF302D3A), onSurface = Color(0xFFF1EFF8),
    onSurfaceVariant = Color(0xFFC6C2D3), outlineVariant = Color(0xFF45434F),
)

@Composable
internal fun AppTheme(window: Window, content: @Composable () -> Unit) {
    val dark = when (LocalPhone.current.theme) {
        ThemeChoice.System -> isSystemInDarkTheme()
        ThemeChoice.Light -> false
        ThemeChoice.Dark -> true
    }
    LaunchedEffect(window, dark) {
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = !dark
            isAppearanceLightNavigationBars = !dark
        }
    }
    CaudraTheme(dark, content)
}

@Composable
fun CaudraTheme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (dark) night else daylight, content = content)
}

@Composable
internal fun RowScope.ActionLabel(icon: ImageVector, label: String, color: Color = LocalContentColor.current) {
    Icon(icon, null, Modifier.size(18.dp), tint = color)
    Text(label, Modifier.padding(start = 6.dp), color = color)
}
