# NovaPortable

Emulador portátil horizontal para Android (`.apk` Debug/Release) desarrollado específicamente para **ejecutar juegos comerciales reales** (no demos ni homebrews simples), con núcleo nativo en **Rust 1.100.1** (Edición 2024), interfaz modular en Kotlin + Jetpack Compose y un entorno web mínimo (`Hello World`) para validación en navegador.

## Características actuales

- **Núcleo nativo en Rust 1.100.1 (32 y 64 bits ARM):**
  - Bus de memoria real (`memory.rs`): Scratchpad (16 KiB), VRAM (2 MiB) y RAM principal (64 MiB) con espejos uncached/kernel y decodificación de framebuffer (RGBA8888, RGB565, RGBA5551, RGBA4444).
  - CPU **MIPS32r2 + FPU (COP1) + VFPU (COP2)** con **Branch Delay Slots**, caché directa de instrucciones pre-decodificadas (`65536` slots) y reloj objetivo de **333 MHz** (`5.55M` ciclos/frame con preempción cooperativa por quantum).
  - Cargador comercial **ELF32 MIPS y módulos PRX (`ET_SCE_RELEXEC`)** (`elf_loader.rs` + `prx_loader.rs`) con cálculo exacto de memoria `PT_LOAD` (`inspect_prx_memory_span`), motor criptográfico **Kirk en Rust puro** (`CMD1`/`CMD4`/`CMD5`/`CMD7`/`CMD8`/`CMD10`/`CMD11` SHA-1/`CMD14` PRNG, `fuse_id`, `mode_keys`, variantes `~PSP` `tag_type` `0..3` y carga de `kirk_keys.json` vía SAF/JNI), descompresión gzip/zlib/RLZ/**KL4E** y normalización `resolve_prx_ptr`.
  - Motor gráfico **GE (`ge.rs` + `sceGe_user`)**: cola de Display Lists (`sceGeListEnQueue`, `UpdateStallAddr`, `ListSync`, `DrawSync`, `sceGeSetCallback`, `SIGNAL`/`FINISH`), modo `THROUGH` 2D, pipeline 3D con matrices `WORLD`/`VIEW`/`PROJ`, prueba de profundidad, alfa/blending, texturas swizzled y paletas CLUT (`T4`/`T8`).
  - Subsistema **HLE comercial y diagnóstico (`hle.rs`)**: registro exacto de NIDs faltantes con `$ra`, anillo de syscalls y detección de deadlocks (`dump_diagnostics_summary`); despacho para `sceDisplay` (`IsVblank`, `GetAccumulatedHcount`), `sceCtrl`, **`ThreadManForUser`** (`Mutex`, `LwMutex`, `MsgPipe`, `Vpl`, `Fpl`, `Semaphore`, `EventFlag`, `Delay`, `Sleep`, `WaitThreadEnd` y callbacks MIPS), `SysMemUserForUser` (liberación real en heap, `DevkitVersion`, `Printf`), `sceRtc`, **`InterruptManagerForUser`** (VBlank #30), `semaphore` (`sceUtilsBufferCopyWithRange`), `ModuleMgrForUser` (`LoadModuleBuffer`, `UnloadModule`, `QueryModuleInfo`, `FindModuleByAddress`), `sceDmac`, `scePower`, `sceUmdUser`, **`IoFileMgrForUser`** (`disc0:/` + `ms0:/`), **`sceUtility`** (`Savedata*`, `MsgDialog*`, `Osk*`, `LoadAvModule`).
  - **Audio real en Rust puro y códecs comerciales (`audio.rs`):** salida Android AAudio de baja latencia mediante **`ndk::audio` + `ringbuf` SPSC lock-free (sin Oboe C++)**, mezclador **`sceAudio`** (8 canales + `SRC` + bloqueo), sintetizador **`sceSasCore`** (32 voces + VAG ADPCM + ADSR), decodificador **`sceAtrac3plus`** (`libatrac` + RIFF/WAVE + streaming), decodificador **`sceMp3`** (`nanomp3-core`) y demuxer **`sceMpeg`/`scePsmf`/`scePsmfPlayer`** (PTS 90 kHz).
  - Lector de imágenes de disco (`disc.rs`, `cso.rs`, `pbp.rs`) con `DiscImage` en streaming para `.iso`/`.cso` y extracción de `PARAM.SFO`, `ICON0.PNG`, `PIC1.PNG` y ejecutables `DATA.PSP`/`BOOT.BIN`/`EBOOT.BIN`.
  - Backend gráfico nativo **OpenGL ES 3.0 con detección automática a OpenGL ES 3.2** (`video.rs`) conectado directamente a `SurfaceView` mediante `ANativeWindow` + EGL + `glow` (sin `Canvas`), con hilos dedicados `nova-cpu-exec`, `nova-gles-render` y `nova-aaudio-out`.
- **App Android horizontal (`sensorLandscape`):**
  - Modo inmersivo edge-to-edge con manejo de recortes de pantalla (`WindowInsets.safeDrawing` y fondo `#0A0F17`), barra superior responsiva en móviles, inicialización automática de `ms0:/` en almacenamiento privado y popups desplazables.
  - Selector de carpeta persistente vía Storage Access Framework (SAF) con detección automática de `kirk_keys.json` y escaneo en segundo plano con Coroutines (`Dispatchers.IO`).
  - Cuatro pantallas separadas: **Juegos**, **Emulador** (con controles táctiles multi-touch L/R, cruceta, stick analógico, △ ○ ✕ □, SELECT/START), **Núcleo Rust** y **Ajustes**, más popups modales contextuales.
- **CI/CD automático en GitHub Actions:**
  - Compila un **APK Debug** con caché de Rust/Gradle, descarga de dependencias (`cargo fetch`), pruebas unitarias (`cargo check` / `cargo test` / `cargo clean`) y generación automática de firma Debug (`scripts/ensure-debug-keystore.sh`).

## Documentación del proyecto

- `ROADMAP.md` — Fases de evolución del emulador.
- `STRUCTURE.md` — Árbol completo de archivos y responsabilidades.
- `AI_CONTEXT.md` — Contexto técnico, invariantes y decisiones arquitectónicas.
- `AGENTS.md` — Reglas estrictas para agentes de desarrollo sobre este repositorio.
- `README_AI.md` — Guía rápida de arranque y flujo para asistentes y colaboradores.
