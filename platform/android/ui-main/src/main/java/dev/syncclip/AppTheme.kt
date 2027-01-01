package dev.syncclip

import android.content.Context
import android.content.res.Configuration
import androidx.core.content.edit
import androidx.core.graphics.drawable.toDrawable
import android.os.Build
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.enableEdgeToEdge
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.dp
import androidx.core.view.WindowInsetsControllerCompat
import dev.syncclip.uimain.R.string as S
import java.util.Locale
import kotlin.math.roundToInt
import top.yukonga.miuix.kmp.basic.*
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.extended.Ok
import top.yukonga.miuix.kmp.preference.*
import top.yukonga.miuix.kmp.theme.*

private val seeds = listOf(0xff006b5b, 0xff3482ff, 0xff5b6cf9, 0xffd97706, 0xff525b6a).map { Color(it) }
private val seedNames = listOf(S.teal, S.blue, S.indigo, S.amber, S.graphite)
private val modes = listOf(S.system, S.light, S.dark, S.oled)
private val languages = listOf(S.system, S.chinese, S.english)

private fun Context.appearance() = getSharedPreferences("appearance", Context.MODE_PRIVATE)

internal class ThemeStore(private val activity: ComponentActivity) {
    private val prefs = activity.appearance()
    var mode by mutableIntStateOf(prefs.getInt("themeMode", 0).coerceIn(modes.indices))
        private set
    var dynamic by mutableStateOf(Build.VERSION.SDK_INT >= 31 && prefs.getBoolean("dynamicColor", true))
        private set
    var accent by mutableIntStateOf(prefs.getInt("accentSeed", 1).coerceIn(seeds.indices))
        private set
    val language = prefs.getInt("language", 0).coerceIn(languages.indices)
    var zoom by mutableIntStateOf(activity.getSharedPreferences("history", 0).getInt("zoom", 100).coerceIn(50, 200))
        private set

    fun mode(index: Int) { mode = index; prefs.edit { putInt("themeMode", index) } }
    fun dynamic(enabled: Boolean) { dynamic = enabled; prefs.edit { putBoolean("dynamicColor", enabled) } }
    fun accent(index: Int) { accent = index; prefs.edit { putInt("accentSeed", index) } }
    fun zoom(value: Float) { zoom = (value / 10).roundToInt() * 10 }
    fun saveZoom() { activity.getSharedPreferences("history", 0).edit { putInt("zoom", zoom) } }
    fun language(index: Int) {
        if (index == language) return
        prefs.edit { putInt("language", index) }
        activity.recreate()
    }

    @Composable fun summary() = s(modes[mode]) + " · " + s(if (dynamic) S.dynamic else seedNames[accent]) + " · $zoom%"
}

internal fun Context.localized(): Context {
    val language = when (appearance().getInt("language", 0)) {
        1 -> Locale.SIMPLIFIED_CHINESE
        2 -> Locale.ENGLISH
        else -> return this
    }
    return createConfigurationContext(Configuration(resources.configuration).apply { setLocale(language) })
}

internal fun ComponentActivity.prepareWindow(transparent: Boolean = false) {
    window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
    if (!transparent && appearance().getInt("themeMode", 0) >= 2)
        window.setBackgroundDrawable(android.graphics.Color.BLACK.toDrawable())
    enableEdgeToEdge()
}

@Composable internal fun ComponentActivity.AppTheme(theme: ThemeStore, content: @Composable () -> Unit) {
    val dark = if (theme.mode == 0) isSystemInDarkTheme() else theme.mode >= 2
    val view = LocalView.current
    SideEffect {
        WindowInsetsControllerCompat(window, view).apply {
            isAppearanceLightStatusBars = !dark
            isAppearanceLightNavigationBars = !dark
        }
    }
    val controller = remember(dark, theme.dynamic, theme.accent) {
        ThemeController(colorSchemeMode = ColorSchemeMode.MonetSystem,
            keyColor = if (theme.dynamic) null else seeds[theme.accent], isDark = dark)
    }
    val base = controller.currentColors()
    val colors = if (theme.mode == 3) base.copy(
        surface = Color.Black, background = Color.Black, surfaceContainer = Color(0xff141416),
        surfaceContainerHigh = Color(0xff1e1e22), surfaceContainerHighest = Color(0xff28282e),
        dividerLine = Color(0xff222226)
    ) else base
    val styles = MiuixTheme.textStyles
    val numbers = remember(styles) {
        styles.copy(main = styles.main.copy(fontFeatureSettings = "tnum"),
            body1 = styles.body1.copy(fontFeatureSettings = "tnum"),
            body2 = styles.body2.copy(fontFeatureSettings = "tnum"),
            footnote1 = styles.footnote1.copy(fontFeatureSettings = "tnum"),
            footnote2 = styles.footnote2.copy(fontFeatureSettings = "tnum"),
            subtitle = styles.subtitle.copy(fontFeatureSettings = "tnum"),
            button = styles.button.copy(fontFeatureSettings = "tnum"))
    }
    MiuixTheme(colors = colors, textStyles = numbers, content = content)
}

@Composable internal fun Appearance(store: ThemeStore) {
    Form {
        Group(S.theme) {
            Choice(S.theme, modes.map { s(it) }, store.mode, store::mode)
            if (Build.VERSION.SDK_INT >= 31) Toggle(S.dynamic, store.dynamic, change = store::dynamic)
            AnimatedVisibility(!store.dynamic) {
                Column {
                    SmallTitle(s(S.accent))
                    Row(Modifier.fillMaxWidth().padding(bottom = 16.dp), horizontalArrangement = Arrangement.SpaceEvenly) {
                        seeds.forEachIndexed { i, color ->
                            IconButton({ store.accent(i) }, backgroundColor = color, cornerRadius = 24.dp) {
                                Icon(MiuixIcons.Ok, s(seedNames[i]), tint = if (i == store.accent) Color.White else Color.Transparent)
                            }
                        }
                    }
                }
            }
        }
        Card(Modifier.fillMaxWidth()) {
            SliderPreference(store.zoom.toFloat(), store::zoom, title = s(S.zoom), valueText = "${store.zoom}%",
                valueRange = 50f..200f, steps = 14, onValueChangeFinished = store::saveZoom)
            Choice(S.language, languages.map { s(it) }, store.language, store::language)
        }
    }
}
