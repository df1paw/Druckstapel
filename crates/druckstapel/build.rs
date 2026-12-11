// Windows: Programmsymbol in die .exe einbetten (auch beim Cross-Build, via windres)
fn main() {
    println!("cargo:rerun-if-changed=../../packaging/icons/druckstapel.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../packaging/icons/druckstapel.ico");
        res.set("ProductName", "Druckstapel");
        res.set("CompanyName", "Andreas Weller");
        res.set("LegalCopyright", "Copyright (c) 2026 Andreas Weller – https://www.andreas-weller.de");
        res.set("FileDescription", "Druckstapel – Druckaufträge sammeln und optimieren");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Symbol konnte nicht eingebettet werden: {e}");
        }
    }
}
