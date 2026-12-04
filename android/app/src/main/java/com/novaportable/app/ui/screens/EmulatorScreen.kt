package com.novaportable.app.ui.screens

import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.Memory
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import com.novaportable.app.ui.EmulatorUiState
import com.novaportable.app.ui.theme.ConsoleColors
import kotlin.math.hypot
import kotlin.math.roundToInt

private object GamepadBits {
    const val SELECT = 0x0001
    const val START = 0x0008
    const val UP = 0x0010
    const val RIGHT = 0x0020
    const val DOWN = 0x0040
    const val LEFT = 0x0080
    const val L = 0x0100
    const val R = 0x0200
    const val TRIANGLE = 0x1000
    const val CIRCLE = 0x2000
    const val CROSS = 0x4000
    const val SQUARE = 0x8000
}

/**
 * Pantalla 2 (Emulador): Usa un `SurfaceView` nativo conectado directamente por EGL / OpenGL ES
 * (3.2 con fallback automático a 3.0) en Rust mediante `ANativeWindow`, evitando por completo `Canvas`.
 * Incluye controles táctiles multi-touch completos (gatillos L/R, cruceta D-Pad, palanca analógica,
 * botones de acción △ ○ ✕ □, SELECT y START) con combinación simultánea de bits hacia `sceCtrl`.
 */
