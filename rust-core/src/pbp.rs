//! Analizador del formato contenedor `PBP` (`\0PBP`, usado en binarios y homebrew portátiles).
//! Extrae `PARAM.SFO`, `ICON0.PNG` (carátula) y `PIC1.PNG` (fondo) usando la tabla de 8 offsets de 32 bits.

use std::io::{Read, Seek, SeekFrom};
use crate::error::{CoreError, CoreResult};
use crate::sfo::{SfoMetadata, parse_sfo};

const PBP_MAGIC: [u8; 4] = [0x00, b'P', b'B', b'P'];
const MAX_MEDIA_BYTES: usize = 4 * 1024 * 1024;

/// Datos extraídos de un archivo `.pbp`.
#[derive(Debug, Clone)]
pub struct PbpContents {
    pub sfo: Option<SfoMetadata>,
    pub icon0_png: Option<Vec<u8>>,
    pub pic1_png: Option<Vec<u8>>,
    pub data_psp: Option<Vec<u8>>,
}

const MAX_EXEC_BYTES: usize = 32 * 1024 * 1024;

/// Inspecciona un lector posicionable que contiene un archivo `.pbp`.
pub fn parse_pbp<R: Read + Seek>(reader: &mut R) -> CoreResult<PbpContents> {
    parse_pbp_with_exec(reader, false)
}

/// Inspecciona un archivo `.pbp` y opcionalmente extrae su ejecutable `DATA.PSP` (sección 6).
pub fn parse_pbp_with_exec<R: Read + Seek>(
    reader: &mut R,
    include_executable: bool,
) -> CoreResult<PbpContents> {
    reader.seek(SeekFrom::Start(0))?;
    let mut header = [0u8; 40];
    reader.read_exact(&mut header)?;

    if header[0..4] != PBP_MAGIC {
        return Err(CoreError::InvalidFormat("Cabecera PBP inválida".into()));
    }

    let file_len = reader.seek(SeekFrom::End(0))? as usize;
    let mut offsets = [0usize; 8];
    for (i, slot) in offsets.iter_mut().enumerate() {
        let pos = 8 + i * 4;
        *slot = u32::from_le_bytes(header[pos..pos + 4].try_into().unwrap()) as usize;
    }

    let read_section = |reader: &mut R, idx: usize, max_bytes: usize| -> CoreResult<Option<Vec<u8>>> {
        let start = offsets[idx];
        let end = if idx + 1 < offsets.len() {
            offsets[idx + 1]
        } else {
            file_len
        };
        if start >= end || end > file_len {
            return Ok(None);
        }
        let len = end - start;
        if len > max_bytes {
            return Err(CoreError::LimitExceeded(
                "Sección PBP excede tamaño máximo permitido".into(),
            ));
        }
        reader.seek(SeekFrom::Start(start as u64))?;
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        Ok(Some(buf))
    };

    // Índice 0: PARAM.SFO, Índice 1: ICON0.PNG, Índice 4: PIC1.PNG, Índice 6: DATA.PSP
    let sfo_bytes = read_section(reader, 0, MAX_MEDIA_BYTES)?;
    let sfo = match sfo_bytes {
        Some(ref bytes) if !bytes.is_empty() => parse_sfo(bytes).ok(),
        _ => None,
    };
    let icon0_png = read_section(reader, 1, MAX_MEDIA_BYTES)?.filter(|b| b.starts_with(b"\x89PNG"));
    let pic1_png = read_section(reader, 4, MAX_MEDIA_BYTES)?.filter(|b| b.starts_with(b"\x89PNG"));
    let data_psp = if include_executable {
        read_section(reader, 6, MAX_EXEC_BYTES)?
    } else {
        None
    };

    Ok(PbpContents {
        sfo,
        icon0_png,
        pic1_png,
        data_psp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn extracts_icon_from_pbp_container() {
        let fake_sfo = b"BAD"; // sfo opcional
        let fake_png = b"\x89PNG\r\n\x1a\nFAKE_ICON_BYTES";
        let header_size = 40u32;
        let off_sfo = header_size;
        let off_icon = off_sfo + fake_sfo.len() as u32;
        let off_rest = off_icon + fake_png.len() as u32;

        let mut pbp = Vec::new();
        pbp.extend_from_slice(&PBP_MAGIC);
        pbp.extend_from_slice(&0x0001_0000u32.to_le_bytes());
        // 8 offsets
        pbp.extend_from_slice(&off_sfo.to_le_bytes());
        pbp.extend_from_slice(&off_icon.to_le_bytes());
        for _ in 0..6 {
            pbp.extend_from_slice(&off_rest.to_le_bytes());
        }
        pbp.extend_from_slice(fake_sfo);
        pbp.extend_from_slice(fake_png);

        let parsed = parse_pbp(&mut Cursor::new(pbp)).expect("parse pbp");
        assert_eq!(parsed.icon0_png.as_deref(), Some(fake_png.as_slice()));
    }
}
