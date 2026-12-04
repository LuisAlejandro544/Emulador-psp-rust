//! Analizador de imágenes de disco ISO-9660 y coordinador de formatos (`.iso`, `.cso`, `.pbp`).
//! Recorre el Descriptor Primario de Volumen (sector 16) y los registros de directorio ISO-9660
//! para localizar los metadatos (`PARAM.SFO`) y las carátulas (`ICON0.PNG`, `PIC1.PNG`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::FromRawFd;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::Serialize;

use crate::cso::CsoReader;
use crate::error::{CoreError, CoreResult};
use crate::pbp::{parse_pbp, parse_pbp_with_exec};
use crate::sfo::parse_sfo;

const SECTOR_SIZE: u64 = 2048;
const MAX_MEDIA_BYTES: usize = 4 * 1024 * 1024;
const MAX_EXEC_BYTES: usize = 32 * 1024 * 1024;

/// Resultado serializable a JSON enviado a Kotlin por JNI para poblar la biblioteca de juegos.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscInspectionResult {
    pub detected: bool,
    pub format: String,
    pub file_name: String,
    pub file_size_bytes: u64,
    pub title: String,
    pub disc_id: String,
    pub disc_version: String,
    pub system_ver: String,
    pub category: String,
    pub icon_png_base64: Option<String>,
    pub banner_png_base64: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone)]
struct IsoEntry {
    name: String,
    lba: u32,
    size: u32,
    is_dir: bool,
}

fn read_directory_entries<R: Read + Seek>(
    reader: &mut R,
    dir_lba: u32,
    dir_size: u32,
) -> CoreResult<Vec<IsoEntry>> {
    let clamped_size = (dir_size as usize).min(512 * 1024);
    reader.seek(SeekFrom::Start(dir_lba as u64 * SECTOR_SIZE))?;
    let mut buf = vec![0u8; clamped_size];
    reader.read_exact(&mut buf)?;

    let mut entries = Vec::new();
    let mut offset = 0usize;

    while offset < buf.len() {
        let rec_len = buf[offset] as usize;
        if rec_len == 0 {
            // Saltar relleno hasta el siguiente sector de 2048 bytes
            let next_sector = ((offset / SECTOR_SIZE as usize) + 1) * SECTOR_SIZE as usize;
            if next_sector <= offset || next_sector >= buf.len() {
                break;
            }
            offset = next_sector;
            continue;
        }
        if offset + rec_len > buf.len() || rec_len < 34 {
            break;
        }

        let rec = &buf[offset..offset + rec_len];
        let lba = u32::from_le_bytes(rec[2..6].try_into().unwrap());
        let size = u32::from_le_bytes(rec[10..14].try_into().unwrap());
        let flags = rec[25];
        let name_len = rec[32] as usize;

        if 33 + name_len <= rec.len() {
            let raw_name = &rec[33..33 + name_len];
            // Ignorar entradas especiales "." (0x00) y ".." (0x01)
            if raw_name != [0] && raw_name != [1] {
                let mut name = String::from_utf8_lossy(raw_name).to_string();
                if let Some((base, _ver)) = name.split_once(';') {
                    name = base.to_string();
                }
                entries.push(IsoEntry {
                    name,
                    lba,
                    size,
                    is_dir: (flags & 0x02) != 0,
                });
            }
        }

        offset += rec_len;
    }

    Ok(entries)
}

fn read_iso_file_bytes<R: Read + Seek>(
    reader: &mut R,
    entry: &IsoEntry,
) -> CoreResult<Vec<u8>> {
    let len = entry.size as usize;
    if len > MAX_MEDIA_BYTES {
        return Err(CoreError::LimitExceeded(format!(
            "Archivo {} supera {} bytes",
            entry.name, MAX_MEDIA_BYTES
        )));
    }
    reader.seek(SeekFrom::Start(entry.lba as u64 * SECTOR_SIZE))?;
    let mut out = vec![0u8; len];
    reader.read_exact(&mut out)?;
    Ok(out)
}

