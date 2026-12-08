//! setu: runs every worktree's app and workers side by side, each at its own URL.
//! Slice 1 plan: docs/slices/01-run-and-route.md

// Do not let a normal Windows product build silently become a reduced runtime.
#[cfg(all(windows, not(feature = "inspect-only")))]
compile_error!("Windows runtime is not implemented; explicitly select --no-default-features --features inspect-only for the limited read-only CLI");

#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod activity;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod app;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod autoremove;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod api;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod claims;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod cloud;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod cli;
#[cfg_attr(any(windows, feature = "inspect-only"), allow(dead_code))]
mod config;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod cutover;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod daemon;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod deps;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod db;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod dbimport;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod disk;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod disk_measure;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod store_prune;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod dns;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod doctor;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod env;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod evaluation;
#[cfg_attr(any(windows, feature = "inspect-only"), allow(dead_code))]
mod globalcfg;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod heavy;
#[cfg_attr(any(windows, feature = "inspect-only"), allow(dead_code))]
mod model;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod mcp;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod mcpcfg;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod migrate;
#[cfg_attr(any(windows, feature = "inspect-only"), allow(dead_code))]
mod naming;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod onboard;
#[cfg_attr(any(windows, feature = "inspect-only"), allow(dead_code))]
mod paths;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod ports;
#[cfg_attr(any(windows, feature = "inspect-only"), allow(dead_code))]
mod presets;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod prio;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod procinfo;
#[cfg_attr(any(windows, feature = "inspect-only"), allow(dead_code))]
mod project;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod proxy;
#[cfg_attr(any(windows, feature = "inspect-only"), allow(dead_code))]
mod recipes;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod githerd;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod ledger;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod selfupdate;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod settings;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod setup;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod state;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod supervisor;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod upstream;
#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
mod worktree;

// Runtime and inspection builds intentionally consume different parts of these shared schemas.
#[cfg_attr(all(unix, feature = "runtime", not(feature = "inspect-only")), allow(dead_code))]
mod repository;
#[cfg(any(test, all(unix, feature = "runtime", not(feature = "inspect-only"))))]
mod secret_keys;
#[cfg(any(windows, feature = "inspect-only"))]
mod inspection_cli;

fn main() {
    #[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
    runtime_main();
    #[cfg(any(windows, feature = "inspect-only"))]
    std::process::exit(inspection_cli::main());
    #[cfg(not(any(windows, feature = "inspect-only", all(unix, feature = "runtime"))))]
    compile_error!("enable runtime on Unix, or inspect-only for the read-only CLI");
}

#[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
fn runtime_main() {
    // CLI output piped into `head` or `grep -q` should end quietly, like any Unix tool, not panic
    // on a broken pipe. The daemon keeps Rust's default (SIGPIPE ignored, EPIPE as an error), so
    // a client that hangs up never kills it.
    if std::env::args().nth(1).as_deref() != Some("daemon") {
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    std::process::exit(cli::main());
}
