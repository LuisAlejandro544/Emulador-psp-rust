package com.novaportable.app.nativebridge

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.Base64
import android.view.Surface
import com.novaportable.app.model.CoreInfo
import com.novaportable.app.model.CpuDiagnosticReport
import com.novaportable.app.model.DiscInspectionResult
import com.novaportable.app.model.LoadedElfReport
import com.novaportable.app.model.VideoStatus
import kotlinx.serialization.json.Json

/**
 * Puente JNI directo hacia la biblioteca nativa compilada en Rust (`libnova_portable_core.so`).
 * Conecta el análisis de imágenes ISO/CSO/PBP, la carga de ejecutables ELF32 en el bus de memoria,
 * la ejecución de CPU MIPS32r2 con Delay Slots y el renderizado EGL/OpenGL ES 3.0-3.2 sin Canvas.
 */
object RustCoreBridge {

    init {
        System.loadLibrary("nova_portable_core")
    }

    private val json = Json {
        ignoreUnknownKeys = true
        isLenient = true
    }

    external fun nativeGetCoreInfo(): String
    external fun nativeInspectGameFd(fd: Int, fileName: String, fileSizeBytes: Long): String
    external fun nativeLoadGameFd(fd: Int): String
    external fun nativeStopGame()
    external fun nativeAttachSurface(surface: Surface)
    external fun nativeResizeSurface(width: Int, height: Int)
    external fun nativeDetachSurface()
    external fun nativeSetInputState(mask: Int, analogX: Int, analogY: Int)
    external fun nativeSetInputMask(mask: Int)
    external fun nativeGetVideoStatus(): String
    external fun nativeRunCpuDiagnostic(): String
    external fun nativeStepCpuBenchmark(iterations: Int): String
    external fun nativeConfigureKirkKeys(jsonConfig: String): Int
    external fun nativeSetMemstickRoot(rootPath: String)

    fun configureKirkKeys(jsonConfig: String): Int {
        return nativeConfigureKirkKeys(jsonConfig)
    }

    fun setMemstickRoot(rootPath: String) {
        nativeSetMemstickRoot(rootPath)
    }

    fun setInputState(mask: Int, analogX: Int, analogY: Int) {
        nativeSetInputState(mask, analogX, analogY)
    }

    fun getCoreInfo(): CoreInfo {
        val raw = nativeGetCoreInfo()
        return json.decodeFromString(CoreInfo.serializer(), raw)
    }

    fun inspectGameFd(fd: Int, fileName: String, fileSizeBytes: Long): DiscInspectionResult {
        val raw = nativeInspectGameFd(fd, fileName, fileSizeBytes)
        return json.decodeFromString(DiscInspectionResult.serializer(), raw)
    }

    fun loadGameFd(fd: Int): LoadedElfReport {
        val raw = nativeLoadGameFd(fd)
        return json.decodeFromString(LoadedElfReport.serializer(), raw)
    }

    fun getVideoStatus(): VideoStatus {
        val raw = nativeGetVideoStatus()
        return json.decodeFromString(VideoStatus.serializer(), raw)
    }

    fun runCpuDiagnostic(): CpuDiagnosticReport {
        val raw = nativeRunCpuDiagnostic()
        return json.decodeFromString(CpuDiagnosticReport.serializer(), raw)
    }

    fun runCpuBenchmark(iterations: Int): CpuDiagnosticReport {
        val raw = nativeStepCpuBenchmark(iterations)
        return json.decodeFromString(CpuDiagnosticReport.serializer(), raw)
    }

    /**
     * Decodifica una imagen PNG en Base64 retornada por Rust hacia un Bitmap de Android.
     */
    fun decodePngBase64(encoded: String?): Bitmap? {
        if (encoded.isNullOrBlank()) return null
        return runCatching {
            val bytes = Base64.decode(encoded, Base64.DEFAULT)
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
        }.getOrNull()
    }
}