/// Inspecciona una imagen ISO-9660 estándar buscando la carpeta del sistema portátil y sus carátulas.
pub fn inspect_iso_reader<R: Read + Seek>(
    reader: &mut R,
    format_label: &str,
    file_name: &str,
    file_size_bytes: u64,
) -> CoreResult<DiscInspectionResult> {
    reader.seek(SeekFrom::Start(16 * SECTOR_SIZE))?;
    let mut pvd = [0u8; 2048];
    reader.read_exact(&mut pvd)?;

    if pvd[0] != 0x01 || &pvd[1..6] != b"CD001" {
        return Err(CoreError::InvalidFormat(
            "Descriptor Primario ISO-9660 (CD001) no encontrado".into(),
        ));
    }

    let volume_id = String::from_utf8_lossy(&pvd[40..72])
        .trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .to_string();
    // Registro raíz dentro del PVD en el byte 156
    let root_lba = u32::from_le_bytes(pvd[158..162].try_into().unwrap());
    let root_size = u32::from_le_bytes(pvd[166..170].try_into().unwrap());

    let root_entries = read_directory_entries(reader, root_lba, root_size)?;
    let game_dir = root_entries
        .iter()
        .find(|e| e.is_dir && e.name.eq_ignore_ascii_case("PSP_GAME"));

    let mut title = if volume_id.is_empty() {
        file_name.to_string()
    } else {
        volume_id
    };
    let mut disc_id = "UNKNOWN".to_string();
    let mut disc_version = "1.00".to_string();
    let mut system_ver = "1.00".to_string();
    let mut category = "GAME".to_string();
    let mut icon_png_base64 = None;
    let mut banner_png_base64 = None;

    if let Some(dir) = game_dir {
        let sub_entries = read_directory_entries(reader, dir.lba, dir.size)?;

        if let Some(sfo_entry) = sub_entries
            .iter()
            .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case("PARAM.SFO"))
            && let Ok(sfo_bytes) = read_iso_file_bytes(reader, sfo_entry)
            && let Ok(meta) = parse_sfo(&sfo_bytes)
        {
            if let Some(t) = meta.title {
                title = t;
            }
            if let Some(id) = meta.disc_id {
                disc_id = id;
            }
            if let Some(v) = meta.disc_version {
                disc_version = v;
            }
            if let Some(sv) = meta.system_ver {
                system_ver = sv;
            }
            if let Some(cat) = meta.category {
                category = cat;
            }
        }

        if let Some(icon_entry) = sub_entries
            .iter()
            .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case("ICON0.PNG"))
            && let Ok(bytes) = read_iso_file_bytes(reader, icon_entry)
            && bytes.starts_with(b"\x89PNG")
        {
            icon_png_base64 = Some(BASE64.encode(bytes));
        }

        if let Some(pic1_entry) = sub_entries
            .iter()
            .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case("PIC1.PNG"))
            && let Ok(bytes) = read_iso_file_bytes(reader, pic1_entry)
            && bytes.starts_with(b"\x89PNG")
        {
            banner_png_base64 = Some(BASE64.encode(bytes));
        }
    }

    Ok(DiscInspectionResult {
        detected: true,
        format: format_label.to_string(),
        file_name: file_name.to_string(),
        file_size_bytes,
        title,
        disc_id,
        disc_version,
        system_ver,
        category,
        icon_png_base64,
        banner_png_base64,
        error_message: None,
    })
}

