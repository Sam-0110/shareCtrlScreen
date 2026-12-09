//! Link the VC runtime statically (see `native/service/build.rs` for why): the
//! probe is copied to test machines that may not have the Visual C++
//! Redistributable. A no-op on non-MSVC targets.
//!
//! Reference: https://docs.rs/static_vcruntime/3.0.0/static_vcruntime/

fn main() {
    static_vcruntime::metabuild();
}
