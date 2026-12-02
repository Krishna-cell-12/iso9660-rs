//! Minimal ISO 9660 reader (ECMA-119): Primary Volume Descriptor + directory listing.
//! First step towards porting parts of libcdio's libiso9660 to Rust.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

pub const SECTOR_SIZE: u64 = 2048;
const PVD_SECTOR: u64 = 16;
const MAX_DEPTH: usize = 32;
const MAX_DESCRIPTORS: u64 = 64;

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
    /// Symlink target from `SL` entries.
    pub symlink: Option<String>,
}

/// The 7-byte recording date and time of a directory record (ECMA-119 9.1.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirTime {
    /// Years since 1900.
    pub years_since_1900: u8,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Offset from GMT in 15-minute units, -48..=52.
    pub gmt_offset: i8,
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

impl DirTime {
    pub fn parse(b: &[u8]) -> DirTime {
        DirTime {
            years_since_1900: b[0],
            month: b[1],
            day: b[2],
            hour: b[3],
            minute: b[4],
            second: b[5],
            gmt_offset: b[6] as i8,
        }
    }

    /// ECMA-119: all-zero means "not specified". libcdio shows the Unix epoch for it.
    fn is_unspecified(&self) -> bool {
        self.years_since_1900 == 0
            && self.month == 0
            && self.day == 0
            && self.hour == 0
            && self.minute == 0
            && self.second == 0
    }

    /// Seconds since the Unix epoch (UTC), applying the GMT offset like
    /// libcdio's `iso9660_get_dtime` does.
    pub fn unix_seconds(&self) -> i64 {
        if self.is_unspecified() {
            return 0;
        }
        let days = days_from_civil(
            1900 + self.years_since_1900 as i64,
            self.month.max(1) as i64,
            self.day.max(1) as i64,
        );
        days * 86400 + self.hour as i64 * 3600 + self.minute as i64 * 60 + self.second as i64
            - self.gmt_offset as i64 * 15 * 60
    }

    /// `Mon DD YYYY HH:MM:SS` in UTC, the format `iso-info` uses
    /// (it shows local time; the two agree when the machine's timezone is UTC).
    pub fn format_utc(&self) -> String {
        let t = self.unix_seconds();
        let (y, m, d) = civil_from_days(t.div_euclid(86400));
        let sod = t.rem_euclid(86400);
        format!(
            "{} {:02} {} {:02}:{:02}:{:02}",
            MONTHS[(m - 1) as usize],
            d,
            y,
            sod / 3600,
            sod % 3600 / 60,
            sod % 60
        )
    }
}

/// A parsed directory record (ECMA-119 section 9.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirRecord {
    pub name: String,
    pub extent_lba: u32,
    pub size: u32,
    pub is_dir: bool,
    pub time: DirTime,
    pub rr: RockRidge,
    /// True for records read from a Joliet (UCS-2) directory tree.
    pub joliet: bool,
}

impl DirRecord {
    /// Rock Ridge name if present, otherwise the libcdio-style translated ISO name.
    /// Size as libcdio's `iso-info` displays it: the link target's length for symlinks.
    pub fn display_size(&self) -> u32 {
        match &self.rr.symlink {
            Some(t) => t.len() as u32,
            None => self.size,
        }
    }

    pub fn display_name(&self) -> String {
        if self.joliet {
            // Joliet names keep their case; only the ";1" version suffix is dropped.
            return name_translate(self.name.as_bytes(), 3);
        }
        match &self.rr.name {
            Some(n) if !n.is_empty() => n.clone(),
            _ => self.translated_name(),
        }
    }
}

const RR_NM_CONTINUE: u8 = 1;
const RR_NM_CURRENT: u8 = 2;
const RR_NM_PARENT: u8 = 4;
const SL_CONTINUE: u8 = 1;
const SL_CURRENT: u8 = 2;
const SL_PARENT: u8 = 4;
const SL_ROOT: u8 = 8;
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
    let mut symlink: Option<Vec<u8>> = None;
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
            b"SL" => {
                if len < 5 {
                    break;
                }
                let target = symlink.get_or_insert_with(Vec::new);
                parse_sl_components(&entry[5..], entry[4] & SL_CONTINUE != 0, target);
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
    rr.symlink = symlink.map(|t| String::from_utf8_lossy(&t).into_owned());
    rr
}

