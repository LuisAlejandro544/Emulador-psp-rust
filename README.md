# NovaPortable

Emulador portátil horizontal para Android (`.apk` Debug/Release) con núcleo nativo en **Rust 1.100.1** (Edición 2024), interfaz modular en Kotlin + Jetpack Compose y un entorno web mínimo (`Hello World`) para validación en navegador.

## Características actuales

- **Núcleo nativo en Rust 1.100.1 (32 y 64 bits ARM):**
  - Bus de memoria real (`memory.rs`): Scratchpad (16 KiB), VRAM (2 MiB) y RAM principal (64 MiB) con espejos uncached/kernel y decodificación de framebuffer (RGBA8888, RGB565, RGBA5551, RGBA4444).
  - CPU **MIPS32r2 + FPU (COP1) + VFPU (COP2)** con **Branch Delay Slots**, caché directa de instrucciones pre-decodificadas (`65536` slots) y reloj objetivo de **333 MHz** (`5.55M` ciclos/frame con adelanto en VBlank).
  - Cargador **ELF32 MIPS y módulos PRX (`ET_SCE_RELEXEC`)** (`elf_loader.rs` + `prx_loader.rs`) con motor criptográfico **Kirk en Rust puro** (AES-128-ECB/CBC/CMAC RFC 4493, SHA-1, CMD1/CMD4/CMD7, descrambled de cabecera `~PSP` por `tag` y carga opcional de `kirk_keys.json` vía SAF/JNI), descompresión gzip/zlib/RLZ y normalización `resolve_prx_ptr` que evita la doble suma de `base_bias` en tablas ya relocalizadas.
  - Motor gráfico **GE (`ge.rs` + `sceGe_user`)**: cola de Display Lists (`sceGeListEnQueue`, `UpdateStallAddr`, `ListSync`, `DrawSync`, `sceGeSetCallback`, `SIGNAL`/`FINISH`), modo `THROUGH` 2D (`SPRITES`/triángulos), pipeline 3D con matrices `WORLD`/`VIEW`/`PROJ`, prueba de profundidad, alfa/blending, texturas swizzled y paletas CLUT (`T4`/`T8`), escribiendo directamente a VRAM de `MemoryBus`.
  - Subsistema **HLE (`hle.rs`)** para `.lib.stub` y `SYSCALL`: `sceDisplay`, `sceCtrl`, **`ThreadManForUser`** con bloqueo real (`Delay`, `Semaphore`, `EventFlag`, `LwMutex`, `Sleep`/`Wakeup`, `WaitThreadEnd`), planificación por prioridad, timeouts y ejecución nativa de callbacks MIPS mediante trampolín `SYSCALL`; `SysMemUserForUser`, `sceDmac` (`sceDmacMemcpy`), `ModuleMgrForUser`, `scePower` (222/333 MHz), **`sceUmdUser`**, **`IoFileMgrForUser`** con lectura en streaming real (`disc0:/`) y almacenamiento persistente en Memory Stick virtual (**`ms0:/`** mapeado a `filesDir/memstick`), **`sceUtilitySavedata*`** (`InitStart`/`Update`/`GetStatus`/`ShutdownStart` sobre `ms0:/PSP/SAVEDATA/`) y `sceAudio`.
  - Lector de imágenes de disco (`disc.rs`, `cso.rs`, `pbp.rs`) con `DiscImage` en streaming para `.iso`/`.cso` (caché de directorios ISO-9660, descarte de `BOOT.BIN` vacíos rellenos de ceros) y extracción de `PARAM.SFO`, `ICON0.PNG`, `PIC1.PNG` y ejecutables `DATA.PSP`/`BOOT.BIN`/`EBOOT.BIN`.
  - Backend gráfico nativo **OpenGL ES 3.0 con detección automática a OpenGL ES 3.2** (`video.rs`) conectado directamente a `SurfaceView` mediante `ANativeWindow` + EGL + `glow` (sin `Canvas`), ejecutando la CPU en un hilo dedicado `nova-cpu-exec` con despacho de ticks HLE (`on_frame_tick`).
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
