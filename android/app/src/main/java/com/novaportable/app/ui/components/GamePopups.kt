package com.novaportable.app.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.SportsEsports
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.novaportable.app.model.CoreInfo
import com.novaportable.app.model.GameItem
import com.novaportable.app.ui.theme.ConsoleColors

/**
 * Popup modal de detalle del juego seleccionado: muestra la carátula, banner de fondo PIC1,
 * metadatos leídos desde PARAM.SFO por Rust y botón directo para lanzar la emulación.
 */
@Composable
fun GameDetailPopup(
    game: GameItem,
    onDismiss: () -> Unit,
    onPlay: (GameItem) -> Unit
) {
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false)
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth(0.84f)
                .widthIn(max = 680.dp)
                .padding(12.dp),
            shape = RoundedCornerShape(18.dp),
            color = ConsoleColors.ChassisPanel,
            border = BorderStroke(1.5.dp, ConsoleColors.ChassisBorder),
            shadowElevation = 16.dp
        ) {
            Column(modifier = Modifier.verticalScroll(rememberScrollState())) {
                // Cabecera con banner PIC1.PNG extraído por Rust si está disponible
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(128.dp)
                        .background(ConsoleColors.ChassisDeep)
                ) {
                    if (game.bannerBitmap != null) {
                        Image(
                            bitmap = game.bannerBitmap.asImageBitmap(),
                            contentDescription = "Fondo de ${game.title}",
                            contentScale = ContentScale.Crop,
                            modifier = Modifier.fillMaxSize()
                        )
                    }
                    Box(
                        modifier = Modifier
                            .fillMaxSize()
                            .background(
                                Brush.verticalGradient(
                                    colors = listOf(
                                        Color.Black.copy(alpha = 0.25f),
                                        ConsoleColors.ChassisPanel
                                    )
                                )
                            )
                    )
                    IconButton(
                        onClick = onDismiss,
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(8.dp)
                    ) {
                        Icon(
                            imageVector = Icons.Default.Close,
                            contentDescription = "Cerrar ventana",
                            tint = ConsoleColors.TextPrimary
                        )
                    }
                    Row(
                        modifier = Modifier
                            .align(Alignment.BottomStart)
                            .padding(horizontal = 20.dp, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Surface(
                            modifier = Modifier.size(width = 112.dp, height = 64.dp),
                            shape = RoundedCornerShape(10.dp),
                            color = ConsoleColors.ChassisCard,
                            border = BorderStroke(1.dp, ConsoleColors.AccentAmber.copy(alpha = 0.6f))
                        ) {
                            if (game.coverBitmap != null) {
                                Image(
                                    bitmap = game.coverBitmap.asImageBitmap(),
                                    contentDescription = "Carátula de ${game.title}",
                                    contentScale = ContentScale.Crop,
                                    modifier = Modifier.fillMaxSize()
                                )
                            } else {
                                Box(contentAlignment = Alignment.Center) {
                                    Icon(
                                        imageVector = Icons.Default.SportsEsports,
                                        contentDescription = null,
                                        tint = ConsoleColors.AccentAmber,
                                        modifier = Modifier.size(30.dp)
                                    )
                                }
                            }
                        }
                        Spacer(modifier = Modifier.width(16.dp))
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = game.title,
                                color = ConsoleColors.TextPrimary,
                                fontSize = 20.sp,
                                fontWeight = FontWeight.Bold,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis
                            )
                            Spacer(modifier = Modifier.height(4.dp))
                            Text(
                                text = "${game.discId} • ${game.format} • ${formatMegabytes(game.fileSizeBytes)}",
                                color = ConsoleColors.AccentCyan,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold
                            )
                        }
                    }
                }

                // Cuerpo con ficha técnica leída en Rust y acciones
                Column(modifier = Modifier.padding(20.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(12.dp)
                    ) {
                        MetadataBadge("Archivo", game.fileName, Modifier.weight(1.4f))
                        MetadataBadge("Versión", game.discVersion, Modifier.weight(0.6f))
                        MetadataBadge("Sistema", game.systemVer, Modifier.weight(0.6f))
                        MetadataBadge("Categoría", game.category, Modifier.weight(0.6f))
                    }

                    if (!game.errorMessage.isNullOrBlank()) {
                        Spacer(modifier = Modifier.height(10.dp))
                        Text(
                            text = "Aviso del analizador Rust: ${game.errorMessage}",
                            color = ConsoleColors.AccentRose,
                            fontSize = 12.sp
                        )
                    }

                    Spacer(modifier = Modifier.height(18.dp))
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.End
                    ) {
                        OutlinedButton(
                            onClick = onDismiss,
                            border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
                        ) {
                            Text("Cerrar", color = ConsoleColors.TextPrimary)
                        }
                        Spacer(modifier = Modifier.width(12.dp))
                        Button(
                            onClick = { onPlay(game) },
                            colors = ButtonDefaults.buttonColors(
                                containerColor = ConsoleColors.AccentAmber,
                                contentColor = ConsoleColors.ChassisDeep
                            )
                        ) {
                            Icon(Icons.Default.PlayArrow, contentDescription = null)
                            Spacer(modifier = Modifier.width(6.dp))
                            Text("Iniciar Emulación", fontWeight = FontWeight.Bold)
                        }
                    }
                }
            }
        }
    }
}

