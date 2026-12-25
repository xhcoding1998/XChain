fn main() {
    slint_build::compile("ui/app.slint").expect("Failed to compile Slint UI");

    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("../../assets/XChain.ico");
        res.set("ProductName", "X链 (XChain)");
        res.set("FileDescription", "X链 · 纯 Rust 高性能 Mihomo 代理客户端");
        res.set("OriginalFilename", "XChain.exe");
        let _ = res.compile();
    }
}
