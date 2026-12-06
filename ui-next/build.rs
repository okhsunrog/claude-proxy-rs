use std::{env, fs, path::PathBuf};

fn main() {
    // Printing any `rerun-if-*` directive turns off Cargo's default tracking of
    // every package file, so each input of the stylesheet is listed here.
    for path in ["build.rs", "styles.css", "src", "assets"] {
        println!("cargo::rerun-if-changed={path}");
    }

    render_stylesheet();
    embed_bundle();
}

/// Runs Tailwind over the Rust sources.
///
/// The output goes to a fixed path inside the package rather than `$OUT_DIR`.
/// A Topcoat asset ID is derived from the file's location, and `$OUT_DIR`
/// differs per profile and target. With a fixed path, a bundle scanned from a
/// debug host build still matches a release or cross-compiled binary.
fn render_stylesheet() {
    fs::create_dir_all("generated").expect("generated directory must be creatable");
    topcoat::tailwind::BuildConfig::new()
        .input("styles.css")
        .output("generated/tailwind.css")
        .render()
        .expect("Tailwind stylesheet must build");
}

/// Hands the asset bundle to memory-serve and exposes its manifest path.
///
/// `ui-next-bundle` writes the bundle to `dist/`. It can only run after this
/// crate compiles, so the first build falls back to an empty bundle.
fn embed_bundle() {
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR"));
    let dist = manifest_dir.join("dist");

    let bundle = if dist.join("manifest.toml").is_file() {
        dist
    } else {
        // memory-serve only watches the directory it loads, so watch for the
        // real bundle appearing.
        println!("cargo::rerun-if-changed=dist");
        println!(
            "cargo::warning=ui-next: no asset bundle in ui-next/dist, pages will fail to render. \
             Run `cargo run -p ui-next-bundle` and rebuild."
        );
        let placeholder =
            PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR")).join("empty-bundle");
        fs::create_dir_all(&placeholder).expect("placeholder bundle must be creatable");
        fs::write(
            placeholder.join("manifest.toml"),
            "version = 1\nassets = []\n",
        )
        .expect("placeholder manifest must be writable");
        placeholder
    };

    println!(
        "cargo::rustc-env=UI_NEXT_MANIFEST={}",
        bundle.join("manifest.toml").display()
    );
    // Release builds embed the files; debug builds read them from disk per request.
    memory_serve::load_directory(bundle);
}
