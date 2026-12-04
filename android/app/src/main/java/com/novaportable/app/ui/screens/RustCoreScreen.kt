package com.novaportable.app.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Memory
import androidx.compose.material.icons.filled.Speed
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.novaportable.app.ui.EmulatorUiState
import com.novaportable.app.ui.theme.ConsoleColors

/**
 * Pantalla 3 (Núcleo Rust): Apartado dedicado para consultar la información compilada
 * de Rust 1.100.1, arquitectura de 32/64 bits y ejecutar las funciones nativas MIPS32r2.
 */
@Composable
fun RustCoreScreen(
    state: EmulatorUiState,
    onRunDiagnostic: () -> Unit,
    onRunBenchmark: () -> Unit
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp)
    ) {
        Text(
            text = "Núcleo Nativo Rust ${state.coreInfo.rustVersion}",
            color = ConsoleColors.TextPrimary,
            fontSize = 20.sp,
            fontWeight = FontWeight.Bold
        )

        BoxWithConstraints(modifier = Modifier.fillMaxWidth()) {
            if (maxWidth >= 680.dp) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    InfoMetricCard("Motor", state.coreInfo.engineName, Modifier.weight(1f))
                    InfoMetricCard("Versión Rust", "${state.coreInfo.rustVersion} (Ed. ${state.coreInfo.rustEdition})", Modifier.weight(1f))
                    InfoMetricCard("Arquitectura ABI", "${state.coreInfo.targetArch} (${state.coreInfo.pointerBits}-bit)", Modifier.weight(1f))
                    InfoMetricCard("CPU Emulada", state.coreInfo.cpuArchitecture, Modifier.weight(1.3f))
                }
            } else {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        InfoMetricCard("Motor", state.coreInfo.engineName, Modifier.weight(1f))
                        InfoMetricCard("Versión Rust", "${state.coreInfo.rustVersion} (Ed. ${state.coreInfo.rustEdition})", Modifier.weight(1f))
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        InfoMetricCard("Arquitectura ABI", "${state.coreInfo.targetArch} (${state.coreInfo.pointerBits}-bit)", Modifier.weight(1f))
                        InfoMetricCard("CPU Emulada", state.coreInfo.cpuArchitecture, Modifier.weight(1f))
                    }
                }
            }
        }

        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(14.dp),
            color = ConsoleColors.ChassisPanel,
            border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
        ) {
            Column(modifier = Modifier.padding(16.dp)) {
                Text(
                    text = "Pruebas de Funciones Nativas en Rust (JNI)",
                    color = ConsoleColors.AccentAmber,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.Bold
                )
                Spacer(modifier = Modifier.height(6.dp))
                Text(
                    text = "Estas acciones invocan directamente al binario compilado en Rust mediante Coroutines (Dispatchers.Default) sin bloquear la interfaz.",
                    color = ConsoleColors.TextSecondary,
                    fontSize = 13.sp
                )
                Spacer(modifier = Modifier.height(14.dp))

                BoxWithConstraints(modifier = Modifier.fillMaxWidth()) {
                    if (maxWidth >= 600.dp) {
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Button(
                                onClick = onRunDiagnostic,
                                enabled = !state.isRunningRustTask,
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = ConsoleColors.AccentAmber,
                                    contentColor = ConsoleColors.ChassisDeep
                                )
                            ) {
                                Icon(Icons.Default.Memory, contentDescription = null)
                                Spacer(modifier = Modifier.width(6.dp))
                                Text("Ejecutar Kernel Fibonacci (MIPS32r2)", fontWeight = FontWeight.Bold)
                            }

                            Button(
                                onClick = onRunBenchmark,
                                enabled = !state.isRunningRustTask,
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = ConsoleColors.AccentCyan,
                                    contentColor = ConsoleColors.ChassisDeep
                                )
                            ) {
                                Icon(Icons.Default.Speed, contentDescription = null)
                                Spacer(modifier = Modifier.width(6.dp))
                                Text("Benchmark 250k Ciclos", fontWeight = FontWeight.Bold)
                            }

                            if (state.isRunningRustTask) {
                                CircularProgressIndicator(color = ConsoleColors.AccentAmber)
                            }
                        }
                    } else {
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            Button(
                                onClick = onRunDiagnostic,
                                enabled = !state.isRunningRustTask,
                                modifier = Modifier.fillMaxWidth(),
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = ConsoleColors.AccentAmber,
                                    contentColor = ConsoleColors.ChassisDeep
                                )
                            ) {
                                Icon(Icons.Default.Memory, contentDescription = null)
                                Spacer(modifier = Modifier.width(6.dp))
                                Text("Ejecutar Kernel Fibonacci (MIPS32r2)", fontWeight = FontWeight.Bold)
                            }

                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Button(
                                    onClick = onRunBenchmark,
                                    enabled = !state.isRunningRustTask,
                                    modifier = Modifier.weight(1f),
                                    colors = ButtonDefaults.buttonColors(
                                        containerColor = ConsoleColors.AccentCyan,
                                        contentColor = ConsoleColors.ChassisDeep
                                    )
                                ) {
                                    Icon(Icons.Default.Speed, contentDescription = null)
                                    Spacer(modifier = Modifier.width(6.dp))
                                    Text("Benchmark 250k Ciclos", fontWeight = FontWeight.Bold)
                                }

                                if (state.isRunningRustTask) {
                                    CircularProgressIndicator(color = ConsoleColors.AccentAmber)
                                }
                            }
                        }
                    }
                }

                if (state.cpuReport != null) {
                    Spacer(modifier = Modifier.height(14.dp))
                    Surface(
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(10.dp),
                        color = ConsoleColors.ChassisCard,
                        border = BorderStroke(
                            1.dp,
                            if (state.cpuReport.passed) ConsoleColors.AccentEmerald else ConsoleColors.AccentRose
                        )
                    ) {
                        Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                text = state.cpuReport.summary,
                                color = ConsoleColors.TextPrimary,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Bold
                            )
                            Text(
                                text = "Ciclos: ${state.cpuReport.cyclesExecuted} • Tiempo: ${state.cpuReport.elapsedMicros} µs • Registro \$v0: ${state.cpuReport.resultV0} • PC final: ${state.cpuReport.finalPc} • ${state.cpuReport.mipsEstimate} MIPS",
                                color = ConsoleColors.AccentCyan,
                                fontSize = 12.sp
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun InfoMetricCard(title: String, value: String, modifier: Modifier = Modifier) {
    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(12.dp),
        color = ConsoleColors.ChassisPanel,
        border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
    ) {
        Column(modifier = Modifier.padding(14.dp)) {
            Text(text = title, color = ConsoleColors.TextSecondary, fontSize = 12.sp)
            Spacer(modifier = Modifier.height(4.dp))
            Text(
                text = value,
                color = ConsoleColors.TextPrimary,
                fontSize = 14.sp,
                fontWeight = FontWeight.Bold
            )
        }
    }
}