@Composable
fun EmulatorScreen(
    state: EmulatorUiState,
    onSurfaceAttached: (Surface) -> Unit,
    onSurfaceResized: (Int, Int) -> Unit,
    onSurfaceDetached: () -> Unit,
    onInputStateChange: (mask: Int, analogX: Int, analogY: Int) -> Unit,
    onRunRustTest: () -> Unit,
    onStopGame: () -> Unit,
    onGoLibrary: () -> Unit
) {
    var lastPressedButton by remember { mutableStateOf("Ninguno") }
    var showQuickMenu by remember { mutableStateOf(false) }

    val activeButtons = remember { mutableStateMapOf<String, Int>() }
    var analogX by remember { mutableIntStateOf(128) }
    var analogY by remember { mutableIntStateOf(128) }

    fun dispatchInput() {
        var combined = 0
        for (bit in activeButtons.values) {
            combined = combined or bit
        }
        onInputStateChange(combined, analogX, analogY)
    }

    fun updateButton(key: String, label: String, bit: Int, pressed: Boolean) {
        if (pressed) {
            activeButtons[key] = bit
            lastPressedButton = label
        } else {
            activeButtons.remove(key)
        }
        dispatchInput()
    }

    DisposableEffect(Unit) {
        onDispose {
            activeButtons.clear()
            onInputStateChange(0, 128, 128)
        }
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(
                Brush.radialGradient(
                    colors = listOf(ConsoleColors.ChassisPanel, ConsoleColors.ChassisDeep)
                )
            )
            .padding(10.dp)
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            // Barra superior de gatillos L / R y estado de OpenGL ES 3.0/3.2
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                ShoulderTouchButton(
                    label = "L",
                    pressed = activeButtons.containsKey("L"),
                    onPressChange = { p -> updateButton("L", "L", GamepadBits.L, p) }
                )

                Surface(
                    modifier = Modifier
                        .weight(1f, fill = false)
                        .padding(horizontal = 8.dp),
                    shape = RoundedCornerShape(10.dp),
                    color = ConsoleColors.ChassisCard,
                    border = BorderStroke(1.dp, ConsoleColors.ChassisBorder)
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Text(
                            text = state.runningGame?.title ?: "Monitor OpenGL ES",
                            color = ConsoleColors.TextPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Bold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false)
                        )
                        if (state.settings.showTelemetryOverlay) {
                            Text(
                                text = "${state.videoStatus.detectedApi} • ${state.settings.resolutionScale}x • Input: $lastPressedButton",
                                color = ConsoleColors.AccentCyan,
                                fontSize = 12.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                        OutlinedButton(
                            onClick = { showQuickMenu = true },
                            border = BorderStroke(1.dp, ConsoleColors.AccentAmber)
                        ) {
                            Icon(
                                Icons.Default.Menu,
                                contentDescription = "Menú rápido",
                                tint = ConsoleColors.AccentAmber,
                                modifier = Modifier.size(16.dp)
                            )
                            Spacer(modifier = Modifier.width(4.dp))
                            Text("Menú", color = ConsoleColors.AccentAmber, fontSize = 12.sp, maxLines = 1, softWrap = false)
                        }
                    }
                }

                ShoulderTouchButton(
                    label = "R",
                    pressed = activeButtons.containsKey("R"),
                    onPressChange = { p -> updateButton("R", "R", GamepadBits.R, p) }
                )
            }

            Spacer(modifier = Modifier.height(8.dp))

            // Zona central horizontal: D-Pad + Stick analógico | SurfaceView GLES | Botones △ ○ ✕ □ + START
            Row(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                if (state.settings.showOnScreenControls) {
                    Column(
                        modifier = Modifier
                            .width(152.dp)
                            .fillMaxHeight(),
                        verticalArrangement = Arrangement.SpaceEvenly,
                        horizontalAlignment = Alignment.CenterHorizontally
                    ) {
                        // Cruceta D-Pad multi-touch
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(2.dp)
                        ) {
                            TouchPadButton(
                                symbol = "▲",
                                pressed = activeButtons.containsKey("UP"),
                                accentColor = ConsoleColors.AccentCyan,
                                sizeDp = 40,
                                onPressChange = { p -> updateButton("UP", "Arriba", GamepadBits.UP, p) }
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(26.dp)) {
                                TouchPadButton(
                                    symbol = "◀",
                                    pressed = activeButtons.containsKey("LEFT"),
                                    accentColor = ConsoleColors.AccentCyan,
                                    sizeDp = 40,
                                    onPressChange = { p -> updateButton("LEFT", "Izquierda", GamepadBits.LEFT, p) }
                                )
                                TouchPadButton(
                                    symbol = "▶",
                                    pressed = activeButtons.containsKey("RIGHT"),
                                    accentColor = ConsoleColors.AccentCyan,
                                    sizeDp = 40,
                                    onPressChange = { p -> updateButton("RIGHT", "Derecha", GamepadBits.RIGHT, p) }
                                )
                            }
                            TouchPadButton(
                                symbol = "▼",
                                pressed = activeButtons.containsKey("DOWN"),
                                accentColor = ConsoleColors.AccentCyan,
                                sizeDp = 40,
                                onPressChange = { p -> updateButton("DOWN", "Abajo", GamepadBits.DOWN, p) }
                            )
                        }

                        // Stick analógico portátil interactivo (0..255, centro 128)
                        AnalogStickPad(
                            onAnalogMove = { x, y ->
                                analogX = x
                                analogY = y
                                if (x != 128 || y != 128) {
                                    lastPressedButton = "Stick($x,$y)"
                                }
                                dispatchInput()
                            }
                        )

                        MiniTouchButton(
                            label = "SELECT",
                            pressed = activeButtons.containsKey("SELECT"),
                            onPressChange = { p -> updateButton("SELECT", "SELECT", GamepadBits.SELECT, p) }
                        )
                    }
                }

                // Marco panorámico 16:9 conectado directamente a SurfaceView -> ANativeWindow -> Rust EGL/GLES
                Surface(
                    modifier = Modifier
                        .weight(1f)
                        .aspectRatio(16f / 9f),
                    shape = RoundedCornerShape(14.dp),
                    color = Color.Black,
                    border = BorderStroke(2.dp, ConsoleColors.ChassisBorder),
                    shadowElevation = 10.dp
                ) {
                    Box(modifier = Modifier.fillMaxSize()) {
                        AndroidView(
                            modifier = Modifier.fillMaxSize(),
                            factory = { context ->
                                SurfaceView(context).apply {
                                    holder.addCallback(object : SurfaceHolder.Callback {
                                        override fun surfaceCreated(holder: SurfaceHolder) {
                                            onSurfaceAttached(holder.surface)
                                        }

                                        override fun surfaceChanged(
                                            holder: SurfaceHolder,
                                            format: Int,
                                            width: Int,
                                            height: Int
                                        ) {
                                            onSurfaceResized(width, height)
                                        }

                                        override fun surfaceDestroyed(holder: SurfaceHolder) {
                                            onSurfaceDetached()
                                        }
                                    })
                                }
                            }
                        )

                        Column(
                            modifier = Modifier
                                .align(Alignment.TopStart)
                                .padding(10.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp)
                        ) {
                            Surface(
                                shape = RoundedCornerShape(8.dp),
                                color = ConsoleColors.ChassisDeep.copy(alpha = 0.78f),
                                border = BorderStroke(1.dp, ConsoleColors.AccentEmerald.copy(alpha = 0.7f))
                            ) {
                                Text(
                                    text = "${state.videoStatus.detectedApi} | ${state.videoStatus.glRenderer}",
                                    color = ConsoleColors.AccentEmerald,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                                )
                            }

                            state.loadedElfReport?.let { elf ->
                                Surface(
                                    shape = RoundedCornerShape(8.dp),
                                    color = ConsoleColors.ChassisDeep.copy(alpha = 0.8f),
                                    border = BorderStroke(
                                        1.dp,
                                        if (elf.loaded) ConsoleColors.AccentCyan else ConsoleColors.AccentAmber
                                    )
                                ) {
                                    Text(
                                        text = elf.message,
                                        color = ConsoleColors.TextPrimary,
                                        fontSize = 11.sp,
                                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                                    )
                                }
                            }
                        }

                        if (state.runningGame == null) {
                            Button(
                                onClick = onGoLibrary,
                                modifier = Modifier
                                    .align(Alignment.BottomCenter)
                                    .padding(bottom = 12.dp),
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = ConsoleColors.AccentAmber,
                                    contentColor = ConsoleColors.ChassisDeep
                                )
                            ) {
                                Text("Elegir Juego en Biblioteca", fontWeight = FontWeight.Bold)
                            }
                        }
                    }
                }

                if (state.settings.showOnScreenControls) {
                    Column(
                        modifier = Modifier
                            .width(152.dp)
                            .fillMaxHeight(),
                        verticalArrangement = Arrangement.SpaceEvenly,
                        horizontalAlignment = Alignment.CenterHorizontally
                    ) {
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(4.dp)
                        ) {
                            TouchPadButton(
                                symbol = "△",
                                pressed = activeButtons.containsKey("TRIANGLE"),
                                accentColor = ConsoleColors.AccentEmerald,
                                sizeDp = 44,
                                onPressChange = { p -> updateButton("TRIANGLE", "Triángulo", GamepadBits.TRIANGLE, p) }
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
                                TouchPadButton(
                                    symbol = "□",
                                    pressed = activeButtons.containsKey("SQUARE"),
                                    accentColor = Color(0xFFD977E6),
                                    sizeDp = 44,
                                    onPressChange = { p -> updateButton("SQUARE", "Cuadrado", GamepadBits.SQUARE, p) }
                                )
                                TouchPadButton(
                                    symbol = "○",
                                    pressed = activeButtons.containsKey("CIRCLE"),
                                    accentColor = ConsoleColors.AccentRose,
                                    sizeDp = 44,
                                    onPressChange = { p -> updateButton("CIRCLE", "Círculo", GamepadBits.CIRCLE, p) }
                                )
                            }
                            TouchPadButton(
                                symbol = "✕",
                                pressed = activeButtons.containsKey("CROSS"),
                                accentColor = ConsoleColors.AccentCyan,
                                sizeDp = 44,
                                onPressChange = { p -> updateButton("CROSS", "Cruz", GamepadBits.CROSS, p) }
                            )
                        }

                        MiniTouchButton(
                            label = "START",
                            pressed = activeButtons.containsKey("START"),
                            onPressChange = { p -> updateButton("START", "START", GamepadBits.START, p) }
                        )
                    }
                }
            }
        }

        if (showQuickMenu) {
            Dialog(onDismissRequest = { showQuickMenu = false }) {
                Surface(
                    shape = RoundedCornerShape(16.dp),
                    color = ConsoleColors.ChassisPanel,
                    border = BorderStroke(1.5.dp, ConsoleColors.ChassisBorder)
                ) {
                    Column(
                        modifier = Modifier.padding(20.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Text(
                            text = "Menú Rápido de Emulación",
                            color = ConsoleColors.TextPrimary,
                            fontSize = 18.sp,
                            fontWeight = FontWeight.Bold
                        )
                        Button(
                            onClick = {
                                onRunRustTest()
                                showQuickMenu = false
                            },
                            modifier = Modifier.fillMaxWidth(),
                            colors = ButtonDefaults.buttonColors(
                                containerColor = ConsoleColors.AccentCyan,
                                contentColor = ConsoleColors.ChassisDeep
                            )
                        ) {
                            Icon(Icons.Default.Memory, contentDescription = null)
                            Spacer(modifier = Modifier.width(8.dp))
                            Text("Ejecutar Test CPU en Rust", fontWeight = FontWeight.Bold)
                        }
                        Button(
                            onClick = {
                                showQuickMenu = false
                                onStopGame()
                            },
                            modifier = Modifier.fillMaxWidth(),
                            colors = ButtonDefaults.buttonColors(
                                containerColor = ConsoleColors.AccentRose,
                                contentColor = Color.White
                            )
                        ) {
                            Icon(Icons.Default.Stop, contentDescription = null)
                            Spacer(modifier = Modifier.width(8.dp))
                            Text("Detener y Volver a Biblioteca", fontWeight = FontWeight.Bold)
                        }
                        OutlinedButton(
                            onClick = { showQuickMenu = false },
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Text("Reanudar", color = ConsoleColors.TextPrimary)
                        }
                    }
                }
            }
        }
    }
}

