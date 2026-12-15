// The shipped environments are built into the app (`include_dir!`, src/backend/shipped.rs); a
// change to any of them rebuilds it.
fn main() {
    println!("cargo:rerun-if-changed=../../environments");
}
