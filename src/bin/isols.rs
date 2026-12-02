use iso9660_rs::Iso;

fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("usage: isols <image.iso>");
        std::process::exit(2);
    });
    let mut iso = Iso::open(&path).unwrap_or_else(|e| {
        eprintln!("isols: {path}: {e}");
        std::process::exit(1);
    });
    println!("Volume      : {}", iso.pvd.volume_id);
    println!("System      : {}", iso.pvd.system_id);
    println!("Block size  : {}", iso.pvd.logical_block_size);
    println!("Space (blks): {}", iso.pvd.volume_space_size);
    println!("Root extent : {}", iso.pvd.root.extent_lba);
    println!("\nRoot directory:");
    for e in iso.read_root().expect("read root") {
        println!("{} {:>10}  {}", if e.is_dir { "d" } else { "-" }, e.size, e.name);
    }
}
