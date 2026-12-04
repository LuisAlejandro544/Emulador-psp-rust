# README_AI.md — Guía Rápida para Asistentes y Flujo de Trabajo

## Objetivo obligatorio para agentes de IA
**NovaPortable se desarrolla exclusivamente para ejecutar juegos comerciales reales, nunca demos ni homebrews de juguete.**
Cada módulo HLE, cargador PRX/Kirk, sincronización o códec multimedia debe implementarse pensando en binarios comerciales reales (`EBOOT.BIN` / `.prx` / `.iso` / `.cso`), diagnosticando bloqueos reales y evitando stubs vacíos sin comportamiento real.

## Cómo está pensado este repositorio
El usuario desarrolla y gestiona este proyecto principalmente desde su teléfono mediante GitHub y GitHub Actions, generando archivos `.apk` Debug instalables directamente.

## Puntos de entrada clave para continuar el desarrollo
- **Si trabajas en CPU / VFPU / Caché 333 MHz:**
  - Revisa `rust-core/src/cpu.rs` (caché directa de `65536` slots pre-decodificados, FPU COP1 y bucle con presupuesto `333 MHz` / `frame_cycle_budget()`).
  - Revisa `rust-core/src/vfpu.rs` (coprocesador vectorial COP2: 128 registros, matrices 4x4, prefijos S/T/D, `lv.q`/`sv.q`).
- **Si trabajas en ejecutables comerciales (`~PSP` / `EBOOT.BIN` / PRX), Kirk y HLE:**
  - Revisa `rust-core/src/prx_loader.rs` y `rust-core/src/elf_loader.rs` (Kirk `CMD1/4/5/7/8/10/11/14`, `fuse_id`, `mode_keys`, variantes `~PSP` `tag_type` `0..3`, `KL4E`/RLZ/gzip/zlib, `inspect_prx_memory_span`, `resolve_prx_ptr`, `.lib.ent`, `.lib.stub`).
  - Revisa `rust-core/src/disc.rs` (`DiscImage` ISO/CSO en streaming real) y `rust-core/src/hle.rs` (diagnósticos `dump_diagnostics_summary` + NIDs faltantes, `ModuleMgrForUser`, `sceRtc`, `InterruptManagerForUser`, `Mutex`/`MsgPipe`/`Vpl`/`Fpl`, `sceUmdUser`, `IoFileMgrForUser`, `sceUtilitySavedata*` / `Osk`, `sceDisplay`, `sceCtrl`).
- **Si trabajas en audio real y códecs comerciales (SIEMPRE Rust puro, NUNCA Oboe C++):**
  - Revisa `rust-core/src/audio.rs`: salida Android AAudio mediante `ndk::audio` + `ringbuf` SPSC lock-free (`nova-aaudio-out`), `sceAudio` (`SRC` + congestión), `sceSasCore` (VAG ADPCM + ADSR), `sceAtrac3plus` (`libatrac`), `sceMp3` (`nanomp3-core`) y `sceMpeg`/`scePsmf`/`scePsmfPlayer`.
- **Si trabajas en gráficos GE → OpenGL ES 3.0/3.2 y runtime:**
  - Revisa `rust-core/src/ge.rs` (`GeEngine`: Display Lists, 2D `THROUGH`, pipeline 3D, Z-buffer, CLUT `T4`/`T8` en VRAM) y `rust-core/src/video.rs` (`nova-cpu-exec` + `maybe_preempt_quantum` + `on_frame_tick` + lifecycle AAudio + `nova-gles-render` sobre `ANativeWindow` con `glow`).
- **Si trabajas en compilación APK:**
  - `scripts/ensure-debug-keystore.sh` crea la firma Debug.
  - `scripts/build-rust.sh` invoca `cargo ndk` para 32 y 64 bits (`--platform 26`).
  - `.github/workflows/build-apk.yml` ejecuta las pruebas Rust, cachea dependencias y publica `NovaPortable-debug-apk`.

## Checklist antes de cerrar cualquier tarea
1. ¿Compila `rust-core` sin warnings en edición 2024 (Rust 1.100.1) para host y Android 32/64 bits?
2. ¿Se mantiene `jni 0.22` (`EnvUnowned` + `with_env`) sin APIs obsoletas de 0.21 ni Oboe C++?
3. ¿Todas las dependencias añadidas usan licencias permisivas (`MIT` / `Apache-2.0` / `BSD` / `ISC`)?
4. ¿Las pruebas unitarias (`cargo test` y `tsx --test`) reflejan los cambios realizados y el objetivo son juegos comerciales reales?
5. ¿El entorno web (`npm run build`) sigue compilando limpio?
