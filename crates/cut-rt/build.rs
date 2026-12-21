//! Where this crate's sources are, for the build scripts of what depends on
//! it as `DEP_CUT_RT_ROOT`: each runtime's fingerprint (see
//! `crates/glade/build.rs`, and Silo's) hashes these sources with its own,
//! since the primitives' codes and the descriptors here are part of the ABI
//! between a compiled program and its runtime. A path dependency in this
//! workspace and a git dependency in another find it the same way.

fn main() {
    println!("cargo:root={}", env!("CARGO_MANIFEST_DIR"));
    println!("cargo:rerun-if-changed=build.rs");
}
