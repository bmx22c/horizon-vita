//! Naming of cached shader binaries: plain arithmetic, tested on the PC.

/// Which stage a program runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Fragment,
}

/// FNV-1a over the source and stage: a stable name for the cached binary.
pub fn source_hash(source: &str, stage: Stage) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in source.bytes().chain([stage as u8]) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::{Stage, source_hash};

    #[test]
    fn the_cache_name_changes_with_the_source_and_the_stage() {
        let a = source_hash("void main() {}", Stage::Vertex);
        assert_ne!(a, source_hash("void main() { }", Stage::Vertex));
        assert_ne!(a, source_hash("void main() {}", Stage::Fragment));
        assert_eq!(a, source_hash("void main() {}", Stage::Vertex));
    }
}
