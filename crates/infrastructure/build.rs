//! Records the commit the app was built from, for diagnostics. Outside a git checkout it is
//! `unknown`.
use std::process::Command;

fn main() {
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let commit = git(&["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=SMALLER_TALK_BUILD_COMMIT={commit}");
    // A commit moves the branch's ref (or `packed-refs`), not `HEAD`, so watch those too. `HEAD`
    // itself changes on a branch switch or a detached checkout.
    let mut watched = vec![
        "HEAD".to_owned(),
        "packed-refs".to_owned(),
        "logs/HEAD".to_owned(),
    ];
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watched.push(branch);
    }
    for name in watched {
        // Cargo treats a missing watched file as changed, which would rebuild every time.
        // `logs/HEAD` is appended to by every commit, checkout and reset, so it catches a new
        // loose ref made while the branch's ref is packed.
        if let Some(path) = git(&["rev-parse", "--git-path", &name])
            .filter(|path| std::path::Path::new(path).exists())
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
}
