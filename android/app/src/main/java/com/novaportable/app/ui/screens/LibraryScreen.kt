package com.novaportable.app.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.FolderOpen
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.SportsEsports
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.novaportable.app.model.GameItem
import com.novaportable.app.ui.EmulatorUiState
import com.novaportable.app.ui.components.formatMegabytes
import com.novaportable.app.ui.theme.ConsoleColors

/**
 * Pantalla 1 (Biblioteca): Diseñada para formato horizontal con barra de selección de carpeta SAF,
 * buscador en tiempo real y cuadrícula de carátulas extraídas por Rust (ISO/CSO/PBP).
 */
@Composable
fun LibraryScreen(
    state: EmulatorUiState,
    onPickFolder: () -> Unit,
    onRescan: () -> Unit,
    onSearchChange: (String) -> Unit,
    onSelectGame: (GameItem) -> Unit
) {
    val filteredGames = state.games.filter { game ->
        val q = state.searchQuery.trim()
        q.isEmpty() ||
            game.title.contains(q, ignoreCase = true) ||
            game.discId.contains(q, ignoreCase = true) ||
            game.fileName.contains(q, ignoreCase = true)
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp)
    ) {
        // Barra superior de biblioteca responsiva para pantallas móviles y tablets en horizontal
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(14.dp),
            color = ConsoleColors.ChassisPanel,
            border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
        ) {
            BoxWithConstraints(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 14.dp, vertical = 10.dp)
            ) {
                val isWideBar = maxWidth >= 740.dp
                val subtitleText = if (state.selectedFolderUri == null) {
                    "Ninguna carpeta seleccionada todavía"
                } else {
                    "${state.games.size} juegos detectados (ISO / CSO / PBP)"
                }

                if (isWideBar) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "Biblioteca de Juegos",
                                color = ConsoleColors.TextPrimary,
                                fontSize = 18.sp,
                                fontWeight = FontWeight.Bold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                            Text(
                                text = subtitleText,
                                color = ConsoleColors.TextSecondary,
                                fontSize = 12.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }

                        OutlinedTextField(
                            value = state.searchQuery,
                            onValueChange = onSearchChange,
                            placeholder = {
                                Text(
                                    "Buscar título o ID...",
                                    fontSize = 13.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            },
                            leadingIcon = {
                                Icon(Icons.Default.Search, contentDescription = null, modifier = Modifier.size(18.dp))
                            },
                            singleLine = true,
                            modifier = Modifier.widthIn(min = 170.dp, max = 230.dp),
                            shape = RoundedCornerShape(10.dp),
                            colors = OutlinedTextFieldDefaults.colors(
                                focusedBorderColor = ConsoleColors.AccentCyan,
                                unfocusedBorderColor = ConsoleColors.ChassisBorder,
                                focusedTextColor = ConsoleColors.TextPrimary,
                                unfocusedTextColor = ConsoleColors.TextPrimary
                            )
                        )

                        if (state.selectedFolderUri != null) {
                            OutlinedButton(
                                onClick = onRescan,
                                enabled = !state.scanProgress.isScanning,
                                border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
                            ) {
                                Icon(Icons.Default.Refresh, contentDescription = null, tint = ConsoleColors.AccentCyan)
                                Spacer(modifier = Modifier.width(6.dp))
                                Text("Reescanear", color = ConsoleColors.TextPrimary, maxLines = 1, softWrap = false)
                            }
                        }

                        Button(
                            onClick = onPickFolder,
                            colors = ButtonDefaults.buttonColors(
                                containerColor = ConsoleColors.AccentAmber,
                                contentColor = ConsoleColors.ChassisDeep
                            )
                        ) {
                            Icon(Icons.Default.FolderOpen, contentDescription = null)
                            Spacer(modifier = Modifier.width(6.dp))
                            Text("Seleccionar Carpeta", fontWeight = FontWeight.Bold, maxLines = 1, softWrap = false)
                        }
                    }
                } else {
                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = "Biblioteca de Juegos",
                                    color = ConsoleColors.TextPrimary,
                                    fontSize = 16.sp,
                                    fontWeight = FontWeight.Bold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                                Text(
                                    text = subtitleText,
                                    color = ConsoleColors.TextSecondary,
                                    fontSize = 11.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }

                            if (state.selectedFolderUri != null) {
                                OutlinedButton(
                                    onClick = onRescan,
                                    enabled = !state.scanProgress.isScanning,
                                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                                    border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
                                ) {
                                    Icon(
                                        Icons.Default.Refresh,
                                        contentDescription = null,
                                        tint = ConsoleColors.AccentCyan,
                                        modifier = Modifier.size(16.dp)
                                    )
                                    Spacer(modifier = Modifier.width(4.dp))
                                    Text(
                                        "Reescanear",
                                        color = ConsoleColors.TextPrimary,
                                        fontSize = 12.sp,
                                        maxLines = 1,
                                        softWrap = false
                                    )
                                }
                            }

                            Button(
                                onClick = onPickFolder,
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = ConsoleColors.AccentAmber,
                                    contentColor = ConsoleColors.ChassisDeep
                                )
                            ) {
                                Icon(
                                    Icons.Default.FolderOpen,
                                    contentDescription = null,
                                    modifier = Modifier.size(16.dp)
                                )
                                Spacer(modifier = Modifier.width(5.dp))
                                Text(
                                    "Seleccionar Carpeta",
                                    fontWeight = FontWeight.Bold,
                                    fontSize = 12.sp,
                                    maxLines = 1,
                                    softWrap = false
                                )
                            }
                        }

                        OutlinedTextField(
                            value = state.searchQuery,
                            onValueChange = onSearchChange,
                            placeholder = {
                                Text(
                                    "Buscar título o ID...",
                                    fontSize = 13.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            },
                            leadingIcon = {
                                Icon(Icons.Default.Search, contentDescription = null, modifier = Modifier.size(18.dp))
                            },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(10.dp),
                            colors = OutlinedTextFieldDefaults.colors(
                                focusedBorderColor = ConsoleColors.AccentCyan,
                                unfocusedBorderColor = ConsoleColors.ChassisBorder,
                                focusedTextColor = ConsoleColors.TextPrimary,
                                unfocusedTextColor = ConsoleColors.TextPrimary
                            )
                        )
                    }
                }
            }
        }

        // Progreso de escaneo en segundo plano (Coroutines + Rust)
        if (state.scanProgress.isScanning) {
            Spacer(modifier = Modifier.height(10.dp))
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(10.dp),
                color = ConsoleColors.ChassisCard,
                border = BorderStroke(1.dp, ConsoleColors.AccentCyan.copy(alpha = 0.5f))
            ) {
                Column(modifier = Modifier.padding(12.dp)) {
                    val total = state.scanProgress.total.coerceAtLeast(1)
                    val ratio = state.scanProgress.scanned.toFloat() / total.toFloat()
                    Text(
                        text = "Analizando en Rust (${state.scanProgress.scanned}/${state.scanProgress.total}): ${state.scanProgress.currentFileName}",
                        color = ConsoleColors.AccentCyan,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium
                    )
                    Spacer(modifier = Modifier.height(6.dp))
                    LinearProgressIndicator(
                        progress = { ratio.coerceIn(0f, 1f) },
                        modifier = Modifier.fillMaxWidth(),
                        color = ConsoleColors.AccentAmber,
                        trackColor = ConsoleColors.ChassisDeep
                    )
                }
            }
        }

        if (!state.scanError.isNullOrBlank()) {
            Spacer(modifier = Modifier.height(10.dp))
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(10.dp),
                color = ConsoleColors.AccentRose.copy(alpha = 0.16f),
                border = BorderStroke(1.dp, ConsoleColors.AccentRose)
            ) {
                Text(
                    text = state.scanError,
                    color = ConsoleColors.TextPrimary,
                    fontSize = 13.sp,
                    modifier = Modifier.padding(12.dp)
                )
            }
        }

        Spacer(modifier = Modifier.height(12.dp))

        // Estado vacío o cuadrícula de juegos horizontal
        if (filteredGames.isEmpty() && !state.scanProgress.isScanning) {
            Surface(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
                shape = RoundedCornerShape(16.dp),
                color = ConsoleColors.ChassisPanel,
                border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 20.dp, vertical = 16.dp),
                    verticalArrangement = Arrangement.Center,
                    horizontalAlignment = Alignment.CenterHorizontally
                ) {
                    Icon(
                        imageVector = Icons.Default.FolderOpen,
                        contentDescription = null,
                        tint = ConsoleColors.AccentAmber,
                        modifier = Modifier.size(46.dp)
                    )
                    Spacer(modifier = Modifier.height(10.dp))
                    Text(
                        text = if (state.selectedFolderUri == null) {
                            "Selecciona la carpeta donde guardas tus juegos"
                        } else {
                            "No se encontraron archivos .ISO, .CSO o .PBP en esta carpeta"
                        },
                        color = ConsoleColors.TextPrimary,
                        fontSize = 16.sp,
                        fontWeight = FontWeight.Bold,
                        textAlign = TextAlign.Center
                    )
                    Spacer(modifier = Modifier.height(6.dp))
                    Text(
                        text = "El analizador nativo en Rust 1.100.1 extraerá automáticamente títulos, IDs y carátulas ICON0.PNG.",
                        color = ConsoleColors.TextSecondary,
                        fontSize = 13.sp,
                        textAlign = TextAlign.Center
                    )
                    Spacer(modifier = Modifier.height(14.dp))
                    Button(
                        onClick = onPickFolder,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = ConsoleColors.AccentAmber,
                            contentColor = ConsoleColors.ChassisDeep
                        )
                    ) {
                        Text("Elegir Carpeta Ahora", fontWeight = FontWeight.Bold)
                    }
                }
            }
        } else {
            LazyVerticalGrid(
                columns = GridCells.Adaptive(minSize = 210.dp),
                contentPadding = PaddingValues(bottom = 12.dp),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth()
            ) {
                items(filteredGames, key = { it.uriString }) { game ->
                    GameCoverCard(game = game, onClick = { onSelectGame(game) })
                }
            }
        }
    }
}

