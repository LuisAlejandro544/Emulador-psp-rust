# NovaPortable

Emulador portátil horizontal para Android (`.apk` Debug/Release) con núcleo nativo en **Rust 1.100.1** (Edición 2024), interfaz modular en Kotlin + Jetpack Compose y un entorno web mínimo (`Hello World`) para validación en navegador.

## Características actuales

- **Núcleo nativo en Rust 1.100.1 (32 y 64 bits ARM):**
  - Bus de memoria real (`memory.rs`): Scratchpad (16 KiB), VRAM (2 MiB) y RAM principal (64 MiB) con espejos uncached/kernel y decodificación de framebuffer (RGBA8888, RGB565, RGBA5551, RGBA4444).
  - CPU **MIPS32r2 + FPU (COP1) + VFPU (COP2)** con **Branch Delay Slots**, caché directa de instrucciones pre-decodificadas (`65536` slots) y reloj objetivo de **333 MHz** (`5.55M` ciclos/frame con adelanto en VBlank).
  - Cargador **ELF32 MIPS y módulos PRX (`ET_SCE_RELEXEC`)** (`elf_loader.rs` + `prx_loader.rs`) con relocalizaciones `SHT_PRXRELOC`/`SHT_REL`, exportaciones `.lib.ent`, parser de cabeceras `~PSP` y descompresión gzip/zlib cuando no están cifradas por hardware.
  - Subsistema **HLE (`hle.rs`)** para `.lib.stub` y `SYSCALL`: `sceDisplay`, `sceCtrl`, `ThreadManForUser` (hilos, semáforos, EventFlags, LwMutex), `SysMemUserForUser`, `ModuleMgrForUser`, `scePower` (222/333 MHz), `IoFileMgrForUser` (`disc0:/` síncrono y asíncrono), `sceUtility`, `sceGe_user` y `sceAudio`.
  - Lector de imágenes de disco (`.iso`, `.cso` con descompresión Deflate `flate2` y `.pbp`) con extracción de `PARAM.SFO`, `ICON0.PNG`, `PIC1.PNG` y ejecutables `DATA.PSP`/`BOOT.BIN`/`EBOOT.BIN`.
  - Backend gráfico nativo **OpenGL ES 3.0 con detección automática a OpenGL ES 3.2** (`video.rs`) conectado directamente a `SurfaceView` mediante `ANativeWindow` + EGL + `glow` (sin `Canvas`), ejecutando la CPU en un hilo dedicado `nova-cpu-exec`.
- **App Android horizontal (`sensorLandscape`):**
  - Selector de carpeta persistente vía Storage Access Framework (SAF) y escaneo con Coroutines (`Dispatchers.IO`).
  - Cuatro pantallas separadas: **Juegos**, **Emulador** (con controles táctiles multi-touch L/R, cruceta, stick analógico, △ ○ ✕ □, SELECT/START), **Núcleo Rust** y **Ajustes**, más popups modales contextuales.
- **CI/CD automático en GitHub Actions:**
  - Compila un **APK Debug** con caché de Rust/Gradle, descarga de dependencias (`cargo fetch`), pruebas unitarias (`cargo check` / `cargo test` / `cargo clean`) y generación automática de firma Debug (`scripts/ensure-debug-keystore.sh`).

## Documentación del proyecto

- `ROADMAP.md` — Fases de evolución del emulador.
- `STRUCTURE.md` — Árbol completo de archivos y responsabilidades.
- `AI_CONTEXT.md` — Contexto técnico, invariantes y decisiones arquitectónicas.
- `AGENTS.md` — Reglas estrictas para agentes de desarrollo sobre este repositorio.
- `README_AI.md` — Guía rápida de arranque y flujo para asistentes y colaboradores.
