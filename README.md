# iso9660-rs

A small, read-only ISO 9660 reader in Rust. It is an experiment towards porting
parts of [libcdio](https://www.gnu.org/software/libcdio/)'s `libiso9660` to Rust,
and every feature is checked against libcdio's `iso-info` on real images.

It has no dependencies beyond the standard library.

## Status

| Feature | State | Reference in libcdio |
|---|---|---|
| Primary Volume Descriptor | done | `lib/iso9660/iso9660.c` |
| Directory walk, file reading, path lookup | done | `lib/iso9660/iso9660_fs.c` |
| Name translation (`;1` removal, lowercasing) | done | `iso9660_name_translate_ext` |
| Directory record timestamps (with GMT offset) | done | `iso9660_get_dtime` |
| Rock Ridge `NM` (names), `PX` (mode, uid, gid, links) | done | `lib/iso9660/rock.c` |
| Rock Ridge `SL` (symlinks) | done | `lib/iso9660/rock.c` |
| Joliet (UCS-2 names, level 1-3) | done | `iso9660_fs.c` |
| Rock Ridge `TF` timestamps | not yet | `rock.c` |
| Rock Ridge `CE` continuation areas, `SP` skip length | not yet | `rock.c` |
| XA extensions, UDF, El Torito, writing images | not planned here | |

## Usage

```
cargo test
cargo run --bin isols -- image.iso            # recursive listing (Rock Ridge if present)
cargo run --bin isols -- image.iso --joliet   # Joliet tree
cargo run --bin isols -- image.iso cat /path  # print a file
```

As a library:

```rust
let mut iso = iso9660_rs::Iso::open("image.iso")?;
for (path, rec) in iso.walk()? {
    println!("{path} {}", rec.display_size());
}
```

## How it is tested

* Unit tests build small ISO images in memory and cover the parsers, including
  malformed and truncated Rock Ridge data.
* Listings are compared by hand with `iso-info -l` (libcdio 2.4.1dev0) on images
  built with `xorriso -as mkisofs -R -J`: LSNs, sizes, permissions, uid/gid,
  link counts, symlink targets, names (including a name over 100 characters and
  non-ASCII Joliet names) and dates all match. File contents were compared
  byte for byte with `cmp`.

Known differences: `iso-info` prints times in the local timezone and this tool
prints UTC. `iso-info` prefers the Rock Ridge `TF` modify time when present;
this tool uses the directory record date until `TF` is parsed.

## License

GPL-3.0-or-later, as this code follows libcdio's behaviour and is meant to be
contributed back to it.
