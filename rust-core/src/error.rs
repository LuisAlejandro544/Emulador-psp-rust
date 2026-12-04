//! Módulo de errores del núcleo nativo.
//! Define tipos de error estructurados con `thiserror` para propagar fallos de lectura,
//! descompresión CSO, parseo PSF/ISO/PBP, carga ELF32, memoria o video OpenGL ES hacia JNI.

use thiserror::Error;

/// Errores posibles dentro del núcleo de emulación, memoria, ELF y video.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("Error de entrada/salida: {0}")]
    Io(#[from] std::io::Error),

    #[error("Formato de imagen no soportado o cabecera inválida: {0}")]
    InvalidFormat(String),

    #[error("Tabla de metadatos PARAM.SFO corrupta o inválida: {0}")]
    InvalidSfo(String),

    #[error("Error al descomprimir bloque CSO: {0}")]
    CsoDecompression(String),

    #[error("Error al cargar ejecutable ELF32: {0}")]
    ElfLoad(String),

    #[error("Error de video EGL / OpenGL ES: {0}")]
    Video(String),

    #[error("Archivo demasiado grande o límite de seguridad excedido: {0}")]
    LimitExceeded(String),
}

pub type CoreResult<T> = Result<T, CoreError>;
