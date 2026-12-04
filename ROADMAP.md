# Roadmap de NovaPortable

## Fase 1 — Cimientos nativos y biblioteca (Completado)
- [x] Proyecto Rust **1.100.1** (Edición 2024) compilado para `armeabi-v7a` (32 bits) y `arm64-v8a` (64 bits).
- [x] Escáner de carpetas Android SAF con extracción nativa en Rust de `.iso`, `.cso` (Deflate) y `.pbp`.
- [x] Lectura de `PARAM.SFO`, carátulas `ICON0.PNG` y fondos `PIC1.PNG`.
- [x] Interfaz Jetpack Compose estrictamente horizontal (`sensorLandscape`) con 4 pantallas modulares.
- [x] Pipeline de GitHub Actions para APK Debug con caché y firma Debug automática.

## Fase 2 — Base de ejecución y salida GPU (Completado)
- [x] Bus de memoria completo (`MemoryBus`: Scratchpad 16 KiB, VRAM 2 MiB, RAM 64 MiB y espejos).
- [x] Núcleo CPU MIPS32r2 con **Branch Delay Slots** reales, FPU (COP1) y set de instrucciones ampliado.
- [x] Cargador **ELF32 MIPS** (`goblin`) integrado con `.pbp` (`DATA.PSP`) y `.iso`/`.cso` (`BOOT.BIN`).
- [x] Renderizado nativo **EGL + OpenGL ES 3.0 con detección automática a 3.2** sobre `SurfaceView` / `ANativeWindow` (sin `Canvas`).

## Fase 3 — HLE del sistema operativo, VFPU, PRX y 333 MHz (Completado)
- [x] Tabla de stubs/NIDs (`.lib.stub`), exportaciones (`.lib.ent`) y despacho `SYSCALL` en Rust (`ThreadManForUser`, `SysMemUserForUser`, `ModuleMgrForUser`, `scePower`, `sceUtility`).
- [x] Módulos PRX relocalizables (`ET_SCE_RELEXEC`, `SHT_PRXRELOC`/`SHT_REL`), análisis de cabeceras `~PSP` y descompresión gzip/zlib.
- [x] Coprocesador vectorial **VFPU (COP2)**: 128 registros en 8 matrices 4x4, prefijos S/T/D, `vmmul`, `vtfm`, `vdot`, `vcmp`, `lv.q`/`sv.q`.
- [x] Caché directa de instrucciones pre-decodificadas (`65536` slots) en hilo CPU dedicado con reloj objetivo de **333 MHz** y adelanto de ciclos idle.
- [x] HLE de pantalla (`sceDisplay` multi-formato), controles (`sceCtrl` multi-touch + stick analógico) y disco `disc0:/` síncrono y asíncrono (`sceIo*Async`).

## Fase 4 — Motor 3D GE, Audio y Rendimiento Nativo (Siguiente)
- [ ] Traductor de Display Lists 3D (GE) hacia OpenGL ES 3.0/3.2 (`sceGeListEnQueue`, texturas CLUT/swizzled, vértices y matrices).
- [ ] Recompilador dinámico (JIT/Dynarec ARM64) para sostener 333 MHz nativos en juegos 3D pesados.
- [ ] Salida de audio PCM / ATRAC3+ de baja latencia (Oboe / `AudioTrack`).
- [ ] Descifrado externo / soporte configurable de módulos comerciales cifrados y *Save States*.
