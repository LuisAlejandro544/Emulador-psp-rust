# Roadmap de NovaPortable

> **Enfoque del proyecto:** NovaPortable se desarrolla exclusivamente para **ejecutar juegos comerciales reales** — nunca para demos ni homebrews simples.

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

## Fase 3 — HLE del sistema operativo, VFPU, PRX, Kirk y Disco Streaming (Completado)
- [x] Tabla de stubs/NIDs (`.lib.stub`), exportaciones (`.lib.ent`) y despacho `SYSCALL` en Rust (`ThreadManForUser`, `SysMemUserForUser`, `ModuleMgrForUser`, `scePower`, `sceUtility`).
- [x] Módulos PRX relocalizables (`ET_SCE_RELEXEC`, `SHT_PRXRELOC`/`SHT_REL`) con `resolve_prx_ptr` (corrección de doble reubicación de `base_bias`).
- [x] Motor criptográfico **Kirk en Rust puro** (AES-128-CBC/CMAC/SHA-1, CMD1/4/7, descrambled `~PSP` por `tag` + carga de `kirk_keys.json` vía SAF/JNI) y descompresión gzip/zlib/RLZ.
- [x] Coprocesador vectorial **VFPU (COP2)**: 128 registros en 8 matrices 4x4, prefijos S/T/D, `vmmul`, `vtfm`, `vdot`, `vcmp`, `lv.q`/`sv.q`.
- [x] Caché directa de instrucciones pre-decodificadas (`65536` slots) en hilo CPU dedicado con reloj objetivo de **333 MHz** y adelanto de ciclos idle.
- [x] HLE de pantalla (`sceDisplay`), controles (`sceCtrl`), unidad óptica (**`sceUmdUser`**) y lectura real de disco en streaming (`DiscImage` + `IoFileMgrForUser` + `sceIoDopen`/`Dread`/`Chdir` sin límite de 32 MiB).
- [x] Interfaz horizontal responsiva con manejo edge-to-edge de recortes de pantalla (`cutouts`) y popups con scroll.

## Fase 4 — Motor gráfico GE, Sincronización real de hilos y Guardado `ms0:/` (Completado)
- [x] Motor gráfico **GE (`ge.rs` + `sceGe_user`)**: cola de Display Lists, modo `THROUGH` 2D, transformaciones 3D (`WORLD`/`VIEW`/`PROJ`), Z-buffer, alpha blending, texturas swizzled y paletas CLUT (`T4`/`T8`) + `sceDmacMemcpy`.
- [x] Sincronización real de hilos (`ThreadManForUser`): esperas bloqueantes reales (`DelayThread`, `Semaphore`, `EventFlag`, `LwMutex`, `Sleep`/`Wakeup`, `WaitThreadEnd`), prioridades, timeouts y trampolín `SYSCALL` para callbacks MIPS nativos (UMD / GE / Kernel).
- [x] Memory Stick persistente (**`ms0:/`** sobre `filesDir/memstick`) con lectura/escritura/directorios reales en `IoFileMgrForUser` y soporte `sceUtilitySavedata*` (`PSP/SAVEDATA/`).

## Fase 5 — Arranque real `EBOOT.BIN`/PRX, Diagnóstico HLE comercial y Audio real en Rust puro (Completado)
- [x] Arranque comercial `EBOOT.BIN` y PRX: Kirk `CMD1`/`CMD4`/`CMD5`/`CMD7`/`CMD8`/`CMD10`/`CMD11` (SHA-1)/`CMD14`, `fuse_id`, `mode_keys`, variantes `~PSP` `tag_type` `0..3`, descompresión **KL4E** (Stored + Range Coder), cálculo exacto de span `PT_LOAD` (`inspect_prx_memory_span`) y `ModuleMgrForUser` (`LoadModuleBuffer`, `UnloadModule` con liberación real, `QueryModuleInfo`, `FindModuleByAddress`).
- [x] Diagnóstico exacto de bloqueos + HLE comercial obligatorio: conteo de NIDs faltantes con `$ra`, anillo de syscalls, detector de deadlocks (`dump_diagnostics_summary`), preempción cooperativa por quantum, `Mutex`, `MsgPipe`, `Vpl`, `Fpl`, `sceRtc`, `InterruptManagerForUser` (VBlank #30), `semaphore` (`sceUtilsBufferCopyWithRange`), `sceUtility` (`LoadAvModule`, `Osk`) y liberación real en `SysMemUserForUser`.
- [x] Audio real Android AAudio en **Rust puro (`ndk::audio` + `ringbuf`, sin Oboe C++)** y códecs multimedia comerciales: `sceAudio` (`SRC` + bloqueo), `sceSasCore` (32 voces + VAG ADPCM + ADSR), `sceAtrac3plus` (`libatrac` + RIFF parser + streaming), `sceMp3` (`nanomp3-core`) y `sceMpeg`/`scePsmf`/`scePsmfPlayer` (`PSMF` + PTS 90 kHz).

## Fase 6 — Aceleración GPU OpenGL ES, Video AVC real y JIT ARM64 (Siguiente)
- [ ] Aceleración por hardware de Display Lists GE directamente sobre shaders OpenGL ES 3.0/3.2 (FBO/texturas GPU).
- [ ] Decodificación hardware/software de streams de video H.264/AVC dentro de `.PMF` (`sceMpegAvcDecode`).
- [ ] Recompilador dinámico (JIT/Dynarec ARM64) para sostener 333 MHz en juegos 3D comerciales exigentes.
- [ ] *Save States* y perfiles de configuración por juego.
