//! Puts the version from the git tags into the program, and the mbelib
//! shared library's folder on the binary's rpath when scanner-core links it
//! dynamically (a prebuilt static library it can't use), so `scanner` finds
//! it at run time.

use std::path::Path;

mod git_version;

fn main() {
    println!("cargo:rerun-if-env-changed=DEP_SCANNER_MBE_RPATH");
    if let Ok(dir) = std::env::var("DEP_SCANNER_MBE_RPATH") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}");
    }

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let v = git_version::read(&repo);
    println!("cargo:rustc-env=SCANNER_VERSION={}", v.version);
    println!("cargo:rustc-env=SCANNER_RELEASES={}", v.releases);
    // Again after a commit, a checkout or a new tag, and after a change to
    // the source, which makes the version "dirty".
    let mut watch: Vec<_> = ["crates", "Cargo.toml", "Cargo.lock"]
        .map(|p| repo.join(p))
        .into();
    for p in ["HEAD", "refs/heads", "refs/tags", "packed-refs", "shallow"] {
        if let Some(p) = git_version::git(&repo, &["rev-parse", "--git-path", p]) {
            watch.push(repo.join(p));
        }
    }
    // Cargo takes a missing file for a changed one, every time.
    for p in watch.iter().filter(|p| p.exists()) {
        println!("cargo:rerun-if-changed={}", p.display());
    }
}
