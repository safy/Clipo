use std::process::Command;

fn main() {
    // The Slint markup is compiled by the clipo-ui crate now, not here, so both
    // shells can use the same windows instead of only the one whose build
    // script happened to own them. Nothing about the UI moved — ui/*.slint and
    // lang/*.po are where they were.

    // Embed the brand icon as the Windows exe/taskbar/Explorer icon. Pure
    // compile-time resource linking — zero runtime cost.
    embed_resource::compile("app.rc", embed_resource::NONE)
        .manifest_required()
        .expect("embed app icon");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/imageicon.ico");

    // Build identity for the About tab — short commit + commit date.
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    println!("cargo:rustc-env=CLIPO_COMMIT={}", git(&["rev-parse", "--short", "HEAD"]));
    println!(
        "cargo:rustc-env=CLIPO_COMMIT_DATE={}",
        git(&["log", "-1", "--format=%cd", "--date=short"])
    );
    // Re-run when HEAD moves so the badges stay current. `.git/HEAD` alone only
    // catches branch switches — committing on the same branch rewrites
    // `.git/refs/heads/<branch>` and leaves HEAD's "ref: …" text untouched, so
    // the badge silently kept showing the previous commit. The reflog is
    // appended on every commit, checkout and reset, which covers both.
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/logs/HEAD");
}
