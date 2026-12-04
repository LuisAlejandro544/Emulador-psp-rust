# README_AI.md — Guía Rápida para Asistentes y Flujo de Trabajo

## Cómo está pensado este repositorio
El usuario desarrolla y gestiona este proyecto principalmente desde su teléfono mediante GitHub y GitHub Actions, generando archivos `.apk` Debug instalables directamente.

## Puntos de entrada clave para continuar el desarrollo
- **Si trabajas en CPU / VFPU / Caché 333 MHz:**
  - Revisa `rust-core/src/cpu.rs` (caché directa de `65536` slots pre-decodificados, FPU COP1 y bucle con presupuesto `333 MHz` / `frame_cycle_budget()`).
  - Revisa `rust-core/src/vfpu.rs` (coprocesador vectorial COP2: 128 registros, matrices 4x4, prefijos S/T/D, `lv.q`/`sv.q`).
- **Si trabajas en ejecutables comerciales (`~PSP` / PRX) y HLE:**
  - Revisa `rust-core/src/prx_loader.rs` y `rust-core/src/elf_loader.rs` (relocalizaciones `ET_SCE_RELEXEC`, `.lib.ent`, `.lib.stub`, parser `~PSP`).
  - Revisa `rust-core/src/hle.rs` (`ModuleMgrForUser`, `scePower`, `ThreadManForUser`, `IoFileMgrForUser` asíncrono, `sceDisplay`, `sceCtrl`).
- **Si trabajas en gráficos 3D (Display Lists GE → OpenGL ES 3.0/3.2):**
  - Revisa `rust-core/src/video.rs` (`nova-cpu-exec` + `nova-gles-render` sobre `ANativeWindow` con `glow`) y conecta `sceGeListEnQueue` en `hle.rs` con un traductor de Display Lists hacia OpenGL ES.
- **Si trabajas en compilación APK:**
  - `scripts/ensure-debug-keystore.sh` crea la firma Debug.
  - `scripts/build-rust.sh` invoca `cargo ndk` para 32 y 64 bits.
  - `.github/workflows/build-apk.yml` ejecuta las pruebas Rust, cachea dependencias y publica `NovaPortable-debug-apk`.

## Checklist antes de cerrar cualquier tarea
1. ¿Compila `rust-core` sin warnings en edición 2024 (Rust 1.100.1) para host y Android 32/64 bits?
2. ¿Se mantiene `jni 0.22` (`EnvUnowned` + `with_env`) sin APIs obsoletas de 0.21?
3. ¿Las pruebas unitarias (`cargo test` y `tsx --test`) reflejan los cambios realizados?
4. ¿El entorno web (`npm run build`) sigue compilando limpio?
