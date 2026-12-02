//! Minimal ISO 9660 reader (ECMA-119): Primary Volume Descriptor + directory listing.
//! First step towards porting parts of libcdio's libiso9660 to Rust.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

pub const SECTOR_SIZE: u64 = 2048;
const PVD_SECTOR: u64 = 16;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// No Primary Volume Descriptor ("CD001", type 1) found.
    NotIso9660,
    /// A directory record was shorter than its fixed header.
    BadRecord,
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::NotIso9660 => write!(f, "not an ISO 9660 image (no primary volume descriptor)"),
            Error::BadRecord => write!(f, "malformed directory record"),
        }
    }
}

impl std::error::Error for Error {}

/// A parsed directory record (ECMA-119 section 9.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirRecord {
    pub name: String,
    pub extent_lba: u32,
    pub size: u32,
    pub is_dir: bool,
}

#[derive(Debug, Clone)]
pub struct PrimaryVolumeDescriptor {
    pub system_id: String,
    pub volume_id: String,
    pub volume_space_size: u32, // in logical blocks
    pub logical_block_size: u16,
    pub root: DirRecord,
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// ISO 9660 "a-characters" fields are space padded.
fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches([' ', '\0']).to_string()
}

pub fn parse_dir_record(b: &[u8]) -> Result<DirRecord, Error> {
    if b.len() < 34 || (b[0] as usize) > b.len() || b[0] < 34 {
        return Err(Error::BadRecord);
    }
    let name_len = b[32] as usize;
    if 33 + name_len > b[0] as usize {
        return Err(Error::BadRecord);
    }
    let raw = &b[33..33 + name_len];
    let name = match raw {
        [0] => ".".to_string(),
        [1] => "..".to_string(),
        _ => String::from_utf8_lossy(raw).to_string(),
    };
    Ok(DirRecord {
        name,
        extent_lba: le32(b, 2),
        size: le32(b, 10),
        is_dir: b[25] & 0x02 != 0,
    })
}

pub struct Iso<R: Read + Seek> {
    reader: R,
    pub pvd: PrimaryVolumeDescriptor,
}

impl Iso<File> {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, Error> {
        Iso::new(File::open(path)?)
    }
}

impl<R: Read + Seek> Iso<R> {
    pub fn new(mut reader: R) -> Result<Self, Error> {
        // Volume descriptors start at sector 16; scan until the terminator (type 255).
        let mut sector = [0u8; SECTOR_SIZE as usize];
        let mut lba = PVD_SECTOR;
        loop {
            reader.seek(SeekFrom::Start(lba * SECTOR_SIZE))?;
            reader.read_exact(&mut sector).map_err(|_| Error::NotIso9660)?;
            if &sector[1..6] != b"CD001" {
                return Err(Error::NotIso9660);
            }
            match sector[0] {
                1 => break,
                255 => return Err(Error::NotIso9660),
                _ => lba += 1,
            }
        }
        let pvd = PrimaryVolumeDescriptor {
            system_id: text(&sector[8..40]),
            volume_id: text(&sector[40..72]),
            volume_space_size: le32(&sector, 80),
            logical_block_size: u16::from_le_bytes([sector[128], sector[129]]),
            root: parse_dir_record(&sector[156..190])?,
        };
        Ok(Iso { reader, pvd })
    }

    /// List the entries of a directory extent (no Rock Ridge/Joliet yet).
    pub fn read_dir(&mut self, dir: &DirRecord) -> Result<Vec<DirRecord>, Error> {
        let mut data = vec![0u8; dir.size as usize];
        self.reader.seek(SeekFrom::Start(dir.extent_lba as u64 * SECTOR_SIZE))?;
        self.reader.read_exact(&mut data)?;

        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < data.len() {
            let len = data[pos] as usize;
            if len == 0 {
                // Records never span sectors: zero padding means "go to next sector".
                pos = (pos / SECTOR_SIZE as usize + 1) * SECTOR_SIZE as usize;
                continue;
            }
            if pos + len > data.len() {
                return Err(Error::BadRecord);
            }
            out.push(parse_dir_record(&data[pos..pos + len])?);
            pos += len;
        }
        Ok(out)
    }

    pub fn read_root(&mut self) -> Result<Vec<DirRecord>, Error> {
        let root = self.pvd.root.clone();
        self.read_dir(&root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn put(buf: &mut [u8], off: usize, s: &[u8]) {
        buf[off..off + s.len()].copy_from_slice(s);
    }

    fn record(name: &[u8], lba: u32, size: u32, dir: bool) -> Vec<u8> {
        let mut len = 33 + name.len();
        if len % 2 == 1 {
            len += 1;
        }
        let mut r = vec![0u8; len];
        r[0] = len as u8;
        r[2..6].copy_from_slice(&lba.to_le_bytes());
        r[10..14].copy_from_slice(&size.to_le_bytes());
        r[25] = if dir { 2 } else { 0 };
        r[32] = name.len() as u8;
        r[33..33 + name.len()].copy_from_slice(name);
        r
    }

    /// Hand-built image: PVD at sector 16, terminator at 17, root dir at sector 18.
    fn synthetic() -> Vec<u8> {
        let mut img = vec![0u8; 20 * SECTOR_SIZE as usize];
        let pvd = 16 * SECTOR_SIZE as usize;
        img[pvd] = 1;
        put(&mut img, pvd + 1, b"CD001");
        img[pvd + 6] = 1;
        put(&mut img, pvd + 8, &[b' '; 32]);
        put(&mut img, pvd + 40, b"TESTVOL                         ");
        img[pvd + 80..pvd + 84].copy_from_slice(&20u32.to_le_bytes());
        img[pvd + 128..pvd + 130].copy_from_slice(&2048u16.to_le_bytes());
        let root = record(&[0], 18, 2048, true);
        let mut root34 = root.clone();
        root34.truncate(34);
        root34[0] = 34;
        put(&mut img, pvd + 156, &root34);
        let term = 17 * SECTOR_SIZE as usize;
        img[term] = 255;
        put(&mut img, term + 1, b"CD001");

        let mut dir = Vec::new();
        dir.extend(record(&[0], 18, 2048, true));
        dir.extend(record(&[1], 18, 2048, true));
        dir.extend(record(b"A.TXT;1", 19, 6, false));
        dir.extend(record(b"SUB", 19, 2048, true));
        put(&mut img, 18 * SECTOR_SIZE as usize, &dir);
        img
    }

    #[test]
    fn parses_pvd() {
        let iso = Iso::new(Cursor::new(synthetic())).unwrap();
        assert_eq!(iso.pvd.volume_id, "TESTVOL");
        assert_eq!(iso.pvd.logical_block_size, 2048);
        assert_eq!(iso.pvd.root.extent_lba, 18);
    }

    #[test]
    fn lists_root() {
        let mut iso = Iso::new(Cursor::new(synthetic())).unwrap();
        let names: Vec<_> = iso.read_root().unwrap().into_iter().map(|r| (r.name, r.is_dir)).collect();
        assert_eq!(
            names,
            vec![
                (".".into(), true),
                ("..".into(), true),
                ("A.TXT;1".into(), false),
                ("SUB".into(), true)
            ]
        );
    }

    #[test]
    fn rejects_garbage() {
        let r = Iso::new(Cursor::new(vec![0u8; 40 * 2048]));
        assert!(matches!(r, Err(Error::NotIso9660)));
    }
}
