package com.novaportable.app.model

import android.graphics.Bitmap
import kotlinx.serialization.Serializable

/**
 * Modelos de datos compartidos entre el puente JNI de Rust, el repositorio SAF
 * y las distintas pantallas Jetpack Compose del emulador.
 */

@Serializable
data class CoreInfo(
    val engineName: String = "NovaPortable Core",
    val rustVersion: String = "1.100.1",
    val rustEdition: String = "2024",
    val targetArch: String = "unknown",
    val pointerBits: Int = 64,
    val supportedFormats: List<String> = listOf("ISO", "CSO", "PBP"),
    val cpuArchitecture: String = "MIPS32r2 + Delay Slots + 64MB Bus"
)

@Serializable
data class DiscInspectionResult(
    val detected: Boolean = false,
    val format: String = "UNKNOWN",
    val fileName: String = "",
    val fileSizeBytes: Long = 0L,
    val title: String = "",
    val discId: String = "UNKNOWN",
    val discVersion: String = "1.00",
    val systemVer: String = "1.00",
    val category: String = "GAME",
    val iconPngBase64: String? = null,
    val bannerPngBase64: String? = null,
    val errorMessage: String? = null
)

@Serializable
data class LoadedElfReport(
    val loaded: Boolean = false,
    val encrypted: Boolean = false,
    val entryPoint: String = "0x00000000",
    val segmentsLoaded: Int = 0,
    val totalBytesMapped: Int = 0,
    val stubsResolved: Int = 0,
    val message: String = ""
)

@Serializable
data class VideoStatus(
    val active: Boolean = false,
    val detectedApi: String = "OpenGL ES 3.0 / 3.2",
    val glVersion: String = "-",
    val glRenderer: String = "-",
    val viewportWidth: Int = 480,
    val viewportHeight: Int = 272,
    val framesRendered: Long = 0L
)

@Serializable
data class CpuDiagnosticReport(
    val passed: Boolean = false,
    val cyclesExecuted: Long = 0L,
    val elapsedMicros: Long = 0L,
    val resultV0: Long = 0L,
    val finalPc: String = "0x00000000",
    val mipsEstimate: Double = 0.0,
    val summary: String = ""
)

data class GameItem(
    val uriString: String,
    val fileName: String,
    val fileSizeBytes: Long,
    val format: String,
    val title: String,
    val discId: String,
    val discVersion: String,
    val systemVer: String,
    val category: String,
    val coverBitmap: Bitmap?,
    val bannerBitmap: Bitmap?,
    val errorMessage: String? = null
)

enum class GraphicsBackend(val label: String) {
    OPENGLES_AUTO("OpenGL ES 3.0 / 3.2 (Auto)"),
    VULKAN("Vulkan (Experimental)")
}

data class EmulatorSettings(
    val graphicsBackend: GraphicsBackend = GraphicsBackend.OPENGLES_AUTO,
    val resolutionScale: Int = 2,
    val frameSkip: Int = 0,
    val showOnScreenControls: Boolean = true,
    val showTelemetryOverlay: Boolean = true
)
