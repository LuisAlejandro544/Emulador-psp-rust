# AI Context (`AI_CONTEXT.md`)

Este archivo resume las decisiones técnicas clave y restricciones del repositorio para mantener coherencia en futuras iteraciones.

## Stack y versiones fijadas
- **Rust:** `1.100.1` (`edition = "2024"`), con targets `aarch64-linux-android` (64 bits) y `armv7-linux-androideabi` (32 bits).
- **Android Toolchain:** AGP `9.5.3` (Kotlin integrado `2.4.20`), Gradle `9.6.0`, NDK `28.2.13676358`, `minSdk = 26`, `targetSdk = 35`, Jetpack Compose BOM `2026.11.01`.
- **Distribución:** APK instalable directamente o en tiendas de terceros (Debug firmado con `android/app/debug.keystore`).
- **Entorno web (`/src`):** Debe permanecer como un `Hello World` limpio para que el preview web compile sin errores.

## Arquitectura del núcleo nativo (`rust-core`)
1. **JNI (`jni = "0.22.4"`):** Usa `EnvUnowned<'local>` + `.with_env(|env| ...).resolve::<ThrowRuntimeExAndDefault>()` y `#[unsafe(no_mangle)]` (sintaxis Rust 2024).
2. **Memoria (`memory.rs`):** `MemoryBus` mapea `0x0001_0000` (Scratchpad 16 KiB), `0x0400_0000` (VRAM 2 MiB) y `0x0800_0000` (RAM 64 MiB), normalizando espejos uncached/kernel con `addr & 0x1FFF_FFFF`, soportando `RGB565`/`RGBA5551`/`RGBA4444`/`RGBA8888` y `code_generation` para coherencia de caché de instrucciones.
3. **CPU (`cpu.rs`) + VFPU (`vfpu.rs`):** Intérprete MIPS32r2 little-endian con **Branch Delay Slots**, Branch Likely (`BEQL`/`BNEL`), FPU (`COP1`), **VFPU (`COP2`)** completa (128 registros en 8 matrices 4x4, prefijos S/T/D, `vmmul`, `vtfm`, `vdot`, `vcmp`, `lv.q`/`sv.q`), caché directa de `65536` instrucciones pre-decodificadas y presupuesto de reloj de **333 MHz** (`5,550,000` ciclos/frame con adelanto en VBlank).
4. **Cargador ELF32 / PRX (`elf_loader.rs` + `prx_loader.rs`):** Basado en `goblin = "0.10.7"`. Soporta `ET_EXEC` y módulos relocalizables `ET_SCE_RELEXEC` (`0xFFA0`) con relocalizaciones `SHT_PRXRELOC`/`SHT_REL`, exportaciones `.lib.ent`, enlace dinámico de `.lib.stub`, inspección `~PSP` y descompresión gzip/zlib (los binarios cifrados por hardware Kirk reportan metadatos completos y requieren un módulo descifrado previo).
5. **HLE (`hle.rs`):** Despachador de `SYSCALL` para `sceDisplay`, `sceCtrl` (digital + analógico `0..255`), `ThreadManForUser` (hilos, semáforos, EventFlags, LwMutex), `SysMemUserForUser`, `ModuleMgrForUser` (`sceKernelLoadModule`/`StartModule`), `scePower` (222/333 MHz), `IoFileMgrForUser` (`disc0:/` síncrono y asíncrono), `sceUtility`, `sceGe_user` y `sceAudio`.
6. **Video y ejecución (`video.rs`):** **Nunca usa `Canvas` de Android.** Separa el hilo `nova-cpu-exec` del hilo `nova-gles-render`. Android pasa el `Surface` de `SurfaceView` por JNI (`ANativeWindow_fromSurface` mediante `ndk 0.9`). Rust inicializa EGL + **OpenGL ES 3.2** (fallback a **3.0**) y sube el framebuffer compartido `480x272` RGBA8888 mediante `glow` preservando relación 16:9.

## Restricciones de licencias y seguridad
- **Licencias permitidas:** Únicamente dependencias MIT, Apache-2.0, BSD o ISC. Prohibido agregar librerías GPL/LGPL/AGPL.
- **Marcas registradas:** No usar nombres comerciales protegidos ni claves propietarias de cifrado en nombres de archivos, paquetes (`com.novaportable.app`), crates (`nova_portable_core`) ni identificadores públicos.
- **Hilo principal Android:** Todas las lecturas SAF y llamadas JNI pesadas deben ejecutarse en Coroutines (`Dispatchers.IO` / `Dispatchers.Default`).