/// Detecta automáticamente por firma mágica si el flujo es CISO, PBP o ISO-9660 y extrae sus datos.
pub fn inspect_any_reader<R: Read + Seek>(
    mut reader: R,
    file_name: &str,
    file_size_bytes: u64,
) -> CoreResult<DiscInspectionResult> {
    reader.seek(SeekFrom::Start(0))?;
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;

    if &magic == b"CISO" {
        let mut cso = CsoReader::open(reader)?;
        return inspect_iso_reader(&mut cso, "CSO", file_name, file_size_bytes);
    }

    if magic == [0x00, b'P', b'B', b'P'] {
        let pbp = parse_pbp(&mut reader)?;
        let fallback_title = file_name
            .rsplit_once('.')
            .map(|(stem, _)| stem.to_string())
            .unwrap_or_else(|| file_name.to_string());
        let (title, disc_id, disc_version, system_ver, category) = if let Some(sfo) = pbp.sfo {
            (
                sfo.title.unwrap_or(fallback_title),
                sfo.disc_id.unwrap_or_else(|| "HOMEBREW".into()),
                sfo.disc_version.unwrap_or_else(|| "1.00".into()),
                sfo.system_ver.unwrap_or_else(|| "1.00".into()),
                sfo.category.unwrap_or_else(|| "HB".into()),
            )
        } else {
            (
                fallback_title,
                "HOMEBREW".into(),
                "1.00".into(),
                "1.00".into(),
                "HB".into(),
            )
        };

        return Ok(DiscInspectionResult {
            detected: true,
            format: "PBP".into(),
            file_name: file_name.to_string(),
            file_size_bytes,
            title,
            disc_id,
            disc_version,
            system_ver,
            category,
            icon_png_base64: pbp.icon0_png.map(|b| BASE64.encode(b)),
            banner_png_base64: pbp.pic1_png.map(|b| BASE64.encode(b)),
            error_message: None,
        });
    }

    inspect_iso_reader(&mut reader, "ISO", file_name, file_size_bytes)
}

/// Recibe un File Descriptor duplicado desde Android SAF (`ParcelFileDescriptor.dup().detachFd()`)
/// y toma posesión del mismo para analizar el juego sin copiar gigabytes a memoria.
///
/// # Seguridad
/// El descriptor pasado debe ser un descriptor de archivo válido y de propiedad exclusiva para esta llamada.
pub unsafe fn inspect_raw_fd(
    fd: i32,
    file_name: &str,
    file_size_bytes: u64,
) -> DiscInspectionResult {
    if fd < 0 {
        return DiscInspectionResult {
            detected: false,
            format: "UNKNOWN".into(),
            file_name: file_name.to_string(),
            file_size_bytes,
            title: file_name.to_string(),
            disc_id: "ERROR".into(),
            disc_version: "-".into(),
            system_ver: "-".into(),
            category: "-".into(),
            icon_png_base64: None,
            banner_png_base64: None,
            error_message: Some("Descriptor de archivo inválido".into()),
        };
    }

    // `File::from_raw_fd` cerrará automáticamente este descriptor duplicado al salir del alcance.
    let file = unsafe { File::from_raw_fd(fd) };
    match inspect_any_reader(file, file_name, file_size_bytes) {
        Ok(res) => res,
        Err(err) => DiscInspectionResult {
            detected: false,
            format: "UNKNOWN".into(),
            file_name: file_name.to_string(),
            file_size_bytes,
            title: file_name.to_string(),
            disc_id: "UNREADABLE".into(),
            disc_version: "-".into(),
            system_ver: "-".into(),
            category: "-".into(),
            icon_png_base64: None,
            banner_png_base64: None,
            error_message: Some(err.to_string()),
        },
    }
}

fn read_iso_exec_bytes<R: Read + Seek>(reader: &mut R, entry: &IsoEntry) -> CoreResult<Vec<u8>> {
    let len = entry.size as usize;
    if len > MAX_EXEC_BYTES {
        return Err(CoreError::LimitExceeded(format!(
            "Ejecutable {} supera {} bytes",
            entry.name, MAX_EXEC_BYTES
        )));
    }
    reader.seek(SeekFrom::Start(entry.lba as u64 * SECTOR_SIZE))?;
    let mut out = vec![0u8; len];
    reader.read_exact(&mut out)?;
    Ok(out)
}

