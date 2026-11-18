//! Write each target's seeds to `fuzz/corpus/<target>/` for cargo-fuzz.
//! Run from the repository root: `cargo run -p mesh-fuzz --example seed_corpus`.

fn main() -> std::io::Result<()> {
    for (name, _) in mesh_fuzz::TARGETS {
        let dir = std::path::Path::new("fuzz/corpus").join(name);
        std::fs::create_dir_all(&dir)?;
        let seeds = mesh_fuzz::seeds::for_target(name);
        for (i, s) in seeds.iter().enumerate() {
            std::fs::write(dir.join(format!("seed-{i:02}")), s)?;
        }
        println!("{name}: {} seeds", seeds.len());
    }
    Ok(())
}
