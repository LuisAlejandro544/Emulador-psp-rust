# AI Context (`AI_CONTEXT.md`)

Este archivo resume las decisiones técnicas clave y restricciones del repositorio para mantener coherencia en futuras iteraciones.

## Stack y versiones fijadas
- **Rust:** `1.100.1` (`edition = "2024"`), con targets `aarch64-linux-android` (64 bits) y `armv7-linux-androideabi` (32 bits).
- **Android Toolchain:** AGP `9.5.3` (Kotlin integrado `2.4.20`), Gradle `9.6.0`, NDK `28.2.13676358`, `minSdk = 26`, `targetSdk = 35`, Jetpack Compose BOM `2026.11.01`.
- **Distribución:** APK instalable directamente o en tiendas de terceros (Debug firmado con `android/app/debug.keystore`).
- **Entorno web (`/src`):** Debe permanecer como un `Hello World` limpio para que el preview web compile sin errores.

## Arquitectura del núcleo nativo (`rust-core`)
1. **JNI (`jni = "0.22.4"`):** Usa `EnvUnowned<'local>` + `.with_env(|env| ...).resolve::<ThrowRuntimeExAndDefault>()` y `#[unsafe(no_mangle)]` (sintaxis Rust 2024). Incluye `nativeConfigureKirkKeys` (`kirk_keys.json` vía SAF) y `nativeSetMemstickRoot` (`ms0:/` en `filesDir/memstick`).
2. **Memoria (`memory.rs`):** `MemoryBus` mapea `0x0001_0000` (Scratchpad 16 KiB), `0x0400_0000` (VRAM 2 MiB) y `0x0800_0000` (RAM 64 MiB), normalizando espejos uncached/kernel con `addr & 0x1FFF_FFFF`, soportando `RGB565`/`RGBA5551`/`RGBA4444`/`RGBA8888` y `code_generation` para coherencia de caché de instrucciones.
3. **CPU (`cpu.rs`) + VFPU (`vfpu.rs`):** Intérprete MIPS32r2 little-endian con **Branch Delay Slots**, Branch Likely (`BEQL`/`BNEL`), FPU (`COP1`), **VFPU (`COP2`)** completa (128 registros en 8 matrices 4x4, prefijos S/T/D, `vmmul`, `vtfm`, `vdot`, `vcmp`, `lv.q`/`sv.q`), caché directa de `65536` instrucciones pre-decodificadas y presupuesto de reloj de **333 MHz** (`5,550,000` ciclos/frame con adelanto en VBlank y saltos en hilos en espera).
4. **Cargador ELF32 / PRX y Kirk (`elf_loader.rs` + `prx_loader.rs`):** Basado en `goblin = "0.10.7"`. Soporta `ET_EXEC` y módulos relocalizables `ET_SCE_RELEXEC` (`0xFFA0`) con relocalizaciones `SHT_PRXRELOC`/`SHT_REL` (`R_MIPS_16/32/26/HI16/LO16/GPREL16`), `resolve_prx_ptr` (evita la doble suma de `base_bias` en `.lib.ent`/`.lib.stub`), enlace dinámico de stubs, descompresión gzip/zlib/RLZ y motor criptográfico **Kirk en Rust puro** (AES-128-ECB/CBC/CMAC RFC 4493, SHA-1, CMD1/CMD4/CMD7, descrambled `~PSP` por `tag`). Sin claves propietarias embebidas: se configuran externamente vía `kirk_keys.json`.
5. **Disco en streaming (`disc.rs` + `cso.rs`):** `DiscImage` abstrae ISO plano y CSO comprimido con caché de directorios ISO-9660 y lectura directa por rangos (`read_range_at`) sin límite de 32 MiB ni carga completa del archivo en RAM. Descarta `BOOT.BIN` vacíos (ceros) para recurrir a `EBOOT.BIN`.
6. **Motor gráfico GE (`ge.rs`) y HLE (`hle.rs`):** `GeEngine` procesa Display Lists (`sceGeListEnQueue`, `UpdateStallAddr`, `ListSync`, `DrawSync`, `sceGeSetCallback`, `SIGNAL`/`FINISH`) con modo `THROUGH` 2D, matrices `WORLD`/`VIEW`/`PROJ`, Z-buffer, alpha blending, texturas swizzled y paletas CLUT (`T4`/`T8`) directamente sobre VRAM. `HleState` despacha `SYSCALL` para `sceDisplay`, `sceCtrl`, **`ThreadManForUser`** (bloqueo real por `Delay`/semáforos/`EventFlag`/`LwMutex`/`Sleep`/`WaitThreadEnd`, prioridad, timeouts y ejecución real de callbacks MIPS vía trampolín `SYSCALL`), `SysMemUserForUser`, `sceDmac` (`sceDmacMemcpy`), `ModuleMgrForUser`, `scePower`, `sceUmdUser`, **`IoFileMgrForUser`** híbrido (`disc0:/` en streaming + **`ms0:/`** persistente en disco host), **`sceUtilitySavedata*`** (`ms0:/PSP/SAVEDATA/`), `sceUtilityMsgDialog*` y `sceAudio`.
7. **Video e UI Android (`video.rs` + `MainActivity.kt`):** **Nunca usa `Canvas` de Android.** Separa `nova-cpu-exec` (que invoca `hle.on_frame_tick`) de `nova-gles-render` (`ANativeWindow` + EGL + OpenGL ES 3.2/3.0 vía `glow`). La UI usa `WindowCompat.setDecorFitsSystemWindows(window, false)`, `WindowInsets.safeDrawing` sobre fondo `#0A0F17` y diseños responsivos (`BoxWithConstraints`) para pantallas horizontales de teléfonos y tablets.

## Restricciones de licencias y seguridad
- **Licencias permitidas:** Únicamente dependencias MIT, Apache-2.0, BSD o ISC. Prohibido agregar librerías GPL/LGPL/AGPL.
- **Marcas registradas:** No usar nombres comerciales protegidos ni claves propietarias de cifrado en nombres de archivos, paquetes (`com.novaportable.app`), crates (`nova_portable_core`) ni identificadores públicos.
- **Hilo principal Android:** Todas las lecturas SAF y llamadas JNI pesadas deben ejecutarse en Coroutines (`Dispatchers.IO` / `Dispatchers.Default`).