fn extract_boot_from_iso<R: Read + Seek>(reader: &mut R) -> CoreResult<Vec<u8>> {
    reader.seek(SeekFrom::Start(16 * SECTOR_SIZE))?;
    let mut pvd = [0u8; 2048];
    reader.read_exact(&mut pvd)?;
    if pvd[0] != 0x01 || &pvd[1..6] != b"CD001" {
        return Err(CoreError::InvalidFormat("Cabecera ISO-9660 no válida".into()));
    }

    let root_lba = u32::from_le_bytes(pvd[158..162].try_into().unwrap());
    let root_size = u32::from_le_bytes(pvd[166..170].try_into().unwrap());
    let root_entries = read_directory_entries(reader, root_lba, root_size)?;

    let game_dir = root_entries
        .iter()
        .find(|e| e.is_dir && e.name.eq_ignore_ascii_case("PSP_GAME"))
        .ok_or_else(|| CoreError::ElfLoad("Directorio de juego no encontrado en ISO".into()))?;

    let game_entries = read_directory_entries(reader, game_dir.lba, game_dir.size)?;
    let sys_dir = game_entries
        .iter()
        .find(|e| e.is_dir && e.name.eq_ignore_ascii_case("SYSDIR"))
        .ok_or_else(|| CoreError::ElfLoad("Directorio SYSDIR no encontrado en ISO".into()))?;

    let sys_entries = read_directory_entries(reader, sys_dir.lba, sys_dir.size)?;
    let boot_entry = sys_entries
        .iter()
        .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case("BOOT.BIN"));
    let eboot_entry = sys_entries
        .iter()
        .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case("EBOOT.BIN"));

    let boot_bytes = boot_entry.and_then(|e| read_iso_exec_bytes(reader, e).ok());
    if let Some(ref b) = boot_bytes
        && b.starts_with(b"\x7FELF")
    {
        return Ok(b.clone());
    }

    let eboot_bytes = eboot_entry.and_then(|e| read_iso_exec_bytes(reader, e).ok());
    if let Some(ref eb) = eboot_bytes
        && eb.starts_with(b"\x7FELF")
    {
        return Ok(eb.clone());
    }

    if let Some(b) = boot_bytes
        && !b.is_empty()
    {
        return Ok(b);
    }
    if let Some(eb) = eboot_bytes
        && !eb.is_empty()
    {
        return Ok(eb);
    }

    Err(CoreError::ElfLoad(
        "No se encontró BOOT.BIN ni EBOOT.BIN válido en SYSDIR".into(),
    ))
}

fn read_path_from_iso<R: Read + Seek>(reader: &mut R, rel_path: &str) -> CoreResult<Vec<u8>> {
    reader.seek(SeekFrom::Start(16 * SECTOR_SIZE))?;
    let mut pvd = [0u8; 2048];
    reader.read_exact(&mut pvd)?;
    if pvd[0] != 0x01 || &pvd[1..6] != b"CD001" {
        return Err(CoreError::InvalidFormat("Cabecera ISO-9660 no válida".into()));
    }

    let mut cur_lba = u32::from_le_bytes(pvd[158..162].try_into().unwrap());
    let mut cur_size = u32::from_le_bytes(pvd[166..170].try_into().unwrap());

    let parts: Vec<&str> = rel_path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(CoreError::InvalidFormat("Ruta disc0:/ vacía".into()));
    }

    for (idx, part) in parts.iter().enumerate() {
        let entries = read_directory_entries(reader, cur_lba, cur_size)?;
        let is_last = idx + 1 == parts.len();
        let found = entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(part) && e.is_dir == !is_last)
            .ok_or_else(|| CoreError::InvalidFormat(format!("Archivo no encontrado en disco: {part}")))?;
        if is_last {
            return read_iso_exec_bytes(reader, found);
        }
        cur_lba = found.lba;
        cur_size = found.size;
    }

    Err(CoreError::InvalidFormat("Ruta no resuelta en disco".into()))
}

/// Lee un archivo interno (`PSP_GAME/...`) desde un `File` ISO o CSO para `sceIoOpen`.
pub fn read_disc_path_from_file(file: &mut File, rel_path: &str) -> CoreResult<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;

    if &magic == b"CISO" {
        let mut cso = CsoReader::open(file)?;
        return read_path_from_iso(&mut cso, rel_path);
    }

    read_path_from_iso(file, rel_path)
}

