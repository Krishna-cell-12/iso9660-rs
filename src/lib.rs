//! Minimal ISO 9660 reader (ECMA-119): Primary Volume Descriptor + directory listing.
//! First step towards porting parts of libcdio's libiso9660 to Rust.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

pub const SECTOR_SIZE: u64 = 2048;
const PVD_SECTOR: u64 = 16;
const MAX_DEPTH: usize = 32;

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

/// Rock Ridge (RRIP) attributes found in a record's System Use area.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RockRidge {
    /// Alternate (POSIX) name from `NM` entries.
    pub name: Option<String>,
    /// `PX`: st_mode, st_nlink, st_uid, st_gid.
    pub mode: Option<u32>,
    pub nlinks: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// A parsed directory record (ECMA-119 section 9.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirRecord {
    pub name: String,
    pub extent_lba: u32,
    pub size: u32,
    pub is_dir: bool,
    pub rr: RockRidge,
}

impl DirRecord {
    /// Rock Ridge name if present, otherwise the libcdio-style translated ISO name.
    pub fn display_name(&self) -> String {
        match &self.rr.name {
            Some(n) if !n.is_empty() => n.clone(),
            _ => self.translated_name(),
        }
    }
}

const RR_NM_CONTINUE: u8 = 1;
const RR_NM_CURRENT: u8 = 2;
const RR_NM_PARENT: u8 = 4;
const RR_NAME_MAX: usize = 254; // libcdio truncates names at this length

/// Parse the System Use area for Rock Ridge `NM` and `PX` entries
/// (modelled on `get_rock_ridge_filename` in libcdio's rock.c).
/// Other entries (SP, CE, ER, TF, SL ...) are skipped; `CE` continuation areas
/// are not followed yet.
pub fn parse_rock_ridge(su: &[u8]) -> RockRidge {
    let mut rr = RockRidge::default();
    let mut name: Vec<u8> = Vec::new();
    let mut have_name = false;
    let mut truncated = false;
    let mut pos = 0usize;

    // There may be one byte of padding at the end.
    while su.len() - pos > 1 {
        let rest = &su[pos..];
        if rest.len() < 4 {
            break;
        }
        let len = rest[2] as usize; // byte 2 is the entry length
        if len < 4 || len > rest.len() {
            break;
        }
        let entry = &rest[..len];
        match &entry[0..2] {
            b"NM" => {
                if len < 5 {
                    break;
                }
                have_name = true;
                let flags = entry[4];
                if truncated {
                    // keep scanning for other fields, but ignore more name data
                } else if flags & RR_NM_PARENT != 0 {
                    if name.len() + 2 >= RR_NAME_MAX {
                        truncated = true;
                    } else {
                        name.extend_from_slice(b"..");
                    }
                } else if flags & RR_NM_CURRENT != 0 {
                    if name.len() + 1 >= RR_NAME_MAX {
                        truncated = true;
                    } else {
                        name.push(b'.');
                    }
                } else if flags & !RR_NM_CONTINUE != 0 {
                    // unsupported flag combination: ignore this entry
                } else if name.len() + len - 5 >= RR_NAME_MAX {
                    truncated = true;
                } else {
                    name.extend_from_slice(&entry[5..len]);
                }
            }
            b"PX" => {
                if len < 36 {
                    break;
                }
                rr.mode = Some(le32(entry, 4));
                rr.nlinks = Some(le32(entry, 12));
                rr.uid = Some(le32(entry, 20));
                rr.gid = Some(le32(entry, 28));
            }
            _ => {}
        }
        pos += len;
    }
    if have_name {
        rr.name = Some(String::from_utf8_lossy(&name).into_owned());
    }
    rr
}