private fun Modifier.multiTouchHold(
    key: Any,
    onPressChange: (Boolean) -> Unit
): Modifier = pointerInput(key) {
    awaitEachGesture {
        awaitFirstDown(requireUnconsumed = false)
        onPressChange(true)
        try {
            do {
                val event = awaitPointerEvent()
            } while (event.changes.any { it.pressed })
        } finally {
            onPressChange(false)
        }
    }
}

@Composable
private fun ShoulderTouchButton(
    label: String,
    pressed: Boolean,
    onPressChange: (Boolean) -> Unit
) {
    Surface(
        modifier = Modifier.multiTouchHold(label, onPressChange),
        shape = RoundedCornerShape(10.dp),
        color = if (pressed) ConsoleColors.AccentAmber.copy(alpha = 0.28f) else ConsoleColors.ChassisCard,
        border = BorderStroke(
            if (pressed) 2.dp else 1.dp,
            if (pressed) ConsoleColors.AccentAmber else ConsoleColors.ChassisBorder
        )
    ) {
        Text(
            text = label,
            color = if (pressed) ConsoleColors.AccentAmber else ConsoleColors.TextPrimary,
            fontWeight = FontWeight.Bold,
            fontSize = 14.sp,
            modifier = Modifier.padding(horizontal = 26.dp, vertical = 8.dp)
        )
    }
}