/// Extrae los bytes del ejecutable principal desde un archivo `.pbp`, `.cso` o `.iso`.
pub fn extract_boot_executable_reader<R: Read + Seek>(mut reader: R) -> CoreResult<Vec<u8>> {
    reader.seek(SeekFrom::Start(0))?;
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;

    if &magic == b"CISO" {
        let mut cso = CsoReader::open(reader)?;
        return extract_boot_from_iso(&mut cso);
    }

    if magic == [0x00, b'P', b'B', b'P'] {
        let pbp = parse_pbp_with_exec(&mut reader, true)?;
        return pbp
            .data_psp
            .ok_or_else(|| CoreError::ElfLoad("El archivo PBP no contiene DATA.PSP".into()));
    }

    extract_boot_from_iso(&mut reader)
}

/// Toma propiedad de un File Descriptor duplicado desde Android SAF y extrae su ejecutable.
///
/// # Seguridad
/// El descriptor pasado debe ser válido y exclusivo para esta llamada.
pub unsafe fn extract_boot_executable_fd(fd: i32) -> CoreResult<Vec<u8>> {
    if fd < 0 {
        return Err(CoreError::InvalidFormat("Descriptor de archivo inválido".into()));
    }
    let file = unsafe { File::from_raw_fd(fd) };
    extract_boot_executable_reader(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn write_dir_record(buf: &mut Vec<u8>, lba: u32, size: u32, is_dir: bool, name: &[u8]) {
        let mut rec_len = 33 + name.len();
        if rec_len % 2 != 0 {
            rec_len += 1;
        }
        let start = buf.len();
        buf.resize(start + rec_len, 0);
        buf[start] = rec_len as u8;
        buf[start + 2..start + 6].copy_from_slice(&lba.to_le_bytes());
        buf[start + 10..start + 14].copy_from_slice(&size.to_le_bytes());
        buf[start + 25] = if is_dir { 0x02 } else { 0x00 };
        buf[start + 32] = name.len() as u8;
        buf[start + 33..start + 33 + name.len()].copy_from_slice(name);
    }

    #[test]
    fn inspects_synthetic_iso9660_with_icon() {
        // Construir imagen ISO mínima de 24 sectores (48 KB)
        let mut iso = vec![0u8; 24 * 2048];
        let pvd = &mut iso[16 * 2048..17 * 2048];
        pvd[0] = 0x01;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[40..49].copy_from_slice(b"NOVA_GAME");
        // Root dir en sector 18
        pvd[158..162].copy_from_slice(&18u32.to_le_bytes());
        pvd[166..170].copy_from_slice(&2048u32.to_le_bytes());

        // Directorio raíz en sector 18 apuntando a PSP_GAME en sector 19
        let mut root_dir = Vec::new();
        write_dir_record(&mut root_dir, 18, 2048, true, &[0]);
        write_dir_record(&mut root_dir, 19, 2048, true, b"PSP_GAME");
        iso[18 * 2048..18 * 2048 + root_dir.len()].copy_from_slice(&root_dir);

        // Icono PNG de prueba en sector 20
        let fake_png = b"\x89PNG\r\n\x1a\nTEST_COVER";
        iso[20 * 2048..20 * 2048 + fake_png.len()].copy_from_slice(fake_png);

        let mut game_dir = Vec::new();
        write_dir_record(&mut game_dir, 19, 2048, true, &[0]);
        write_dir_record(&mut game_dir, 20, fake_png.len() as u32, false, b"ICON0.PNG;1");
        iso[19 * 2048..19 * 2048 + game_dir.len()].copy_from_slice(&game_dir);

        let result = inspect_any_reader(Cursor::new(iso), "demo.iso", 24 * 2048)
            .expect("should inspect synthetic iso");
        assert!(result.detected);
        assert_eq!(result.format, "ISO");
        assert_eq!(result.title, "NOVA_GAME");
        assert!(result.icon_png_base64.is_some());
        let decoded = BASE64.decode(result.icon_png_base64.unwrap()).unwrap();
        assert_eq!(decoded, fake_png);
    }
}