pub fn parse_dir_record(b: &[u8]) -> Result<DirRecord, Error> {
    if b.len() < 34 || (b[0] as usize) > b.len() || b[0] < 34 {
        return Err(Error::BadRecord);
    }
    let rec_len = b[0] as usize;
    let name_len = b[32] as usize;
    if 33 + name_len > rec_len {
        return Err(Error::BadRecord);
    }
    let raw = &b[33..33 + name_len];
    let name = match raw {
        [0] => ".".to_string(),
        [1] => "..".to_string(),
        _ => String::from_utf8_lossy(raw).to_string(),
    };
    // A padding byte follows the name when the name length is even.
    let su_start = 33 + name_len + usize::from(name_len % 2 == 0);
    let rr = if su_start < rec_len {
        parse_rock_ridge(&b[su_start..rec_len])
    } else {
        RockRidge::default()
    };
    Ok(DirRecord {
        name,
        extent_lba: le32(b, 2),
        size: le32(b, 10),
        is_dir: b[25] & 0x02 != 0,
        rr,
    })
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
    String::from_utf8_lossy(b)
        .trim_end_matches([' ', '\0'])
        .to_string()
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
            reader
                .read_exact(&mut sector)
                .map_err(|_| Error::NotIso9660)?;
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
        self.reader
            .seek(SeekFrom::Start(dir.extent_lba as u64 * SECTOR_SIZE))?;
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

    /// Recursively list every file and directory as `(path, record)`, like `find . -print`.
    /// `.` and `..` entries are skipped.
    pub fn walk(&mut self) -> Result<Vec<(String, DirRecord)>, Error> {
        let root = self.pvd.root.clone();
        let mut out = Vec::new();
        self.walk_dir(&root, "", 0, &mut out)?;
        Ok(out)
    }

    fn walk_dir(
        &mut self,
        dir: &DirRecord,
        prefix: &str,
        depth: usize,
        out: &mut Vec<(String, DirRecord)>,
    ) -> Result<(), Error> {
        // ISO 9660 limits nesting to 8 levels; the cap also guards against loops
        // in a corrupt image.
        if depth > MAX_DEPTH {
            return Err(Error::BadRecord);
        }
        for rec in self.read_dir(dir)? {
            if rec.name == "." || rec.name == ".." {
                continue;
            }
            let path = format!("{prefix}/{}", rec.display_name());
            out.push((path.clone(), rec.clone()));
            if rec.is_dir {
                self.walk_dir(&rec, &path, depth + 1, out)?;
            }
        }
        Ok(())
    }

    /// Read the contents of a file record.
    pub fn read_file(&mut self, rec: &DirRecord) -> Result<Vec<u8>, Error> {
        let mut data = vec![0u8; rec.size as usize];
        self.reader
            .seek(SeekFrom::Start(rec.extent_lba as u64 * SECTOR_SIZE))?;
        self.reader.read_exact(&mut data)?;
        Ok(data)
    }

    /// Find an entry by path such as `/sub/b.txt`. Matching ignores case and the
    /// `;1` version suffix, since plain ISO 9660 names are uppercase and versioned.
    pub fn find(&mut self, path: &str) -> Result<Option<DirRecord>, Error> {
        let mut cur = self.pvd.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            let want = normalize(part);
            let found = self.read_dir(&cur)?.into_iter().find(|r| {
                r.name != "."
                    && r.name != ".."
                    && (r.display_name() == part || normalize(&r.name) == want)
            });
            match found {
                Some(r) => cur = r,
                None => return Ok(None),
            }
        }
        Ok(Some(cur))
    }
}

