fn main() {
    // `sqlx::migrate!` embeds the directory; a new file must rebuild the crate.
    println!("cargo:rerun-if-changed=../../migrations");
}