/**
 * Popup informativo sobre el motor NovaPortable y la compilación en Rust.
 */
@Composable
fun AboutCorePopup(
    coreInfo: CoreInfo,
    onDismiss: () -> Unit
) {
    Dialog(onDismissRequest = onDismiss) {
        Surface(
            shape = RoundedCornerShape(16.dp),
            color = ConsoleColors.ChassisPanel,
            border = BorderStroke(1.5.dp, ConsoleColors.ChassisBorder)
        ) {
            Column(
                modifier = Modifier
                    .verticalScroll(rememberScrollState())
                    .padding(22.dp)
            ) {
                Text(
                    text = coreInfo.engineName,
                    fontSize = 20.sp,
                    fontWeight = FontWeight.Bold,
                    color = ConsoleColors.AccentAmber
                )
                Spacer(modifier = Modifier.height(8.dp))
                Text(
                    text = "Emulador portátil horizontal con núcleo nativo en Rust ${coreInfo.rustVersion} (Edición ${coreInfo.rustEdition}).",
                    color = ConsoleColors.TextPrimary,
                    fontSize = 14.sp
                )
                Spacer(modifier = Modifier.height(8.dp))
                Text(
                    text = "Arquitectura activa: ${coreInfo.targetArch} (${coreInfo.pointerBits} bits)\n" +
                        "Formatos soportados: ${coreInfo.supportedFormats.joinToString(", ")}\n" +
                        "Licencias de dependencias: Apache-2.0 / MIT.",
                    color = ConsoleColors.TextSecondary,
                    fontSize = 13.sp
                )
                Spacer(modifier = Modifier.height(16.dp))
                Button(
                    onClick = onDismiss,
                    modifier = Modifier.align(Alignment.End),
                    colors = ButtonDefaults.buttonColors(
                        containerColor = ConsoleColors.AccentCyan,
                        contentColor = ConsoleColors.ChassisDeep
                    )
                ) {
                    Text("Entendido", fontWeight = FontWeight.Bold)
                }
            }
        }
    }
}

@Composable
private fun MetadataBadge(label: String, value: String, modifier: Modifier = Modifier) {
    Surface(
        modifier = modifier.clip(RoundedCornerShape(10.dp)),
        color = ConsoleColors.ChassisCard,
        border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
    ) {
        Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp)) {
            Text(text = label, color = ConsoleColors.TextSecondary, fontSize = 11.sp)
            Text(
                text = value,
                color = ConsoleColors.TextPrimary,
                fontSize = 13.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

fun formatMegabytes(bytes: Long): String {
    if (bytes <= 0) return "0 MB"
    val mb = bytes / (1024.0 * 1024.0)
    return if (mb >= 1024.0) {
        String.format("%.2f GB", mb / 1024.0)
    } else {
        String.format("%.1f MB", mb)
    }
}