/// Translate a raw ISO 9660 name the way libcdio's `iso9660_name_translate_ext` does:
/// lowercase (unless `joliet_level` is non-zero), drop a trailing `.;1` or `;1`,
/// and turn any remaining `;` into `.`. Processing stops at an embedded NUL.
pub fn name_translate(old: &[u8], joliet_level: u8) -> String {
    let len = old.len();
    let mut out = Vec::with_capacity(len);
    for (i, &b) in old.iter().enumerate() {
        if b == 0 {
            break;
        }
        let mut c = b;
        if joliet_level == 0 {
            c = c.to_ascii_lowercase();
        }
        // Drop trailing ".;1" (ISO 9660:1988 7.5.1 requires the period).
        if c == b'.' && i + 3 == len && old[i + 1] == b';' && old[i + 2] == b'1' {
            break;
        }
        // Drop trailing ";1".
        if c == b';' && i + 2 == len && old[i + 1] == b'1' {
            break;
        }
        if c == b';' {
            c = b'.';
        }
        out.push(c);
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl DirRecord {
    /// The name as libcdio would show it for a plain ISO 9660 (non-Joliet) tree.
    pub fn translated_name(&self) -> String {
        name_translate(self.name.as_bytes(), 0)
    }
}

fn normalize(name: &str) -> String {
    let base = name.split(';').next().unwrap_or(name);
    base.trim_end_matches('.').to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn put(buf: &mut [u8], off: usize, s: &[u8]) {
        buf[off..off + s.len()].copy_from_slice(s);
    }

    fn record(name: &[u8], lba: u32, size: u32, dir: bool) -> Vec<u8> {
        record_su(name, lba, size, dir, &[])
    }

    fn nm(flags: u8, name: &[u8]) -> Vec<u8> {
        let mut e = vec![b'N', b'M', (5 + name.len()) as u8, 1, flags];
        e.extend_from_slice(name);
        e
    }

    fn both32(v: u32) -> Vec<u8> {
        let mut b = v.to_le_bytes().to_vec();
        b.extend_from_slice(&v.to_be_bytes());
        b
    }

    fn px(mode: u32, nlinks: u32, uid: u32, gid: u32) -> Vec<u8> {
        let mut e = vec![b'P', b'X', 36, 1];
        for v in [mode, nlinks, uid, gid] {
            e.extend(both32(v));
        }
        e
    }

    fn record_su(name: &[u8], lba: u32, size: u32, dir: bool, su: &[u8]) -> Vec<u8> {
        let pad = usize::from(name.len() % 2 == 0);
        let mut len = 33 + name.len() + pad + su.len();
        if len % 2 == 1 {
            len += 1;
        }
        let mut r = vec![0u8; len];
        let su_at = 33 + name.len() + pad;
        r[su_at..su_at + su.len()].copy_from_slice(su);
        r[0] = len as u8;
        r[2..6].copy_from_slice(&lba.to_le_bytes());
        r[10..14].copy_from_slice(&size.to_le_bytes());
        r[25] = if dir { 2 } else { 0 };
        r[32] = name.len() as u8;
        r[33..33 + name.len()].copy_from_slice(name);
        r
    }

    /// Hand-built image. Sectors: 16 PVD, 17 terminator, 18 root dir, 19 /SUB dir,
    /// 20 A.TXT data, 21 SUB/B.TXT data.
    fn synthetic() -> Vec<u8> {
        let ss = SECTOR_SIZE as usize;
        let mut img = vec![0u8; 24 * ss];
        let pvd = 16 * ss;
        img[pvd] = 1;
        put(&mut img, pvd + 1, b"CD001");
        img[pvd + 6] = 1;
        put(&mut img, pvd + 8, &[b' '; 32]);
        put(&mut img, pvd + 40, b"TESTVOL                         ");
        img[pvd + 80..pvd + 84].copy_from_slice(&24u32.to_le_bytes());
        img[pvd + 128..pvd + 130].copy_from_slice(&2048u16.to_le_bytes());
        let mut root34 = record(&[0], 18, 2048, true);
        root34.truncate(34);
        root34[0] = 34;
        put(&mut img, pvd + 156, &root34);
        let term = 17 * ss;
        img[term] = 255;
        put(&mut img, term + 1, b"CD001");

        let mut root = Vec::new();
        root.extend(record(&[0], 18, 2048, true));
        root.extend(record(&[1], 18, 2048, true));
        root.extend(record(b"A.TXT;1", 20, 6, false));
        root.extend(record(b"SUB", 19, 2048, true));
        put(&mut img, 18 * ss, &root);

        let mut sub = Vec::new();
        sub.extend(record(&[0], 19, 2048, true));
        sub.extend(record(&[1], 18, 2048, true));
        sub.extend(record(b"B.TXT;1", 21, 6, false));
        put(&mut img, 19 * ss, &sub);

        put(&mut img, 20 * ss, b"hello\n");
        put(&mut img, 21 * ss, b"world\n");
        img
    }

    #[test]
    fn parses_pvd() {
        let iso = Iso::new(Cursor::new(synthetic())).unwrap();
        assert_eq!(iso.pvd.volume_id, "TESTVOL");
        assert_eq!(iso.pvd.volume_space_size, 24);
        assert_eq!(iso.pvd.logical_block_size, 2048);
        assert_eq!(iso.pvd.root.extent_lba, 18);
    }

    #[test]
    fn lists_root() {
        let mut iso = Iso::new(Cursor::new(synthetic())).unwrap();
        let names: Vec<_> = iso
            .read_root()
            .unwrap()
            .into_iter()
            .map(|r| (r.name, r.is_dir))
            .collect();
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

    #[test]
    fn walks_recursively() {
        let mut iso = Iso::new(Cursor::new(synthetic())).unwrap();
        let paths: Vec<_> = iso.walk().unwrap().into_iter().map(|(p, _)| p).collect();
        assert_eq!(paths, vec!["/a.txt", "/sub", "/sub/b.txt"]);
    }

    #[test]
    fn reads_files_by_path() {
        let mut iso = Iso::new(Cursor::new(synthetic())).unwrap();
        let rec = iso.find("/sub/b.txt").unwrap().expect("found");
        assert_eq!(iso.read_file(&rec).unwrap(), b"world\n");
        let rec = iso.find("a.txt").unwrap().expect("found");
        assert_eq!(iso.read_file(&rec).unwrap(), b"hello\n");
        assert!(iso.find("/nope").unwrap().is_none());
    }

    #[test]
    fn name_translation_matches_libcdio() {
        let t = |n: &str| name_translate(n.as_bytes(), 0);
        assert_eq!(t("A.TXT;1"), "a.txt");
        assert_eq!(t("README.;1"), "readme"); // trailing ".;1" dropped
        assert_eq!(t("DIR"), "dir");
        assert_eq!(t("A;1"), "a");
        assert_eq!(t("FILE;2"), "file.2"); // other versions: ';' becomes '.'
        assert_eq!(t("FOO.BAR;12"), "foo.bar.12");
        assert_eq!(t(";1"), "");
        assert_eq!(t(""), "");
        assert_eq!(t("AB\0CD"), "ab"); // stops at NUL
        // Joliet keeps case
        assert_eq!(name_translate(b"MiXed;1", 3), "MiXed");
    }

    #[test]
    fn parses_rock_ridge_nm_and_px() {
        let mut su = nm(0, b"hello-world.txt");
        su.extend(px(0o100644, 1, 1000, 1000));
        let rec = parse_dir_record(&record_su(b"HELLO_~1.TXT;1", 20, 6, false, &su)).unwrap();
        assert_eq!(rec.rr.name.as_deref(), Some("hello-world.txt"));
        assert_eq!(rec.rr.mode, Some(0o100644));
        assert_eq!(
            (rec.rr.nlinks, rec.rr.uid, rec.rr.gid),
            (Some(1), Some(1000), Some(1000))
        );
        assert_eq!(rec.display_name(), "hello-world.txt");
    }

    #[test]
    fn rock_ridge_name_split_across_entries() {
        let mut su = nm(RR_NM_CONTINUE, b"a-rather-");
        su.extend(nm(0, b"long-name"));
        let rec = parse_dir_record(&record_su(b"A.;1", 20, 0, false, &su)).unwrap();
        assert_eq!(rec.rr.name.as_deref(), Some("a-rather-long-name"));
    }

    #[test]
    fn rock_ridge_current_and_parent() {
        assert_eq!(
            parse_rock_ridge(&nm(RR_NM_CURRENT, b"")).name.as_deref(),
            Some(".")
        );
        assert_eq!(
            parse_rock_ridge(&nm(RR_NM_PARENT, b"")).name.as_deref(),
            Some("..")
        );
    }

    #[test]
    fn rock_ridge_tolerates_garbage() {
        // truncated entry, zero length, padding byte: must not panic
        assert_eq!(parse_rock_ridge(&[b'N', b'M']), RockRidge::default());
        assert_eq!(
            parse_rock_ridge(&[b'N', b'M', 0, 1, 0]),
            RockRidge::default()
        );
        assert_eq!(
            parse_rock_ridge(&[b'N', b'M', 200, 1, 0, b'x']),
            RockRidge::default()
        );
        assert_eq!(parse_rock_ridge(&[0]), RockRidge::default());
        assert_eq!(parse_rock_ridge(&[]), RockRidge::default());
    }

    #[test]
    fn find_uses_rock_ridge_name() {
        let ss = SECTOR_SIZE as usize;
        let mut img = synthetic();
        let su = nm(0, b"Real-Name.txt");
        let mut root = Vec::new();
        root.extend(record(&[0], 18, 2048, true));
        root.extend(record(&[1], 18, 2048, true));
        root.extend(record_su(b"REAL_N~1.TXT;1", 20, 6, false, &su));
        img[18 * ss..18 * ss + root.len()].copy_from_slice(&root);
        let mut iso = Iso::new(Cursor::new(img)).unwrap();
        let rec = iso
            .find("/Real-Name.txt")
            .unwrap()
            .expect("found by RR name");
        assert_eq!(iso.read_file(&rec).unwrap(), b"hello\n");
    }
}
