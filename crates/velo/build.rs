//! Puts the icon and the version into the Windows program.

fn main() {
    println!("cargo::rerun-if-changed=../../assets/velo.ico");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let mut r = winresource::WindowsResource::new();
    r.set_icon_with_id("../../assets/velo.ico", "1");
    r.set("ProductName", "Velo").set("FileDescription", "Velo video player");
    if let Err(e) = r.compile() {
        println!("cargo::warning=no icon in the program: {e}");
    }
}
