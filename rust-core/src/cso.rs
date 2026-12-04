//! Lector de imágenes comprimidas `CISO` (`.cso`) con acceso aleatorio (`Read + Seek`).
//! Descomprime bloques Deflate bajo demanda usando `flate2` (backend `miniz_oxide` bajo licencia MIT/Apache-2.0)
//! manteniendo en caché el último bloque descomprimido para recorrer el sistema ISO-9660 sin cargar todo el juego en RAM.

use std::io::{self, Read, Seek, SeekFrom};
use flate2::read::DeflateDecoder;
use crate::error::{CoreError, CoreResult};

const CISO_MAGIC: [u8; 4] = *b"CISO";
const UNCOMPRESSED_FLAG: u32 = 0x8000_0000;

/// Lector transparente de archivos `.cso` que expone una interfaz `Read + Seek` como un `.iso` plano.
pub struct CsoReader<R: Read + Seek> {
    inner: R,
    total_bytes: u64,
    block_size: u32,
    align: u8,
    index: Vec<u32>,
    position: u64,
    cached_block_idx: Option<usize>,
    cached_block_data: Vec<u8>,
}

impl<R: Read + Seek> CsoReader<R> {
    /// Abre un archivo `.cso`, valida la cabecera CISO y carga la tabla de índices de sectores.
    pub fn open(mut inner: R) -> CoreResult<Self> {
        inner.seek(SeekFrom::Start(0))?;
        let mut header = [0u8; 24];
        inner.read_exact(&mut header)?;

        if header[0..4] != CISO_MAGIC {
            return Err(CoreError::InvalidFormat("Cabecera CISO inválida".into()));
        }

        let total_bytes = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let block_size = u32::from_le_bytes(header[16..20].try_into().unwrap());
        let align = header[21];

        if block_size == 0 || block_size > 1024 * 1024 {
            return Err(CoreError::InvalidFormat("Tamaño de bloque CSO inválido".into()));
        }

        let block_count = total_bytes.div_ceil(block_size as u64) as usize;
        if block_count > 4_000_000 {
            return Err(CoreError::LimitExceeded("Tabla CSO excede el límite permitido".into()));
        }

        // La tabla contiene (block_count + 1) entradas u32 para conocer el tamaño de cada bloque.
        let mut raw_index = vec![0u8; (block_count + 1) * 4];
        inner.read_exact(&mut raw_index)?;
        let index: Vec<u32> = raw_index
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();

        Ok(Self {
            inner,
            total_bytes,
            block_size,
            align,
            index,
            position: 0,
            cached_block_idx: None,
            cached_block_data: vec![0u8; block_size as usize],
        })
    }

    fn load_block(&mut self, block_idx: usize) -> io::Result<()> {
        if self.cached_block_idx == Some(block_idx) {
            return Ok(());
        }
        if block_idx + 1 >= self.index.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Índice de bloque CSO fuera de rango",
            ));
        }

        let raw_entry = self.index[block_idx];
        let next_entry = self.index[block_idx + 1];
        let is_uncompressed = (raw_entry & UNCOMPRESSED_FLAG) != 0;

        let start_offset = ((raw_entry & 0x7FFF_FFFF) as u64) << self.align;
        let end_offset = ((next_entry & 0x7FFF_FFFF) as u64) << self.align;
        if end_offset < start_offset {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Offset CSO inconsistente",
            ));
        }
        let compressed_len = (end_offset - start_offset) as usize;

        self.inner.seek(SeekFrom::Start(start_offset))?;

        if is_uncompressed {
            self.cached_block_data.resize(self.block_size as usize, 0);
            let to_read = compressed_len.min(self.block_size as usize);
            self.inner.read_exact(&mut self.cached_block_data[..to_read])?;
            if to_read < self.block_size as usize {
                self.cached_block_data[to_read..].fill(0);
            }
        } else {
            let mut compressed = vec![0u8; compressed_len];
            self.inner.read_exact(&mut compressed)?;
            let mut decoder = DeflateDecoder::new(&compressed[..]);
            self.cached_block_data.clear();
            decoder.read_to_end(&mut self.cached_block_data)?;
            if self.cached_block_data.len() < self.block_size as usize {
                self.cached_block_data.resize(self.block_size as usize, 0);
            }
        }

        self.cached_block_idx = Some(block_idx);
        Ok(())
    }
}

impl<R: Read + Seek> Read for CsoReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.total_bytes || buf.is_empty() {
            return Ok(0);
        }

        let mut total_read = 0usize;
        let bs = self.block_size as u64;

        while total_read < buf.len() && self.position < self.total_bytes {
            let block_idx = (self.position / bs) as usize;
            let offset_in_block = (self.position % bs) as usize;
            self.load_block(block_idx)?;

            let available_in_block = self.cached_block_data.len().saturating_sub(offset_in_block);
            let remaining_file = (self.total_bytes - self.position) as usize;
            let chunk = (buf.len() - total_read)
                .min(available_in_block)
                .min(remaining_file);

            if chunk == 0 {
                break;
            }

            buf[total_read..total_read + chunk]
                .copy_from_slice(&self.cached_block_data[offset_in_block..offset_in_block + chunk]);
            self.position += chunk as u64;
            total_read += chunk;
        }

        Ok(total_read)
    }
}

impl<R: Read + Seek> Seek for CsoReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next: i64 = match pos {
            SeekFrom::Start(offset) => offset as i64,
            SeekFrom::Current(delta) => (self.position as i64).saturating_add(delta),
            SeekFrom::End(delta) => (self.total_bytes as i64).saturating_add(delta),
        };
        if next < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Posición negativa en CsoReader",
            ));
        }
        self.position = next as u64;
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    use std::io::{Cursor, Write};

    #[test]
    fn reads_and_seeks_compressed_cso_blocks() {
        let block_size = 2048usize;
        let mut original = vec![0xAAu8; block_size * 2];
        original[123] = 0x42;
        original[block_size + 512] = 0x99;

        // Comprimir bloque 0 y dejar bloque 1 sin comprimir
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&original[0..block_size]).unwrap();
        let comp0 = encoder.finish().unwrap();
        let raw1 = &original[block_size..block_size * 2];

        let header_and_index_size = 24 + 3 * 4;
        let off0 = header_and_index_size as u32;
        let off1 = off0 + comp0.len() as u32;
        let off2 = off1 + raw1.len() as u32;

        let mut cso = Vec::new();
        cso.extend_from_slice(b"CISO");
        cso.extend_from_slice(&24u32.to_le_bytes());
        cso.extend_from_slice(&(original.len() as u64).to_le_bytes());
        cso.extend_from_slice(&(block_size as u32).to_le_bytes());
        cso.push(1); // version
        cso.push(0); // align
        cso.extend_from_slice(&[0u8; 2]);
        // Tabla de índices (bloque 0 comprimido, bloque 1 sin comprimir)
        cso.extend_from_slice(&off0.to_le_bytes());
        cso.extend_from_slice(&(off1 | UNCOMPRESSED_FLAG).to_le_bytes());
        cso.extend_from_slice(&off2.to_le_bytes());
        cso.extend_from_slice(&comp0);
        cso.extend_from_slice(raw1);

        let mut reader = CsoReader::open(Cursor::new(cso)).expect("open cso");
        reader.seek(SeekFrom::Start(block_size as u64 + 512)).unwrap();
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).unwrap();
        assert_eq!(byte[0], 0x99);

        reader.seek(SeekFrom::Start(123)).unwrap();
        reader.read_exact(&mut byte).unwrap();
        assert_eq!(byte[0], 0x42);
    }
}
