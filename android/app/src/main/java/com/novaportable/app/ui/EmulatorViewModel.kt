package com.novaportable.app.ui

import android.app.Application
import android.net.Uri
import android.view.Surface
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.novaportable.app.data.GameLibraryRepository
import com.novaportable.app.model.CoreInfo
import com.novaportable.app.model.CpuDiagnosticReport
import com.novaportable.app.model.EmulatorSettings
import com.novaportable.app.model.GameItem
import com.novaportable.app.model.GraphicsBackend
import com.novaportable.app.model.LoadedElfReport
import com.novaportable.app.model.VideoStatus
import com.novaportable.app.nativebridge.RustCoreBridge
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/**
 * Rutas de navegación entre pantallas independientes en diseño horizontal.
 */
enum class AppScreen {
    LIBRARY,
    EMULATOR,
    RUST_CORE,
    SETTINGS
}

data class ScanProgress(
    val isScanning: Boolean = false,
    val scanned: Int = 0,
    val total: Int = 0,
    val currentFileName: String = ""
)

data class EmulatorUiState(
    val activeScreen: AppScreen = AppScreen.LIBRARY,
    val selectedFolderUri: String? = null,
    val games: List<GameItem> = emptyList(),
    val searchQuery: String = "",
    val scanProgress: ScanProgress = ScanProgress(),
    val scanError: String? = null,
    val inspectedPopupGame: GameItem? = null,
    val runningGame: GameItem? = null,
    val loadedElfReport: LoadedElfReport? = null,
    val videoStatus: VideoStatus = VideoStatus(),
    val coreInfo: CoreInfo = CoreInfo(),
    val cpuReport: CpuDiagnosticReport? = null,
    val isRunningRustTask: Boolean = false,
    val settings: EmulatorSettings = EmulatorSettings(),
    val showAboutPopup: Boolean = false
)

/**
 * ViewModel principal que coordina las corrutinas hacia Rust, la carga ELF32,
 * el SurfaceView nativo OpenGL ES 3.0/3.2 y el repositorio SAF.
 */
class EmulatorViewModel(application: Application) : AndroidViewModel(application) {

    private val repository = GameLibraryRepository(application.applicationContext)

    private val _uiState = MutableStateFlow(EmulatorUiState())
    val uiState: StateFlow<EmulatorUiState> = _uiState.asStateFlow()

    init {
        viewModelScope.launch(Dispatchers.IO) {
            runCatching {
                val memstickDir = application.filesDir.resolve("memstick")
                memstickDir.mkdirs()
                RustCoreBridge.setMemstickRoot(memstickDir.absolutePath)
            }
        }
        loadRustCoreInfo()
        val savedUri = repository.getSavedFolderUri()
        if (savedUri != null) {
            _uiState.update { it.copy(selectedFolderUri = savedUri.toString()) }
            scanFolderUri(savedUri)
        }
    }

    fun navigateTo(screen: AppScreen) {
        _uiState.update { it.copy(activeScreen = screen) }
    }

    fun updateSearchQuery(query: String) {
        _uiState.update { it.copy(searchQuery = query) }
    }

    fun openGamePopup(game: GameItem) {
        _uiState.update { it.copy(inspectedPopupGame = game) }
    }

    fun dismissGamePopup() {
        _uiState.update { it.copy(inspectedPopupGame = null) }
    }

    fun launchGame(game: GameItem) {
        _uiState.update {
            it.copy(
                inspectedPopupGame = null,
                runningGame = game,
                loadedElfReport = null,
                activeScreen = AppScreen.EMULATOR
            )
        }
        viewModelScope.launch(Dispatchers.IO) {
            val elfReport = runCatching {
                repository.loadGameIntoRustCore(game.uriString)
            }.getOrElse { err ->
                LoadedElfReport(
                    loaded = false,
                    message = err.message ?: "Error cargando ELF32 en Rust"
                )
            }
            _uiState.update { it.copy(loadedElfReport = elfReport) }
            refreshVideoStatus()
        }
    }

    fun stopGame() {
        viewModelScope.launch(Dispatchers.Default) {
            runCatching { RustCoreBridge.nativeStopGame() }
        }
        _uiState.update {
            it.copy(
                runningGame = null,
                loadedElfReport = null,
                activeScreen = AppScreen.LIBRARY
            )
        }
    }

    fun onSurfaceAttached(surface: Surface) {
        viewModelScope.launch(Dispatchers.Default) {
            runCatching {
                RustCoreBridge.nativeAttachSurface(surface)
                kotlinx.coroutines.delay(120)
                refreshVideoStatus()
            }
        }
    }

