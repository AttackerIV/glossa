fn main() {
    println!("cargo:rerun-if-changed=assets/io.github.attackeriv.glossa.ico");

    #[cfg(windows)]
    {
        if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("assets/io.github.attackeriv.glossa.ico");
            if let Err(err) = res.compile() {
                panic!("failed to compile Windows icon resource: {err}");
            }
        }
    }
}
