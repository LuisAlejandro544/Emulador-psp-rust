package com.novaportable.app.data

import android.content.Context
import android.net.Uri
import androidx.documentfile.provider.DocumentFile
import com.novaportable.app.model.GameItem
import com.novaportable.app.nativebridge.RustCoreBridge
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Repositorio modular encargado de persistir la carpeta elegida mediante Storage Access Framework (SAF),
 * recorrer archivos compatibles (.iso, .cso, .pbp) en segundo plano con Coroutines
 * y delegar la inspección binaria y extracción de carátulas al núcleo en Rust.
 */
class GameLibraryRepository(private val context: Context) {

    private val prefs = context.getSharedPreferences("nova_portable_prefs", Context.MODE_PRIVATE)

    companion object {
        private const val KEY_FOLDER_URI = "selected_games_folder_uri"
        private val SUPPORTED_EXTENSIONS = setOf("iso", "cso", "pbp")
        private const val MAX_SCAN_DEPTH = 3
    }

    fun saveSelectedFolderUri(uri: Uri) {
        prefs.edit().putString(KEY_FOLDER_URI, uri.toString()).apply()
    }

    fun getSavedFolderUri(): Uri? {
        val raw = prefs.getString(KEY_FOLDER_URI, null) ?: return null
        return runCatching { Uri.parse(raw) }.getOrNull()
    }

    fun clearSavedFolderUri() {
        prefs.edit().remove(KEY_FOLDER_URI).apply()
    }

    /**
     * Escanea la carpeta seleccionada usando Dispatchers.IO para no bloquear nunca el hilo principal.
     * Cada archivo encontrado se abre con ParcelFileDescriptor y su descriptor duplicado se pasa a Rust.
     */
    suspend fun scanFolder(
        treeUri: Uri,
        onProgress: (scanned: Int, total: Int, currentName: String) -> Unit
    ): Result<List<GameItem>> = withContext(Dispatchers.IO) {
        runCatching {
            val rootDir = DocumentFile.fromTreeUri(context, treeUri)
                ?: error("No se pudo acceder a la carpeta seleccionada.")

            // Carga opcional de claves Kirk externas (`kirk_keys.json`) desde la carpeta SAF
            rootDir.findFile("kirk_keys.json")
                ?.takeIf { it.isFile && it.length() in 1..524_288 }
                ?.let { keyDoc ->
                    runCatching {
                        context.contentResolver.openInputStream(keyDoc.uri)?.use { stream ->
                            val text = stream.bufferedReader(Charsets.UTF_8).readText()
                            RustCoreBridge.configureKirkKeys(text)
                        }
                    }
                }

            val candidateFiles = mutableListOf<DocumentFile>()
            collectGameFiles(rootDir, depth = 0, out = candidateFiles)

            val sortedFiles = candidateFiles.sortedBy { it.name?.lowercase().orEmpty() }
            val total = sortedFiles.size
            val results = mutableListOf<GameItem>()

            sortedFiles.forEachIndexed { index, doc ->
                val name = doc.name ?: "desconocido.iso"
                onProgress(index + 1, total, name)

                val inspected = inspectSingleDocument(doc, name)
                if (inspected != null) {
                    results.add(inspected)
                }
            }

            results
        }
    }

    private fun collectGameFiles(
        dir: DocumentFile,
        depth: Int,
        out: MutableList<DocumentFile>
    ) {
        if (depth > MAX_SCAN_DEPTH || !dir.canRead()) return

        for (child in dir.listFiles()) {
            if (child.isDirectory) {
                collectGameFiles(child, depth + 1, out)
            } else if (child.isFile) {
                val ext = child.name?.substringAfterLast('.', "")?.lowercase().orEmpty()
                if (ext in SUPPORTED_EXTENSIONS) {
                    out.add(child)
                }
            }
        }
    }

    private fun inspectSingleDocument(doc: DocumentFile, fileName: String): GameItem? {
        val size = doc.length()
        return context.contentResolver.openFileDescriptor(doc.uri, "r")?.use { pfd ->
            // Duplicamos el descriptor y transferimos la propiedad a Rust (quien lo cerrará en Drop)
            val duplicatedFd = pfd.dup().detachFd()
            val report = RustCoreBridge.inspectGameFd(duplicatedFd, fileName, size)
            val cover = RustCoreBridge.decodePngBase64(report.iconPngBase64)
            val banner = RustCoreBridge.decodePngBase64(report.bannerPngBase64)

            GameItem(
                uriString = doc.uri.toString(),
                fileName = fileName,
                fileSizeBytes = size,
                format = report.format,
                title = report.title.ifBlank { fileName.substringBeforeLast('.') },
                discId = report.discId,
                discVersion = report.discVersion,
                systemVer = report.systemVer,
                category = report.category,
                coverBitmap = cover,
                bannerBitmap = banner,
                errorMessage = report.errorMessage
            )
        }
    }

    /**
     * Abre el archivo seleccionado por SAF y transfiere el descriptor duplicado a Rust
     * para extraer DATA.PSP / BOOT.BIN y cargar el binario ELF32 en MemoryBus.
     */
    suspend fun loadGameIntoRustCore(uriString: String) = withContext(Dispatchers.IO) {
        val uri = Uri.parse(uriString)
        context.contentResolver.openFileDescriptor(uri, "r")?.use { pfd ->
            val duplicatedFd = pfd.dup().detachFd()
            RustCoreBridge.loadGameFd(duplicatedFd)
        } ?: error("No se pudo abrir el archivo del juego para cargarlo en Rust.")
    }
}
