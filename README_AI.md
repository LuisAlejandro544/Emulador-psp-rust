# README_AI.md — Guía Rápida para Asistentes y Flujo de Trabajo

## Cómo está pensado este repositorio
El usuario desarrolla y gestiona este proyecto principalmente desde su teléfono mediante GitHub y GitHub Actions, generando archivos `.apk` Debug instalables directamente.

## Puntos de entrada clave para continuar el desarrollo
- **Si trabajas en CPU / VFPU / Caché 333 MHz:**
  - Revisa `rust-core/src/cpu.rs` (caché directa de `65536` slots pre-decodificados, FPU COP1 y bucle con presupuesto `333 MHz` / `frame_cycle_budget()`).
  - Revisa `rust-core/src/vfpu.rs` (coprocesador vectorial COP2: 128 registros, matrices 4x4, prefijos S/T/D, `lv.q`/`sv.q`).
- **Si trabajas en ejecutables comerciales (`~PSP` / PRX), Kirk y HLE:**
  - Revisa `rust-core/src/prx_loader.rs` y `rust-core/src/elf_loader.rs` (motor Kirk AES-CBC/CMAC/SHA-1, `configure_kirk_keys_json`, descompresión RLZ/gzip/zlib, `resolve_prx_ptr` sin doble `base_bias`, `.lib.ent`, `.lib.stub`).
  - Revisa `rust-core/src/disc.rs` (`DiscImage` ISO/CSO en streaming real) y `rust-core/src/hle.rs` (`sceUmdUser`, `IoFileMgrForUser` para `disc0:/` y `ms0:/`, `sceUtilitySavedata*`, `ThreadManForUser` con esperas reales/callbacks, `sceDisplay`, `sceCtrl`).
- **Si trabajas en gráficos GE → OpenGL ES 3.0/3.2 y audio:**
  - Revisa `rust-core/src/ge.rs` (`GeEngine`: Display Lists, 2D `THROUGH`, pipeline 3D, Z-buffer, CLUT `T4`/`T8` en VRAM) y `rust-core/src/video.rs` (`nova-cpu-exec` + `on_frame_tick` + `nova-gles-render` sobre `ANativeWindow` con `glow`).
- **Si trabajas en compilación APK:**
  - `scripts/ensure-debug-keystore.sh` crea la firma Debug.
  - `scripts/build-rust.sh` invoca `cargo ndk` para 32 y 64 bits.
  - `.github/workflows/build-apk.yml` ejecuta las pruebas Rust, cachea dependencias y publica `NovaPortable-debug-apk`.

## Checklist antes de cerrar cualquier tarea
1. ¿Compila `rust-core` sin warnings en edición 2024 (Rust 1.100.1) para host y Android 32/64 bits?
2. ¿Se mantiene `jni 0.22` (`EnvUnowned` + `with_env`) sin APIs obsoletas de 0.21?
3. ¿Las pruebas unitarias (`cargo test` y `tsx --test`) reflejan los cambios realizados?
4. ¿El entorno web (`npm run build`) sigue compilando limpio?