@Composable
private fun TouchPadButton(
    symbol: String,
    pressed: Boolean,
    accentColor: Color,
    sizeDp: Int,
    onPressChange: (Boolean) -> Unit
) {
    Surface(
        shape = CircleShape,
        color = if (pressed) accentColor.copy(alpha = 0.30f) else ConsoleColors.ChassisCard.copy(alpha = 0.92f),
        border = BorderStroke(
            if (pressed) 2.dp else 1.5.dp,
            if (pressed) accentColor else ConsoleColors.ChassisBorder
        ),
        modifier = Modifier
            .size(sizeDp.dp)
            .multiTouchHold(symbol, onPressChange)
    ) {
        Box(contentAlignment = Alignment.Center) {
            Text(
                text = symbol,
                color = if (pressed) accentColor else ConsoleColors.TextPrimary,
                fontSize = 15.sp,
                fontWeight = FontWeight.Bold
            )
        }
    }
}

@Composable
private fun AnalogStickPad(
    onAnalogMove: (x: Int, y: Int) -> Unit
) {
    var knobOffset by remember { mutableStateOf(Offset.Zero) }
    val isActive = knobOffset != Offset.Zero

    Surface(
        shape = CircleShape,
        color = ConsoleColors.ChassisDeep.copy(alpha = 0.9f),
        border = BorderStroke(
            1.5.dp,
            if (isActive) ConsoleColors.AccentAmber else ConsoleColors.ChassisBorder
        ),
        modifier = Modifier
            .size(72.dp)
            .pointerInput(Unit) {
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    var pointerId = down.id
                    fun updateFromPosition(pos: Offset) {
                        val center = Offset(size.width / 2f, size.height / 2f)
                        val maxRadius = (size.width / 2f) * 0.65f
                        val delta = pos - center
                        val dist = hypot(delta.x, delta.y)
                        val clamped = if (dist > maxRadius && dist > 0f) {
                            delta * (maxRadius / dist)
                        } else {
                            delta
                        }
                        knobOffset = clamped
                        val nx = ((clamped.x / maxRadius) * 127f + 128f).roundToInt().coerceIn(0, 255)
                        val ny = ((clamped.y / maxRadius) * 127f + 128f).roundToInt().coerceIn(0, 255)
                        onAnalogMove(nx, ny)
                    }
                    updateFromPosition(down.position)
                    try {
                        while (true) {
                            val event = awaitPointerEvent()
                            val active = event.changes.firstOrNull { it.id == pointerId }
                                ?: event.changes.firstOrNull { it.pressed }
                            if (active == null || !active.pressed) {
                                break
                            }
                            pointerId = active.id
                            updateFromPosition(active.position)
                            active.consume()
                        }
                    } finally {
                        knobOffset = Offset.Zero
                        onAnalogMove(128, 128)
                    }
                }
            }
    ) {
        Box(contentAlignment = Alignment.Center) {
            Surface(
                shape = CircleShape,
                color = if (isActive) ConsoleColors.AccentAmber.copy(alpha = 0.35f) else ConsoleColors.ChassisCard,
                border = BorderStroke(1.5.dp, if (isActive) ConsoleColors.AccentAmber else ConsoleColors.TextSecondary),
                modifier = Modifier
                    .offset {
                        IntOffset(knobOffset.x.roundToInt(), knobOffset.y.roundToInt())
                    }
                    .size(34.dp)
            ) {}
        }
    }
}

@Composable
private fun MiniTouchButton(
    label: String,
    pressed: Boolean,
    onPressChange: (Boolean) -> Unit
) {
    Surface(
        modifier = Modifier.multiTouchHold(label, onPressChange),
        shape = RoundedCornerShape(8.dp),
        color = if (pressed) ConsoleColors.AccentCyan.copy(alpha = 0.25f) else ConsoleColors.ChassisCard,
        border = BorderStroke(1.dp, if (pressed) ConsoleColors.AccentCyan else ConsoleColors.ChassisBorder)
    ) {
        Text(
            text = label,
            color = if (pressed) ConsoleColors.AccentCyan else ConsoleColors.TextSecondary,
            fontSize = 10.sp,
            fontWeight = FontWeight.Bold,
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 5.dp)
        )
    }
}
