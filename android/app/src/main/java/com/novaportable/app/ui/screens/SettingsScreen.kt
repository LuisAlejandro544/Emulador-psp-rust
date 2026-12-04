package com.novaportable.app.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.rememberSliderState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.novaportable.app.model.GraphicsBackend
import com.novaportable.app.ui.EmulatorUiState
import com.novaportable.app.ui.theme.ConsoleColors
import kotlin.math.roundToInt

/**
 * Pantalla 4 (Ajustes): Configuración modular de renderizado, escalado de resolución,
 * controles en pantalla, carpeta guardada y acceso al popup "Acerca de".
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(
    state: EmulatorUiState,
    onBackendChange: (GraphicsBackend) -> Unit,
    onScaleChange: (Int) -> Unit,
    onFrameSkipChange: (Int) -> Unit,
    onToggleControls: (Boolean) -> Unit,
    onToggleTelemetry: (Boolean) -> Unit,
    onPickFolder: () -> Unit,
    onOpenAbout: () -> Unit
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = "Ajustes del Emulador",
                color = ConsoleColors.TextPrimary,
                fontSize = 20.sp,
                fontWeight = FontWeight.Bold
            )
            OutlinedButton(
                onClick = onOpenAbout,
                border = BorderStroke(1.dp, ConsoleColors.AccentCyan)
            ) {
                Text("Acerca de NovaPortable", color = ConsoleColors.AccentCyan)
            }
        }

        // Motor gráfico
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(14.dp),
            color = ConsoleColors.ChassisPanel,
            border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
        ) {
            Column(modifier = Modifier.padding(16.dp)) {
                Text("Motor Gráfico y Resolución", color = ConsoleColors.AccentAmber, fontWeight = FontWeight.Bold)
                Spacer(modifier = Modifier.height(10.dp))
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    GraphicsBackend.entries.forEach { backend ->
                        val selected = state.settings.graphicsBackend == backend
                        Button(
                            onClick = { onBackendChange(backend) },
                            colors = ButtonDefaults.buttonColors(
                                containerColor = if (selected) ConsoleColors.AccentAmber else ConsoleColors.ChassisCard,
                                contentColor = if (selected) ConsoleColors.ChassisDeep else ConsoleColors.TextPrimary
                            )
                        ) {
                            Text(backend.label, fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
                Spacer(modifier = Modifier.height(12.dp))
                val scaleSliderState = rememberSliderState(
                    value = state.settings.resolutionScale.toFloat(),
                    valueRange = 1f..4f,
                    steps = 2
                )
                LaunchedEffect(state.settings.resolutionScale) {
                    scaleSliderState.value = state.settings.resolutionScale.toFloat()
                }
                Text(
                    text = "Resolución interna: ${state.settings.resolutionScale}x (${state.settings.resolutionScale * 480}×${state.settings.resolutionScale * 272})",
                    color = ConsoleColors.TextPrimary,
                    fontSize = 13.sp
                )
                Slider(
                    state = scaleSliderState,
                    onValueChange = {
                        scaleSliderState.value = it
                        onScaleChange(it.roundToInt())
                    },
                    colors = SliderDefaults.colors(
                        thumbColor = ConsoleColors.AccentAmber,
                        activeTrackColor = ConsoleColors.AccentAmber
                    )
                )

                val frameSkipSliderState = rememberSliderState(
                    value = state.settings.frameSkip.toFloat(),
                    valueRange = 0f..3f,
                    steps = 2
                )
                LaunchedEffect(state.settings.frameSkip) {
                    frameSkipSliderState.value = state.settings.frameSkip.toFloat()
                }
                Text(
                    text = "Salto de fotogramas (Frameskip): ${state.settings.frameSkip}",
                    color = ConsoleColors.TextPrimary,
                    fontSize = 13.sp
                )
                Slider(
                    state = frameSkipSliderState,
                    onValueChange = {
                        frameSkipSliderState.value = it
                        onFrameSkipChange(it.roundToInt())
                    },
                    colors = SliderDefaults.colors(
                        thumbColor = ConsoleColors.AccentCyan,
                        activeTrackColor = ConsoleColors.AccentCyan
                    )
                )
            }
        }

        // Controles y almacenamiento
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(14.dp),
            color = ConsoleColors.ChassisPanel,
            border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
        ) {
            Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text("Mostrar controles táctiles en pantalla", color = ConsoleColors.TextPrimary)
                    Switch(
                        checked = state.settings.showOnScreenControls,
                        onCheckedChange = onToggleControls
                    )
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text("Mostrar información de backend y entrada en juego", color = ConsoleColors.TextPrimary)
                    Switch(
                        checked = state.settings.showTelemetryOverlay,
                        onCheckedChange = onToggleTelemetry
                    )
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text("Carpeta de juegos SAF", color = ConsoleColors.TextPrimary, fontWeight = FontWeight.SemiBold)
                        Text(
                            text = state.selectedFolderUri ?: "Sin configurar",
                            color = ConsoleColors.TextSecondary,
                            fontSize = 12.sp
                        )
                    }
                    Button(
                        onClick = onPickFolder,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = ConsoleColors.AccentCyan,
                            contentColor = ConsoleColors.ChassisDeep
                        )
                    ) {
                        Text("Cambiar Carpeta", fontWeight = FontWeight.Bold)
                    }
                }
            }
        }
    }
}