/// Append the path components of one `SL` entry to `out`.
/// Each component is `flags, len, text`. Components are joined with `/` unless
/// the component is continued (`SL_CONTINUE`) or is a root (`/`) component.
/// `entry_continues` is the SL entry's own continue flag: the path goes on in
/// the next SL entry.
fn parse_sl_components(mut comps: &[u8], entry_continues: bool, out: &mut Vec<u8>) {
    while comps.len() >= 2 {
        let flags = comps[0];
        let clen = comps[1] as usize;
        if clen > comps.len() - 2 {
            return; // malformed
        }
        let text = &comps[2..2 + clen];
        let mut is_root = false;
        match flags & !SL_CONTINUE {
            0 => out.extend_from_slice(text),
            SL_PARENT => out.extend_from_slice(b".."),
            SL_CURRENT => out.push(b'.'),
            SL_ROOT => {
                is_root = true;
                out.push(b'/');
            }
            _ => {} // unsupported component flags: libcdio warns and skips
        }
        comps = &comps[2 + clen..];
        let continued = flags & SL_CONTINUE != 0;
        // Separator after a finished component, unless it was a root component.
        // At the end of an entry, only add it if the path continues in the next entry.
        if !is_root && !continued && (comps.len() >= 2 || entry_continues) {
            out.push(b'/');
        }
    }
}

pub fn parse_dir_record(b: &[u8]) -> Result<DirRecord, Error> {
    parse_dir_record_ext(b, false)
}