    fun onSurfaceResized(width: Int, height: Int) {
        viewModelScope.launch(Dispatchers.Default) {
            runCatching {
                RustCoreBridge.nativeResizeSurface(width, height)
                refreshVideoStatus()
            }
        }
    }

    fun onSurfaceDetached() {
        viewModelScope.launch(Dispatchers.Default) {
            runCatching { RustCoreBridge.nativeDetachSurface() }
        }
    }

    fun sendInputState(mask: Int, analogX: Int, analogY: Int) {
        RustCoreBridge.setInputState(mask, analogX, analogY)
    }

    fun sendButtonInputMask(mask: Int) {
        RustCoreBridge.nativeSetInputMask(mask)
    }

    fun refreshVideoStatus() {
        viewModelScope.launch(Dispatchers.Default) {
            runCatching { RustCoreBridge.getVideoStatus() }
                .onSuccess { status ->
                    _uiState.update { it.copy(videoStatus = status) }
                }
        }
    }

    fun onFolderPicked(uri: Uri) {
        repository.saveSelectedFolderUri(uri)
        _uiState.update { it.copy(selectedFolderUri = uri.toString(), scanError = null) }
        scanFolderUri(uri)
    }

    fun rescanCurrentFolder() {
        val raw = _uiState.value.selectedFolderUri ?: return
        val uri = runCatching { Uri.parse(raw) }.getOrNull() ?: return
        scanFolderUri(uri)
    }

    private fun scanFolderUri(uri: Uri) {
        viewModelScope.launch {
            _uiState.update {
                it.copy(
                    scanProgress = ScanProgress(isScanning = true, scanned = 0, total = 0, currentFileName = "Explorando..."),
                    scanError = null
                )
            }

            val result = repository.scanFolder(uri) { scanned, total, currentName ->
                _uiState.update {
                    it.copy(
                        scanProgress = ScanProgress(
                            isScanning = true,
                            scanned = scanned,
                            total = total,
                            currentFileName = currentName
                        )
                    )
                }
            }

            result.fold(
                onSuccess = { games ->
                    _uiState.update {
                        it.copy(
                            games = games,
                            scanProgress = ScanProgress(isScanning = false),
                            scanError = null
                        )
                    }
                },
                onFailure = { err ->
                    _uiState.update {
                        it.copy(
                            scanProgress = ScanProgress(isScanning = false),
                            scanError = err.message ?: "Error al escanear la carpeta."
                        )
                    }
                }
            )
        }
    }

    fun loadRustCoreInfo() {
        viewModelScope.launch(Dispatchers.Default) {
            runCatching { RustCoreBridge.getCoreInfo() }
                .onSuccess { info ->
                    _uiState.update { it.copy(coreInfo = info) }
                }
        }
    }

    fun runCpuDiagnostic() {
        viewModelScope.launch(Dispatchers.Default) {
            _uiState.update { it.copy(isRunningRustTask = true) }
            val report = runCatching { RustCoreBridge.runCpuDiagnostic() }.getOrNull()
            _uiState.update { it.copy(cpuReport = report, isRunningRustTask = false) }
        }
    }

    fun runCpuBenchmark(iterations: Int = 250_000) {
        viewModelScope.launch(Dispatchers.Default) {
            _uiState.update { it.copy(isRunningRustTask = true) }
            val report = runCatching { RustCoreBridge.runCpuBenchmark(iterations) }.getOrNull()
            _uiState.update { it.copy(cpuReport = report, isRunningRustTask = false) }
        }
    }

    fun updateBackend(backend: GraphicsBackend) {
        _uiState.update { it.copy(settings = it.settings.copy(graphicsBackend = backend)) }
    }

    fun updateResolutionScale(scale: Int) {
        _uiState.update { it.copy(settings = it.settings.copy(resolutionScale = scale.coerceIn(1, 4))) }
    }

    fun updateFrameSkip(skip: Int) {
        _uiState.update { it.copy(settings = it.settings.copy(frameSkip = skip.coerceIn(0, 3))) }
    }

    fun toggleControlsOverlay(enabled: Boolean) {
        _uiState.update { it.copy(settings = it.settings.copy(showOnScreenControls = enabled)) }
    }

    fun toggleTelemetryOverlay(enabled: Boolean) {
        _uiState.update { it.copy(settings = it.settings.copy(showTelemetryOverlay = enabled)) }
    }

    fun setAboutPopup(visible: Boolean) {
        _uiState.update { it.copy(showAboutPopup = visible) }
    }
}
