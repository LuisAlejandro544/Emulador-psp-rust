package com.novaportable.app

import android.content.Intent
import android.content.pm.ActivityInfo
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CollectionsBookmark
import androidx.compose.material.icons.filled.Gamepad
import androidx.compose.material.icons.filled.Memory
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationRail
import androidx.compose.material3.NavigationRailItem
import androidx.compose.material3.NavigationRailItemDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import com.novaportable.app.ui.AppScreen
import com.novaportable.app.ui.EmulatorViewModel
import com.novaportable.app.ui.components.AboutCorePopup
import com.novaportable.app.ui.components.GameDetailPopup
import com.novaportable.app.ui.screens.EmulatorScreen
import com.novaportable.app.ui.screens.LibraryScreen
import com.novaportable.app.ui.screens.RustCoreScreen
import com.novaportable.app.ui.screens.SettingsScreen
import com.novaportable.app.ui.theme.ConsoleColors
import com.novaportable.app.ui.theme.NovaPortableTheme

/**
 * Actividad principal de NovaPortable.
 * Fuerza orientación horizontal (landscape), administra permisos persistentes SAF
 * para carpetas de juegos y coordina la navegación lateral entre las 4 pantallas.
 */
class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        WindowCompat.setDecorFitsSystemWindows(window, false)
        WindowInsetsControllerCompat(window, window.decorView).apply {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsetsCompat.Type.systemBars())
        }

        setContent {
            NovaPortableTheme {
                val vm: EmulatorViewModel = viewModel()
                val state by vm.uiState.collectAsStateWithLifecycle()

                val folderPickerLauncher = rememberLauncherForActivityResult(
                    contract = ActivityResultContracts.OpenDocumentTree()
                ) { uri: Uri? ->
                    if (uri != null) {
                        val flags = Intent.FLAG_GRANT_READ_URI_PERMISSION
                        runCatching { contentResolver.takePersistableUriPermission(uri, flags) }
                        vm.onFolderPicked(uri)
                    }
                }

                NovaPortableScaffold(
                    activeScreen = state.activeScreen,
                    onNavigate = vm::navigateTo
                ) {
                    when (state.activeScreen) {
                        AppScreen.LIBRARY -> LibraryScreen(
                            state = state,
                            onPickFolder = { folderPickerLauncher.launch(null) },
                            onRescan = vm::rescanCurrentFolder,
                            onSearchChange = vm::updateSearchQuery,
                            onSelectGame = vm::openGamePopup
                        )

                        AppScreen.EMULATOR -> EmulatorScreen(
                            state = state,
                            onSurfaceAttached = vm::onSurfaceAttached,
                            onSurfaceResized = vm::onSurfaceResized,
                            onSurfaceDetached = vm::onSurfaceDetached,
                            onInputStateChange = vm::sendInputState,
                            onRunRustTest = vm::runCpuDiagnostic,
                            onStopGame = vm::stopGame,
                            onGoLibrary = { vm.navigateTo(AppScreen.LIBRARY) }
                        )

                        AppScreen.RUST_CORE -> RustCoreScreen(
                            state = state,
                            onRunDiagnostic = vm::runCpuDiagnostic,
                            onRunBenchmark = { vm.runCpuBenchmark(250_000) }
                        )

                        AppScreen.SETTINGS -> SettingsScreen(
                            state = state,
                            onBackendChange = vm::updateBackend,
                            onScaleChange = vm::updateResolutionScale,
                            onFrameSkipChange = vm::updateFrameSkip,
                            onToggleControls = vm::toggleControlsOverlay,
                            onToggleTelemetry = vm::toggleTelemetryOverlay,
                            onPickFolder = { folderPickerLauncher.launch(null) },
                            onOpenAbout = { vm.setAboutPopup(true) }
                        )
                    }
                }

                // Popups modales contextuales
                state.inspectedPopupGame?.let { game ->
                    GameDetailPopup(
                        game = game,
                        onDismiss = vm::dismissGamePopup,
                        onPlay = vm::launchGame
                    )
                }

                if (state.showAboutPopup) {
                    AboutCorePopup(
                        coreInfo = state.coreInfo,
                        onDismiss = { vm.setAboutPopup(false) }
                    )
                }
            }
        }
    }
}

@Composable
private fun NovaPortableScaffold(
    activeScreen: AppScreen,
    onNavigate: (AppScreen) -> Unit,
    content: @Composable () -> Unit
) {
    Row(
        modifier = Modifier
            .fillMaxSize()
            .background(ConsoleColors.ChassisDeep)
            .windowInsetsPadding(WindowInsets.safeDrawing)
    ) {
        Surface(
            modifier = Modifier
                .width(96.dp)
                .fillMaxHeight(),
            color = ConsoleColors.ChassisPanel,
            border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
        ) {
            NavigationRail(
                containerColor = ConsoleColors.ChassisPanel,
                modifier = Modifier.fillMaxHeight()
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxHeight()
                        .verticalScroll(rememberScrollState())
                        .padding(vertical = 12.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.SpaceBetween
                ) {
                    Surface(
                        shape = RoundedCornerShape(10.dp),
                        color = ConsoleColors.AccentAmber.copy(alpha = 0.16f),
                        border = BorderStroke(1.dp, ConsoleColors.AccentAmber)
                    ) {
                        Text(
                            text = "NOVA",
                            color = ConsoleColors.AccentAmber,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.ExtraBold,
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                        )
                    }

                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        NavItem(
                            selected = activeScreen == AppScreen.LIBRARY,
                            onClick = { onNavigate(AppScreen.LIBRARY) },
                            icon = { Icon(Icons.Default.CollectionsBookmark, contentDescription = null) },
                            label = "Juegos"
                        )
                        NavItem(
                            selected = activeScreen == AppScreen.EMULATOR,
                            onClick = { onNavigate(AppScreen.EMULATOR) },
                            icon = { Icon(Icons.Default.Gamepad, contentDescription = null) },
                            label = "Emulador"
                        )
                        NavItem(
                            selected = activeScreen == AppScreen.RUST_CORE,
                            onClick = { onNavigate(AppScreen.RUST_CORE) },
                            icon = { Icon(Icons.Default.Memory, contentDescription = null) },
                            label = "Rust"
                        )
                        NavItem(
                            selected = activeScreen == AppScreen.SETTINGS,
                            onClick = { onNavigate(AppScreen.SETTINGS) },
                            icon = { Icon(Icons.Default.Settings, contentDescription = null) },
                            label = "Ajustes"
                        )
                    }

                    Spacer(modifier = Modifier.height(4.dp))
                }
            }
        }

        Box(
            modifier = Modifier
                .weight(1f)
                .fillMaxHeight()
        ) {
            content()
        }
    }
}

@Composable
private fun NavItem(
    selected: Boolean,
    onClick: () -> Unit,
    icon: @Composable () -> Unit,
    label: String
) {
    NavigationRailItem(
        selected = selected,
        onClick = onClick,
        icon = icon,
        label = { Text(label, fontSize = 11.sp, fontWeight = FontWeight.SemiBold) },
        colors = NavigationRailItemDefaults.colors(
            selectedIconColor = ConsoleColors.ChassisDeep,
            selectedTextColor = ConsoleColors.AccentAmber,
            indicatorColor = ConsoleColors.AccentAmber,
            unselectedIconColor = ConsoleColors.TextSecondary,
            unselectedTextColor = ConsoleColors.TextSecondary
        )
    )
}
