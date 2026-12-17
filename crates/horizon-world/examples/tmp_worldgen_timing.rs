// Temporary: times the worldgen bundle load on a prepared root. Deleted after measuring.
fn main() {
    let root = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    let bytes = std::fs::read(root.join("facts.json")).unwrap();
    let (registry, _) =
        horizon_world::registry::BlockRegistry::from_facts_json_bytes(&bytes).unwrap();
    let registry: &'static _ = Box::leak(Box::new(registry));
    for _ in 0..2 {
        let t = std::time::Instant::now();
        let data = horizon_world::worldgen::generator::GeneratorData::load(
            &root.join("worldgen"),
            registry,
        )
        .unwrap();
        println!("worldgen data {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let _ = data.prepare_decoration("minecraft:normal", "minecraft:overworld");
        println!("decoration {:?}", t.elapsed());
    }
}
