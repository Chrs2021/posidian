// gtk4-layer-shell 1.3, built for GTK 4.8 (out/gtk4-layer-shell/stage; on the phone beside the
// binary's other libraries). Linked directly, it comes before libwayland-client in the symbol
// lookup, as it requires (it wraps some of libwayland's calls).
fn main() {
    let stage = std::env::var("TITAN_LS_STAGE")
        .unwrap_or_else(|_| "/workspace/out/gtk4-layer-shell/stage/usr/local/lib/aarch64-linux-gnu".into());
    println!("cargo:rustc-link-search=native={stage}");
    println!("cargo:rustc-link-lib=dylib=gtk4-layer-shell");
    println!("cargo:rerun-if-env-changed=TITAN_LS_STAGE");
}
