use iso9660_rs::Iso;
use std::io::Write;

fn mode_string(m: u32) -> String {
    let kind = match m & 0o170000 {
        0o040000 => 'd',
        0o100000 => '-',
        0o120000 => 'l',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '?',
    };
    let mut out = String::from(kind);
    for (bit, ch) in [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ] {
        out.push(if m & bit != 0 { ch } else { '-' });
    }
    out
}

fn usage() -> ! {
    eprintln!("usage: isols <image.iso> [--joliet]  # header + recursive listing");
    eprintln!("       isols <image.iso> cat <path> # write a file's contents to stdout");
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let path = &args[0];
    let mut iso = Iso::open(path).unwrap_or_else(|e| {
        eprintln!("isols: {path}: {e}");
        std::process::exit(1);
    });

    match args.get(1).map(String::as_str) {
        Some("--joliet") => {
            let Some(j) = iso.joliet.clone() else {
                eprintln!("isols: {path}: no Joliet extensions");
                std::process::exit(1);
            };
            println!("Volume      : {}", j.volume_id);
            println!("Joliet level: {}", j.level);
            println!("Root extent : {}\n", j.root.extent_lba);
            for (p, e) in iso.walk_from(&j.root).expect("walk") {
                println!(
                    "{} [LSN {:>6}] {:>10} {}  {p}",
                    if e.is_dir { "d" } else { "-" },
                    e.extent_lba,
                    e.size,
                    e.time.format_utc()
                );
            }
        }
        None => {
            println!("Volume      : {}", iso.pvd.volume_id);
            println!("System      : {}", iso.pvd.system_id);
            println!("Block size  : {}", iso.pvd.logical_block_size);
            println!("Space (blks): {}", iso.pvd.volume_space_size);
            println!("Root extent : {}\n", iso.pvd.root.extent_lba);
            for (p, e) in iso.walk().expect("walk") {
                // Like `ls -l` when Rock Ridge PX data is present.
                let perms = match e.rr.mode {
                    Some(m) => format!(
                        "{} {:>2} {:>5} {:>5}",
                        mode_string(m),
                        e.rr.nlinks.unwrap_or(1),
                        e.rr.uid.unwrap_or(0),
                        e.rr.gid.unwrap_or(0)
                    ),
                    None => (if e.is_dir { "d" } else { "-" }).to_string(),
                };
                let target = match &e.rr.symlink {
                    Some(t) => format!(" -> {t}"),
                    None => String::new(),
                };
                println!(
                    "{perms} [LSN {:>6}] {:>10} {}  {p}{target}",
                    e.extent_lba,
                    e.display_size(),
                    e.time.format_utc()
                );
            }
        }
        Some("cat") => {
            let target = args.get(2).unwrap_or_else(|| usage());
            match iso.find(target).expect("lookup") {
                Some(rec) if !rec.is_dir => {
                    let data = iso.read_file(&rec).expect("read");
                    std::io::stdout().write_all(&data).expect("write");
                }
                Some(_) => {
                    eprintln!("isols: {target}: is a directory");
                    std::process::exit(1);
                }
                None => {
                    eprintln!("isols: {target}: not found");
                    std::process::exit(1);
                }
            }
        }
        _ => usage(),
    }
}
