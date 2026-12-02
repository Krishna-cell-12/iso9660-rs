use iso9660_rs::Iso;
use std::io::Write;

fn usage() -> ! {
    eprintln!("usage: isols <image.iso>            # header + recursive listing");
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
        None => {
            println!("Volume      : {}", iso.pvd.volume_id);
            println!("System      : {}", iso.pvd.system_id);
            println!("Block size  : {}", iso.pvd.logical_block_size);
            println!("Space (blks): {}", iso.pvd.volume_space_size);
            println!("Root extent : {}\n", iso.pvd.root.extent_lba);
            for (p, e) in iso.walk().expect("walk") {
                // Show names as libcdio does (lowercase, ";1" stripped).
                let p = p
                    .split('/')
                    .map(|c| iso9660_rs::name_translate(c.as_bytes(), 0))
                    .collect::<Vec<_>>()
                    .join("/");
                println!(
                    "{} [LSN {:>6}] {:>10}  {}",
                    if e.is_dir { "d" } else { "-" },
                    e.extent_lba,
                    e.size,
                    p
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
