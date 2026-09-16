//! Compile the shared UI.
//!
//! The sources are at the repository root rather than inside this crate: the
//! markup is the app's, not this crate's, and moving it would turn one change
//! into two. Paths are relative to this manifest, hence the `../..`.

fn main() {
    // slint-build takes the gettext domain from CARGO_PKG_NAME, so from here it
    // would look for `clipo-ui.po` and find eleven files called `clipo.po`.
    //
    // Overriding the variable rather than renaming the translations, because
    // the translations belong to the application and not to whichever crate
    // happens to compile its markup. Renaming them would also change the domain
    // baked into the binary, for no reason a translator could name.
    //
    // SAFETY: a build script is single-threaded here — nothing else has been
    // spawned — so no other thread can be reading the environment concurrently.
    unsafe {
        std::env::set_var("CARGO_PKG_NAME", "clipo");
    }

    // The .po files are bundled into the binary so the UI switches language at
    // runtime with nothing to install. They are keyed by the plain English
    // string, so there is no per-component translation context.
    let cfg = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("../../lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("../../ui/app.slint", cfg).expect("compile app.slint");
    println!("cargo:rerun-if-changed=../../ui");
    println!("cargo:rerun-if-changed=../../lang");
}
