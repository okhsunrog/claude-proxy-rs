//! Writes the asset bundle that ui-next's build script embeds into the next build.
//!
//! Topcoat finds `asset!` declarations by scanning a compiled binary. This
//! binary links the same pages as the proxy, so it scans itself: the bundle
//! can be produced without building the proxy first.
//!
//! ```sh
//! cargo run -p ui-next-bundle [-- <out-dir>]
//! ```

use std::{
    env,
    error::Error,
    fs::{self, File},
    path::PathBuf,
    sync::Arc,
};

use topcoat_asset::{BundleEvent, Bundler, BundlerConfig, MANIFEST_NAME};
use ui_next::data::DemoUsage;

fn main() -> Result<(), Box<dyn Error>> {
    // Building the router keeps every page, and with it every asset
    // declaration the pages use, in this binary.
    drop(ui_next::app_router(Arc::new(DemoUsage::default())));

    let out_dir = env::args_os()
        .nth(1)
        .map_or_else(|| PathBuf::from(ui_next::BUNDLE_DIR), PathBuf::from);

    let exe = env::current_exe()?;
    // `target/<profile>/ui-next-bundle` -> `target/topcoat/cache/assets`, the
    // download cache the Topcoat CLI uses.
    let cache_dir = exe
        .ancestors()
        .nth(2)
        .ok_or("executable is not inside a Cargo target directory")?
        .join("topcoat/cache/assets");

    let manifest = out_dir.join(MANIFEST_NAME);
    let previous = fs::read(&manifest)
        .and_then(|contents| Ok((contents, fs::metadata(&manifest)?.modified()?)))
        .ok();

    let config = BundlerConfig::new()
        .cache_dir(cache_dir)
        .subscribe(|event: &BundleEvent| println!("{event}"));
    Bundler::new(&config).bundle(&fs::read(&exe)?, &out_dir)?;

    // The bundler rewrites the manifest even when nothing changed. Cargo
    // compares modification times, so put the old one back to keep an
    // unchanged bundle from rebuilding ui-next and relinking the proxy.
    if let Some((contents, modified)) = previous
        && fs::read(&manifest)? == contents
    {
        File::options()
            .write(true)
            .open(&manifest)?
            .set_modified(modified)?;
    }

    println!("Bundled assets into {}", out_dir.display());
    Ok(())
}