/// Decode a big-endian UCS-2/UTF-16 Joliet name.
fn decode_ucs2_be(raw: &[u8]) -> String {
    let units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Parse a directory record. Joliet records (`joliet == true`) have UCS-2 names
/// and no Rock Ridge data.
pub fn parse_dir_record_ext(b: &[u8], joliet: bool) -> Result<DirRecord, Error> {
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
        _ if joliet => decode_ucs2_be(raw),
        _ => String::from_utf8_lossy(raw).to_string(),
    };
    // A padding byte follows the name when the name length is even.
    let su_start = 33 + name_len + usize::from(name_len % 2 == 0);
    let rr = if !joliet && su_start < rec_len {
        parse_rock_ridge(&b[su_start..rec_len])
    } else {
        RockRidge::default()
    };
    Ok(DirRecord {
        name,
        extent_lba: le32(b, 2),
        size: le32(b, 10),
        is_dir: b[25] & 0x02 != 0,
        time: DirTime::parse(&b[18..25]),
        rr,
        joliet,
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

/// The Joliet Supplementary Volume Descriptor, if the image has one.
#[derive(Debug, Clone)]
pub struct JolietInfo {
    /// Joliet level 1, 2 or 3 (from the escape sequence `%/@`, `%/C`, `%/E`).
    pub level: u8,
    pub volume_id: String,
    pub root: DirRecord,
}

pub struct Iso<R: Read + Seek> {
    reader: R,
    pub pvd: PrimaryVolumeDescriptor,
    pub joliet: Option<JolietInfo>,
}

impl Iso<File> {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, Error> {
        Iso::new(File::open(path)?)
    }
}

impl<R: Read + Seek> Iso<R> {
    pub fn new(mut reader: R) -> Result<Self, Error> {
        // Volume descriptors start at sector 16 and run until the terminator (type 255).
        let mut sector = [0u8; SECTOR_SIZE as usize];
        let mut pvd_sector: Option<[u8; SECTOR_SIZE as usize]> = None;
        let mut joliet: Option<JolietInfo> = None;
        let mut lba = PVD_SECTOR;
        while lba < PVD_SECTOR + MAX_DESCRIPTORS {
            reader.seek(SeekFrom::Start(lba * SECTOR_SIZE))?;
            reader
                .read_exact(&mut sector)
                .map_err(|_| Error::NotIso9660)?;
            if &sector[1..6] != b"CD001" {
                return Err(Error::NotIso9660);
            }
            match sector[0] {
                1 if pvd_sector.is_none() => pvd_sector = Some(sector),
                2 if joliet.is_none() => {
                    let level = match &sector[88..91] {
                        b"%/@" => 1,
                        b"%/C" => 2,
                        b"%/E" => 3,
                        _ => 0, // some other supplementary descriptor
                    };
                    if level != 0 {
                        joliet = Some(JolietInfo {
                            level,
                            volume_id: decode_ucs2_be(&sector[40..72])
                                .trim_end_matches([' ', '\0'])
                                .to_string(),
                            root: parse_dir_record_ext(&sector[156..190], true)?,
                        });
                    }
                }
                255 => break,
                _ => {}
            }
            lba += 1;
        }
        let sector = pvd_sector.ok_or(Error::NotIso9660)?;
        let pvd = PrimaryVolumeDescriptor {
            system_id: text(&sector[8..40]),
            volume_id: text(&sector[40..72]),
            volume_space_size: le32(&sector, 80),
            logical_block_size: u16::from_le_bytes([sector[128], sector[129]]),
            root: parse_dir_record(&sector[156..190])?,
        };
        Ok(Iso {
            reader,
            pvd,
            joliet,
        })
    }

    /// List the entries of a directory extent (Rock Ridge or Joliet, as `dir` says).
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
            out.push(parse_dir_record_ext(&data[pos..pos + len], dir.joliet)?);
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
        self.walk_from(&root)
    }

    /// Like [`walk`](Self::walk) but over the Joliet tree. `None` if the image has no Joliet.
    pub fn walk_joliet(&mut self) -> Result<Option<Vec<(String, DirRecord)>>, Error> {
        match self.joliet.clone() {
            Some(j) => Ok(Some(self.walk_from(&j.root)?)),
            None => Ok(None),
        }
    }

    pub fn walk_from(&mut self, root: &DirRecord) -> Result<Vec<(String, DirRecord)>, Error> {
        let mut out = Vec::new();
        self.walk_dir(root, "", 0, &mut out)?;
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
        let root = self.pvd.root.clone();
        self.find_in(&root, path)
    }

    /// Like [`find`](Self::find) but starting from `root` (for example the Joliet root).
    pub fn find_in(&mut self, root: &DirRecord, path: &str) -> Result<Option<DirRecord>, Error> {
        let mut cur = root.clone();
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

    fn sl(entry_flags: u8, comps: &[(u8, &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (f, t) in comps {
            body.push(*f);
            body.push(t.len() as u8);
            body.extend_from_slice(t);
        }
        let mut e = vec![b'S', b'L', (5 + body.len()) as u8, 1, entry_flags];
        e.extend(body);
        e
    }

    #[test]
    fn rock_ridge_symlink_targets() {
        // ../README.md
        let su = sl(0, &[(SL_PARENT, b""), (0, b"README.md")]);
        assert_eq!(
            parse_rock_ridge(&su).symlink.as_deref(),
            Some("../README.md")
        );
        // /usr/bin/env
        let su = sl(0, &[(SL_ROOT, b""), (0, b"usr"), (0, b"bin"), (0, b"env")]);
        assert_eq!(
            parse_rock_ridge(&su).symlink.as_deref(),
            Some("/usr/bin/env")
        );
        // ./a
        let su = sl(0, &[(SL_CURRENT, b""), (0, b"a")]);
        assert_eq!(parse_rock_ridge(&su).symlink.as_deref(), Some("./a"));
        // component continued inside one entry: "ab" + "cd" are one name
        let su = sl(0, &[(SL_CONTINUE, b"ab"), (0, b"cd")]);
        assert_eq!(parse_rock_ridge(&su).symlink.as_deref(), Some("abcd"));
    }

    #[test]
    fn rock_ridge_symlink_spanning_entries() {
        let mut su = sl(1, &[(0, b"dir"), (0, b"sub")]);
        su.extend(sl(0, &[(0, b"file")]));
        assert_eq!(
            parse_rock_ridge(&su).symlink.as_deref(),
            Some("dir/sub/file")
        );
    }

    #[test]
    fn symlink_display_size_is_target_length() {
        let su = sl(0, &[(SL_PARENT, b""), (0, b"README.md")]);
        let rec = parse_dir_record(&record_su(b"LINK.;1", 0, 0, false, &su)).unwrap();
        assert_eq!(rec.size, 0);
        assert_eq!(rec.display_size(), 12);
    }

    #[test]
    fn symlink_malformed_does_not_panic() {
        assert!(
            parse_rock_ridge(&[b'S', b'L', 6, 1, 0, 9])
                .symlink
                .is_some()
        );
        let _ = parse_rock_ridge(&[b'S', b'L', 7, 1, 0, 0, 200]);
    }

    #[test]
    fn dir_time_formats_like_iso_info() {
        // 2026-12-02 13:06:41 GMT+0
        let t = DirTime::parse(&[126, 12, 2, 13, 6, 41, 0]);
        assert_eq!(t.format_utc(), "Dec 02 2026 13:06:41");
        // same instant recorded as 18:36:41 at GMT+5:30 (22 quarter-hours)
        let ist = DirTime::parse(&[126, 12, 2, 18, 36, 41, 22]);
        assert_eq!(ist.unix_seconds(), t.unix_seconds());
        assert_eq!(ist.format_utc(), "Dec 02 2026 13:06:41");
        // negative offset: 08:00 at GMT-5 (-20) is 13:00 UTC
        let west = DirTime::parse(&[126, 12, 2, 8, 0, 0, (-20i8) as u8]);
        assert_eq!(west.format_utc(), "Dec 02 2026 13:00:00");
    }

    #[test]
    fn dir_time_known_values() {
        // 2000-01-01 00:00:00 UTC is 946684800 seconds after the epoch
        assert_eq!(
            DirTime::parse(&[100, 1, 1, 0, 0, 0, 0]).unix_seconds(),
            946_684_800
        );
        // leap day 2024-02-29 12:00:00
        let t = DirTime::parse(&[124, 2, 29, 12, 0, 0, 0]);
        assert_eq!(t.format_utc(), "Feb 29 2024 12:00:00");
        // unspecified date shows the epoch
        assert_eq!(DirTime::default().format_utc(), "Jan 01 1970 00:00:00");
        // an offset can roll the date back across a year boundary
        let t = DirTime::parse(&[125, 1, 1, 1, 0, 0, 8]); // 2025-01-01 01:00 at +2h
        assert_eq!(t.format_utc(), "Dec 31 2024 23:00:00");
    }

    #[test]
    fn record_carries_time() {
        let mut r = record(b"A.;1", 20, 0, false);
        r[18..25].copy_from_slice(&[126, 12, 2, 13, 6, 41, 0]);
        let rec = parse_dir_record(&r).unwrap();
        assert_eq!(rec.time.format_utc(), "Dec 02 2026 13:06:41");
    }

    fn ucs2(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect()
    }

    /// Image with both trees. Sectors: 16 PVD, 17 Joliet SVD, 18 terminator,
    /// 19 plain root, 20 Joliet root, 21 file data (shared).
    fn with_joliet() -> Vec<u8> {
        let ss = SECTOR_SIZE as usize;
        let mut img = vec![0u8; 24 * ss];

        let pvd = 16 * ss;
        img[pvd] = 1;
        put(&mut img, pvd + 1, b"CD001");
        put(&mut img, pvd + 40, b"PLAINVOL                        ");
        let mut r = record(&[0], 19, 2048, true);
        r.truncate(34);
        r[0] = 34;
        put(&mut img, pvd + 156, &r);

        let svd = 17 * ss;
        img[svd] = 2;
        put(&mut img, svd + 1, b"CD001");
        put(&mut img, svd + 40, &ucs2("JOLIETVOL"));
        put(&mut img, svd + 88, b"%/E");
        let mut r = record(&[0], 20, 2048, true);
        r.truncate(34);
        r[0] = 34;
        put(&mut img, svd + 156, &r);

        let term = 18 * ss;
        img[term] = 255;
        put(&mut img, term + 1, b"CD001");

        let mut plain = Vec::new();
        plain.extend(record(&[0], 19, 2048, true));
        plain.extend(record(&[1], 19, 2048, true));
        plain.extend(record(b"UNI.TXT;1", 21, 6, false));
        put(&mut img, 19 * ss, &plain);

        let mut jol = Vec::new();
        jol.extend(record(&[0], 20, 2048, true));
        jol.extend(record(&[1], 20, 2048, true));
        jol.extend(record(&ucs2("Ünï Ça.TXT;1"), 21, 6, false));
        put(&mut img, 20 * ss, &jol);

        put(&mut img, 21 * ss, b"hello\n");
        img
    }

    #[test]
    fn detects_joliet_descriptor() {
        let iso = Iso::new(Cursor::new(with_joliet())).unwrap();
        assert_eq!(iso.pvd.volume_id, "PLAINVOL");
        let j = iso.joliet.as_ref().expect("joliet");
        assert_eq!(j.level, 3);
        assert_eq!(j.volume_id, "JOLIETVOL");
        assert_eq!(j.root.extent_lba, 20);
        assert_ne!(j.root.extent_lba, iso.pvd.root.extent_lba);
    }

    #[test]
    fn walks_joliet_tree_with_unicode_names() {
        let mut iso = Iso::new(Cursor::new(with_joliet())).unwrap();
        let plain: Vec<_> = iso.walk().unwrap().into_iter().map(|(p, _)| p).collect();
        assert_eq!(plain, vec!["/uni.txt"]);
        let jol: Vec<_> = iso
            .walk_joliet()
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert_eq!(jol, vec!["/Ünï Ça.TXT"]); // case kept, ";1" dropped
    }

    #[test]
    fn reads_file_through_joliet_path() {
        let mut iso = Iso::new(Cursor::new(with_joliet())).unwrap();
        let root = iso.joliet.clone().unwrap().root;
        let rec = iso.find_in(&root, "/Ünï Ça.TXT").unwrap().expect("found");
        assert_eq!(iso.read_file(&rec).unwrap(), b"hello\n");
    }

    #[test]
    fn image_without_joliet_has_none() {
        let mut iso = Iso::new(Cursor::new(synthetic())).unwrap();
        assert!(iso.joliet.is_none());
        assert!(iso.walk_joliet().unwrap().is_none());
    }
}