@Composable
private fun GameCoverCard(game: GameItem, onClick: () -> Unit) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(14.dp),
        color = ConsoleColors.ChassisPanel,
        border = BorderStroke(1.dp, ConsoleColors.ChassisBorder),
        shadowElevation = 4.dp
    ) {
        Column {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(114.dp)
                    .background(
                        Brush.linearGradient(
                            colors = listOf(ConsoleColors.ChassisCard, ConsoleColors.ChassisDeep)
                        )
                    )
            ) {
                if (game.coverBitmap != null) {
                    Image(
                        bitmap = game.coverBitmap.asImageBitmap(),
                        contentDescription = "Carátula de ${game.title}",
                        contentScale = ContentScale.Crop,
                        modifier = Modifier.fillMaxSize()
                    )
                } else {
                    Column(
                        modifier = Modifier.fillMaxSize(),
                        verticalArrangement = Arrangement.Center,
                        horizontalAlignment = Alignment.CenterHorizontally
                    ) {
                        Icon(
                            imageVector = Icons.Default.SportsEsports,
                            contentDescription = null,
                            tint = ConsoleColors.AccentAmber.copy(alpha = 0.8f),
                            modifier = Modifier.size(34.dp)
                        )
                        Text(
                            text = "Sin carátula ICON0",
                            color = ConsoleColors.TextSecondary,
                            fontSize = 11.sp
                        )
                    }
                }

                // Etiqueta de formato en esquina superior derecha
                Surface(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(8.dp),
                    shape = RoundedCornerShape(6.dp),
                    color = ConsoleColors.ChassisDeep.copy(alpha = 0.85f),
                    border = BorderStroke(1.dp, ConsoleColors.AccentCyan.copy(alpha = 0.7f))
                ) {
                    Text(
                        text = game.format,
                        color = ConsoleColors.AccentCyan,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        modifier = Modifier.padding(horizontal = 7.dp, vertical = 2.dp)
                    )
                }
            }

            Column(modifier = Modifier.padding(12.dp)) {
                Text(
                    text = game.title,
                    color = ConsoleColors.TextPrimary,
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Bold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
                Spacer(modifier = Modifier.height(4.dp))
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween
                ) {
                    Text(
                        text = game.discId,
                        color = ConsoleColors.AccentAmber,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold
                    )
                    Text(
                        text = formatMegabytes(game.fileSizeBytes),
                        color = ConsoleColors.TextSecondary,
                        fontSize = 12.sp
                    )
                }
            }
        }
    }
}
